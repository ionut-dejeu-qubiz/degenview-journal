//! Background application of committed Pine observations to the local ledger.

pub(crate) mod deadlines;
pub(crate) mod execution;
pub(crate) mod feed;
pub(crate) mod history;
pub(crate) mod runner;
pub(crate) mod scan;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::host::paper::{PaperHost, linked::LinkedSubmissionError};
use crate::model::paper::PaperOrderRequest;
use crate::model::paper::ticket::is_aligned;
use crate::model::trade_suggestion::{
    Decision, DecisionCommand, DecisionOutcome, EntryType, EntryWindow, ExpiryReason, Prices,
    RuleMonitor, RunCursor, RunKey, Side, SignalKey, SignalTerms, Suggestion,
};
use crate::service::notify::Notify;
use crate::service::work_queue::{self, Pending};
use crate::store::trade_suggestion::{DecisionEvidence, LedgerError, PaperCommit, WindowUpdate};
use crate::store::{SharedStore, Store};
use degenview_market_core::lock::lock;
use degenview_pine::suggestion::{Batch, Observation};

#[derive(Clone)]
pub struct RunDescription {
    pub key: RunKey,
    pub script_name: String,
    pub quote_currency: String,
    pub tick_size: f64,
    pub inputs: BTreeMap<String, serde_json::Value>,
}

/// A feed owner must explicitly say when the observed candle sequence is no longer continuous.
#[derive(Clone, Copy)]
pub enum Continuity {
    Verified,
    Interrupted { at_ms: i64 },
}

/// A feed owner's proof that the data was current at `as_of_ms` and stays usable until the bound.
#[derive(Clone, Copy)]
pub struct FeedFreshness {
    pub as_of_ms: i64,
    pub fresh_until_ms: i64,
}

#[cfg(test)]
#[derive(Debug)]
pub struct RejectedSignal {
    pub observation: Observation,
    pub reason: Rejection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rejection {
    MissingTerms,
    InvalidPrices,
    OffIncrement,
    InvalidExpiry,
    DeadlinePassed,
}

#[derive(Default)]
pub struct AppliedBatch {
    pub created: usize,
    /// Signals that crossed live eligibility and were committed in this batch.
    pub published: Vec<Suggestion>,
    #[cfg(test)]
    pub rejected: Vec<RejectedSignal>,
    pub interrupted: bool,
    cursor: Option<RunCursor>,
    new_live: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum MonitorError {
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Storage(#[from] rusqlite::Error),
    #[error("invalid or inconsistent suggestion observations")]
    InvalidObservations,
    #[error("a suggestion worker stopped without an answer")]
    WorkerStopped,
    #[error("the suggestion run was paused or replaced")]
    Obsolete,
    #[error("the suggestion workspace is busy")]
    WorkspaceBusy,
}

/// Holds a non-blocking workspace permit through a ledger transaction's actual commit. The
/// transaction calls `acquire` after taking SQLite's write lock; a busy workspace must return
/// immediately, so the UI can never wait on a worker that is itself waiting for the UI.
#[derive(Clone, Debug, PartialEq)]
pub enum CommitPurpose {
    Observation,
    Acceptance,
    Paper(PaperCommitGuard),
}

/// The reviewed sheet and its workspace identity, checked under the workspace lock at commit.
#[derive(Clone, Debug, PartialEq)]
pub struct PaperCommitGuard {
    pub key: SignalKey,
    pub chart_id: u64,
    pub generation: u64,
    pub draft: crate::trading::draft::TradeDraft,
}

pub trait CommitPermit: Send + Sync {
    fn with_permit(
        &self,
        purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError>;
}

/// Revocation shares the SQLite commit point, without holding the gate while waiting for SQLite.
struct GenerationPermit {
    inner: Arc<dyn CommitPermit>,
    gate: Arc<Mutex<u64>>,
    generation: u64,
    paper_guard: Option<PaperCommitGuard>,
}

impl CommitPermit for GenerationPermit {
    fn with_permit(
        &self,
        purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError> {
        let mut held = None;
        let purpose = self
            .paper_guard
            .clone()
            .map_or(purpose, CommitPurpose::Paper);
        let result = self.inner.with_permit(purpose, &mut |acquire| {
            transaction(&mut || {
                held = Some(lock(&self.gate));
                if held.as_ref().is_none_or(|guard| **guard != self.generation) {
                    return Err(MonitorError::Obsolete);
                }
                acquire()
            })
        });
        drop(held);
        result
    }
}

#[cfg(test)]
pub(crate) struct UnrestrictedTestPermit;

#[cfg(test)]
impl CommitPermit for UnrestrictedTestPermit {
    fn with_permit(
        &self,
        _purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError> {
        transaction(&mut || Ok(()))
    }
}

/// One run's writes are serialized; a caller must wait for the pending answer before submitting
/// another batch. A stale cursor or window from another writer rejects the whole transaction.
pub struct Monitor {
    pending: Option<Pending<Result<AppliedBatch, MonitorError>>>,
    pending_evidence: Option<PendingEvidence>,
    pending_run: Option<RunKey>,
    current_run: Option<RunKey>,
    evidence: Option<DecisionEvidence>,
    decision: Option<Pending<Result<DecisionOutcome, MonitorError>>>,
    paper: Option<Pending<Result<PaperCommit, LinkedSubmissionError>>>,
    interruption: Option<Pending<Result<(), MonitorError>>>,
    /// Serializes a pause with the decision's actual SQLite commit, without waiting on the
    /// database lock while holding this gate.
    decision_gate: Arc<Mutex<u64>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    commit_permit: Option<Arc<dyn CommitPermit>>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            pending: None,
            pending_evidence: None,
            pending_run: None,
            current_run: None,
            evidence: None,
            decision: None,
            paper: None,
            interruption: None,
            decision_gate: Arc::default(),
            clock: Arc::new(crate::clock::now_ms),
            commit_permit: None,
        }
    }
}

struct PendingEvidence {
    run: RunKey,
    freshness: FeedFreshness,
    eligible: bool,
    prior_live: bool,
}

impl Monitor {
    /// Set before scheduling work. Without a permit the monitor is useful only for isolated tests
    /// and hosts that can prove their execution context cannot change during a commit.
    pub fn set_commit_permit(&mut self, permit: Arc<dyn CommitPermit>) {
        self.commit_permit = Some(permit);
    }
    #[cfg(test)]
    pub fn start(
        &mut self,
        store: SharedStore,
        description: RunDescription,
        batch: Batch,
        continuity: Continuity,
        now_ms: i64,
        notify: Option<Notify>,
    ) -> Result<(), Batch> {
        self.start_inner(store, description, batch, continuity, now_ms, None, notify)
    }

    /// Supplies a freshness bound from the feed. A successful live observation is required before
    /// this run can accept a suggestion; an empty update can extend a still-continuous proof.
    pub fn start_fresh(
        &mut self,
        store: SharedStore,
        description: RunDescription,
        batch: Batch,
        continuity: Continuity,
        now_ms: i64,
        freshness: FeedFreshness,
        notify: Option<Notify>,
    ) -> Result<(), Batch> {
        self.start_inner(
            store,
            description,
            batch,
            continuity,
            now_ms,
            Some(freshness),
            notify,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_inner(
        &mut self,
        store: SharedStore,
        description: RunDescription,
        batch: Batch,
        mut continuity: Continuity,
        now_ms: i64,
        freshness: Option<FeedFreshness>,
        notify: Option<Notify>,
    ) -> Result<(), Batch> {
        if self.pending.is_some() || self.decision.is_some() || self.paper.is_some() {
            return Err(batch);
        }
        if self.current_run.as_ref() != Some(&description.key)
            && !batch.rebuilt
            && matches!(continuity, Continuity::Verified)
        {
            // A new host has no evidence it followed the feed since the persisted cursor.
            continuity = Continuity::Interrupted { at_ms: now_ms };
        }
        self.pending_run = Some(description.key.clone());
        let previous = self.evidence.take();
        let generation = {
            let mut generation = lock(&self.decision_gate);
            *generation = generation.wrapping_add(1);
            *generation
        };
        let gate = Arc::clone(&self.decision_gate);
        let clock = Arc::clone(&self.clock);
        let permit = self.commit_permit.clone();
        let prior_live = previous.as_ref().is_some_and(|proof| {
            proof.run == description.key
                && proof.observed_at_ms <= now_ms
                && now_ms < proof.fresh_until_ms
                && freshness.is_some_and(|fresh| fresh.as_of_ms >= proof.observed_at_ms)
        });
        let complete = batch.bars.iter().all(|bar| {
            bar.rules
                .iter()
                .all(|rule| rule.trigger.is_some() && rule.valid.is_some())
        });
        self.pending_evidence = freshness.map(|freshness| PendingEvidence {
            run: description.key.clone(),
            freshness,
            eligible: matches!(continuity, Continuity::Verified)
                && !batch.rebuilt
                && !batch.overflowed
                && complete
                && freshness.as_of_ms <= now_ms
                && now_ms < freshness.fresh_until_ms,
            prior_live,
        });
        self.pending = Some(work_queue::start(notify, move || {
            let store = lock(&store);
            let mut gate_guard = None;
            let mut applied = None;
            let mut transaction = |acquire: &mut dyn FnMut() -> Result<(), MonitorError>| {
                store.in_transaction(|| {
                    gate_guard = Some(lock(&gate));
                    if gate_guard
                        .as_ref()
                        .is_none_or(|guard| **guard != generation)
                    {
                        return Err(MonitorError::Obsolete);
                    }
                    acquire()?;
                    let processed_ms = clock().max(now_ms);
                    applied = Some(apply_at(
                        &store,
                        &description,
                        &batch,
                        continuity,
                        now_ms,
                        processed_ms,
                    )?);
                    Ok(())
                })
            };
            let result = match permit {
                Some(permit) => permit.with_permit(CommitPurpose::Observation, &mut transaction),
                None => transaction(&mut || Ok(())),
            };
            drop(transaction);
            drop(gate_guard);
            result.and_then(|()| applied.ok_or(MonitorError::WorkerStopped))
        }));
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Result<AppliedBatch, MonitorError>> {
        let answer = self
            .pending
            .as_mut()?
            .poll_or(|| Err(MonitorError::WorkerStopped))?;
        self.pending = None;
        let pending_run = self.pending_run.take();
        if !matches!(&answer, Err(MonitorError::WorkspaceBusy)) {
            self.current_run = match (&answer, pending_run) {
                (Ok(_), Some(run)) => Some(run),
                _ => None,
            };
        }
        let pending_evidence = self.pending_evidence.take();
        self.evidence = match (&answer, pending_evidence) {
            (Ok(applied), Some(pending))
                if pending.eligible
                    && !applied.interrupted
                    && (pending.prior_live || applied.new_live) =>
            {
                applied
                    .cursor
                    .as_ref()
                    .filter(|cursor| cursor.close_ms <= pending.freshness.as_of_ms)
                    .map(|cursor| DecisionEvidence {
                        run: pending.run,
                        cursor: cursor.clone(),
                        observed_at_ms: pending.freshness.as_of_ms,
                        fresh_until_ms: pending.freshness.fresh_until_ms,
                    })
            }
            _ => None,
        };
        Some(answer)
    }

    /// Immediately blocks acceptance when the feed, workspace or execution becomes unavailable.
    pub fn pause(&mut self) {
        let mut generation = lock(&self.decision_gate);
        *generation = generation.wrapping_add(1);
        self.evidence = None;
        self.pending_evidence = None;
        self.pending_run = None;
        self.current_run = None;
    }

    /// Revokes in-flight work immediately and persists interruption even if this host is dropped.
    pub fn suspend(&mut self, store: SharedStore, run: RunKey, at_ms: i64, notify: Option<Notify>) {
        self.pause();
        let gate = Arc::clone(&self.decision_gate);
        let generation = *lock(&gate);
        self.interruption = Some(work_queue::start(notify, move || {
            let store = lock(&store);
            let mut gate_guard = None;
            let result = store.in_transaction(|| {
                gate_guard = Some(lock(&gate));
                if gate_guard
                    .as_ref()
                    .is_none_or(|guard| **guard != generation)
                {
                    return Err(MonitorError::Obsolete);
                }
                store.interrupt_suggestion_run(&run, at_ms)?;
                Ok(())
            });
            drop(gate_guard);
            result
        }));
    }

    pub fn poll_interruption(&mut self) -> Option<Result<(), MonitorError>> {
        let result = self
            .interruption
            .as_mut()?
            .poll_or(|| Err(MonitorError::WorkerStopped))?;
        self.interruption = None;
        Some(result)
    }

    pub fn interruption_pending(&self) -> bool {
        self.interruption.is_some()
    }

    pub fn acceptance_available(&self, now_ms: i64) -> bool {
        self.commit_permit.is_some()
            && self.pending.is_none()
            && self.decision.is_none()
            && self.paper.is_none()
            && self.evidence.as_ref().is_some_and(|proof| {
                proof.observed_at_ms <= now_ms && now_ms < proof.fresh_until_ms
            })
    }

    /// A click may wait for an in-flight observation, but it never commits against that
    /// observation's old cursor. The actual decision still requires fresh evidence.
    pub fn acceptance_request_available(&self, now_ms: i64) -> bool {
        self.commit_permit.is_some()
            && self.decision.is_none()
            && self.paper.is_none()
            && (self.evidence.as_ref().is_some_and(|proof| {
                proof.observed_at_ms <= now_ms && now_ms < proof.fresh_until_ms
            }) || self.pending_evidence.as_ref().is_some_and(|pending| {
                pending.eligible
                    && pending.prior_live
                    && pending.freshness.as_of_ms <= now_ms
                    && now_ms < pending.freshness.fresh_until_ms
            }))
    }

    pub fn start_decision(
        &mut self,
        store: SharedStore,
        key: SignalKey,
        command: DecisionCommand,
        notify: Option<Notify>,
    ) -> Result<(), SignalKey> {
        if self.pending.is_some() || self.decision.is_some() || self.paper.is_some() {
            return Err(key);
        }
        let evidence = self
            .evidence
            .clone()
            .filter(|_| command != DecisionCommand::Accept || self.commit_permit.is_some());
        let gate = Arc::clone(&self.decision_gate);
        let clock = Arc::clone(&self.clock);
        let generation = *lock(&gate);
        // Dismissal is deliberately available offline. An acceptance needs the workspace permit
        // until commit, unless the row already has a final decision and is merely being repeated.
        let permit = (command == DecisionCommand::Accept)
            .then(|| self.commit_permit.clone())
            .flatten();
        self.decision = Some(work_queue::start(notify, move || {
            let store = lock(&store);
            let mut gate_guard = None;
            let mut outcome = None;
            // SQLite takes its write lock before the gate, so a busy database never holds up a
            // pause. Keep the gate until after commit to serialize revocation with the decision.
            let mut transaction = |acquire: &mut dyn FnMut() -> Result<(), MonitorError>| {
                store.in_transaction(|| {
                    gate_guard = Some(lock(&gate));
                    let current = gate_guard
                        .as_ref()
                        .is_some_and(|guard| **guard == generation);
                    let mut proof = evidence.as_ref().filter(|_| current);
                    let checked_at_ms = clock();
                    if command == DecisionCommand::Accept
                        && proof.is_some_and(|proof| {
                            proof.run == key.run
                                && proof.observed_at_ms <= checked_at_ms
                                && checked_at_ms < proof.fresh_until_ms
                        })
                        && store.suggestion(&key)?.is_some_and(|entry| {
                            entry.window.decision == Decision::Pending
                                && entry.window.expiry.is_none()
                                && entry
                                    .window
                                    .deadline_ms
                                    .is_none_or(|deadline| checked_at_ms < deadline)
                        })
                    {
                        match acquire() {
                            Ok(()) => {}
                            Err(MonitorError::Obsolete) => proof = None,
                            Err(error) => return Err(error),
                        }
                    }
                    // Queue and database delays count against freshness.
                    outcome = Some(store.decide_suggestion(&key, command, proof, clock())?);
                    Ok(())
                })
            };
            let result = match permit {
                Some(permit) => permit.with_permit(CommitPurpose::Acceptance, &mut transaction),
                None => transaction(&mut || Ok(())),
            };
            drop(transaction);
            drop(gate_guard);
            result.and_then(|()| outcome.ok_or(MonitorError::WorkerStopped))
        }));
        Ok(())
    }

    pub fn poll_decision(&mut self) -> Option<Result<DecisionOutcome, MonitorError>> {
        let answer = self
            .decision
            .as_mut()?
            .poll_or(|| Err(MonitorError::WorkerStopped))?;
        self.decision = None;
        Some(answer)
    }

    /// Submit only the monitor's own live proof; a pause invalidates a queued worker.
    pub(crate) fn start_paper(
        &mut self,
        host: Arc<Mutex<PaperHost>>,
        key: SignalKey,
        request: PaperOrderRequest,
        paper_guard: Option<PaperCommitGuard>,
        notify: Option<Notify>,
    ) -> Result<(), (SignalKey, PaperOrderRequest)> {
        if !self.acceptance_available((self.clock)()) {
            return Err((key, request));
        }
        let Some(proof) = self.evidence.clone().filter(|proof| proof.run == key.run) else {
            return Err((key, request));
        };
        let Some(inner) = self.commit_permit.clone() else {
            return Err((key, request));
        };
        let permit = GenerationPermit {
            inner,
            gate: self.decision_gate.clone(),
            generation: *lock(&self.decision_gate),
            paper_guard,
        };
        let clock = self.clock.clone();
        self.paper = Some(work_queue::start(notify, move || {
            lock(&host).submit_suggestion(request, &key, &proof, &permit, clock.as_ref())
        }));
        Ok(())
    }

    pub(crate) fn poll_paper(&mut self) -> Option<Result<PaperCommit, LinkedSubmissionError>> {
        let result = self
            .paper
            .as_mut()?
            .poll_or(|| Err(MonitorError::WorkerStopped.into()))?;
        self.paper = None;
        Some(result)
    }

    pub(crate) fn paper_pending(&self) -> bool {
        self.paper.is_some()
    }
}

struct Tracked {
    entry: Suggestion,
    original: EntryWindow,
    new: bool,
}

/// Applies a worker pass under one write lock, including the cursor and every window transition.
#[cfg(test)]
fn apply(
    store: &Store,
    description: &RunDescription,
    batch: &Batch,
    continuity: Continuity,
    now_ms: i64,
) -> Result<AppliedBatch, MonitorError> {
    apply_at(store, description, batch, continuity, now_ms, now_ms)
}

fn apply_at(
    store: &Store,
    description: &RunDescription,
    batch: &Batch,
    continuity: Continuity,
    observed_ms: i64,
    now_ms: i64,
) -> Result<AppliedBatch, MonitorError> {
    if !description.tick_size.is_finite()
        || description.tick_size <= 0.0
        || batch
            .bars
            .windows(2)
            .any(|pair| pair[0].close_ms >= pair[1].close_ms)
        || batch
            .bars
            .iter()
            .any(|bar| bar.open_ms >= bar.close_ms || bar.close_ms > observed_ms)
    {
        return Err(MonitorError::InvalidObservations);
    }
    store.in_transaction(|| {
        let previous = store.suggestion_cursor(&description.key)?;
        let mut cursor = previous.clone().unwrap_or(RunCursor {
            close_ms: i64::MIN,
            rules: BTreeMap::new(),
        });
        let mut entries: Vec<Tracked> = store
            .open_suggestions_for_run(&description.key, cursor.close_ms)?
            .into_iter()
            .map(|entry| Tracked {
                original: entry.window.clone(),
                entry,
                new: false,
            })
            .collect();
        let mut open_rules = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            if open_rules
                .insert(entry.entry.key.rule_id.clone(), index)
                .is_some()
            {
                return Err(MonitorError::InvalidObservations);
            }
        }
        let interrupted = batch.overflowed
            || (batch.rebuilt && previous.is_some())
            || matches!(continuity, Continuity::Interrupted { .. })
            || (!batch.rebuilt && batch.bars.iter().any(|bar| !bar.eligible_live));
        if interrupted {
            let at = match continuity {
                Continuity::Interrupted { at_ms } => at_ms,
                Continuity::Verified => now_ms,
            };
            if at > now_ms
                || entries
                    .iter()
                    .any(|entry| at < entry.entry.window.last_bar_ms)
            {
                return Err(MonitorError::InvalidObservations);
            }
            for entry in &mut entries {
                entry.entry.window.interrupt(at);
            }
            open_rules.clear();
            cursor.rules.clear();
        }
        let mut result = AppliedBatch {
            interrupted,
            ..Default::default()
        };
        if !batch.overflowed {
            for bar in &batch.bars {
                let mut ids = HashSet::new();
                if bar.rules.iter().any(|rule| !ids.insert(rule.id.as_str())) {
                    return Err(MonitorError::InvalidObservations);
                }
                // Missing rules are an unavailable evaluation, not a false validity result.
                if cursor.rules.keys().any(|id| !ids.contains(id.as_str())) {
                    return Err(MonitorError::InvalidObservations);
                }
                // After a gap, this batch can establish a baseline but cannot publish edges:
                // the time at which continuity was lost may precede any of its closes.
                let live = !interrupted && !batch.rebuilt && bar.eligible_live;
                if live
                    && !bar.rules.is_empty()
                    && previous
                        .as_ref()
                        .is_none_or(|old| bar.close_ms > old.close_ms)
                {
                    result.new_live = true;
                }
                for observation in &bar.rules {
                    let mut index = open_rules.get(&observation.id).copied();
                    if let Some(open) = index {
                        entries[open].entry.window.advance_time(bar.close_ms);
                        if entries[open].entry.window.expiry.is_some_and(|expiry| {
                            expiry.reason != ExpiryReason::TimeLimit || bar.close_ms >= expiry.at_ms
                        }) {
                            open_rules.remove(&observation.id);
                            index = None;
                        }
                    }
                    let monitor = cursor
                        .rules
                        .entry(observation.id.clone())
                        .or_insert_with(RuleMonitor::default);
                    let edge = monitor.confirmed_bar(
                        bar.close_ms,
                        observation.trigger,
                        observation.valid,
                        live,
                        index.map(|index| &mut entries[index].entry.window),
                    );
                    if index.is_some_and(|index| {
                        entries[index].entry.window.expiry.is_some_and(|expiry| {
                            expiry.reason != ExpiryReason::TimeLimit || bar.close_ms >= expiry.at_ms
                        })
                    }) {
                        open_rules.remove(&observation.id);
                    }
                    if edge {
                        match make_signal(
                            description,
                            observation,
                            bar.close_ms,
                            observed_ms,
                            now_ms,
                        ) {
                            Ok(entry) => {
                                result.created += 1;
                                result.published.push(entry.clone());
                                open_rules.insert(observation.id.clone(), entries.len());
                                entries.push(Tracked {
                                    original: entry.window.clone(),
                                    entry,
                                    new: true,
                                });
                            }
                            #[cfg(test)]
                            Err(reason) => result.rejected.push(RejectedSignal {
                                observation: observation.clone(),
                                reason,
                            }),
                            #[cfg(not(test))]
                            Err(_) => {}
                        }
                    }
                }
                cursor.close_ms = cursor.close_ms.max(bar.close_ms);
            }
        }
        for entry in &mut entries {
            entry.entry.window.advance_time(now_ms);
        }
        let mut inserted = Vec::new();
        let mut updates = Vec::new();
        for entry in entries {
            if entry.new {
                let mut initial = entry.entry.clone();
                initial.window = entry.original.clone();
                inserted.push(initial);
            }
            if entry.original != entry.entry.window {
                updates.push(WindowUpdate {
                    key: entry.entry.key,
                    before: entry.original,
                    after: entry.entry.window,
                });
            }
        }
        if cursor.close_ms != i64::MIN
            && (previous.as_ref() != Some(&cursor) || !inserted.is_empty() || !updates.is_empty())
        {
            store.commit_suggestion_batch(
                &description.key,
                previous.as_ref(),
                &cursor,
                &inserted,
                &updates,
            )?;
        } else if !updates.is_empty() || !inserted.is_empty() {
            return Err(MonitorError::InvalidObservations);
        }
        if cursor.close_ms != i64::MIN {
            result.cursor = Some(cursor);
        }
        Ok(result)
    })
}

fn make_signal(
    description: &RunDescription,
    observation: &Observation,
    close_ms: i64,
    observed_ms: i64,
    now_ms: i64,
) -> Result<Suggestion, Rejection> {
    let (Some(entry), Some(stop_loss), Some(take_profit), Some(ttl_minutes), Some(max_bars)) = (
        observation.entry,
        observation.stop_loss,
        observation.take_profit,
        observation.ttl_minutes,
        observation.max_bars,
    ) else {
        return Err(Rejection::MissingTerms);
    };
    let side = match observation.side.as_str() {
        "long" => Side::Long,
        "short" => Side::Short,
        _ => return Err(Rejection::InvalidPrices),
    };
    let entry_type = match observation.entry_type.as_str() {
        "limit" => EntryType::Limit,
        "market" => EntryType::Market,
        _ => return Err(Rejection::InvalidPrices),
    };
    let prices = Prices {
        entry,
        stop_loss,
        take_profit,
    };
    if !prices.valid_for(side) {
        return Err(Rejection::InvalidPrices);
    }
    if [entry, stop_loss, take_profit]
        .into_iter()
        .any(|value| !is_aligned(value, description.tick_size))
    {
        return Err(Rejection::OffIncrement);
    }
    let ttl_minutes = u32::try_from(ttl_minutes).map_err(|_| Rejection::InvalidExpiry)?;
    let max_bars = u32::try_from(max_bars).map_err(|_| Rejection::InvalidExpiry)?;
    if ttl_minutes > 525_600 || max_bars > 100_000 {
        return Err(Rejection::InvalidExpiry);
    }
    let window =
        EntryWindow::new(close_ms, ttl_minutes, max_bars).ok_or(Rejection::InvalidExpiry)?;
    if window
        .deadline_ms
        .is_some_and(|deadline| now_ms >= deadline)
    {
        return Err(Rejection::DeadlinePassed);
    }
    Ok(Suggestion {
        key: SignalKey {
            run: description.key.clone(),
            rule_id: observation.id.clone(),
            close_ms,
        },
        terms: SignalTerms {
            script_name: description.script_name.clone(),
            side,
            entry_type,
            prices,
            quote_currency: description.quote_currency.clone(),
            ttl_minutes,
            max_bars,
            reason: observation.reason.clone(),
            inputs: description.inputs.clone(),
        },
        observed_ms,
        window,
        paper_link: None,
    })
}

#[cfg(test)]
mod tests;
