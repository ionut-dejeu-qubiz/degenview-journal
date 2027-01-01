//! Local replay-only Paper profiles and independent per-run ledgers.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

use degenview_market_core::{Kline, Timeframe, VenueSymbol};

use crate::model::paper::engine::PaperTradingEngine;
use crate::model::paper::replay::{
    ReplayPaperCheckpoint, ReplayPaperExecutionPolicy, ReplayPaperLedger, ReplayPaperProfile,
    ReplayPaperProfileId, ReplayPaperRun, ReplayPaperRunContext, ReplayPaperRunId,
    ReplayPaperState, ReplayStrategyIdentity,
};
use crate::model::paper::{
    PaperAccount, PaperAccountSettings, PaperBracketEdit, PaperCurrency, PaperOrderChanges,
    PaperOrderRequest, PaperOrderSide, PaperOrderType, PaperQuote, PaperTimeInForce,
    PaperTradingSnapshot,
};
use crate::store::SharedStore;

const STATE_KEY: &str = "paper.replay.local";

pub(super) fn delete_challenge_runs(
    store: &crate::store::Store,
    attempts: &[u64],
) -> rusqlite::Result<Option<ReplayPaperState>> {
    let Some(mut state) = store.setting_strict::<ReplayPaperState>(STATE_KEY)? else {
        return Ok(None);
    };
    state.runs.retain(|run| {
        run.context
            .challenge_attempt_id
            .is_none_or(|id| !attempts.contains(&id))
    });
    if state
        .selected_run_id
        .is_some_and(|id| !state.runs.iter().any(|run| run.context.id == id))
    {
        state.selected_run_id = None;
    }
    store.set_setting(STATE_KEY, &state)?;
    Ok(Some(state))
}
const EXECUTION_POLICY_VERSION: u32 = 1;

fn bracket_is_ambiguous(snapshot: &PaperTradingSnapshot, candle: &Kline) -> bool {
    let grouped: Vec<_> = snapshot
        .orders
        .iter()
        .filter(|order| order.status.is_working() && order.oco_group_id.is_some())
        .collect();
    grouped
        .iter()
        .filter(|order| order.role == crate::model::paper::PaperOrderRole::StopLoss)
        .any(|stop| {
            let target_touched = grouped.iter().any(|target| {
                target.oco_group_id == stop.oco_group_id
                    && target.role == crate::model::paper::PaperOrderRole::TakeProfit
                    && target.limit_price.is_some_and(|price| {
                        if target.side == crate::model::paper::PaperOrderSide::Sell {
                            candle.high >= price
                        } else {
                            candle.low <= price
                        }
                    })
            });
            let stop_touched = stop.stop_price.is_some_and(|price| {
                if stop.side == crate::model::paper::PaperOrderSide::Sell {
                    candle.low <= price
                } else {
                    candle.high >= price
                }
            });
            target_touched && stop_touched
        })
}

#[derive(Clone, Debug, thiserror::Error, PartialEq)]
pub enum ReplayPaperError {
    #[error("A replay paper profile needs a name and a positive starting balance.")]
    InvalidProfile,
    #[error("A replay paper profile for this strategy already uses that name.")]
    DuplicateProfile,
    #[error("Choose at least one replay paper profile for this run.")]
    NoProfiles,
    #[error("The replay paper profile does not belong to this strategy.")]
    WrongStrategy,
    #[error("The replay paper run was not found.")]
    RunNotFound,
    #[error("The replay paper profile was not selected for this run.")]
    ProfileNotInRun,
    #[error("The order instrument does not match this replay run.")]
    WrongInstrument,
    #[error("The simulated order was rejected: {0}")]
    Engine(String),
    #[error("Replay candles must have finite, positive OHLC values in a valid range.")]
    InvalidCandle,
    #[error("Replay candles must be processed in strictly increasing time order.")]
    NonMonotonicCandle,
    #[error("The replay paper store is unavailable: {0}")]
    Store(String),
}

pub struct ReplayPaperHost {
    store: SharedStore,
    state: ReplayPaperState,
    attached: HashMap<ReplayPaperRunId, Weak<()>>,
}

impl ReplayPaperHost {
    pub(super) fn adopt_cascade(&mut self, state: ReplayPaperState) {
        self.attached
            .retain(|id, _| state.runs.iter().any(|run| run.context.id == *id));
        self.state = state;
    }
    pub fn load(store: SharedStore) -> Result<Self, ReplayPaperError> {
        let state = store
            .lock()
            .map_err(|error| ReplayPaperError::Store(error.to_string()))?
            .setting_strict(STATE_KEY)
            .map_err(|error| ReplayPaperError::Store(error.to_string()))?
            .unwrap_or_default();
        Ok(Self {
            store,
            state,
            attached: HashMap::new(),
        })
    }

    pub fn state(&self) -> &ReplayPaperState {
        &self.state
    }

    pub fn is_attached(&self, id: ReplayPaperRunId) -> bool {
        self.attached
            .get(&id)
            .is_some_and(|owner| owner.strong_count() > 0)
    }

    pub fn attach(&mut self, id: ReplayPaperRunId) -> Option<Arc<()>> {
        if self.is_attached(id) || !self.state.runs.iter().any(|run| run.context.id == id) {
            return None;
        }
        let owner = Arc::new(());
        self.attached.insert(id, Arc::downgrade(&owner));
        Some(owner)
    }

    fn save(&mut self, candidate: ReplayPaperState) -> Result<(), ReplayPaperError> {
        self.store
            .lock()
            .map_err(|error| ReplayPaperError::Store(error.to_string()))?
            .set_setting(STATE_KEY, &candidate)
            .map_err(|error| ReplayPaperError::Store(error.to_string()))?;
        self.state = candidate;
        Ok(())
    }

    pub fn register_profile(
        &mut self,
        strategy: ReplayStrategyIdentity,
        name: String,
        currency: PaperCurrency,
        starting_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<ReplayPaperProfileId, ReplayPaperError> {
        let name = name.trim().to_owned();
        if name.is_empty() || !starting_balance.is_finite() || starting_balance <= 0.0 {
            return Err(ReplayPaperError::InvalidProfile);
        }
        if self
            .state
            .profiles
            .iter()
            .any(|profile| profile.strategy == strategy && profile.name.eq_ignore_ascii_case(&name))
        {
            return Err(ReplayPaperError::DuplicateProfile);
        }
        let next_id = self.state.next_profile_id.max(
            self.state
                .profiles
                .iter()
                .map(|profile| profile.id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let id = ReplayPaperProfileId(next_id);
        let mut candidate = self.state.clone();
        candidate.next_profile_id = next_id.saturating_add(1);
        candidate.profiles.push(ReplayPaperProfile {
            id,
            strategy,
            name,
            version: 1,
            base_currency: currency,
            starting_balance,
            settings,
        });
        self.save(candidate)?;
        Ok(id)
    }

    pub fn update_profile(
        &mut self,
        id: ReplayPaperProfileId,
        name: String,
        currency: PaperCurrency,
        starting_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<(), ReplayPaperError> {
        let name = name.trim().to_owned();
        if name.is_empty() || !starting_balance.is_finite() || starting_balance <= 0.0 {
            return Err(ReplayPaperError::InvalidProfile);
        }
        let Some(profile) = self.state.profiles.iter().find(|profile| profile.id == id) else {
            return Err(ReplayPaperError::ProfileNotInRun);
        };
        if self.state.profiles.iter().any(|other| {
            other.id != id
                && other.strategy == profile.strategy
                && other.name.eq_ignore_ascii_case(&name)
        }) {
            return Err(ReplayPaperError::DuplicateProfile);
        }
        let mut candidate = self.state.clone();
        let profile = candidate
            .profiles
            .iter_mut()
            .find(|profile| profile.id == id)
            .unwrap();
        profile.name = name;
        profile.base_currency = currency;
        profile.starting_balance = starting_balance;
        profile.settings = settings;
        profile.version = profile.version.saturating_add(1);
        self.save(candidate)
    }

    pub fn remove_profile(&mut self, id: ReplayPaperProfileId) -> Result<(), ReplayPaperError> {
        let mut candidate = self.state.clone();
        let before = candidate.profiles.len();
        candidate.profiles.retain(|profile| profile.id != id);
        if candidate.profiles.len() == before {
            return Err(ReplayPaperError::ProfileNotInRun);
        }
        // Existing runs retain their copied profile configuration and ledger.
        self.save(candidate)
    }

    pub fn start_run(
        &mut self,
        market: VenueSymbol,
        timeframe: Timeframe,
        reference_candle: &Kline,
        strategy: ReplayStrategyIdentity,
        selected: &[ReplayPaperProfileId],
    ) -> Result<ReplayPaperRunId, ReplayPaperError> {
        let mut profiles = Vec::new();
        for id in selected {
            let profile = self
                .state
                .profiles
                .iter()
                .find(|profile| profile.id == *id)
                .ok_or(ReplayPaperError::ProfileNotInRun)?;
            if profile.strategy != strategy {
                return Err(ReplayPaperError::WrongStrategy);
            }
            if !profiles
                .iter()
                .any(|existing: &ReplayPaperProfile| existing.id == *id)
            {
                profiles.push(profile.clone());
            }
        }
        if profiles.is_empty() {
            return Err(ReplayPaperError::NoProfiles);
        }
        let start_ms = reference_candle.open_time;
        let next_id = self.state.next_run_id.max(
            self.state
                .runs
                .iter()
                .map(|run| run.context.id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let id = ReplayPaperRunId(next_id);
        let instrument_key = format!("{}:{}", market.source().display_name(), market.as_str());
        let ledgers = profiles
            .iter()
            .map(|profile| {
                let mut snapshot = PaperTradingSnapshot {
                    accounts: vec![PaperAccount {
                        id: profile.id.0,
                        name: profile.name.clone(),
                        base_currency: profile.base_currency,
                        initial_balance: profile.starting_balance,
                        cash_balance: profile.starting_balance,
                        realized_pnl: 0.0,
                        settings: profile.settings.clone(),
                        created_at: start_ms,
                    }],
                    selected_account_id: Some(profile.id.0),
                    ..PaperTradingSnapshot::default()
                };
                snapshot.quotes.insert(
                    instrument_key.clone(),
                    PaperQuote {
                        instrument_key: instrument_key.clone(),
                        bid: None,
                        ask: None,
                        last: Some(reference_candle.close),
                        timestamp: start_ms,
                        // This is a reference for the ticket only. No order may fill on the already
                        // observed candle from which the user made the decision.
                        is_market_open: false,
                    },
                );
                ReplayPaperLedger {
                    profile_id: profile.id,
                    snapshot,
                }
            })
            .collect();
        let run = ReplayPaperRun {
            context: ReplayPaperRunContext {
                id,
                source: market.source(),
                symbol: market.as_str().to_owned(),
                timeframe,
                session: market.session(),
                start_ms,
                strategy,
                policy: ReplayPaperExecutionPolicy {
                    version: EXECUTION_POLICY_VERSION,
                },
                challenge_attempt_id: None,
                profiles,
            },
            checkpoint: ReplayPaperCheckpoint {
                processed_through_ms: Some(start_ms),
            },
            ledgers,
            ambiguous_bars: Vec::new(),
        };
        let mut candidate = self.state.clone();
        candidate.next_run_id = next_id.saturating_add(1);
        candidate.runs.push(run);
        candidate.selected_run_id = Some(id);
        self.save(candidate)?;
        Ok(id)
    }

    /// Saves replay context and a checkpoint for a challenge whose ledger remains in PaperHost.
    pub fn start_challenge_run(
        &mut self,
        market: VenueSymbol,
        timeframe: Timeframe,
        reference_candle: &Kline,
        attempt_id: u64,
    ) -> Result<ReplayPaperRunId, ReplayPaperError> {
        let next_id = self.state.next_run_id.max(
            self.state
                .runs
                .iter()
                .map(|run| run.context.id.0)
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        let id = ReplayPaperRunId(next_id);
        let run = ReplayPaperRun {
            context: ReplayPaperRunContext {
                id,
                source: market.source(),
                symbol: market.as_str().to_owned(),
                timeframe,
                session: market.session(),
                start_ms: reference_candle.open_time,
                strategy: ReplayStrategyIdentity::manual(),
                policy: ReplayPaperExecutionPolicy {
                    version: EXECUTION_POLICY_VERSION,
                },
                challenge_attempt_id: Some(attempt_id),
                profiles: Vec::new(),
            },
            checkpoint: ReplayPaperCheckpoint {
                processed_through_ms: Some(reference_candle.open_time),
            },
            ledgers: Vec::new(),
            ambiguous_bars: Vec::new(),
        };
        let mut candidate = self.state.clone();
        candidate.next_run_id = next_id.saturating_add(1);
        candidate.runs.push(run);
        candidate.selected_run_id = Some(id);
        self.save(candidate)?;
        Ok(id)
    }

    pub fn checkpoint_challenge_run(
        &mut self,
        id: ReplayPaperRunId,
        attempt_id: u64,
        candle_ms: i64,
    ) -> Result<(), ReplayPaperError> {
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|run| run.context.id == id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        if run.context.challenge_attempt_id != Some(attempt_id) {
            return Err(ReplayPaperError::RunNotFound);
        }
        if run
            .checkpoint
            .processed_through_ms
            .is_some_and(|processed| candle_ms <= processed)
        {
            return Err(ReplayPaperError::NonMonotonicCandle);
        }
        run.checkpoint.processed_through_ms = Some(candle_ms);
        self.save(candidate)
    }

    pub fn delete_run(&mut self, id: ReplayPaperRunId) -> Result<(), ReplayPaperError> {
        let mut candidate = self.state.clone();
        let before = candidate.runs.len();
        candidate.runs.retain(|run| run.context.id != id);
        if candidate.runs.len() == before {
            return Err(ReplayPaperError::RunNotFound);
        }
        if candidate.selected_run_id == Some(id) {
            candidate.selected_run_id = None;
        }
        self.save(candidate)?;
        self.attached.remove(&id);
        Ok(())
    }

    pub fn submit(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        mut request: PaperOrderRequest,
    ) -> Result<u64, ReplayPaperError> {
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        if !run
            .context
            .profiles
            .iter()
            .any(|profile| profile.id == profile_id)
        {
            return Err(ReplayPaperError::ProfileNotInRun);
        }
        if request.instrument.source != run.context.source
            || request.instrument.symbol != run.context.symbol
        {
            return Err(ReplayPaperError::WrongInstrument);
        }
        let ledger = run
            .ledgers
            .iter_mut()
            .find(|ledger| ledger.profile_id == profile_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        request.account_id = profile_id.0;
        let mut engine = PaperTradingEngine::new(ledger.snapshot.clone());
        let cursor = run
            .checkpoint
            .processed_through_ms
            .unwrap_or(run.context.start_ms);
        engine.set_execution_time(Some(cursor));
        engine
            .process_except(
                PaperQuote {
                    instrument_key: request.instrument.key.clone(),
                    bid: None,
                    ask: None,
                    last: ledger
                        .snapshot
                        .quotes
                        .get(&request.instrument.key)
                        .and_then(|quote| quote.last),
                    timestamp: cursor,
                    is_market_open: false,
                },
                &HashSet::new(),
            )
            .ok();
        let result = engine.submit(request);
        ledger.snapshot = engine.snapshot().clone();
        self.save(candidate)?;
        result.map_err(|error| ReplayPaperError::Engine(error.text()))
    }

    pub fn cancel(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        order_id: u64,
    ) -> Result<(), ReplayPaperError> {
        self.edit_ledger(run_id, profile_id, |engine| engine.cancel(order_id))
    }

    pub fn modify(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        order_id: u64,
        changes: PaperOrderChanges,
    ) -> Result<(), ReplayPaperError> {
        self.edit_ledger(run_id, profile_id, move |engine| {
            engine.modify(order_id, changes)
        })
    }

    pub fn move_order(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        order_id: u64,
        price: f64,
    ) -> Result<(), ReplayPaperError> {
        let run = self
            .state
            .runs
            .iter()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        let ledger = run
            .ledgers
            .iter()
            .find(|ledger| ledger.profile_id == profile_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let order = ledger
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let changes = if order.kind == PaperOrderType::Stop
            || (order.kind == PaperOrderType::StopLimit && !order.stop_triggered)
        {
            PaperOrderChanges {
                stop_price: Some(price),
                ..PaperOrderChanges::default()
            }
        } else {
            PaperOrderChanges {
                limit_price: Some(price),
                ..PaperOrderChanges::default()
            }
        };
        self.modify(run_id, profile_id, order_id, changes)
    }

    pub fn modify_bracket(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        edit: PaperBracketEdit,
    ) -> Result<(), ReplayPaperError> {
        self.edit_ledger(run_id, profile_id, move |engine| {
            engine.modify_bracket(edit)
        })
    }

    fn edit_ledger(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        edit: impl FnOnce(&mut PaperTradingEngine) -> Result<(), crate::model::paper::PaperTradingError>,
    ) -> Result<(), ReplayPaperError> {
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        let ledger = run
            .ledgers
            .iter_mut()
            .find(|ledger| ledger.profile_id == profile_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let mut engine = PaperTradingEngine::new(ledger.snapshot.clone());
        engine.set_execution_time(
            run.checkpoint
                .processed_through_ms
                .or(Some(run.context.start_ms)),
        );
        let result = edit(&mut engine);
        ledger.snapshot = engine.snapshot().clone();
        self.save(candidate)?;
        result.map_err(|error| ReplayPaperError::Engine(error.text()))
    }

    pub fn close_position(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        instrument_key: &str,
    ) -> Result<(), ReplayPaperError> {
        let run = self
            .state
            .runs
            .iter()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        let ledger = run
            .ledgers
            .iter()
            .find(|ledger| ledger.profile_id == profile_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let position = ledger
            .snapshot
            .positions
            .iter()
            .find(|position| position.instrument.key == instrument_key)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let request = PaperOrderRequest {
            account_id: profile_id.0,
            instrument: position.instrument.clone(),
            side: if position.signed_quantity > 0.0 {
                PaperOrderSide::Sell
            } else {
                PaperOrderSide::Buy
            },
            kind: PaperOrderType::Market,
            quantity: position.quantity(),
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        };
        self.submit(run_id, profile_id, request).map(drop)
    }

    pub fn reverse_position(
        &mut self,
        run_id: ReplayPaperRunId,
        profile_id: ReplayPaperProfileId,
        instrument_key: &str,
    ) -> Result<(), ReplayPaperError> {
        let run = self
            .state
            .runs
            .iter()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        let ledger = run
            .ledgers
            .iter()
            .find(|ledger| ledger.profile_id == profile_id)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let position = ledger
            .snapshot
            .positions
            .iter()
            .find(|position| position.instrument.key == instrument_key)
            .ok_or(ReplayPaperError::ProfileNotInRun)?;
        let request = PaperOrderRequest {
            account_id: profile_id.0,
            instrument: position.instrument.clone(),
            side: if position.signed_quantity > 0.0 {
                PaperOrderSide::Sell
            } else {
                PaperOrderSide::Buy
            },
            kind: PaperOrderType::Market,
            quantity: position.quantity() * 2.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        };
        self.submit(run_id, profile_id, request).map(drop)
    }

    /// Processes a revealed candle once. Open is handled first for gap-through fills. The
    /// conservative OHLC path visits the adverse extreme before the favorable extreme, then close.
    pub fn process_bar(
        &mut self,
        run_id: ReplayPaperRunId,
        candle: &Kline,
    ) -> Result<(), ReplayPaperError> {
        if ![candle.open, candle.high, candle.low, candle.close]
            .into_iter()
            .all(|price| price.is_finite() && price > 0.0)
            || candle.low > candle.high
            || candle.low > candle.open
            || candle.low > candle.close
            || candle.high < candle.open
            || candle.high < candle.close
        {
            return Err(ReplayPaperError::InvalidCandle);
        }
        let mut candidate = self.state.clone();
        let run = candidate
            .runs
            .iter_mut()
            .find(|run| run.context.id == run_id)
            .ok_or(ReplayPaperError::RunNotFound)?;
        if run
            .checkpoint
            .processed_through_ms
            .is_some_and(|processed| candle.open_time <= processed)
        {
            return Ok(());
        }
        if candle.open_time < run.context.start_ms {
            return Err(ReplayPaperError::NonMonotonicCandle);
        }
        let mut ambiguous = false;
        for ledger in &mut run.ledgers {
            let mut engine = PaperTradingEngine::new(ledger.snapshot.clone());
            let has_short = ledger.snapshot.positions.iter().any(|position| {
                position.instrument.key
                    == format!(
                        "{}:{}",
                        run.context.source.display_name(),
                        run.context.symbol
                    )
                    && position.signed_quantity < 0.0
            });
            let (first_extreme, second_extreme) = if has_short {
                (candle.high, candle.low)
            } else {
                (candle.low, candle.high)
            };
            let prices = [candle.open, first_extreme, second_extreme, candle.close];
            for (index, price) in prices.into_iter().enumerate() {
                engine.set_execution_time(Some(candle.open_time));
                let quote = PaperQuote {
                    instrument_key: run.context.source.display_name().to_owned()
                        + ":"
                        + &run.context.symbol,
                    bid: None,
                    ask: None,
                    last: Some(price),
                    timestamp: candle.open_time,
                    is_market_open: true,
                };
                let _ = engine.process_except(quote, &HashSet::new());
                // A market entry can create its protective children at this candle's open. Read
                // the orders at that point so an entry and both exits touched by the same bar are
                // reported as ambiguous too.
                if index == 0 {
                    ambiguous |= bracket_is_ambiguous(engine.snapshot(), candle);
                }
            }
            ledger.snapshot = engine.snapshot().clone();
        }
        if ambiguous {
            run.ambiguous_bars.push(candle.open_time);
        }
        run.checkpoint.processed_through_ms = Some(candle.open_time);
        self.save(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::paper::{PaperInstrument, PaperOrderSide, PaperOrderType, PaperTimeInForce};
    use crate::store::Store;
    use degenview_market_core::DataSource;
    use std::sync::{Arc, Mutex};

    fn host() -> ReplayPaperHost {
        ReplayPaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap()))).unwrap()
    }

    fn candle(time: i64, open: f64, high: f64, low: f64, close: f64) -> Kline {
        Kline {
            open_time: time,
            close_time: time + 59_999,
            open,
            high,
            low,
            close,
            volume: 1.0,
        }
    }

    fn setup() -> (ReplayPaperHost, ReplayPaperRunId, ReplayPaperProfileId) {
        let mut host = host();
        let strategy = ReplayStrategyIdentity::manual();
        let profile = host
            .register_profile(
                strategy.clone(),
                "Baseline".to_owned(),
                PaperCurrency::Usd,
                100_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        let run = host
            .start_run(
                VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
                Timeframe::MINUTE_1,
                &candle(1_000, 100.0, 101.0, 99.0, 100.5),
                strategy,
                &[profile],
            )
            .unwrap();
        (host, run, profile)
    }

    #[test]
    fn a_market_order_waits_for_the_next_revealed_bar_open_and_keeps_replay_time() {
        let (mut host, run, profile) = setup();
        let instrument = PaperInstrument::chart("BTCUSDT", "BTCUSDT", DataSource::Binance);
        host.submit(
            run,
            profile,
            PaperOrderRequest {
                account_id: 0,
                instrument,
                side: PaperOrderSide::Buy,
                kind: PaperOrderType::Market,
                quantity: 1.0,
                limit_price: None,
                stop_price: None,
                time_in_force: PaperTimeInForce::GoodTilCanceled,
                take_profit: None,
                stop_loss: None,
            },
        )
        .unwrap();
        let ledger = &host.state().runs[0].ledgers[0].snapshot;
        assert!(
            ledger.fills.is_empty(),
            "the observed candle did not fill the order"
        );
        host.process_bar(run, &candle(61_000, 103.0, 105.0, 102.0, 104.0))
            .unwrap();
        let ledger = &host.state().runs[0].ledgers[0].snapshot;
        assert_eq!(ledger.fills.len(), 1);
        assert_eq!(ledger.fills[0].price, 103.0);
        assert_eq!(ledger.fills[0].timestamp, 61_000);
    }

    #[test]
    fn limit_and_stop_orders_fill_only_when_a_later_revealed_range_reaches_them() {
        let (mut host, run, profile) = setup();
        let instrument = PaperInstrument::chart("BTCUSDT", "BTCUSDT", DataSource::Binance);
        for (side, kind, price) in [
            (PaperOrderSide::Buy, PaperOrderType::Limit, 100.0),
            (PaperOrderSide::Buy, PaperOrderType::Stop, 105.0),
        ] {
            host.submit(
                run,
                profile,
                PaperOrderRequest {
                    account_id: 0,
                    instrument: instrument.clone(),
                    side,
                    kind,
                    quantity: 1.0,
                    limit_price: (kind == PaperOrderType::Limit).then_some(price),
                    stop_price: (kind == PaperOrderType::Stop).then_some(price),
                    time_in_force: PaperTimeInForce::GoodTilCanceled,
                    take_profit: None,
                    stop_loss: None,
                },
            )
            .unwrap();
        }
        assert!(host.state().runs[0].ledgers[0].snapshot.fills.is_empty());
        host.process_bar(run, &candle(61_000, 103.0, 106.0, 99.0, 104.0))
            .unwrap();
        let fills = &host.state().runs[0].ledgers[0].snapshot.fills;
        assert_eq!(fills.len(), 2);
        assert_eq!(fills[0].price, 99.0);
        assert_eq!(fills[1].price, 106.0);
        assert!(fills.iter().all(|fill| fill.timestamp == 61_000));
    }

    #[test]
    fn ambiguous_bracket_bars_are_recorded_and_resolve_stop_first() {
        let (mut host, run, profile) = setup();
        host.submit(
            run,
            profile,
            PaperOrderRequest {
                account_id: 0,
                instrument: PaperInstrument::chart("BTCUSDT", "BTCUSDT", DataSource::Binance),
                side: PaperOrderSide::Buy,
                kind: PaperOrderType::Market,
                quantity: 1.0,
                limit_price: None,
                stop_price: None,
                time_in_force: PaperTimeInForce::GoodTilCanceled,
                take_profit: Some(110.0),
                stop_loss: Some(90.0),
            },
        )
        .unwrap();
        host.process_bar(run, &candle(61_000, 100.0, 112.0, 88.0, 101.0))
            .unwrap();
        let saved = &host.state().runs[0];
        assert_eq!(saved.ambiguous_bars, vec![61_000]);
        assert_eq!(saved.ledgers[0].snapshot.closed_trades.len(), 1);
        assert_eq!(saved.ledgers[0].snapshot.closed_trades[0].exit_price, 88.0);
    }

    #[test]
    fn replay_bar_processing_is_idempotent_and_does_not_change_ordinary_paper() {
        let (mut host, run, _) = setup();
        let ordinary = host.store.lock().unwrap().paper_trading().unwrap();
        let bar = candle(61_000, 103.0, 105.0, 102.0, 104.0);
        host.process_bar(run, &bar).unwrap();
        let saved = host.state().clone();
        host.process_bar(run, &candle(61_000, 50.0, 60.0, 40.0, 45.0))
            .unwrap();
        assert_eq!(*host.state(), saved);
        let ordinary_after = host.store.lock().unwrap().paper_trading().unwrap();
        assert_eq!(ordinary, ordinary_after);
    }

    #[test]
    fn removing_or_editing_a_profile_does_not_rewrite_a_run_snapshot() {
        let (mut host, run, profile) = setup();
        let mut changed_settings = PaperAccountSettings::default();
        changed_settings.slippage_ticks = 2.5;
        let saved = host.state().runs[0].context.profiles[0].clone();
        host.update_profile(
            profile,
            "Updated".to_owned(),
            PaperCurrency::Eur,
            20_000.0,
            changed_settings,
        )
        .unwrap();
        host.remove_profile(profile).unwrap();
        assert_eq!(host.state().runs[0].context.id, run);
        assert_eq!(host.state().runs[0].context.profiles[0], saved);
    }

    #[test]
    fn replay_runs_and_progress_survive_reloading_the_host() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut host = ReplayPaperHost::load(Arc::clone(&store)).unwrap();
        let strategy = ReplayStrategyIdentity::manual();
        let profile = host
            .register_profile(
                strategy.clone(),
                "Persistent".to_owned(),
                PaperCurrency::Usd,
                100_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        let run = host
            .start_run(
                VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
                Timeframe::MINUTE_1,
                &candle(1_000, 100.0, 101.0, 99.0, 100.5),
                strategy,
                &[profile],
            )
            .unwrap();
        host.process_bar(run, &candle(61_000, 103.0, 105.0, 102.0, 104.0))
            .unwrap();
        let reloaded = ReplayPaperHost::load(store).unwrap();
        assert_eq!(reloaded.state().runs[0].context.id, run);
        assert_eq!(
            reloaded.state().runs[0].checkpoint.processed_through_ms,
            Some(61_000)
        );
    }

    #[test]
    fn challenge_replay_sessions_and_checkpoints_survive_reloading_the_host() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut host = ReplayPaperHost::load(Arc::clone(&store)).unwrap();
        let run = host
            .start_challenge_run(
                VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
                Timeframe::MINUTE_1,
                &candle(1_000, 100.0, 101.0, 99.0, 100.5),
                42,
            )
            .unwrap();
        host.checkpoint_challenge_run(run, 42, 61_000).unwrap();

        let reloaded = ReplayPaperHost::load(store).unwrap();
        let saved = &reloaded.state().runs[0];
        assert_eq!(saved.context.id, run);
        assert_eq!(saved.context.challenge_attempt_id, Some(42));
        assert!(saved.ledgers.is_empty());
        assert_eq!(saved.checkpoint.processed_through_ms, Some(61_000));
    }
}
