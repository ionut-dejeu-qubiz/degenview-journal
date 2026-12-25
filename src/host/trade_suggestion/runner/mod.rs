//! Coordinates the shared chart reader, Pine worker and ledger worker for one enabled run.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::host::paper::{PaperHost, linked::LinkedSubmissionError};
use crate::host::trade_suggestion::execution::{
    Configuration, ConfigurationError, Executor, Output,
};
use crate::host::trade_suggestion::feed::{ChartFeed, Frame, Read};
use crate::host::trade_suggestion::{
    CommitPermit, Continuity, FeedFreshness, Monitor, MonitorError, RunDescription,
};
use crate::model::paper::PaperOrderRequest;
use crate::model::trade_suggestion::{
    DecisionCommand, DecisionOutcome, RunKey, SignalKey, Suggestion,
};
use crate::service::notify::Notify;
use crate::store::SharedStore;
use crate::store::trade_suggestion::PaperCommit;
use degenview_pine::suggestion::Batch;

const RETRY_DELAY: Duration = Duration::from_secs(1);
const WORKSPACE_RETRY_DELAY: Duration = Duration::from_millis(25);

pub enum Status {
    Loading,
    Monitoring,
    Unavailable,
    ScriptFailed,
    ExecutionFailed,
    StoreFailed,
}

enum Work {
    Idle,
    Executing,
    Saving {
        frame: Frame,
        batch: Batch,
        running: bool,
        retry_at: Instant,
    },
}

/// Owns one enabled configuration. The workspace must call `tick` while visible and call
/// `suspend` on hide, replay, disable, replacement or removal.
pub struct Runner {
    store: SharedStore,
    description: RunDescription,
    feed: ChartFeed,
    executor: Executor,
    monitor: Monitor,
    work: Work,
    suspended: bool,
    draining: bool,
    terminal: bool,
    decision_key: Option<SignalKey>,
    paper_key: Option<SignalKey>,
    pub status: Status,
    published: Vec<Suggestion>,
}

impl Runner {
    #[cfg(test)]
    pub(crate) fn test_feed_mut(&mut self) -> &mut ChartFeed {
        &mut self.feed
    }

    #[cfg(test)]
    pub(crate) fn test_monitor_mut(&mut self) -> &mut Monitor {
        &mut self.monitor
    }

    #[cfg(test)]
    pub(crate) fn test_set_clock(&mut self, clock: Arc<dyn Fn() -> i64 + Send + Sync>) {
        self.monitor.clock = clock;
    }
    pub fn run_key(&self) -> &RunKey {
        &self.description.key
    }
    pub fn new(
        store: SharedStore,
        instance_id: String,
        script_name: String,
        quote_currency: String,
        tick_size: f64,
        config: Configuration,
        permit: Arc<dyn CommitPermit>,
    ) -> Result<Self, ConfigurationError> {
        let description = config.describe(instance_id, script_name, quote_currency, tick_size)?;
        let mut monitor = Monitor::default();
        monitor.set_commit_permit(permit);
        Ok(Self {
            store,
            description,
            feed: ChartFeed::new(config.market().clone(), config.timeframe()),
            executor: Executor::new(config),
            monitor,
            work: Work::Idle,
            suspended: false,
            draining: false,
            terminal: false,
            decision_key: None,
            paper_key: None,
            status: Status::Loading,
            published: Vec::new(),
        })
    }

    /// Signals committed by the latest monitor pass, drained once by the owning workspace.
    pub(crate) fn take_published(&mut self) -> Vec<Suggestion> {
        std::mem::take(&mut self.published)
    }

    /// Stops acquisition and schedules closure of open windows even if this runner is dropped.
    pub fn suspend(&mut self, now_ms: i64, notify: Option<Notify>) {
        self.feed.suspend(now_ms);
        self.suspend_monitor(now_ms, notify);
    }

    /// Once retirement is requested, a replacement with this instance identity must wait for
    /// the interruption transaction and any revoked ledger worker to finish.
    pub fn poll_retirement(&mut self) -> Option<Result<(), MonitorError>> {
        if !self.suspended {
            return None;
        }
        if let Some(Err(error)) = self.monitor.poll_interruption() {
            self.suspended = false;
            return Some(Err(error));
        }
        if self.draining && self.monitor.poll().is_some() {
            self.draining = false;
        }
        if self.draining || self.monitor.interruption_pending() || self.monitor.paper_pending() {
            None
        } else {
            Some(Ok(()))
        }
    }

    // A loading or temporarily stale chart must keep its reader, so the chart can publish again.
    fn suspend_monitor(&mut self, now_ms: i64, notify: Option<Notify>) {
        if self.suspended {
            return;
        }
        self.executor.stop();
        self.draining |= matches!(self.work, Work::Saving { running: true, .. });
        self.work = Work::Idle;
        let at_ms = self.feed.interrupted_at_ms().unwrap_or(now_ms);
        self.monitor.suspend(
            self.store.clone(),
            self.description.key.clone(),
            at_ms,
            notify,
        );
        self.suspended = true;
    }

    pub fn acceptance_available(&self, now_ms: i64) -> bool {
        !self.suspended
            && !self.terminal
            && matches!(self.work, Work::Idle)
            && self.monitor.acceptance_available(now_ms)
    }

    pub fn acceptance_request_available(&self, now_ms: i64) -> bool {
        !self.suspended && !self.terminal && self.monitor.acceptance_request_available(now_ms)
    }

    pub fn acceptance_snapshot_current(
        &self,
        snapshot: Option<&crate::service::chart_series::ChartSnapshot>,
        now_ms: i64,
    ) -> bool {
        !self.suspended
            && !self.terminal
            && matches!(self.work, Work::Idle)
            && self.feed.acceptance_snapshot_current(snapshot, now_ms)
    }

    /// An acceptance may be queued only after the current observation has been persisted. The
    /// commit permit rechecks the fenced chart and workspace when the worker actually runs.
    pub fn start_decision(
        &mut self,
        key: SignalKey,
        command: DecisionCommand,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<(), SignalKey> {
        if command == DecisionCommand::Accept && !self.acceptance_available(now_ms) {
            return Err(key);
        }
        self.monitor
            .start_decision(self.store.clone(), key.clone(), command, notify)?;
        self.decision_key = Some(key);
        Ok(())
    }

    pub fn poll_decision(
        &mut self,
        key: &SignalKey,
    ) -> Option<Result<DecisionOutcome, MonitorError>> {
        if self.decision_key.as_ref() != Some(key) {
            return None;
        }
        let result = self.monitor.poll_decision()?;
        self.decision_key = None;
        Some(result)
    }

    pub(crate) fn start_paper(
        &mut self,
        host: Arc<Mutex<PaperHost>>,
        key: SignalKey,
        request: PaperOrderRequest,
        paper_guard: Option<crate::host::trade_suggestion::PaperCommitGuard>,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<(), (SignalKey, PaperOrderRequest)> {
        if !self.acceptance_available(now_ms) {
            return Err((key, request));
        }
        self.monitor
            .start_paper(host, key.clone(), request, paper_guard, notify)?;
        self.paper_key = Some(key);
        Ok(())
    }

    pub(crate) fn poll_paper(
        &mut self,
        key: &SignalKey,
    ) -> Option<Result<PaperCommit, LinkedSubmissionError>> {
        if self.paper_key.as_ref() != Some(key) {
            return None;
        }
        let result = self.monitor.poll_paper()?;
        self.paper_key = None;
        Some(result)
    }

    pub fn set_script_name(&mut self, name: String) {
        self.description.script_name = name;
    }

    /// Does no Pine execution or SQLite work on the caller's thread.
    pub fn tick(
        &mut self,
        now: Instant,
        now_ms: i64,
        visible: bool,
        replay: bool,
        notify: Option<Notify>,
    ) {
        if let Some(result) = self.monitor.poll_interruption()
            && let Err(error) = result
            && !matches!(error, MonitorError::Obsolete)
        {
            let _ = error;
            self.status = Status::StoreFailed;
            self.suspended = false;
        }
        if self.draining {
            if self.monitor.poll().is_some() {
                self.draining = false;
            } else {
                return;
            }
        }
        if self.terminal {
            return;
        }
        let offered = match self.feed.read(now, now_ms, visible, replay) {
            Read::Unavailable(reason) => {
                self.suspend_monitor(now_ms, notify);
                if !matches!(self.status, Status::StoreFailed) {
                    let _ = reason;
                    self.status = Status::Unavailable;
                }
                return;
            }
            Read::Ready(frame) => {
                self.suspended = false;
                Some(frame)
            }
            Read::Busy | Read::Unchanged => None,
        };

        let work = std::mem::replace(&mut self.work, Work::Idle);
        self.work = match work {
            Work::Idle => {
                if let Some(frame) = offered {
                    match self.executor.start(frame, notify.clone()) {
                        Ok(()) => Work::Executing,
                        Err(frame) => {
                            self.feed.finish(&frame, false, now_ms);
                            self.status = Status::Loading;
                            Work::Idle
                        }
                    }
                } else {
                    Work::Idle
                }
            }
            Work::Executing => match self.executor.poll() {
                None => Work::Executing,
                Some(Err(error)) => {
                    self.suspend(now_ms, notify);
                    self.terminal = true;
                    let _ = error;
                    self.status = Status::ExecutionFailed;
                    Work::Idle
                }
                Some(Ok(Output { frame, update })) => {
                    if let Some(error) = update.error {
                        self.feed.finish(&frame, false, now_ms);
                        self.suspend(now_ms, notify);
                        self.terminal = true;
                        let _ = error;
                        self.status = Status::ScriptFailed;
                        Work::Idle
                    } else if !self.feed.is_current(&frame, now_ms) {
                        self.suspend(now_ms, notify);
                        self.status = Status::Loading;
                        Work::Idle
                    } else {
                        Work::Saving {
                            frame,
                            batch: update.batch,
                            running: false,
                            retry_at: now,
                        }
                    }
                }
            },
            Work::Saving {
                frame,
                batch,
                mut running,
                mut retry_at,
            } => {
                if running && let Some(result) = self.monitor.poll() {
                    running = false;
                    match result {
                        Ok(applied) => {
                            self.published.extend(applied.published);
                            if self.feed.finish(&frame, true, now_ms) {
                                self.status = Status::Monitoring;
                                return;
                            }
                            self.suspend(now_ms, notify);
                            self.status = Status::Loading;
                            return;
                        }
                        Err(MonitorError::Obsolete) => {
                            self.suspend(now_ms, notify);
                            self.status = Status::Loading;
                            return;
                        }
                        Err(MonitorError::WorkspaceBusy) => {
                            retry_at = now + WORKSPACE_RETRY_DELAY;
                        }
                        Err(error) => {
                            let _ = error;
                            self.status = Status::StoreFailed;
                            retry_at = now + RETRY_DELAY;
                        }
                    }
                }
                if !running && now >= retry_at {
                    let continuity = frame
                        .interrupted_at_ms
                        .map_or(Continuity::Verified, |at_ms| Continuity::Interrupted {
                            at_ms,
                        });
                    let freshness = FeedFreshness {
                        as_of_ms: frame.as_of_ms,
                        fresh_until_ms: frame.fresh_until_ms,
                    };
                    running = self
                        .monitor
                        .start_fresh(
                            self.store.clone(),
                            self.description.clone(),
                            batch.clone(),
                            continuity,
                            frame.observed_ms,
                            freshness,
                            notify,
                        )
                        .is_ok();
                }
                Work::Saving {
                    frame,
                    batch,
                    running,
                    retry_at,
                }
            }
        };
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.suspend(crate::clock::now_ms(), None);
    }
}

#[cfg(test)]
mod tests;
