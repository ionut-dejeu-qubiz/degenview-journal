//! Durable attempt lifecycle over local challenge records and Paper accounts.

use crate::model::challenge::{
    ChallengeAttempt, ChallengeObservation, ChallengePreset, ChallengeStatus, ObjectiveState,
    evaluate,
};
use crate::model::paper::{PaperAccountSettings, PaperCurrency};
use crate::store::SharedStore;
use jiff::{Span, Timestamp, tz::TimeZone};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChallengeAttemptCounts {
    pub started: usize,
    pub active: usize,
    pub passed: usize,
    pub failed: usize,
    pub abandoned: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ChallengeHostError {
    #[error("Could not load challenge attempts: {0}")]
    Load(String),
    #[error("Could not save challenge attempts: {0}")]
    Save(String),
    #[error("The challenge is invalid: {0}")]
    Invalid(&'static str),
    #[error("Challenge attempt not found")]
    NotFound,
    #[error("The challenge account could not be created: {0}")]
    Paper(String),
}

pub struct ChallengeHost {
    store: SharedStore,
    attempts: Vec<ChallengeAttempt>,
    error: Option<ChallengeHostError>,
    last_sample_at: Option<i64>,
    day_history_cache: HashMap<u64, (u64, (u16, f64, f64, f64))>,
}

impl ChallengeHost {
    pub fn load(store: SharedStore) -> Self {
        let loaded = store
            .lock()
            .map_err(|_| ChallengeHostError::Load("database unavailable".into()))
            .and_then(|store| {
                store
                    .challenge_attempts()
                    .map_err(|error| ChallengeHostError::Load(error.to_string()))
            });
        match loaded {
            Ok(mut attempts) => {
                for attempt in &mut attempts {
                    let gap_open = attempt
                        .monitoring_gaps
                        .last()
                        .is_some_and(|gap| gap.recovered_at.is_none());
                    if attempt.status == ChallengeStatus::Active && !gap_open {
                        attempt.monitoring_gap = true;
                        attempt.monitoring_gaps.push(
                            crate::model::challenge::ChallengeMonitoringGap {
                                started_at: crate::clock::now_ms(),
                                reason: "application_restart".into(),
                                recovered_at: None,
                            },
                        );
                    }
                }
                Self {
                    store,
                    attempts,
                    error: None,
                    last_sample_at: None,
                    day_history_cache: HashMap::new(),
                }
            }
            Err(error) => Self {
                store,
                attempts: Vec::new(),
                error: Some(error),
                last_sample_at: None,
                day_history_cache: HashMap::new(),
            },
        }
    }

    pub fn attempts(&self) -> &[ChallengeAttempt] {
        &self.attempts
    }

    pub(crate) fn forget_deleted_attempts(&mut self, ids: &[u64]) {
        self.attempts.retain(|attempt| !ids.contains(&attempt.id));
        self.day_history_cache.clear();
    }

    pub(crate) fn delete_confirmed_history(
        &mut self,
        paper: &mut crate::host::paper::PaperHost,
        id: u64,
    ) -> Result<(), ChallengeHostError> {
        if !self
            .attempts
            .iter()
            .any(|attempt| attempt.id == id && attempt.status != ChallengeStatus::Active)
        {
            return Err(ChallengeHostError::NotFound);
        }
        paper
            .delete_confirmed_historical_attempt(id)
            .map_err(|error| ChallengeHostError::Save(error.to_string()))?;
        self.forget_deleted_attempts(&[id]);
        Ok(())
    }

    pub fn error(&self) -> Option<&ChallengeHostError> {
        self.error.as_ref()
    }

    pub fn counts(&self) -> ChallengeAttemptCounts {
        ChallengeAttemptCounts {
            started: self.attempts.len(),
            active: self
                .attempts
                .iter()
                .filter(|a| a.status == ChallengeStatus::Active)
                .count(),
            passed: self
                .attempts
                .iter()
                .filter(|a| a.status == ChallengeStatus::Passed)
                .count(),
            failed: self
                .attempts
                .iter()
                .filter(|a| a.status == ChallengeStatus::Failed)
                .count(),
            abandoned: self
                .attempts
                .iter()
                .filter(|a| a.status == ChallengeStatus::Abandoned)
                .count(),
        }
    }

    pub fn start(
        &mut self,
        paper: &mut crate::host::paper::PaperHost,
        preset: ChallengePreset,
        name: String,
        created_at: i64,
    ) -> Result<u64, ChallengeHostError> {
        if self.error.is_some() {
            return Err(ChallengeHostError::Save(
                "challenge data could not be loaded".into(),
            ));
        }
        if preset.phases.is_empty() {
            return Err(ChallengeHostError::Invalid(
                "a challenge needs at least one phase",
            ));
        }
        for phase in &preset.phases {
            phase.validate().map_err(ChallengeHostError::Invalid)?;
        }
        let last_deleted = degenview_market_core::lock::lock(&self.store)
            .last_deleted_challenge_id()
            .map_err(|error| ChallengeHostError::Load(error.to_string()))?;
        let first = &preset.phases[0];
        let account_id = paper
            .create_account(
                &name,
                PaperCurrency::Usd,
                first.initial_balance,
                PaperAccountSettings::default(),
            )
            .map_err(|error| ChallengeHostError::Paper(error.to_string()))?;
        let id = self
            .attempts
            .iter()
            .map(|a| a.id)
            .max()
            .unwrap_or(0)
            .max(last_deleted)
            .saturating_add(1);
        let attempt = ChallengeAttempt {
            id,
            name,
            preset_id: preset.id.clone(),
            rules: preset,
            phase_index: 0,
            phase_passed: false,
            paper_account_id: account_id,
            paper_account_ids: vec![account_id],
            status: ChallengeStatus::Active,
            created_at,
            completed_at: None,
            first_breach: None,
            last_observation: None,
            monitoring_gap: true,
            monitoring_gaps: Vec::new(),
        };
        if let Err(error) = self.persist_with(attempt.clone()) {
            let _ = paper.delete_account(account_id);
            return Err(error);
        }
        Ok(id)
    }

    pub fn record_observation(
        &mut self,
        id: u64,
        observation: ChallengeObservation,
        timestamp: i64,
    ) -> Result<(), ChallengeHostError> {
        let index = self
            .attempts
            .iter()
            .position(|a| a.id == id)
            .ok_or(ChallengeHostError::NotFound)?;
        let mut attempt = self.attempts[index].clone();
        if attempt.status != ChallengeStatus::Active {
            return Ok(());
        }
        let monitoring_gap_recovery_pending = observation.equity_available
            && attempt
                .monitoring_gaps
                .last()
                .is_some_and(|gap| gap.recovered_at.is_none());
        if attempt.last_observation == Some(observation) && !monitoring_gap_recovery_pending {
            return Ok(());
        }
        if attempt.last_observation.is_none() && !observation.equity_available {
            let gap_open = attempt
                .monitoring_gaps
                .last()
                .is_some_and(|gap| gap.recovered_at.is_none());
            if !gap_open {
                attempt
                    .monitoring_gaps
                    .push(crate::model::challenge::ChallengeMonitoringGap {
                        started_at: timestamp,
                        reason: "quote_unavailable".into(),
                        recovered_at: None,
                    });
            }
        }
        if attempt.last_observation.is_none()
            && observation.equity_available
            && timestamp >= attempt.created_at
            && timestamp.saturating_sub(attempt.created_at) > 5_000
            && attempt.monitoring_gaps.is_empty()
        {
            attempt
                .monitoring_gaps
                .push(crate::model::challenge::ChallengeMonitoringGap {
                    started_at: attempt.created_at,
                    reason: "initial_monitoring_delayed".into(),
                    recovered_at: Some(timestamp),
                });
        } else if observation.equity_available
            && let Some(last) = attempt.monitoring_gaps.last_mut()
            && last.recovered_at.is_none()
        {
            last.recovered_at = Some(timestamp);
        }
        attempt.monitoring_gap = !attempt.monitoring_gaps.is_empty();
        let rules = attempt
            .rules
            .phases
            .get(attempt.phase_index)
            .ok_or(ChallengeHostError::NotFound)?;
        let progress = evaluate(rules, observation);
        attempt.last_observation = Some(observation);
        if progress.daily_loss == ObjectiveState::Breached
            || progress.overall_loss == ObjectiveState::Breached
        {
            let (rule, floor) = if progress.daily_loss == ObjectiveState::Breached {
                ("daily_loss", progress.daily_floor.unwrap_or_default())
            } else {
                ("overall_loss", progress.overall_floor.unwrap_or_default())
            };
            attempt
                .first_breach
                .get_or_insert(crate::model::challenge::ChallengeBreach {
                    rule: rule.into(),
                    observed_at: timestamp,
                    equity: observation.equity,
                    floor,
                });
            attempt.status = ChallengeStatus::Failed;
            attempt.completed_at = Some(timestamp);
        } else if progress.profit_target == ObjectiveState::Met
            && progress.trading_days == ObjectiveState::Met
            && (rules.consistency_cap_pct.is_none() || progress.consistency == ObjectiveState::Met)
        {
            attempt.phase_passed = !attempt.monitoring_gap;
            if attempt.phase_index + 1 == attempt.rules.phases.len() && attempt.phase_passed {
                attempt.status = ChallengeStatus::Passed;
                attempt.completed_at = Some(timestamp);
            }
        }
        self.persist_with(attempt)
    }

    /// Samples active challenge accounts from Paper's current ledger and quote marks. Reset
    /// baselines, watermarks and trading-day history are reconstructed from the account ledger;
    /// gaps in quote coverage or app sampling still prevent a verified pass.
    pub fn observe_paper(
        &mut self,
        paper: &crate::host::paper::PaperHost,
        timestamp: i64,
    ) -> Result<(), ChallengeHostError> {
        let snapshot = paper.snapshot();
        let ledger_revision = paper.revision();
        let sample_gap = self
            .last_sample_at
            .is_some_and(|last| timestamp.saturating_sub(last) > 10_000);
        let active: Vec<_> = self
            .attempts
            .iter()
            .filter(|attempt| attempt.status == ChallengeStatus::Active)
            .cloned()
            .collect();
        for mut attempt in active {
            if sample_gap && !attempt.monitoring_gap {
                self.mark_monitoring_gap(attempt.id, timestamp, true, "sampling_pause")?;
                attempt.monitoring_gap = true;
            }
            let account_id = attempt.paper_account_id;
            let Some(account) = snapshot.accounts.iter().find(|row| row.id == account_id) else {
                self.mark_monitoring_gap(attempt.id, timestamp, true, "paper_account_unavailable")?;
                continue;
            };
            if paper.account_is_elsewhere(account_id) {
                self.mark_monitoring_gap(attempt.id, timestamp, true, "account_owned_elsewhere")?;
                continue;
            }
            let metrics = paper.metrics(account_id);
            let positions: Vec<_> = snapshot
                .positions
                .iter()
                .filter(|position| position.account_id == account_id)
                .collect();
            let equity_available = positions
                .iter()
                .all(|position| paper.has_challenge_mark(position, timestamp));
            let Some(phase) = attempt.rules.phases.get(attempt.phase_index) else {
                self.mark_monitoring_gap(attempt.id, timestamp, true, "invalid_phase_rules")?;
                continue;
            };
            let timezone = TimeZone::get(&phase.timezone).ok();
            let current_session = timezone
                .as_ref()
                .and_then(|zone| reset_boundary(timestamp, zone, phase.daily_reset_minute));
            let session_balance = current_session
                .map(|session| balance_at(account.initial_balance, snapshot, account_id, session));
            let (trading_days, day_profit, positive_days_profit, best_day_profit) =
                if let Some(zone) = timezone.as_ref() {
                    match self.day_history_cache.get(&attempt.id) {
                        Some((revision, history)) if *revision == ledger_revision => *history,
                        _ => {
                            let history = paper_day_history(
                                snapshot,
                                account_id,
                                phase.daily_reset_minute,
                                zone,
                            );
                            self.day_history_cache
                                .insert(attempt.id, (ledger_revision, history));
                            history
                        }
                    }
                } else {
                    Default::default()
                };
            let previous_session_observation = attempt.last_observation.filter(|observation| {
                observation.session_start_ms == current_session
                    && observation.high_eod_balance_available
            });
            let high_eod_balance = previous_session_observation
                .map(|observation| observation.high_eod_balance)
                .or_else(|| {
                    timezone.as_ref().and_then(|zone| {
                        current_session.and_then(|current| {
                            eod_high_water(
                                account.initial_balance,
                                snapshot,
                                account_id,
                                account.created_at,
                                timestamp,
                                current,
                                phase.daily_reset_minute,
                                zone,
                            )
                        })
                    })
                });
            let previous_high = attempt
                .last_observation
                .filter(|observation| observation.high_equity_available)
                .map_or(phase.initial_balance, |observation| observation.high_equity);
            let observation = ChallengeObservation {
                balance: metrics.balance,
                equity: metrics.equity,
                closed_profit: metrics.balance - phase.initial_balance,
                day_profit,
                positive_days_profit,
                best_day_profit,
                trading_days,
                session_balance: session_balance.unwrap_or_default(),
                high_eod_balance: high_eod_balance.unwrap_or_default(),
                high_equity: if equity_available {
                    previous_high.max(metrics.equity)
                } else {
                    previous_high
                },
                all_positions_closed: positions.is_empty(),
                equity_available,
                balance_available: metrics.balance.is_finite(),
                session_balance_available: session_balance.is_some(),
                high_eod_balance_available: high_eod_balance.is_some(),
                high_equity_available: equity_available
                    && (attempt.last_observation.is_none() || !attempt.monitoring_gap),
                day_history_available: timezone.is_some(),
                session_start_ms: current_session,
            };
            self.record_observation(attempt.id, observation, timestamp)?;
        }
        self.last_sample_at = Some(timestamp);
        Ok(())
    }

    fn mark_monitoring_gap(
        &mut self,
        id: u64,
        timestamp: i64,
        gap: bool,
        reason: &str,
    ) -> Result<(), ChallengeHostError> {
        let mut attempt = self
            .attempts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(ChallengeHostError::NotFound)?;
        let gap_open = attempt
            .monitoring_gaps
            .last()
            .is_some_and(|gap| gap.recovered_at.is_none());
        if gap && !gap_open {
            attempt
                .monitoring_gaps
                .push(crate::model::challenge::ChallengeMonitoringGap {
                    started_at: timestamp,
                    reason: reason.into(),
                    recovered_at: None,
                });
        } else if !gap && gap_open {
            if let Some(last) = attempt.monitoring_gaps.last_mut()
                && last.recovered_at.is_none()
            {
                last.recovered_at = Some(timestamp);
            }
        }
        attempt.monitoring_gap = !attempt.monitoring_gaps.is_empty() || gap;
        self.persist_with(attempt)
    }

    pub fn archive(&mut self, id: u64, timestamp: i64) -> Result<(), ChallengeHostError> {
        let mut attempt = self
            .attempts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(ChallengeHostError::NotFound)?;
        if attempt.status == ChallengeStatus::Active {
            attempt.status = ChallengeStatus::Archived;
            attempt.completed_at = Some(timestamp);
            self.persist_with(attempt)?;
        }
        Ok(())
    }

    /// Marks an active attempt as intentionally abandoned. It remains in history and is not a
    /// successful or failed attempt.
    pub fn abandon(&mut self, id: u64, timestamp: i64) -> Result<(), ChallengeHostError> {
        let mut attempt = self
            .attempts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(ChallengeHostError::NotFound)?;
        if attempt.status == ChallengeStatus::Active {
            attempt.status = ChallengeStatus::Abandoned;
            attempt.completed_at = Some(timestamp);
            self.persist_with(attempt)?;
        }
        Ok(())
    }

    /// Starts the next phase only after its prior phase was observed passing. The new Paper
    /// account is removed again if persisting the phase switch fails.
    pub fn advance_phase(
        &mut self,
        paper: &mut crate::host::paper::PaperHost,
        id: u64,
        _timestamp: i64,
    ) -> Result<(), ChallengeHostError> {
        let mut attempt = self
            .attempts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or(ChallengeHostError::NotFound)?;
        if attempt.status != ChallengeStatus::Active
            || !attempt.phase_passed
            || attempt.monitoring_gap
        {
            return Err(ChallengeHostError::Invalid(
                "the current phase is not verified as passed",
            ));
        }
        let next = attempt.phase_index + 1;
        let rules = attempt
            .rules
            .phases
            .get(next)
            .ok_or(ChallengeHostError::Invalid("there is no next phase"))?;
        let account_id = paper
            .create_account(
                &format!("{} · {}", attempt.name, rules.name),
                PaperCurrency::Usd,
                rules.initial_balance,
                PaperAccountSettings::default(),
            )
            .map_err(|error| ChallengeHostError::Paper(error.to_string()))?;
        attempt.phase_index = next;
        attempt.phase_passed = false;
        attempt.paper_account_id = account_id;
        attempt.paper_account_ids.push(account_id);
        attempt.last_observation = None;
        attempt.monitoring_gap = true;
        if let Err(error) = self.persist_with(attempt) {
            let _ = paper.delete_account(account_id);
            return Err(error);
        }
        Ok(())
    }

    fn persist_with(&mut self, updated: ChallengeAttempt) -> Result<(), ChallengeHostError> {
        let mut candidate = self.attempts.clone();
        if let Some(existing) = candidate.iter_mut().find(|a| a.id == updated.id) {
            *existing = updated;
        } else {
            candidate.push(updated);
        }
        let result = self
            .store
            .lock()
            .map_err(|_| ChallengeHostError::Save("database unavailable".into()))
            .and_then(|store| {
                store
                    .save_challenge_attempts(&candidate)
                    .map_err(|error| ChallengeHostError::Save(error.to_string()))
            });
        if result.is_ok() {
            self.attempts = candidate;
        }
        result
    }
}

fn reset_boundary(timestamp: i64, zone: &TimeZone, reset_minute: u16) -> Option<i64> {
    if reset_minute >= 24 * 60 {
        return None;
    }
    let zoned = Timestamp::from_millisecond(timestamp)
        .ok()?
        .to_zoned_datetime(zone.clone());
    let local_minute = i16::from(zoned.hour()) * 60 + i16::from(zoned.minute());
    let date = if local_minute < i16::try_from(reset_minute).ok()? {
        zoned.date().saturating_sub(Span::new().days(1))
    } else {
        zoned.date()
    };
    let boundary = date
        .at(
            i8::try_from(reset_minute / 60).ok()?,
            i8::try_from(reset_minute % 60).ok()?,
            0,
            0,
        )
        .to_zoned_datetime(zone.clone())
        .ok()?;
    Some(boundary.timestamp().as_millisecond())
}

fn next_reset_boundary(boundary: i64, zone: &TimeZone, reset_minute: u16) -> Option<i64> {
    if reset_minute >= 24 * 60 {
        return None;
    }
    let zoned = Timestamp::from_millisecond(boundary)
        .ok()?
        .to_zoned_datetime(zone.clone());
    let date = zoned.date().saturating_add(Span::new().days(1));
    let next = date
        .at(
            i8::try_from(reset_minute / 60).ok()?,
            i8::try_from(reset_minute % 60).ok()?,
            0,
            0,
        )
        .to_zoned_datetime(zone.clone())
        .ok()?;
    Some(next.timestamp().as_millisecond())
}

/// Reconstructs cash balance at a session boundary from fills and realized trade segments.
fn balance_at(
    initial_balance: f64,
    snapshot: &crate::model::paper::PaperTradingSnapshot,
    account_id: u64,
    boundary: i64,
) -> f64 {
    let realized: f64 = snapshot
        .closed_trades
        .iter()
        .filter(|trade| trade.account_id == account_id && trade.exit_timestamp < boundary)
        .map(|trade| trade.gross_pnl)
        .sum();
    let commissions: f64 = snapshot
        .fills
        .iter()
        .filter(|fill| fill.account_id == account_id && fill.timestamp < boundary)
        .map(|fill| fill.commission)
        .sum();
    initial_balance + realized - commissions
}

fn paper_day_history(
    snapshot: &crate::model::paper::PaperTradingSnapshot,
    account_id: u64,
    reset_minute: u16,
    zone: &TimeZone,
) -> (u16, f64, f64, f64) {
    let roles: HashMap<u64, crate::model::paper::PaperOrderRole> = snapshot
        .orders
        .iter()
        .map(|order| (order.id, order.role))
        .collect();
    let mut fills: Vec<_> = snapshot
        .fills
        .iter()
        .filter(|fill| fill.account_id == account_id)
        .collect();
    fills.sort_by_key(|fill| fill.timestamp);
    let mut signed_positions: HashMap<String, f64> = HashMap::new();
    let mut trading_sessions = HashSet::new();
    let mut by_session = BTreeMap::<i64, f64>::new();
    for fill in fills {
        let delta = if fill.side.is_buy() {
            fill.quantity
        } else {
            -fill.quantity
        };
        let previous = signed_positions
            .get(&fill.instrument.key)
            .copied()
            .unwrap_or_default();
        let same_direction = previous == 0.0 || previous.signum() == delta.signum();
        if roles.get(&fill.order_id) == Some(&crate::model::paper::PaperOrderRole::Entry)
            && (same_direction || delta.abs() > previous.abs())
            && let Some(session) = reset_boundary(fill.timestamp, zone, reset_minute)
        {
            trading_sessions.insert(session);
        }
        let position = previous + delta;
        if position.abs() < f64::EPSILON {
            signed_positions.remove(&fill.instrument.key);
        } else {
            signed_positions.insert(fill.instrument.key.clone(), position);
        }
        if let Some(session) = reset_boundary(fill.timestamp, zone, reset_minute) {
            *by_session.entry(session).or_default() -= fill.commission;
        }
    }
    for trade in snapshot
        .closed_trades
        .iter()
        .filter(|trade| trade.account_id == account_id)
    {
        if let Some(session) = reset_boundary(trade.exit_timestamp, zone, reset_minute) {
            *by_session.entry(session).or_default() += trade.gross_pnl;
        }
    }
    let positive_days_profit = by_session.values().map(|pnl| pnl.max(0.0)).sum();
    let best_day_profit = by_session.values().copied().fold(0.0, f64::max);
    let day_profit = by_session.values().sum();
    (
        trading_sessions.len().min(u16::MAX as usize) as u16,
        day_profit,
        positive_days_profit,
        best_day_profit,
    )
}

fn eod_high_water(
    initial_balance: f64,
    snapshot: &crate::model::paper::PaperTradingSnapshot,
    account_id: u64,
    attempt_created_at: i64,
    now: i64,
    current_boundary: i64,
    reset_minute: u16,
    zone: &TimeZone,
) -> Option<f64> {
    let first = reset_boundary(attempt_created_at, zone, reset_minute)?;
    let mut cursor = if first <= attempt_created_at {
        next_reset_boundary(first, zone, reset_minute)?
    } else {
        first
    };
    let mut high = initial_balance;
    let mut samples = 0usize;
    while cursor <= current_boundary && cursor <= now && samples < 100_000 {
        high = high.max(balance_at(initial_balance, snapshot, account_id, cursor));
        cursor = next_reset_boundary(cursor, zone, reset_minute)?;
        samples += 1;
    }
    (samples < 100_000).then_some(high)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::challenge::verified_presets;
    use crate::store::Store;
    use std::sync::{Arc, Mutex};

    fn hosts() -> (ChallengeHost, crate::host::paper::PaperHost) {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        (
            ChallengeHost::load(store.clone()),
            crate::host::paper::PaperHost::load(store),
        )
    }

    #[test]
    fn a_verified_phase_advances_to_a_fresh_paper_account() {
        let (mut challenge, mut paper) = hosts();
        let id = challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        let first = challenge.attempts()[0].paper_account_id;
        challenge
            .mark_monitoring_gap(id, 2, false, "test_recovery")
            .unwrap();
        challenge
            .record_observation(
                id,
                ChallengeObservation {
                    balance: 110_000.0,
                    equity: 110_000.0,
                    closed_profit: 10_000.0,
                    trading_days: 4,
                    session_balance: 110_000.0,
                    high_eod_balance: 110_000.0,
                    high_equity: 110_000.0,
                    all_positions_closed: true,
                    equity_available: true,
                    balance_available: true,
                    session_balance_available: true,
                    high_eod_balance_available: true,
                    high_equity_available: true,
                    day_history_available: true,
                    ..Default::default()
                },
                2,
            )
            .unwrap();
        assert_eq!(challenge.attempts()[0].phase_passed, true);
        challenge.advance_phase(&mut paper, id, 3).unwrap();
        let attempt = &challenge.attempts()[0];
        assert_eq!(attempt.phase_index, 1);
        assert_ne!(attempt.paper_account_id, first);
        assert_eq!(attempt.rules.phases[1].profit_target_pct, Some(5.0));
    }

    #[test]
    fn a_breach_is_terminal_once_and_counts_as_one_failure() {
        let (mut challenge, mut paper) = hosts();
        let id = challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        challenge
            .record_observation(
                id,
                ChallengeObservation {
                    equity: 89_000.0,
                    session_balance: 100_000.0,
                    high_eod_balance: 100_000.0,
                    high_equity: 100_000.0,
                    equity_available: true,
                    ..Default::default()
                },
                8,
            )
            .unwrap();
        challenge
            .record_observation(id, ChallengeObservation::default(), 9)
            .unwrap();
        assert_eq!(challenge.attempts()[0].status, ChallengeStatus::Failed);
        assert_eq!(
            challenge.attempts()[0]
                .first_breach
                .as_ref()
                .unwrap()
                .observed_at,
            8
        );
        assert_eq!(challenge.counts().failed, 1);
        assert_eq!(
            challenge.attempts()[0].last_observation.unwrap().equity,
            89_000.0
        );
    }

    #[test]
    fn a_monitoring_gap_prevents_a_verified_pass() {
        let (mut challenge, mut paper) = hosts();
        let id = challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        challenge
            .mark_monitoring_gap(id, 2, false, "test_recovery")
            .unwrap();
        challenge
            .mark_monitoring_gap(id, 3, true, "test_gap")
            .unwrap();
        challenge
            .record_observation(
                id,
                ChallengeObservation {
                    closed_profit: 10_000.0,
                    trading_days: 4,
                    all_positions_closed: true,
                    session_balance: 110_000.0,
                    equity: 110_000.0,
                    high_eod_balance: 110_000.0,
                    high_equity: 110_000.0,
                    equity_available: true,
                    balance_available: true,
                    ..Default::default()
                },
                4,
            )
            .unwrap();
        assert_eq!(challenge.attempts()[0].status, ChallengeStatus::Active);
        assert_eq!(challenge.attempts()[0].phase_passed, false);
        let gap = &challenge.attempts()[0].monitoring_gaps[0];
        assert_eq!(gap.started_at, 3);
        assert_eq!(gap.recovered_at, Some(4));
    }

    #[test]
    fn abandoning_is_not_a_failure() {
        let (mut challenge, mut paper) = hosts();
        let id = challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        challenge.abandon(id, 12).unwrap();
        assert_eq!(challenge.counts().started, 1);
        assert_eq!(challenge.counts().failed, 0);
        assert_eq!(challenge.counts().abandoned, 1);
    }

    #[test]
    fn failed_persistence_does_not_publish_a_terminal_attempt_state() {
        let (mut challenge, mut paper) = hosts();
        let id = challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        let store = challenge.store.clone();
        store
            .lock()
            .unwrap()
            .raw_connection()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_challenge_update BEFORE INSERT ON setting
                 WHEN NEW.key = 'challenge.attempts'
                 BEGIN SELECT RAISE(ABORT, 'challenge write failed'); END;",
            )
            .unwrap();
        let result = challenge.record_observation(
            id,
            ChallengeObservation {
                equity: 89_000.0,
                session_balance: 100_000.0,
                high_eod_balance: 100_000.0,
                high_equity: 100_000.0,
                equity_available: true,
                ..Default::default()
            },
            2,
        );
        assert!(result.is_err());
        assert_eq!(challenge.attempts()[0].status, ChallengeStatus::Active);
        assert_eq!(challenge.counts().failed, 0);
    }

    #[test]
    fn paper_monitor_records_known_metrics_but_keeps_unknown_rules_unverified() {
        let (mut challenge, mut paper) = hosts();
        challenge
            .start(
                &mut paper,
                verified_presets().remove(0),
                "Practice FTMO".into(),
                1,
            )
            .unwrap();
        challenge.observe_paper(&paper, 2).unwrap();
        let attempt = &challenge.attempts()[0];
        let observation = attempt.last_observation.unwrap();
        assert!(observation.balance_available);
        assert!(observation.equity_available);
        assert!(observation.session_balance_available);
        assert!(observation.high_eod_balance_available);
        assert!(observation.day_history_available);
        assert!(!attempt.monitoring_gap);
        assert!(!attempt.phase_passed);
        assert_eq!(challenge.counts().passed, 0);
        assert_eq!(challenge.counts().failed, 0);
        let mut reloaded = ChallengeHost::load(challenge.store.clone());
        assert!(reloaded.attempts()[0].monitoring_gap);
        assert_eq!(
            reloaded.attempts()[0]
                .monitoring_gaps
                .last()
                .unwrap()
                .reason,
            "application_restart"
        );
        reloaded.observe_paper(&paper, 3).unwrap();
        let gap = reloaded.attempts()[0].monitoring_gaps.last().unwrap();
        assert_eq!(gap.recovered_at, Some(3));
        assert!(reloaded.attempts()[0].monitoring_gap);
    }

    #[test]
    fn reset_boundaries_follow_daylight_saving_changes() {
        let zone = TimeZone::get("Europe/Prague").unwrap();
        let before: Timestamp = "2026-03-29T21:30:00Z".parse().unwrap();
        let after: Timestamp = "2026-03-29T22:30:00Z".parse().unwrap();
        let before_boundary = reset_boundary(before.as_millisecond(), &zone, 0).unwrap();
        let after_boundary = reset_boundary(after.as_millisecond(), &zone, 0).unwrap();
        let expected_before: Timestamp = "2026-03-28T23:00:00Z".parse().unwrap();
        let expected_after: Timestamp = "2026-03-29T22:00:00Z".parse().unwrap();
        assert_eq!(before_boundary, expected_before.as_millisecond());
        assert_eq!(after_boundary, expected_after.as_millisecond());
    }

    #[test]
    fn session_balance_reconstructs_realized_pnl_and_fill_costs() {
        use crate::model::paper::{
            PaperClosedTrade, PaperFill, PaperFillPriceSource, PaperInstrument, PaperPositionSide,
        };
        use degenview_market_core::DataSource;

        let instrument = PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance);
        let fill = |id, timestamp| PaperFill {
            id,
            order_id: id,
            account_id: 7,
            instrument: instrument.clone(),
            side: crate::model::paper::PaperOrderSide::Buy,
            quantity: 1.0,
            price: 100.0,
            commission: 5.0,
            price_source: PaperFillPriceSource::BidAsk,
            timestamp,
        };
        let snapshot = crate::model::paper::PaperTradingSnapshot {
            fills: vec![fill(1, 1_000), fill(2, 2_000)],
            closed_trades: vec![PaperClosedTrade {
                id: 1,
                account_id: 7,
                entry_order_ids: Some(vec![1]),
                instrument,
                side: PaperPositionSide::Long,
                entry_timestamp: 1_000,
                exit_timestamp: 2_000,
                entry_price: 100.0,
                exit_price: 600.0,
                quantity: 1.0,
                gross_pnl: 500.0,
                commission: 10.0,
            }],
            ..Default::default()
        };
        assert_eq!(balance_at(100_000.0, &snapshot, 7, 1_500), 99_995.0);
        assert_eq!(balance_at(100_000.0, &snapshot, 7, 2_500), 100_490.0);
    }
}
