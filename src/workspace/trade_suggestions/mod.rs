//! Owns the suggestion runners of one tab and retires them before replacing a run.

pub(super) mod panel;
mod scan;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::host::paper::{PaperHost, linked::LinkedSubmissionError};
use crate::host::trade_suggestion::CommitPermit;
use crate::host::trade_suggestion::execution::{Configuration, ConfigurationError};
use crate::host::trade_suggestion::runner::Runner;
use crate::model::paper::PaperOrderRequest;
use crate::model::pine::instance::StoredInput;
use crate::model::trade_suggestion::{DecisionCommand, DecisionOutcome, SignalKey, Suggestion};
use crate::service::notify::Notify;
use crate::store::scripts::registry::LibraryRegistry;
use crate::store::trade_suggestion::PaperCommit;
use crate::workspace::{ChartWorkspace, PersistedWorkspace};
use degenview_bars::kind::DataClass;
use degenview_market_core::{Timeframe, VenueSymbol};

type SlotId = (u64, u64);
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_PENDING_ALERT_REQUESTS: usize = 64;

#[derive(Clone, PartialEq)]
struct Signature {
    instance_id: String,
    chart_generation: u64,
    enabled: bool,
    source: Arc<str>,
    inputs: HashMap<String, StoredInput>,
    market: VenueSymbol,
    timeframe: Timeframe,
    standard_ohlc: bool,
    tradable: bool,
    library_revision: u64,
}

struct Candidate {
    id: SlotId,
    signature: Signature,
    name: String,
    alerts_enabled: bool,
}

/// A durable suggestion commit paired with its exact local source chart generation.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SuggestionAlertRequest {
    pub suggestion: Suggestion,
    pub chart_id: u64,
    pub chart_generation: u64,
}

/// A worker's immutable execution context, checked again under the workspace lock at commit.
#[derive(Clone)]
pub(crate) struct CommitContext {
    id: SlotId,
    signature: Signature,
}

impl CommitContext {
    pub(crate) fn library_revision(&self) -> u64 {
        self.signature.library_revision
    }

    pub(crate) fn market(&self) -> &VenueSymbol {
        &self.signature.market
    }
    pub(crate) fn timeframe(&self) -> Timeframe {
        self.signature.timeframe
    }
}

struct Slot {
    signature: Signature,
    checked_generation: u64,
    confirmed: bool,
    requested_generation: Option<u64>,
    runner: Option<Runner>,
    error: Option<ConfigurationError>,
}

struct Retired {
    instance_id: String,
    runner: Runner,
    retry_at: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Runs {
    slots: HashMap<SlotId, Slot>,
    retired: Vec<Retired>,
}

impl ChartWorkspace {
    pub(crate) fn take_suggestion_alert_requests(&mut self) -> Vec<SuggestionAlertRequest> {
        std::mem::take(&mut self.suggestion_pane.alert_requests)
    }

    /// A Paper handoff must originate from the focused chart's currently monitored run.
    pub(crate) fn suggestion_can_open_ticket(&self, key: &SignalKey, now_ms: i64) -> bool {
        let Some(chart) = self.focused_market_chart() else {
            return false;
        };
        !self.replay.is_engaged()
            && self
                .suggestion_runs
                .slots
                .iter()
                .any(|(&(chart_id, _), slot)| {
                    chart_id == chart.id
                        && slot.confirmed
                        && slot.runner.as_ref().is_some_and(|runner| {
                            runner.run_key() == &key.run && runner.acceptance_available(now_ms)
                        })
                })
    }
    #[cfg(test)]
    pub(crate) fn install_suggestion_runner_for_test(
        &mut self,
        chart: u64,
        script: u64,
        runner: Runner,
    ) {
        let candidate = self
            .suggestion_candidates()
            .into_iter()
            .find(|candidate| candidate.id == (chart, script))
            .expect("candidate");
        self.suggestion_runs.slots.insert(
            candidate.id,
            Slot {
                signature: candidate.signature,
                checked_generation: 0,
                confirmed: true,
                requested_generation: None,
                runner: Some(runner),
                error: None,
            },
        );
    }
    pub(crate) fn start_suggestion_acceptance(
        &mut self,
        key: SignalKey,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<(), SignalKey> {
        let Some(runner) = self
            .suggestion_runs
            .slots
            .values_mut()
            .filter_map(|slot| slot.runner.as_mut())
            .find(|runner| runner.run_key() == &key.run)
        else {
            return Err(key);
        };
        runner.start_decision(key, DecisionCommand::Accept, now_ms, notify)
    }

    pub(crate) fn poll_suggestion_decision(
        &mut self,
        key: &SignalKey,
    ) -> Option<Result<DecisionOutcome, crate::host::trade_suggestion::MonitorError>> {
        self.suggestion_runs
            .slots
            .values_mut()
            .filter_map(|slot| slot.runner.as_mut())
            .find(|runner| runner.run_key() == &key.run)?
            .poll_decision(key)
    }

    pub(crate) fn start_suggestion_paper(
        &mut self,
        host: Arc<Mutex<PaperHost>>,
        key: SignalKey,
        request: PaperOrderRequest,
        paper_guard: Option<crate::host::trade_suggestion::PaperCommitGuard>,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<(), (SignalKey, PaperOrderRequest)> {
        // The unbound path is retained only for worker tests that exercise the feed permit.
        #[cfg(not(test))]
        if paper_guard.is_none() {
            return Err((key, request));
        }
        let Some(runner) = self
            .suggestion_runs
            .slots
            .values_mut()
            .filter_map(|slot| slot.runner.as_mut())
            .find(|runner| runner.run_key() == &key.run)
        else {
            return Err((key, request));
        };
        runner.start_paper(host, key, request, paper_guard, now_ms, notify)
    }

    pub(crate) fn poll_suggestion_paper(
        &mut self,
        key: &SignalKey,
    ) -> Option<Result<PaperCommit, LinkedSubmissionError>> {
        let result = self
            .suggestion_runs
            .slots
            .values_mut()
            .filter_map(|slot| slot.runner.as_mut())
            .chain(
                self.suggestion_runs
                    .retired
                    .iter_mut()
                    .map(|old| &mut old.runner),
            )
            .find(|runner| runner.run_key() == &key.run)
            .and_then(|runner| runner.poll_paper(key));
        if result.is_some() {
            self.finish_suggestion_ticket_submission(key);
        }
        result
    }
    /// Called only while the matching chart publication is fenced against concurrent updates.
    pub(crate) fn suggestion_acceptance_feed_current(
        &self,
        context: &CommitContext,
        snapshot: Option<&crate::service::chart_series::ChartSnapshot>,
        now_ms: i64,
    ) -> bool {
        self.suggestion_runs
            .slots
            .get(&context.id)
            .is_some_and(|slot| {
                slot.confirmed
                    && slot.signature == context.signature
                    && slot
                        .runner
                        .as_ref()
                        .is_some_and(|runner| runner.acceptance_snapshot_current(snapshot, now_ms))
            })
    }
    pub(crate) fn set_suggestions_enabled(
        &mut self,
        chart_id: u64,
        script_id: u64,
        enabled: bool,
    ) -> Result<bool, getrandom::Error> {
        let Some(chart) = self.charts.iter_mut().find(|chart| chart.id == chart_id) else {
            return Ok(false);
        };
        chart.chart.set_suggestions_enabled(script_id, enabled)
    }

    pub(crate) fn set_suggestion_alerts_enabled(
        &mut self,
        chart_id: u64,
        script_id: u64,
        enabled: bool,
    ) -> bool {
        let Some(chart) = self.charts.iter_mut().find(|chart| chart.id == chart_id) else {
            return false;
        };
        chart
            .chart
            .set_suggestion_alerts_enabled(script_id, enabled)
    }

    #[cfg(test)]
    pub(crate) fn suggestion_context_for_test(
        &self,
        chart: u64,
        script: u64,
    ) -> Option<CommitContext> {
        self.suggestion_candidates()
            .into_iter()
            .find(|candidate| candidate.id == (chart, script))
            .map(|candidate| CommitContext {
                id: candidate.id,
                signature: candidate.signature,
            })
    }

    pub(crate) fn suggestion_context_is_current(&self, context: &CommitContext) -> bool {
        if self.replay.is_engaged() {
            return false;
        }
        let candidates = self.suggestion_candidates();
        let mut matches = candidates
            .iter()
            .filter(|candidate| candidate.id == context.id);
        let Some(candidate) = matches.next() else {
            return false;
        };
        matches.next().is_none()
            && candidates
                .iter()
                .filter(|candidate| {
                    candidate.signature.instance_id == context.signature.instance_id
                })
                .count()
                == 1
            && candidate.signature == context.signature
            && candidate.signature.enabled
            && candidate.signature.tradable
            && candidate.signature.standard_ohlc
    }

    fn suggestion_candidates(&self) -> Vec<Candidate> {
        let revision = LibraryRegistry::revision();
        let mut candidates = Vec::new();
        for chart in &self.charts {
            let timeframe = chart.timeframe_in(self.shared_timeframe);
            let market = chart.venue_symbol().for_timeframe(timeframe);
            let chart_type = chart.chart.effective_chart_type(chart.source);
            for script in chart.chart.pine_instances() {
                let Some(instance_id) = &script.suggestion_instance_id else {
                    continue;
                };
                candidates.push(Candidate {
                    id: (chart.id, script.id),
                    signature: Signature {
                        instance_id: instance_id.clone(),
                        chart_generation: chart.generation,
                        enabled: script.suggestion_enabled,
                        source: script.source.clone(),
                        inputs: script.inputs.clone(),
                        market: market.clone(),
                        timeframe,
                        standard_ohlc: chart_type.data_class() == DataClass::StandardOhlc,
                        tradable: chart.is_market()
                            && !chart.is_unlisted()
                            && Self::supports_paper_trading(chart.source),
                        library_revision: revision,
                    },
                    name: script.name.clone(),
                    alerts_enabled: script.suggestion_alerts_enabled,
                });
            }
        }
        candidates
    }

    /// Returns whether any changed local suggestion state needs a session save.
    pub(crate) fn tick_suggestions(
        &mut self,
        now: Instant,
        now_ms: i64,
        visible: bool,
        saved_generation: u64,
        mut saved: impl FnMut(&PersistedWorkspace, u64, u64) -> bool,
        mut permit: impl FnMut(CommitContext) -> Arc<dyn CommitPermit>,
        notify: Option<Notify>,
    ) -> bool {
        let candidates = self.suggestion_candidates();
        let requires_check = candidates.iter().any(|candidate| {
            self.suggestion_runs
                .slots
                .get(&candidate.id)
                .is_none_or(|slot| {
                    slot.signature != candidate.signature
                        || slot.checked_generation != saved_generation
                })
        });
        // A tab snapshot can contain drawings; take it only when a run or saved session changed.
        let snapshot = requires_check.then(|| self.persisted());
        let mut needs_save = std::mem::take(&mut self.suggestion_pane.save_requested);
        let retained: HashSet<_> = candidates.iter().map(|candidate| candidate.id).collect();
        let removed: Vec<_> = self
            .suggestion_runs
            .slots
            .keys()
            .filter(|id| !retained.contains(id))
            .copied()
            .collect();
        for id in removed {
            if let Some(slot) = self.suggestion_runs.slots.remove(&id) {
                self.suggestion_runs.retire(slot, now_ms, notify.clone());
                needs_save = true;
            }
        }
        self.suggestion_runs
            .poll_retired(now, now_ms, notify.clone());
        for candidate in candidates {
            let changed = self
                .suggestion_runs
                .slots
                .get(&candidate.id)
                .is_some_and(|slot| slot.signature != candidate.signature);
            if changed && let Some(slot) = self.suggestion_runs.slots.remove(&candidate.id) {
                self.suggestion_runs.retire(slot, now_ms, notify.clone());
            }
            let blocked = self
                .suggestion_runs
                .retired
                .iter()
                .any(|old| old.instance_id == candidate.signature.instance_id);
            let slot = self
                .suggestion_runs
                .slots
                .entry(candidate.id)
                .or_insert_with(|| Slot {
                    signature: candidate.signature.clone(),
                    checked_generation: u64::MAX,
                    confirmed: false,
                    requested_generation: None,
                    runner: None,
                    error: None,
                });
            if slot.checked_generation != saved_generation {
                slot.confirmed = snapshot
                    .as_ref()
                    .is_some_and(|snapshot| saved(snapshot, candidate.id.0, candidate.id.1));
                slot.checked_generation = saved_generation;
            }
            if !slot.confirmed {
                if slot.requested_generation != Some(saved_generation) {
                    needs_save = true;
                    slot.requested_generation = Some(saved_generation);
                }
                if let Some(mut runner) = slot.runner.take() {
                    runner.suspend(now_ms, notify.clone());
                    self.suggestion_runs.retired.push(Retired {
                        instance_id: slot.signature.instance_id.clone(),
                        runner,
                        retry_at: None,
                    });
                }
                continue;
            }
            if !slot.signature.enabled || !slot.signature.tradable || !slot.signature.standard_ohlc
            {
                continue;
            }
            if slot.runner.is_none() && slot.error.is_none() && !blocked {
                let config = Configuration::new(
                    slot.signature.source.clone(),
                    slot.signature
                        .inputs
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone().into()))
                        .collect(),
                    slot.signature.market.clone(),
                    slot.signature.timeframe,
                );
                let instrument = crate::model::paper::PaperInstrument::chart(
                    slot.signature.market.as_str(),
                    slot.signature.market.as_str(),
                    slot.signature.market.source(),
                );
                match config.and_then(|config| {
                    Runner::new(
                        self.store.clone(),
                        slot.signature.instance_id.clone(),
                        candidate.name.clone(),
                        instrument.quote_currency(),
                        instrument.tick_size,
                        config,
                        permit(CommitContext {
                            id: candidate.id,
                            signature: slot.signature.clone(),
                        }),
                    )
                }) {
                    Ok(runner) => slot.runner = Some(runner),
                    Err(error) => slot.error = Some(error),
                }
            }
            if let Some(runner) = &mut slot.runner {
                runner.set_script_name(candidate.name);
                runner.tick(
                    now,
                    now_ms,
                    visible,
                    self.replay.is_engaged(),
                    notify.clone(),
                );
                let published = runner.take_published();
                if candidate.alerts_enabled {
                    for suggestion in published {
                        if self.suggestion_pane.alert_requests.len() < MAX_PENDING_ALERT_REQUESTS {
                            self.suggestion_pane
                                .alert_requests
                                .push(SuggestionAlertRequest {
                                    suggestion,
                                    chart_id: candidate.id.0,
                                    chart_generation: slot.signature.chart_generation,
                                });
                        }
                    }
                }
            }
        }
        needs_save
    }
}

impl Runs {
    fn retire(&mut self, mut slot: Slot, now_ms: i64, notify: Option<Notify>) {
        if let Some(mut runner) = slot.runner.take() {
            runner.suspend(now_ms, notify);
            self.retired.push(Retired {
                instance_id: slot.signature.instance_id,
                runner,
                retry_at: None,
            });
        }
    }

    fn poll_retired(&mut self, now: Instant, now_ms: i64, notify: Option<Notify>) {
        self.retired.retain_mut(|old| {
            if let Some(retry_at) = old.retry_at {
                if now < retry_at {
                    return true;
                }
                old.runner.suspend(now_ms, notify.clone());
                old.retry_at = None;
            }
            match old.runner.poll_retirement() {
                Some(Ok(())) => false,
                Some(Err(_)) => {
                    old.retry_at = Some(now + RETRY_DELAY);
                    true
                }
                None => true,
            }
        });
    }
}

#[cfg(test)]
mod tests;
