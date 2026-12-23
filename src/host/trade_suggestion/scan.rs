//! Reconstructs historical suggestion windows without writing to the live ledger.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use degenview_pine::suggestion::Batch;

use super::execution::{Configuration, ScanFailure, scan_history};
use super::{Rejection, RunDescription, make_signal};
use crate::model::trade_suggestion::{RuleMonitor, Suggestion};
use crate::service::chart_series::ChartSnapshot;
use crate::service::notify::Notify;
use crate::service::work_queue::{Pending, SCRIPTS};
use degenview_market_core::market::bucket::Calendar;

/// A scan owns its snapshot and never writes to the live suggestion ledger.
pub(crate) struct ScanJob {
    cancellation: Arc<AtomicBool>,
    pending: Pending<Result<ScanResult, JobError>>,
}

pub(crate) struct ScanResult {
    pub requested_bars: usize,
    pub available_bars: usize,
    pub suggestions: Vec<Suggestion>,
    pub rejected: Vec<(i64, Rejection)>,
}

#[derive(Debug)]
pub(crate) enum JobError {
    Unavailable,
    Gap,
    Execution(ScanFailure),
    Storage(rusqlite::Error),
    WorkerStopped,
}

impl ScanJob {
    pub(crate) fn start(
        config: Configuration,
        description: RunDescription,
        snapshot: ChartSnapshot,
        requested_bars: usize,
        now_ms: i64,
        store: Option<crate::store::SharedStore>,
        notify: Option<Notify>,
    ) -> Self {
        let cancellation = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&cancellation);
        let pending = SCRIPTS.start(notify, move || {
            let data = snapshot.snapshot;
            if !snapshot.warmed || data.error.is_some() || data.freshness.gap || requested_bars == 0
            {
                return Err(JobError::Unavailable);
            }
            let as_of = data
                .freshness
                .as_of_ms
                .filter(|as_of| *as_of <= now_ms)
                .ok_or(JobError::Unavailable)?;
            let delay = config
                .market()
                .source()
                .settle_delay_ms()
                .ok_or(JobError::Unavailable)?;
            if data
                .bars
                .windows(2)
                .any(|pair| pair[0].close_time >= pair[1].close_time)
            {
                return Err(JobError::Gap);
            }
            let settled = data
                .bars
                .partition_point(|bar| bar.close_time.saturating_add(delay) <= as_of);
            let bars = &data.bars[..settled];
            if bars.is_empty() {
                return Err(JobError::Unavailable);
            }
            let calendar = Calendar {
                grid: config.market().grid(),
                timeframe: config.timeframe(),
            };
            if bars.iter().any(|bar| bar.open_time >= bar.close_time)
                || bars
                    .windows(2)
                    .any(|pair| calendar.after(pair[0].open_time, 1.0) != pair[1].open_time)
            {
                return Err(JobError::Gap);
            }
            let (mut suggestions, rejected) =
                scan_history(&config, description, bars, requested_bars, as_of, stop)
                    .map_err(JobError::Execution)?;
            if let Some(store) = store {
                let store = degenview_market_core::lock::lock(&store);
                for suggestion in &mut suggestions {
                    if let Some(saved) = store
                        .scanned_acceptance(&suggestion.key)
                        .map_err(JobError::Storage)?
                    {
                        if saved.terms != suggestion.terms {
                            return Err(JobError::Unavailable);
                        }
                        *suggestion = saved;
                    }
                }
            }
            Ok(ScanResult {
                requested_bars,
                available_bars: bars.len().min(requested_bars),
                suggestions,
                rejected,
            })
        });
        Self {
            cancellation,
            pending,
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<ScanResult, JobError>> {
        self.pending.poll_or(|| Err(JobError::WorkerStopped))
    }

    pub(crate) fn cancel(&self) {
        self.cancellation.store(true, Ordering::Release);
    }
}

impl Drop for ScanJob {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A separate accumulator is needed for each script instance and candle sequence.
/// Callers must supply contiguous confirmed bars, including a warm-up prefix.
pub(crate) struct Scan {
    description: RunDescription,
    first_result_close_ms: i64,
    last_close_ms: Option<i64>,
    rules: BTreeMap<String, RuleMonitor>,
    open: HashMap<String, usize>,
    results: Vec<Suggestion>,
    rejected: Vec<(i64, Rejection)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScanError {
    IncompleteObservations,
    InvalidObservations,
}

impl Scan {
    pub(crate) fn new(description: RunDescription, first_result_close_ms: i64) -> Self {
        Self {
            description,
            first_result_close_ms,
            last_close_ms: None,
            rules: BTreeMap::new(),
            open: HashMap::new(),
            results: Vec::new(),
            rejected: Vec::new(),
        }
    }

    /// Batches must be ordered and complete. A rebuild after the first batch or an overflow
    /// invalidates the entire scan, since silently skipping observations can invent signals.
    pub(crate) fn push(&mut self, batch: &Batch) -> Result<(), ScanError> {
        if batch.overflowed || (batch.rebuilt && self.last_close_ms.is_some()) {
            return Err(ScanError::IncompleteObservations);
        }
        let mut last = self.last_close_ms;
        let mut known: HashSet<String> = self.rules.keys().cloned().collect();
        for bar in &batch.bars {
            if bar.open_ms >= bar.close_ms || last.is_some_and(|time| bar.close_ms <= time) {
                return Err(ScanError::InvalidObservations);
            }
            let mut ids = HashSet::new();
            if bar.rules.iter().any(|rule| !ids.insert(rule.id.clone())) || !known.is_subset(&ids) {
                return Err(ScanError::IncompleteObservations);
            }
            known = ids;
            last = Some(bar.close_ms);
        }

        for bar in &batch.bars {
            for observation in &bar.rules {
                let mut index = self.open.get(&observation.id).copied();
                if let Some(i) = index {
                    self.results[i].window.advance_time(bar.close_ms);
                    if self.results[i].window.expiry.is_some() {
                        self.open.remove(&observation.id);
                        index = None;
                    }
                }
                let rule = self.rules.entry(observation.id.clone()).or_default();
                let edge = rule.confirmed_bar(
                    bar.close_ms,
                    observation.trigger,
                    observation.valid,
                    true,
                    index.map(|i| &mut self.results[i].window),
                );
                if index.is_some_and(|i| self.results[i].window.expiry.is_some()) {
                    self.open.remove(&observation.id);
                }
                if edge {
                    match make_signal(
                        &self.description,
                        observation,
                        bar.close_ms,
                        bar.close_ms,
                        bar.close_ms,
                    ) {
                        Ok(entry) => {
                            self.open.insert(observation.id.clone(), self.results.len());
                            self.results.push(entry);
                        }
                        Err(reason) => self.rejected.push((bar.close_ms, reason)),
                    }
                }
            }
            self.last_close_ms = Some(bar.close_ms);
        }
        Ok(())
    }

    /// Warm-up signals participate in window reconstruction but are omitted from results.
    pub(crate) fn finish(mut self) -> (Vec<Suggestion>, Vec<(i64, Rejection)>) {
        self.results
            .retain(|entry| entry.key.close_ms >= self.first_result_close_ms);
        self.rejected
            .retain(|(close_ms, _)| *close_ms >= self.first_result_close_ms);
        (self.results, self.rejected)
    }
}
