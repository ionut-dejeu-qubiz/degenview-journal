//! Stateful bridge between the paper-trading execution engine, SQLite, and the panel views in
//! `ui::paper::panel`.
//!
//! The execution engine deliberately records rejected orders before returning their error. This
//! host therefore persists and publishes every candidate engine state, including a domain-error
//! result, while still refusing all writes after an initial load failure.

use crate::i18n::{tr, tr_n};
use crate::model::paper::engine::PaperTradingEngine;
use crate::model::paper::prefs::{KEY as PREFS_KEY, PaperPrefs};
use crate::model::paper::{
    PaperAccountMetrics, PaperAccountSettings, PaperBracketEdit, PaperCurrency, PaperInstrument,
    PaperOrderChanges, PaperOrderRequest, PaperOrderSide, PaperOrderType, PaperPosition,
    PaperQuote, PaperTimeInForce, PaperTradingError, PaperTradingSnapshot,
};
use crate::service::sound::{Sound, Sounder};
use crate::store::sync::Elsewhere;
use crate::store::{SharedStore, Store};
use degenview_market_core::{Kline, VenueSymbol};
use std::collections::{HashMap, HashSet};

pub mod background;
mod deletion;
pub(crate) mod linked;
pub mod replay;
pub mod trade_journal;

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum PaperHostError {
    #[error("Could not load paper trading: {0}")]
    Load(String),
    #[error("{}", .0.text())]
    Engine(PaperTradingError),
    #[error("Could not save paper trading: {0}")]
    Persistence(String),
    /// The data disagrees with itself; nothing was saved or shown from it.
    #[error("Paper trading data failed a consistency check: {0}")]
    Integrity(String),
    #[error("The paper-trading database is unavailable.")]
    StoreUnavailable,
    #[error("{}", trade_not_found())]
    TradeNotFound,
    #[error("{}", challenge_account_locked())]
    ChallengeAccountLocked,
}

fn trade_not_found() -> &'static str {
    tr!("Paper trade not found.")
}

fn challenge_account_locked() -> &'static str {
    tr!("Challenge account is locked. Close positions or cancel orders.")
}

struct ReplayControl {
    owner: std::sync::Weak<()>,
    account: u64,
    instrument: String,
}

pub struct PaperHost {
    store: SharedStore,
    engine: PaperTradingEngine,
    /// What charts call the markets whose ids say nothing, by instrument key.
    names: HashMap<String, String>,
    load_error: Option<PaperHostError>,
    last_error: Option<PaperHostError>,
    /// Accounts another Mac runs through iCloud Sync. They are shown but never filled here, so a
    /// working order is not filled twice; acting on one takes it over.
    elsewhere: HashMap<u64, Elsewhere>,
    /// Counts every change to what the panel lists (orders, positions, history, accounts), not a
    /// quote tick, so a view built from the snapshot is rebuilt only when it could differ.
    revision: u64,
    /// How the user wants paper trading to behave on this Mac.
    prefs: PaperPrefs,
    /// Fills this Mac made since [`Self::drain_fills`] last ran: from its own quotes and the
    /// user's own actions, never from a reload of what another Mac or the background agent wrote.
    unheard_fills: usize,
    replay_paper: Option<replay::ReplayPaperHost>,
    replay_paper_error: Option<replay::ReplayPaperError>,
    replay_control: Option<ReplayControl>,
}

/// Whether two snapshots hold the same accounts and history, ignoring the transient quotes.
fn same_ledger(a: &PaperTradingSnapshot, b: &PaperTradingSnapshot) -> bool {
    a.selected_account_id == b.selected_account_id
        && a.accounts == b.accounts
        && a.orders == b.orders
        && a.fills == b.fills
        && a.positions == b.positions
        && a.order_events == b.order_events
        && a.closed_trades == b.closed_trades
        && a.journal == b.journal
}

/// How many fills `after` holds that `before` did not.
fn new_fills(before: &PaperTradingSnapshot, after: &PaperTradingSnapshot) -> usize {
    let known: HashSet<u64> = before.fills.iter().map(|fill| fill.id).collect();
    after
        .fills
        .iter()
        .filter(|fill| !known.contains(&fill.id))
        .count()
}

/// Refuses a snapshot whose rows disagree with each other.
fn check_integrity(snapshot: &PaperTradingSnapshot) -> Result<(), PaperHostError> {
    let issues = snapshot.integrity_issues();
    match issues.first() {
        None => Ok(()),
        Some(first) => Err(PaperHostError::Integrity(if issues.len() > 1 {
            tr_n!(
                issues.len() - 1,
                "{first} (and {count} more)",
                "{first} (and {count} more)",
                first = first
            )
        } else {
            first.clone()
        })),
    }
}

impl PaperHost {
    pub fn load(store: SharedStore) -> Self {
        let replay_paper = replay::ReplayPaperHost::load(store.clone());
        let (replay_paper, replay_paper_error) = match replay_paper {
            Ok(host) => (Some(host), None),
            Err(error) => (None, Some(error)),
        };
        let prefs = store
            .lock()
            .ok()
            .and_then(|store| store.setting(PREFS_KEY))
            .unwrap_or_default();
        let loaded = store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)
            .and_then(|store| {
                store
                    .paper_trading()
                    .map_err(|error| PaperHostError::Load(error.to_string()))
            });
        match loaded.and_then(|snapshot| check_integrity(&snapshot).map(|()| snapshot)) {
            Ok(mut snapshot) => {
                // A quote restored from an earlier process is stale by definition. Keeping it
                // would put the previous session's price into a new order ticket until the first
                // live update arrives.
                snapshot.quotes.clear();
                let mut host = Self {
                    store,
                    engine: PaperTradingEngine::new(snapshot),
                    names: HashMap::new(),
                    load_error: None,
                    last_error: None,
                    elsewhere: HashMap::new(),
                    revision: 0,
                    prefs,
                    unheard_fills: 0,
                    replay_paper,
                    replay_paper_error,
                    replay_control: None,
                };
                host.refresh_ownership();
                host.retire_unbookable();
                host
            }
            Err(error) => Self {
                store,
                engine: PaperTradingEngine::new(PaperTradingSnapshot::default()),
                names: HashMap::new(),
                load_error: Some(error.clone()),
                last_error: Some(error),
                elsewhere: HashMap::new(),
                revision: 0,
                prefs,
                unheard_fills: 0,
                replay_paper,
                replay_paper_error,
                replay_control: None,
            },
        }
    }

    /// Reads a local reflection without loading its image.
    #[cfg(test)]
    pub fn trade_reflection(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    ) -> Result<Option<crate::model::paper::trade_journal::PaperTradeJournal>, PaperHostError> {
        self.store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .paper_trade_reflection(account, anchor)
            .map_err(|e| PaperHostError::Load(e.to_string()))
    }

    /// Returns every local reflection associated with a closed trade. Multiple entry orders
    /// remain distinct; callers must not choose one as if it represented the whole position.
    #[cfg(test)]
    pub fn closed_trade_reflections(
        &self,
        account: u64,
        trade_id: u64,
    ) -> Result<Vec<crate::model::paper::trade_journal::PaperTradeJournal>, PaperHostError> {
        use crate::model::paper::trade_journal::TradeJournalAnchor;
        let trade = self
            .snapshot()
            .closed_trades
            .iter()
            .find(|trade| trade.account_id == account && trade.id == trade_id)
            .ok_or(PaperHostError::TradeNotFound)?;
        let store = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?;
        let mut entries = Vec::new();
        let anchors = std::iter::once(TradeJournalAnchor::ClosedTrade(trade_id)).chain(
            trade
                .entry_order_ids
                .iter()
                .flatten()
                .copied()
                .map(TradeJournalAnchor::Order),
        );
        for anchor in anchors {
            if let Some(entry) = store
                .paper_trade_reflection(account, anchor)
                .map_err(|error| PaperHostError::Load(error.to_string()))?
            {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    pub fn save_trade_reflection(
        &mut self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
        description: Option<String>,
        image: crate::model::paper::trade_journal::JournalImageChange<'_>,
    ) -> Result<(), PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        self.store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .save_paper_trade_reflection(account, anchor, description, image)
            .map_err(|e| PaperHostError::Persistence(e.to_string()))?;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn remove_trade_reflection_image(
        &mut self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    ) -> Result<(), PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        self.store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .remove_paper_trade_image(account, anchor)
            .map_err(|error| PaperHostError::Persistence(error.to_string()))?;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub fn replay_paper(&self) -> Result<&replay::ReplayPaperHost, replay::ReplayPaperError> {
        self.replay_paper.as_ref().ok_or_else(|| {
            self.replay_paper_error.clone().unwrap_or_else(|| {
                replay::ReplayPaperError::Store("replay paper is unavailable".to_owned())
            })
        })
    }

    pub fn replay_paper_mut(
        &mut self,
    ) -> Result<&mut replay::ReplayPaperHost, replay::ReplayPaperError> {
        self.replay_paper.as_mut().ok_or_else(|| {
            self.replay_paper_error.clone().unwrap_or_else(|| {
                replay::ReplayPaperError::Store("replay paper is unavailable".to_owned())
            })
        })
    }

    fn refresh_ownership(&mut self) {
        self.elsewhere = self
            .store
            .lock()
            .ok()
            .and_then(|store| store.paper_elsewhere().ok())
            .unwrap_or_default();
    }

    /// Re-reads everything after iCloud Sync changed it underneath. Live quotes stay; an account
    /// that vanished is not selected any more. A snapshot that cannot be read leaves the one in
    /// memory alone.
    pub fn reload(&mut self) {
        if self.load_error.is_some() {
            return;
        }
        let loaded = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)
            .and_then(|store| {
                store
                    .paper_trading()
                    .map_err(|error| PaperHostError::Load(error.to_string()))
            });
        match loaded.and_then(|snapshot| check_integrity(&snapshot).map(|()| snapshot)) {
            Ok(mut snapshot) => {
                snapshot.quotes = self.engine.snapshot().quotes.clone();
                let selected_exists = snapshot
                    .selected_account_id
                    .is_some_and(|id| snapshot.accounts.iter().any(|a| a.id == id));
                if !selected_exists {
                    snapshot.selected_account_id = snapshot.accounts.first().map(|a| a.id);
                }
                self.engine = PaperTradingEngine::new(snapshot);
                self.revision = self.revision.wrapping_add(1);
                self.refresh_ownership();
                self.retire_unbookable();
            }
            Err(error) => self.last_error = Some(error),
        }
    }

    /// Retires what the accounts this Mac runs hold in markets their currency cannot book (see
    /// [`PaperTradingEngine::retire_unbookable`]), left by an earlier build here or on the Mac
    /// that ran the account before. A mirror is left to its owner.
    fn retire_unbookable(&mut self) {
        let stale: Vec<u64> = self
            .snapshot()
            .accounts
            .iter()
            .map(|account| account.id)
            .filter(|id| !self.elsewhere.contains_key(id) && self.engine.has_unbookable(*id))
            .collect();
        for id in stale {
            // A save that fails is reported by `apply`; the engine still never fills such an order.
            let _ = self.apply(|engine| {
                engine.retire_unbookable(id);
                Ok(())
            });
        }
    }

    /// Whether this Mac has a working order or an open position on the instrument, in an account
    /// it runs. Quotes for anything else matter only to an open panel.
    pub fn tracks(&self, instrument_key: &str) -> bool {
        let snapshot = self.snapshot();
        snapshot.orders.iter().any(|order| {
            order.instrument.key == instrument_key
                && order.status.is_working()
                && !self.elsewhere.contains_key(&order.account_id)
        }) || snapshot.positions.iter().any(|position| {
            position.instrument.key == instrument_key
                && !self.elsewhere.contains_key(&position.account_id)
        })
    }

    /// Markets with exposure or a working order on an account this device runs.
    pub fn tracked_instruments(&self) -> Vec<crate::model::paper::PaperInstrument> {
        let snapshot = self.snapshot();
        let mut instruments = HashMap::new();
        for order in &snapshot.orders {
            if order.status.is_working() && !self.elsewhere.contains_key(&order.account_id) {
                instruments.insert(order.instrument.key.clone(), order.instrument.clone());
            }
        }
        for position in &snapshot.positions {
            if !self.elsewhere.contains_key(&position.account_id) {
                instruments.insert(position.instrument.key.clone(), position.instrument.clone());
            }
        }
        let mut instruments: Vec<_> = instruments.into_values().collect();
        instruments.sort_by(|a, b| a.key.cmp(&b.key));
        instruments
    }

    /// Who runs the account when it is not this Mac.
    pub fn owned_elsewhere(&self, account_id: u64) -> Option<&Elsewhere> {
        self.elsewhere.get(&account_id)
    }

    pub fn snapshot(&self) -> &PaperTradingSnapshot {
        self.engine.snapshot()
    }

    /// Changes whenever the lists the panel shows could differ; not on a quote tick.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn account_is_elsewhere(&self, account_id: u64) -> bool {
        self.elsewhere.contains_key(&account_id)
    }

    pub fn prefs(&self) -> PaperPrefs {
        self.prefs
    }

    /// Applies the choices and saves them through `store`, which the caller already holds (the
    /// Settings page draws under its lock). They apply even when the save fails.
    pub fn set_prefs(&mut self, store: &Store, prefs: PaperPrefs) -> rusqlite::Result<()> {
        self.prefs = prefs;
        store.set_setting(PREFS_KEY, &prefs)
    }

    /// Takes the number of fills this Mac made since the last call.
    pub fn drain_fills(&mut self) -> usize {
        std::mem::take(&mut self.unheard_fills)
    }

    /// Plays the fill sound once for everything filled since the last call, however many fills a
    /// burst held, unless the user turned it off.
    pub fn announce_fills(&mut self, sounder: &dyn Sounder) {
        if self.drain_fills() > 0 && self.prefs.fill_sound {
            sounder.play(Sound::OrderFilled);
        }
    }

    pub fn load_failed(&self) -> bool {
        self.load_error.is_some()
    }

    pub fn last_error(&self) -> Option<&PaperHostError> {
        self.last_error.as_ref()
    }

    pub fn clear_error(&mut self) {
        self.last_error = None;
    }

    pub fn metrics(&self, account_id: u64) -> PaperAccountMetrics {
        self.engine.metrics(account_id)
    }

    pub fn ensure_default_account(&mut self) -> Result<Option<u64>, PaperHostError> {
        if !self.snapshot().accounts.is_empty() {
            return Ok(None);
        }
        self.create_account(
            "Paper Trading",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .map(Some)
    }

    /// The executable side used to mark a position: bid for a long and ask for a short, with the
    /// last trade as the fallback.
    pub fn mark(&self, position: &PaperPosition) -> Option<f64> {
        let quote = self.snapshot().quotes.get(&position.instrument.key)?;
        if position.signed_quantity >= 0.0 {
            quote.bid.or(quote.last)
        } else {
            quote.ask.or(quote.last)
        }
    }

    pub fn unrealized_pnl(&self, position: &PaperPosition) -> f64 {
        self.engine.unrealized_pnl(position)
    }

    pub fn return_ratio(&self, position: &PaperPosition) -> Option<f64> {
        let cost =
            position.average_entry_price * position.quantity() * position.instrument.point_value;
        (cost > 0.0 && self.mark(position).is_some()).then(|| self.unrealized_pnl(position) / cost)
    }

    pub fn create_account(
        &mut self,
        name: &str,
        currency: PaperCurrency,
        initial_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<u64, PaperHostError> {
        self.apply(|engine| engine.create_account(name, currency, initial_balance, settings))
    }

    pub fn select_account(&mut self, id: u64) -> Result<(), PaperHostError> {
        self.apply(|engine| engine.select_account(id))
    }

    pub fn update_account_properties(
        &mut self,
        id: u64,
        name: String,
        settings: PaperAccountSettings,
    ) -> Result<(), PaperHostError> {
        self.apply_for(Some(id), move |engine| {
            engine.update_account_properties(id, &name, settings)
        })
    }

    pub fn reset_account(
        &mut self,
        id: u64,
        currency: PaperCurrency,
        initial_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<(), PaperHostError> {
        if self.challenge_owns_account(id)? {
            return Err(PaperHostError::ChallengeAccountLocked);
        }
        self.apply_for(Some(id), move |engine| {
            engine.reset_account(id, currency, initial_balance, settings)
        })
    }

    pub fn delete_account(&mut self, id: u64) -> Result<(), PaperHostError> {
        if self.challenge_owns_account(id)? {
            return Err(PaperHostError::ChallengeAccountLocked);
        }
        self.apply_for(Some(id), |engine| engine.delete_account(id))
    }

    /// Keeps what a chart calls `instrument`, for an order that names it by id alone.
    pub fn name_instrument(&mut self, instrument: &PaperInstrument) {
        if let Some(name) = instrument.given_name()
            && instrument.source.is_opaque(&instrument.symbol)
            && self.names.get(&instrument.key).map(String::as_str) != Some(name)
        {
            self.names.insert(instrument.key.clone(), name.to_owned());
        }
    }

    /// Gives an instrument that goes by its id alone the name a chart gave it.
    pub fn give_name(&self, instrument: &mut PaperInstrument) {
        if instrument.given_name().is_none()
            && let Some(name) = self.names.get(&instrument.key)
        {
            instrument.display_name.clone_from(name);
        }
    }

    pub fn submit(&mut self, mut request: PaperOrderRequest) -> Result<u64, PaperHostError> {
        self.give_name(&mut request.instrument);
        let account = request.account_id;
        self.ensure_challenge_order_allowed(&request)?;
        self.apply_for(Some(account), move |engine| engine.submit(request))
    }

    /// Commits the order and its optional reflection together. Rejected orders retain the
    /// engine's ordinary audit history but never acquire a reflection.
    pub fn submit_with_reflection(
        &mut self,
        request: PaperOrderRequest,
        description: Option<String>,
        image: crate::model::paper::trade_journal::JournalImageChange<'_>,
    ) -> Result<u64, PaperHostError> {
        let account = request.account_id;
        self.ensure_challenge_order_allowed(&request)?;
        self.apply_for_with(
            Some(account),
            move |engine| engine.submit(request),
            move |store, order| {
                if let Ok(order) = order {
                    store.save_paper_trade_reflection(
                        account,
                        crate::model::paper::trade_journal::TradeJournalAnchor::Order(*order),
                        description,
                        image,
                    )?;
                }
                Ok(())
            },
        )
    }

    fn challenge_account_locked(&self, account_id: u64) -> Result<bool, PaperHostError> {
        let attempts = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .challenge_attempts()
            .map_err(|error| PaperHostError::Load(error.to_string()))?;
        Ok(attempts.iter().any(|attempt| {
            let belongs = attempt.paper_account_id == account_id
                || attempt.paper_account_ids.contains(&account_id);
            belongs
                && (attempt.status != crate::model::challenge::ChallengeStatus::Active
                    || attempt.paper_account_id != account_id
                    || attempt.phase_passed)
        }))
    }

    fn challenge_owns_account(&self, account_id: u64) -> Result<bool, PaperHostError> {
        let attempts = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .challenge_attempts()
            .map_err(|error| PaperHostError::Load(error.to_string()))?;
        Ok(attempts.iter().any(|attempt| {
            attempt.paper_account_id == account_id
                || attempt.paper_account_ids.contains(&account_id)
        }))
    }

    /// Once a challenge is locked, accept only an order that strictly reduces an existing
    /// position. A cross through zero or a new entry is rejected.
    fn ensure_challenge_order_allowed(
        &self,
        request: &PaperOrderRequest,
    ) -> Result<(), PaperHostError> {
        if !self.challenge_account_locked(request.account_id)? {
            return Ok(());
        }
        let reducing = self.snapshot().positions.iter().any(|position| {
            if position.account_id != request.account_id
                || position.instrument.key != request.instrument.key
                || request.quantity <= 0.0
                || request.quantity > position.quantity()
            {
                return false;
            }
            (position.signed_quantity > 0.0 && !request.side.is_buy())
                || (position.signed_quantity < 0.0 && request.side.is_buy())
        });
        if reducing {
            Ok(())
        } else {
            Err(PaperHostError::ChallengeAccountLocked)
        }
    }

    fn cancel_locked_challenge_entries(&mut self) -> Result<(), PaperHostError> {
        if !self.snapshot().orders.iter().any(|order| {
            order.role == crate::model::paper::PaperOrderRole::Entry && order.status.is_working()
        }) {
            return Ok(());
        }
        let attempts = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .challenge_attempts()
            .map_err(|error| PaperHostError::Load(error.to_string()))?;
        let locked: HashSet<u64> = attempts
            .iter()
            .flat_map(|attempt| {
                let locked = attempt.status != crate::model::challenge::ChallengeStatus::Active
                    || attempt.phase_passed;
                attempt
                    .paper_account_ids
                    .iter()
                    .copied()
                    .filter(move |account_id| locked || *account_id != attempt.paper_account_id)
            })
            .collect();
        let entries: Vec<u64> = self
            .snapshot()
            .orders
            .iter()
            .filter(|order| {
                locked.contains(&order.account_id)
                    && !self.elsewhere.contains_key(&order.account_id)
                    && order.role == crate::model::paper::PaperOrderRole::Entry
                    && order.status.is_working()
            })
            .map(|order| order.id)
            .collect();
        for id in entries {
            self.cancel(id)?;
        }
        Ok(())
    }

    fn account_of_order(&self, order_id: u64) -> Option<u64> {
        self.snapshot()
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .map(|order| order.account_id)
    }

    /// Whether `request` would be accepted right now, decided on a throwaway copy: nothing is
    /// saved, no order is recorded (not even a refused one) and no account changes hands.
    pub fn check_order(&self, request: PaperOrderRequest) -> Result<(), PaperHostError> {
        self.ensure_challenge_order_allowed(&request)?;
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let mut candidate = self.order_engine();
        candidate
            .submit(request)
            .map(|_| ())
            .map_err(PaperHostError::Engine)
    }

    pub fn cancel(&mut self, order_id: u64) -> Result<(), PaperHostError> {
        let account = self.account_of_order(order_id);
        self.apply_for(account, |engine| engine.cancel(order_id))
    }

    pub fn modify(
        &mut self,
        order_id: u64,
        changes: PaperOrderChanges,
    ) -> Result<(), PaperHostError> {
        let account = self.account_of_order(order_id);
        if let Some(account) = account
            && self.challenge_account_locked(account)?
        {
            return Err(PaperHostError::ChallengeAccountLocked);
        }
        self.apply_for(account, move |engine| engine.modify(order_id, changes))
    }

    pub fn modify_bracket(&mut self, edit: PaperBracketEdit) -> Result<(), PaperHostError> {
        let account_id = edit.account_id;
        if self.challenge_account_locked(account_id)? {
            return Err(PaperHostError::ChallengeAccountLocked);
        }
        self.apply_for(Some(account_id), move |engine| engine.modify_bracket(edit))
    }

    pub fn modify_pending_bracket(
        &mut self,
        edit: crate::model::paper::PaperPendingBracketEdit,
    ) -> Result<(), PaperHostError> {
        let account_id = edit.expected.parent.account_id;
        if self.challenge_account_locked(account_id)? {
            return Err(PaperHostError::ChallengeAccountLocked);
        }
        self.apply_for(Some(account_id), move |engine| {
            engine.modify_pending_bracket(edit)
        })
    }

    pub fn move_order(&mut self, order_id: u64, price: f64) -> Result<(), PaperHostError> {
        let order = self
            .snapshot()
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .ok_or(PaperHostError::Engine(PaperTradingError::OrderNotFound))?;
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
        self.modify(order_id, changes)
    }

    pub fn process_quote(&mut self, quote: PaperQuote) -> Result<(), PaperHostError> {
        if let Some(error) = &self.load_error {
            self.last_error = Some(error.clone());
            return Err(error.clone());
        }
        // Challenge-linked Bar Replay supplies its own deterministic prices and fills. A live
        // quote is shared across Paper accounts, so accepting one here would also mark the
        // replay-controlled challenge account with a price it has not replayed.
        self.clear_expired_replay_control();
        if self.replay_control.is_some() {
            return Ok(());
        }
        self.cancel_locked_challenge_entries()?;

        // Quotes are transient marks. Match the Swift actor: publish all of them in memory, but
        // rewrite the paper tables only when this quote could evaluate a working order.
        let is_outdated = self
            .snapshot()
            .quotes
            .get(&quote.instrument_key)
            .is_some_and(|previous| quote.timestamp < previous.timestamp);
        let skip: HashSet<u64> = self.elsewhere.keys().copied().collect();
        let should_persist = !is_outdated
            && self.snapshot().orders.iter().any(|order| {
                order.instrument.key == quote.instrument_key
                    && order.status.is_working()
                    && !skip.contains(&order.account_id)
            });
        if !should_persist {
            // Nothing can fill: record the mark in place. Cloning the whole history to do that
            // cost more than everything else a tick does.
            let _ = self.engine.process_except(quote, &skip);
            self.last_error = None;
            return Ok(());
        }
        let mut candidate = PaperTradingEngine::new(self.engine.snapshot().clone());
        let result = candidate.process_except(quote, &skip);
        if let Err(error) = check_integrity(candidate.snapshot()) {
            self.last_error = Some(error.clone());
            return Err(error);
        }
        // A mark that filled, rejected or changed nothing is not worth a rewrite of every table
        // (80 ms at 5,000 fills): quotes are cleared on load anyway, so only a changed ledger is
        // saved.
        if !same_ledger(candidate.snapshot(), self.engine.snapshot()) {
            let saved = self
                .store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)
                .and_then(|store| {
                    store
                        .save_paper_trading(candidate.snapshot())
                        .map_err(|error| PaperHostError::Persistence(error.to_string()))
                });
            if let Err(error) = saved {
                self.last_error = Some(error.clone());
                return Err(error);
            }
            self.revision = self.revision.wrapping_add(1);
            self.unheard_fills += new_fills(self.engine.snapshot(), candidate.snapshot());
        }

        self.engine = candidate;
        match result {
            Ok(()) => {
                self.last_error = None;
                Ok(())
            }
            Err(error) => {
                let error = PaperHostError::Engine(error);
                self.last_error = Some(error.clone());
                Err(error)
            }
        }
    }

    pub(crate) fn has_challenge_replay(&self) -> bool {
        self.replay_control
            .as_ref()
            .is_some_and(|control| control.owner.strong_count() > 0)
    }

    pub(crate) fn has_challenge_mark(&self, position: &PaperPosition, now: i64) -> bool {
        let instrument = &position.instrument.key;
        self.snapshot().quotes.get(instrument).is_some_and(|quote| {
            let current = match self.replay_control.as_ref() {
                Some(control) if control.instrument == *instrument => {
                    control.account == position.account_id && control.owner.strong_count() > 0
                }
                _ => (0..=crate::model::paper::engine::QUOTE_MAX_AGE_MS)
                    .contains(&now.saturating_sub(quote.timestamp)),
            };
            current
                && quote
                    .last
                    .is_some_and(|price| price.is_finite() && price > 0.0)
        })
    }

    fn clear_expired_replay_control(&mut self) {
        if !self.has_challenge_replay()
            && let Some(control) = self.replay_control.take()
        {
            self.engine.remove_quote(&control.instrument);
        }
    }

    fn order_engine(&self) -> PaperTradingEngine {
        let mut engine = PaperTradingEngine::new(self.snapshot().clone());
        if let Some(control) = &self.replay_control {
            if self.has_challenge_replay() {
                engine.set_replay_quote(control.account, control.instrument.clone());
            } else {
                engine.remove_quote(&control.instrument);
            }
        }
        engine
    }

    pub(crate) fn claim_challenge_replay(
        &mut self,
        owner: &std::sync::Arc<()>,
        account: u64,
        symbol: &VenueSymbol,
        close: Option<f64>,
    ) -> Result<(), PaperHostError> {
        self.clear_expired_replay_control();
        let owner = std::sync::Arc::downgrade(owner);
        let instrument = crate::model::paper::PaperInstrument::chart(
            symbol.as_str(),
            symbol.as_str(),
            symbol.source(),
        );
        if let Some(control) = &self.replay_control {
            return if control.owner.ptr_eq(&owner)
                && control.account == account
                && control.instrument == instrument.key
            {
                Ok(())
            } else {
                Err(PaperHostError::Engine(PaperTradingError::InvalidTransition))
            };
        }
        let account_row = self
            .snapshot()
            .accounts
            .iter()
            .find(|row| row.id == account)
            .ok_or(PaperHostError::Engine(PaperTradingError::AccountNotFound))?;
        account_row
            .check_currency(&instrument)
            .map_err(PaperHostError::Engine)?;
        let close = close.ok_or(PaperHostError::Engine(PaperTradingError::NoMarketData))?;
        self.set_replay_mark(account, symbol, close)?;
        self.replay_control = Some(ReplayControl {
            owner,
            account,
            instrument: instrument.key,
        });
        Ok(())
    }

    /// Marks the Paper snapshot with the replay cursor's current close without matching orders
    /// against a candle that was already open when challenge replay was enabled.
    fn set_replay_mark(
        &mut self,
        account_id: u64,
        symbol: &VenueSymbol,
        price: f64,
    ) -> Result<(), PaperHostError> {
        if !price.is_finite() || price <= 0.0 {
            return Err(PaperHostError::Engine(PaperTradingError::UnsupportedSymbol));
        }
        if !self
            .snapshot()
            .accounts
            .iter()
            .any(|account| account.id == account_id)
        {
            return Err(PaperHostError::Engine(PaperTradingError::AccountNotFound));
        }
        let instrument = crate::model::paper::PaperInstrument::chart(
            symbol.as_str().to_owned(),
            symbol.as_str().to_owned(),
            symbol.source(),
        );
        let mut candidate = PaperTradingEngine::new(self.engine.snapshot().clone());
        candidate.remove_quote(&instrument.key);
        let skip: HashSet<u64> = candidate
            .snapshot()
            .accounts
            .iter()
            .map(|account| account.id)
            .collect();
        let timestamp = crate::clock::now_ms();
        candidate.set_execution_time(Some(timestamp));
        let _ = candidate.process_except(
            PaperQuote {
                instrument_key: instrument.key,
                bid: None,
                ask: None,
                last: Some(price),
                timestamp,
                is_market_open: true,
            },
            &skip,
        );
        if let Err(error) = check_integrity(candidate.snapshot()) {
            return Err(error);
        }
        self.store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?
            .save_paper_trading(candidate.snapshot())
            .map_err(|error| PaperHostError::Persistence(error.to_string()))?;
        self.engine = candidate;
        self.revision = self.revision.wrapping_add(1);
        self.last_error = None;
        Ok(())
    }

    /// Applies one revealed candle to one challenge account, leaving every other Paper account
    /// untouched. Prices follow the conservative open/adverse/favourable/close path used by
    /// replay paper. The event timestamps use the current challenge session clock.
    pub fn process_replay_bar(
        &mut self,
        account_id: u64,
        symbol: &VenueSymbol,
        candle: &Kline,
        mut observe: impl FnMut(&PaperHost, i64) -> Result<(), PaperHostError>,
    ) -> Result<(), PaperHostError> {
        if [candle.open, candle.high, candle.low, candle.close]
            .into_iter()
            .any(|price| !price.is_finite() || price <= 0.0)
            || candle.low > candle.high
            || candle.low > candle.open
            || candle.low > candle.close
            || candle.high < candle.open
            || candle.high < candle.close
        {
            return Err(PaperHostError::Engine(PaperTradingError::UnsupportedSymbol));
        }
        let account = self
            .snapshot()
            .accounts
            .iter()
            .find(|row| row.id == account_id)
            .ok_or(PaperHostError::Engine(PaperTradingError::AccountNotFound))?;
        let instrument = crate::model::paper::PaperInstrument::chart(
            symbol.as_str().to_owned(),
            symbol.as_str().to_owned(),
            symbol.source(),
        );
        account
            .check_currency(&instrument)
            .map_err(PaperHostError::Engine)?;
        let short = self.engine.snapshot().positions.iter().any(|position| {
            position.account_id == account_id
                && position.instrument.key == instrument.key
                && position.signed_quantity < 0.0
        });
        let extremes = if short {
            [candle.high, candle.low]
        } else {
            [candle.low, candle.high]
        };
        let timestamp = crate::clock::now_ms();
        for price in [candle.open, extremes[0], extremes[1], candle.close] {
            // A breach on an earlier extreme locks the attempt before the next price can fill
            // another entry. Protective exits remain eligible to execute.
            self.cancel_locked_challenge_entries()?;
            let mut candidate = PaperTradingEngine::new(self.engine.snapshot().clone());
            let other_accounts: HashSet<u64> = candidate
                .snapshot()
                .accounts
                .iter()
                .map(|row| row.id)
                .filter(|id| *id != account_id)
                .collect();
            candidate.set_execution_time(Some(timestamp));
            let _ = candidate.process_except(
                PaperQuote {
                    instrument_key: instrument.key.clone(),
                    bid: None,
                    ask: None,
                    last: Some(price),
                    timestamp,
                    is_market_open: true,
                },
                &other_accounts,
            );
            if let Err(error) = check_integrity(candidate.snapshot()) {
                return Err(error);
            }
            self.store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?
                .save_paper_trading(candidate.snapshot())
                .map_err(|error| PaperHostError::Persistence(error.to_string()))?;
            self.unheard_fills += new_fills(self.engine.snapshot(), candidate.snapshot());
            self.engine = candidate;
            self.revision = self.revision.wrapping_add(1);
            self.last_error = None;
            observe(self, timestamp)?;
        }
        Ok(())
    }

    pub fn close_position(
        &mut self,
        account_id: u64,
        instrument_key: &str,
    ) -> Result<u64, PaperHostError> {
        self.market_against_position(account_id, instrument_key, 1.0)
    }

    pub fn reverse_position(
        &mut self,
        account_id: u64,
        instrument_key: &str,
    ) -> Result<u64, PaperHostError> {
        self.market_against_position(account_id, instrument_key, 2.0)
    }

    pub fn close_all_positions(&mut self, account_id: u64) -> Vec<Result<u64, PaperHostError>> {
        let keys: Vec<String> = self
            .snapshot()
            .positions
            .iter()
            .filter(|position| position.account_id == account_id)
            .map(|position| position.instrument.key.clone())
            .collect();
        keys.into_iter()
            .map(|key| self.close_position(account_id, &key))
            .collect()
    }

    pub fn cancel_all_orders(&mut self, account_id: u64) -> Vec<Result<(), PaperHostError>> {
        let ids: Vec<u64> = self
            .snapshot()
            .orders
            .iter()
            .filter(|order| order.account_id == account_id && order.status.is_working())
            .map(|order| order.id)
            .collect();
        ids.into_iter().map(|id| self.cancel(id)).collect()
    }

    fn market_against_position(
        &mut self,
        account_id: u64,
        instrument_key: &str,
        quantity_multiplier: f64,
    ) -> Result<u64, PaperHostError> {
        let position = self
            .snapshot()
            .positions
            .iter()
            .find(|position| {
                position.account_id == account_id && position.instrument.key == instrument_key
            })
            .cloned()
            .ok_or(PaperHostError::Engine(PaperTradingError::UnsupportedSymbol))?;
        let side = if position.signed_quantity > 0.0 {
            PaperOrderSide::Sell
        } else {
            PaperOrderSide::Buy
        };
        let quantity = position.quantity() * quantity_multiplier;
        self.submit(PaperOrderRequest {
            account_id,
            instrument: position.instrument,
            side,
            kind: PaperOrderType::Market,
            quantity,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        })
    }

    /// Runs an engine operation not tied to one account.
    fn apply<T>(
        &mut self,
        operation: impl FnOnce(&mut PaperTradingEngine) -> Result<T, PaperTradingError>,
    ) -> Result<T, PaperHostError> {
        self.apply_for(None, operation)
    }

    /// Runs an engine operation, persists whatever state it produced (including rejected-order
    /// audit rows), and publishes only after persistence succeeds. A successful operation on an
    /// account another Mac runs takes that account over in the same save.
    fn apply_for<T>(
        &mut self,
        account: Option<u64>,
        operation: impl FnOnce(&mut PaperTradingEngine) -> Result<T, PaperTradingError>,
    ) -> Result<T, PaperHostError> {
        self.apply_for_with(account, operation, |_, _| Ok(()))
    }

    fn apply_for_with<T>(
        &mut self,
        account: Option<u64>,
        operation: impl FnOnce(&mut PaperTradingEngine) -> Result<T, PaperTradingError>,
        persist_extra: impl FnOnce(&Store, &Result<T, PaperTradingError>) -> rusqlite::Result<()>,
    ) -> Result<T, PaperHostError> {
        if let Some(error) = &self.load_error {
            self.last_error = Some(error.clone());
            return Err(error.clone());
        }

        self.clear_expired_replay_control();
        let mut candidate = self.order_engine();
        // A mirror being taken over was never swept here: the Mac that ran it may be older.
        if let Some(id) = account.filter(|id| self.elsewhere.contains_key(id)) {
            candidate.retire_unbookable(id);
        }
        let result = operation(&mut candidate);
        if let Err(error) = check_integrity(candidate.snapshot()) {
            self.last_error = Some(error.clone());
            return Err(error);
        }
        // Acting on a mirrored account takes it over, and so does a refused order the engine
        // recorded for audit: that already changed the account, which must not stay owned by the
        // Mac that did not see it. A refusal that changed nothing (an unknown order, an invalid
        // ticket) leaves the owner alone.
        let changed = candidate.snapshot() != self.engine.snapshot();
        let claim = account
            .filter(|id| self.elsewhere.contains_key(id))
            .filter(|_| result.is_ok() || changed);
        let saved = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)
            .and_then(|store| {
                let persistence =
                    |error: rusqlite::Error| PaperHostError::Persistence(error.to_string());
                store
                    .in_transaction(|| {
                        if let Some(id) = claim {
                            store.set_paper_owner(&id.to_string(), None)?;
                        }
                        store.save_paper_trading(candidate.snapshot())?;
                        persist_extra(&store, &result)
                    })
                    .map_err(persistence)
            });
        if let Err(error) = saved {
            self.last_error = Some(error.clone());
            return Err(error);
        }
        if let Some(id) = claim {
            self.elsewhere.remove(&id);
        }

        self.unheard_fills += new_fills(self.engine.snapshot(), candidate.snapshot());
        self.engine = candidate;
        self.revision = self.revision.wrapping_add(1);
        match result {
            Ok(value) => {
                self.last_error = None;
                Ok(value)
            }
            Err(error) => {
                let error = PaperHostError::Engine(error);
                self.last_error = Some(error.clone());
                Err(error)
            }
        }
    }
}

/// What a mirrored account says about itself, in one quiet line.
pub fn owner_text(elsewhere: &Elsewhere) -> String {
    if elsewhere.paused {
        tr!("Paused: two Macs changed this account. Placing an order here takes it over.")
            .to_owned()
    } else if elsewhere.name.is_empty() {
        tr!("Running on another Mac. Placing an order here takes it over.").to_owned()
    } else {
        tr!(
            "Running on {name}. Placing an order here takes it over.",
            name = elsewhere.name
        )
    }
}

#[cfg(test)]
mod tests;
