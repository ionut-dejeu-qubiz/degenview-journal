//! Owns one selected chart's historical scan and rejects results after context changes.

use super::*;
use crate::host::trade_suggestion::scan::{JobError, ScanJob, ScanResult};
use crate::service::chart_series::Reader;

pub(super) struct ChartScan {
    chart_id: u64,
    jobs: Vec<(CommitContext, Option<ScanJob>)>,
    results: Vec<ScanResult>,
}

#[derive(Debug)]
pub(super) enum ScanError {
    NoChart,
    NoScripts,
    Unavailable,
    Changed,
    Job(JobError),
}

impl ChartScan {
    pub(super) fn start(
        workspace: &ChartWorkspace,
        requested: usize,
        now: Instant,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<Self, ScanError> {
        let chart = workspace.focused_market_chart().ok_or(ScanError::NoChart)?;
        let chart_id = chart.id;
        if workspace.replay.is_engaged() {
            return Err(ScanError::Unavailable);
        }
        let candidates: Vec<_> = workspace
            .suggestion_candidates()
            .into_iter()
            .filter(|candidate| candidate.id.0 == chart_id && candidate.signature.enabled)
            .collect();
        if candidates.is_empty() {
            return Err(ScanError::NoScripts);
        }
        let market = &candidates[0].signature.market;
        let timeframe = candidates[0].signature.timeframe;
        let snapshot = Reader::new(market, timeframe)
            .chart(now)
            .ok_or(ScanError::Unavailable)?;
        let mut jobs = Vec::new();
        for candidate in candidates {
            let context = CommitContext {
                id: candidate.id,
                signature: candidate.signature,
            };
            if !workspace.suggestion_context_is_current(&context)
                || !workspace
                    .suggestion_runs
                    .slots
                    .get(&context.id)
                    .is_some_and(|slot| slot.confirmed)
            {
                return Err(ScanError::Unavailable);
            }
            let signature = &context.signature;
            let config = Configuration::new(
                signature.source.clone(),
                signature
                    .inputs
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone().into()))
                    .collect(),
                signature.market.clone(),
                signature.timeframe,
            )
            .map_err(|_| ScanError::Unavailable)?;
            let instrument = crate::model::paper::PaperInstrument::chart(
                signature.market.as_str(),
                signature.market.as_str(),
                signature.market.source(),
            );
            let description = config
                .describe(
                    signature.instance_id.clone(),
                    candidate.name,
                    instrument.quote_currency(),
                    instrument.tick_size,
                )
                .map_err(|_| ScanError::Unavailable)?;
            jobs.push((
                context,
                Some(ScanJob::start(
                    config,
                    description,
                    snapshot.clone(),
                    requested,
                    now_ms,
                    Some(workspace.store.clone()),
                    notify.clone(),
                )),
            ));
        }
        Ok(Self {
            chart_id,
            jobs,
            results: Vec::new(),
        })
    }

    pub(super) fn poll(
        &mut self,
        workspace: &ChartWorkspace,
    ) -> Option<Result<Vec<ScanResult>, ScanError>> {
        if !self.is_current(workspace) {
            return Some(Err(ScanError::Changed));
        }
        for (_, pending) in &mut self.jobs {
            if let Some(job) = pending
                && let Some(result) = job.poll()
            {
                *pending = None;
                match result {
                    Ok(result) => self.results.push(result),
                    Err(error) => return Some(Err(ScanError::Job(error))),
                }
            }
        }
        self.jobs
            .iter()
            .all(|(_, job)| job.is_none())
            .then(|| Ok(std::mem::take(&mut self.results)))
    }

    pub(super) fn is_current(&self, workspace: &ChartWorkspace) -> bool {
        workspace.focused_market_chart().map(|chart| chart.id) == Some(self.chart_id)
            && !workspace.replay.is_engaged()
            && !self
                .jobs
                .iter()
                .any(|(context, _)| !workspace.suggestion_context_is_current(context))
            && workspace
                .suggestion_candidates()
                .iter()
                .filter(|candidate| candidate.id.0 == self.chart_id && candidate.signature.enabled)
                .count()
                == self.jobs.len()
    }
}
