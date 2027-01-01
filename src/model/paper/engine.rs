//! Paper-trading execution engine: the order/fill/position state machine over
//! `PaperTradingSnapshot`. Ported from `PaperTradingEngine.swift`. Quotes arrive
//! via `process`; the engine itself never touches the network.

use std::collections::HashSet;

use crate::clock::now_ms;
use crate::i18n::tr;
use crate::model::paper::{
    PaperAccount, PaperAccountMetrics, PaperAccountSettings, PaperBracketEdit, PaperBracketLeg,
    PaperClosedTrade, PaperCommissionConfiguration, PaperCurrency, PaperFill, PaperFillPriceSource,
    PaperInstrument, PaperJournalEntry, PaperNote, PaperOrder, PaperOrderChanges, PaperOrderEvent,
    PaperOrderEventKind, PaperOrderRequest, PaperOrderRole, PaperOrderSide, PaperOrderStatus,
    PaperOrderType, PaperPendingBracketEdit, PaperPosition, PaperPositionSide, PaperQuote,
    PaperTimeInForce, PaperTradingError, PaperTradingSnapshot, UNPROTECTED_BRACKET_GROUP_ID,
};

pub struct PaperTradingEngine {
    snapshot: PaperTradingSnapshot,
    next_id: u64,
    quote_max_age_ms: i64,
    execution_time_ms: Option<i64>,
    replay_quote: Option<(u64, String)>,
}

/// How old a price may be and still fill an order.
pub const QUOTE_MAX_AGE_MS: i64 = 30_000;

impl PaperTradingEngine {
    pub fn new(snapshot: PaperTradingSnapshot) -> Self {
        let next_id = snapshot
            .accounts
            .iter()
            .map(|account| account.id)
            .chain(snapshot.orders.iter().map(|order| order.id))
            .chain(snapshot.fills.iter().map(|fill| fill.id))
            .chain(snapshot.order_events.iter().map(|event| event.id))
            .chain(snapshot.closed_trades.iter().map(|trade| trade.id))
            .chain(snapshot.journal.iter().map(|entry| entry.id))
            // Ids at or above the legacy limit belong to records that arrived from another Mac.
            .filter(|id| *id < crate::model::ids::LEGACY_LIMIT)
            .max()
            .map_or(1, |max| max + 1);
        Self {
            snapshot,
            next_id,
            quote_max_age_ms: QUOTE_MAX_AGE_MS,
            execution_time_ms: None,
            replay_quote: None,
        }
    }

    /// Makes ledger timestamps and quote freshness follow a replay candle instead of wall time.
    pub fn set_execution_time(&mut self, timestamp_ms: Option<i64>) {
        self.execution_time_ms = timestamp_ms;
    }

    pub(crate) fn set_replay_quote(&mut self, account: u64, instrument: String) {
        self.replay_quote = Some((account, instrument));
    }

    pub(crate) fn remove_quote(&mut self, instrument: &str) {
        self.replay_quote = None;
        self.snapshot.quotes.remove(instrument);
    }

    fn execution_quote(&self, account: u64, instrument: &str) -> Option<&PaperQuote> {
        if self
            .replay_quote
            .as_ref()
            .is_some_and(|(owner, key)| key == instrument && *owner != account)
        {
            return None;
        }
        self.snapshot.quotes.get(instrument)
    }

    fn quote_is_stale(&self, account: u64, quote: &PaperQuote) -> bool {
        !self
            .replay_quote
            .as_ref()
            .is_some_and(|(owner, key)| *owner == account && *key == quote.instrument_key)
            && self.now_ms().saturating_sub(quote.timestamp) > self.quote_max_age_ms
    }

    fn now_ms(&self) -> i64 {
        self.execution_time_ms.unwrap_or_else(now_ms)
    }

    pub fn snapshot(&self) -> &PaperTradingSnapshot {
        &self.snapshot
    }

    #[cfg(test)]
    pub fn into_snapshot(self) -> PaperTradingSnapshot {
        self.snapshot
    }

    // MARK: Accounts

    pub fn create_account(
        &mut self,
        name: &str,
        currency: PaperCurrency,
        initial_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<u64, PaperTradingError> {
        if initial_balance <= 0.0 {
            return Err(PaperTradingError::InvalidQuantity(
                "Initial balance must be greater than zero.".to_owned(),
            ));
        }
        let id = self.mint();
        let account = PaperAccount {
            id,
            name: if name.is_empty() {
                "Paper Trading".to_owned()
            } else {
                name.to_owned()
            },
            base_currency: currency,
            initial_balance,
            cash_balance: initial_balance,
            realized_pnl: 0.0,
            settings,
            created_at: self.now_ms(),
        };
        self.snapshot.accounts.push(account);
        self.snapshot.selected_account_id = Some(id);
        self.journal(
            id,
            format!("PAPER account created with {initial_balance} {currency:?}"),
            PaperNote::AccountCreated {
                balance: initial_balance,
                currency,
            },
        );
        Ok(id)
    }

    pub fn select_account(&mut self, id: u64) -> Result<(), PaperTradingError> {
        if !self
            .snapshot
            .accounts
            .iter()
            .any(|account| account.id == id)
        {
            return Err(PaperTradingError::AccountNotFound);
        }
        self.snapshot.selected_account_id = Some(id);
        Ok(())
    }

    pub fn update_account_properties(
        &mut self,
        id: u64,
        name: &str,
        settings: PaperAccountSettings,
    ) -> Result<(), PaperTradingError> {
        let index = self
            .account_index(id)
            .ok_or(PaperTradingError::AccountNotFound)?;
        if name.trim().is_empty() {
            return Err(PaperTradingError::InvalidQuantity(
                tr!("Enter a name.").to_owned(),
            ));
        }
        let leverage = [
            settings.leverage.stocks,
            settings.leverage.crypto,
            settings.leverage.forex,
            settings.leverage.futures,
            settings.leverage.prediction,
        ];
        if leverage
            .into_iter()
            .any(|value| !value.is_finite() || !(1.0..=1000.0).contains(&value))
        {
            return Err(PaperTradingError::InvalidQuantity(
                tr!("Must be between 1× and 1000×.").to_owned(),
            ));
        }
        let account = &mut self.snapshot.accounts[index];
        account.name = name.trim().to_owned();
        account.settings = settings;
        Ok(())
    }

    pub fn reset_account(
        &mut self,
        id: u64,
        currency: PaperCurrency,
        initial_balance: f64,
        settings: PaperAccountSettings,
    ) -> Result<(), PaperTradingError> {
        let index = self
            .account_index(id)
            .ok_or(PaperTradingError::AccountNotFound)?;
        if initial_balance <= 0.0 {
            return Err(PaperTradingError::InvalidQuantity(
                "Initial balance must be greater than zero.".to_owned(),
            ));
        }
        let name = self.snapshot.accounts[index].name.clone();
        self.snapshot.accounts[index] = PaperAccount {
            id,
            name,
            base_currency: currency,
            initial_balance,
            cash_balance: initial_balance,
            realized_pnl: 0.0,
            settings,
            created_at: self.now_ms(),
        };
        self.snapshot.orders.retain(|order| order.account_id != id);
        self.snapshot.fills.retain(|fill| fill.account_id != id);
        self.snapshot
            .positions
            .retain(|position| position.account_id != id);
        self.snapshot
            .order_events
            .retain(|event| event.account_id != id);
        self.snapshot
            .closed_trades
            .retain(|trade| trade.account_id != id);
        self.snapshot.journal.retain(|entry| entry.account_id != id);
        self.journal(
            id,
            format!("PAPER account reset to {initial_balance} {currency:?}"),
            PaperNote::AccountReset {
                balance: initial_balance,
                currency,
            },
        );
        Ok(())
    }

    pub fn delete_account(&mut self, id: u64) -> Result<(), PaperTradingError> {
        if !self
            .snapshot
            .accounts
            .iter()
            .any(|account| account.id == id)
        {
            return Err(PaperTradingError::AccountNotFound);
        }
        self.snapshot.accounts.retain(|account| account.id != id);
        self.snapshot.orders.retain(|order| order.account_id != id);
        self.snapshot.fills.retain(|fill| fill.account_id != id);
        self.snapshot
            .positions
            .retain(|position| position.account_id != id);
        self.snapshot
            .order_events
            .retain(|event| event.account_id != id);
        self.snapshot
            .closed_trades
            .retain(|trade| trade.account_id != id);
        self.snapshot.journal.retain(|entry| entry.account_id != id);
        if self.snapshot.selected_account_id == Some(id) {
            self.snapshot.selected_account_id =
                self.snapshot.accounts.first().map(|account| account.id);
        }
        Ok(())
    }

    // MARK: Orders

    pub fn submit(&mut self, request: PaperOrderRequest) -> Result<u64, PaperTradingError> {
        let request = with_typed_prices(request);
        let account = self.account(request.account_id)?;
        self.validate(&request, &account)?;
        let timestamp = self.now_ms();
        let id = self.mint();
        let mut order = PaperOrder {
            id,
            account_id: request.account_id,
            instrument: request.instrument.clone(),
            side: request.side,
            kind: request.kind,
            original_quantity: request.quantity,
            filled_quantity: 0.0,
            average_fill_price: None,
            limit_price: request.limit_price,
            stop_price: request.stop_price,
            time_in_force: request.time_in_force,
            status: PaperOrderStatus::PendingSubmission,
            role: PaperOrderRole::Entry,
            parent_order_id: None,
            oco_group_id: None,
            stop_triggered: false,
            reserved_margin: 0.0,
            rejection_reason: None,
            created_at: timestamp,
            updated_at: timestamp,
        };
        self.snapshot.orders.push(order.clone());
        self.event(
            order.clone(),
            PaperOrderEventKind::Placed,
            format!(
                "{} {} {} {:?} order submitted",
                side_label(request.side),
                request.quantity,
                request.instrument.written(),
                request.kind
            ),
            PaperNote::OrderSubmitted {
                side: request.side,
                quantity: request.quantity,
                symbol: request.instrument.written(),
                kind: request.kind,
            },
        );

        match self.try_accept(
            &mut order,
            &account,
            timestamp,
            request.take_profit,
            request.stop_loss,
        ) {
            Ok(()) => Ok(id),
            Err(error) => {
                order.status = PaperOrderStatus::Rejected;
                order.rejection_reason = Some(error.message());
                order.updated_at = timestamp;
                self.replace(order.clone());
                self.cancel_awaiting_children(order.id);
                self.event(
                    order,
                    PaperOrderEventKind::Rejected,
                    error.message(),
                    PaperNote::Rejected {
                        error: error.clone(),
                    },
                );
                Err(error)
            }
        }
    }

    fn try_accept(
        &mut self,
        order: &mut PaperOrder,
        account: &PaperAccount,
        timestamp: i64,
        take_profit: Option<f64>,
        stop_loss: Option<f64>,
    ) -> Result<(), PaperTradingError> {
        let (margin, needed) = self.funds_needed(order, account)?;
        let available = self.available_excluding(account.id, order.id);
        if needed > available {
            return Err(PaperTradingError::InsufficientFunds {
                required: needed,
                available,
            });
        }
        order.reserved_margin = margin;
        order.status = PaperOrderStatus::Working;
        order.updated_at = timestamp;
        self.replace(order.clone());
        self.event(
            order.clone(),
            PaperOrderEventKind::Accepted,
            "PAPER order accepted".to_owned(),
            PaperNote::OrderAccepted,
        );
        if take_profit.is_some() || stop_loss.is_some() {
            let group = self.mint();
            for (price, kind, role) in [
                (
                    take_profit,
                    PaperOrderType::Limit,
                    PaperOrderRole::TakeProfit,
                ),
                (stop_loss, PaperOrderType::Stop, PaperOrderRole::StopLoss),
            ] {
                if let Some(price) = price {
                    self.append_bracket_child(
                        order,
                        group,
                        kind,
                        price,
                        role,
                        order.original_quantity,
                        PaperOrderStatus::AwaitingParent,
                    );
                }
            }
        }
        self.evaluate(order.id)
    }

    pub fn cancel(&mut self, order_id: u64) -> Result<(), PaperTradingError> {
        let Some(mut order) = self
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .cloned()
        else {
            return Err(PaperTradingError::OrderNotFound);
        };
        if !order.status.is_working() {
            return Err(PaperTradingError::InvalidTransition);
        }
        order.status = PaperOrderStatus::PendingCancel;
        order.updated_at = self.now_ms();
        self.replace(order.clone());
        if order.role == PaperOrderRole::Entry {
            self.cancel_awaiting_children(order.id);
        }
        order.status = PaperOrderStatus::Canceled;
        order.reserved_margin = 0.0;
        self.replace(order.clone());
        self.event(
            order,
            PaperOrderEventKind::Canceled,
            "PAPER order canceled".to_owned(),
            PaperNote::OrderCanceled,
        );
        Ok(())
    }

    pub fn modify(
        &mut self,
        order_id: u64,
        changes: PaperOrderChanges,
    ) -> Result<(), PaperTradingError> {
        let Some(mut order) = self
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .cloned()
        else {
            return Err(PaperTradingError::OrderNotFound);
        };
        if !order.status.is_working() {
            return Err(PaperTradingError::InvalidTransition);
        }
        if let Some(quantity) = changes.quantity {
            if quantity < order.filled_quantity || quantity <= 0.0 {
                return Err(PaperTradingError::InvalidQuantity(
                    "Quantity cannot be below the already-filled quantity.".to_owned(),
                ));
            }
            validate_step(quantity, order.instrument.quantity_increment, false)?;
            order.original_quantity = quantity;
        }
        if let Some(price) = changes.limit_price {
            let price = order.instrument.typed_price(price);
            validate_price(price, &order.instrument)?;
            order.limit_price = Some(price);
        }
        if let Some(price) = changes.stop_price {
            let price = order.instrument.typed_price(price);
            validate_price(price, &order.instrument)?;
            order.stop_price = Some(price);
        }
        if order.role == PaperOrderRole::Entry {
            let children: Vec<_> = self
                .snapshot
                .orders
                .iter()
                .filter(|child| {
                    child.parent_order_id == Some(order.id)
                        && child.status == PaperOrderStatus::AwaitingParent
                })
                .collect();
            if !children.is_empty() {
                let take_profit = children
                    .iter()
                    .find(|child| child.role == PaperOrderRole::TakeProfit)
                    .and_then(|child| child.limit_price);
                let stop_loss = children
                    .iter()
                    .find(|child| child.role == PaperOrderRole::StopLoss)
                    .and_then(|child| child.stop_price);
                validate_protection_sides(
                    order.side,
                    self.reference_price(&order)?,
                    take_profit,
                    stop_loss,
                )?;
            }
        }
        order.updated_at = self.now_ms();
        let account = self.account(order.account_id)?;
        // The same check as at submission, so a modification cannot grow an order past what the
        // account could have placed. The order's own current reservation is not held against it.
        let (margin, needed) = self.funds_needed(&order, &account)?;
        let available = self.available_excluding(account.id, order.id);
        if needed > available {
            return Err(PaperTradingError::InsufficientFunds {
                required: needed,
                available,
            });
        }
        order.reserved_margin = margin;
        self.replace(order.clone());
        if order.role == PaperOrderRole::Entry {
            for child in &mut self.snapshot.orders {
                if child.parent_order_id == Some(order.id)
                    && child.status == PaperOrderStatus::AwaitingParent
                {
                    child.original_quantity = order.original_quantity;
                    child.updated_at = order.updated_at;
                }
            }
        }
        self.event(
            order.clone(),
            PaperOrderEventKind::Modified,
            "PAPER order modified".to_owned(),
            PaperNote::OrderModified,
        );
        match self.evaluate(order.id) {
            Err(error @ PaperTradingError::InsufficientFunds { .. }) => {
                self.reject_working(order.id, &error);
                Err(error)
            }
            other => other,
        }
    }

    /// Changes one unarmed exit only if the parent and both children still match the proposal.
    pub fn modify_pending_bracket(
        &mut self,
        edit: PaperPendingBracketEdit,
    ) -> Result<(), PaperTradingError> {
        let parent = &edit.expected.parent;
        if parent.filled_quantity != 0.0
            || !matches!(
                edit.role,
                PaperOrderRole::TakeProfit | PaperOrderRole::StopLoss
            )
        {
            return Err(PaperTradingError::InvalidTransition);
        }
        let current = self
            .snapshot
            .pending_brackets(parent.account_id)
            .into_iter()
            .find(|bracket| bracket.parent.id == parent.id && edit.expected.matches(bracket))
            .ok_or(PaperTradingError::InvalidTransition)?;
        self.account(parent.account_id)?;
        let existing = current.leg(edit.role).cloned();
        if let Some(price) = edit.price {
            validate_price(price, &parent.instrument)?;
            if parent.kind == PaperOrderType::Market {
                let quote = self
                    .execution_quote(parent.account_id, &parent.instrument.key)
                    .ok_or(PaperTradingError::NoMarketData)?;
                let now = self.now_ms();
                if !quote.is_market_open || quote.timestamp > now {
                    return Err(PaperTradingError::NoMarketData);
                }
                if self.quote_is_stale(parent.account_id, quote) {
                    return Err(PaperTradingError::StaleMarketData);
                }
                if !quote
                    .executable_price(parent.side)
                    .is_some_and(|(price, _)| price.is_finite() && price > 0.0)
                {
                    return Err(PaperTradingError::NoMarketData);
                }
            }
            let reference = self.reference_price(parent)?;
            validate_protection_sides(
                parent.side,
                reference,
                (edit.role == PaperOrderRole::TakeProfit).then_some(price),
                (edit.role == PaperOrderRole::StopLoss).then_some(price),
            )?;
            if let Some(mut child) = existing {
                match edit.role {
                    PaperOrderRole::TakeProfit => child.limit_price = Some(price),
                    PaperOrderRole::StopLoss => child.stop_price = Some(price),
                    PaperOrderRole::Entry => unreachable!(),
                }
                child.updated_at = self.now_ms();
                self.replace(child);
            } else {
                let sibling = match edit.role {
                    PaperOrderRole::TakeProfit => current.stop_loss.as_ref(),
                    PaperOrderRole::StopLoss => current.take_profit.as_ref(),
                    PaperOrderRole::Entry => unreachable!(),
                };
                let group = match sibling.and_then(|child| child.oco_group_id) {
                    Some(group) => group,
                    None => self.mint(),
                };
                let kind = if edit.role == PaperOrderRole::TakeProfit {
                    PaperOrderType::Limit
                } else {
                    PaperOrderType::Stop
                };
                self.append_bracket_child(
                    parent,
                    group,
                    kind,
                    price,
                    edit.role,
                    parent.original_quantity,
                    PaperOrderStatus::AwaitingParent,
                );
            }
            self.event(
                parent.clone(),
                PaperOrderEventKind::Modified,
                "PAPER order modified".to_owned(),
                PaperNote::OrderModified,
            );
        } else {
            let mut child = existing.ok_or(PaperTradingError::InvalidTransition)?;
            child.status = PaperOrderStatus::Canceled;
            child.updated_at = self.now_ms();
            self.replace(child.clone());
            self.event(
                child,
                PaperOrderEventKind::Canceled,
                "PAPER order canceled".to_owned(),
                PaperNote::OrderCanceled,
            );
        }
        Ok(())
    }

    /// Changes the active take-profit and/or stop-loss in one engine operation. The caller's
    /// snapshot is a precondition: fills, cancels, position changes or another edit invalidate it.
    pub fn modify_bracket(&mut self, edit: PaperBracketEdit) -> Result<(), PaperTradingError> {
        let before = self.snapshot.clone();
        let next_id = self.next_id;
        if let Err(error) = self.modify_bracket_inner(edit) {
            self.snapshot = before;
            self.next_id = next_id;
            return Err(error);
        }
        Ok(())
    }

    fn modify_bracket_inner(&mut self, edit: PaperBracketEdit) -> Result<(), PaperTradingError> {
        if edit.take_profit_price.is_none() && edit.stop_loss_price.is_none() {
            return Err(PaperTradingError::InvalidTransition);
        }
        let creating_first_group = edit.oco_group_id == UNPROTECTED_BRACKET_GROUP_ID;
        if creating_first_group && (edit.take_profit.is_some() || edit.stop_loss.is_some()) {
            return Err(PaperTradingError::InvalidTransition);
        }
        let Some(position) = self.snapshot.positions.iter().find(|position| {
            position.account_id == edit.account_id && position.instrument.key == edit.instrument_key
        }) else {
            return Err(PaperTradingError::InvalidTransition);
        };
        if position.signed_quantity != edit.signed_position_quantity
            || position.updated_at != edit.position_updated_at
            || position.average_entry_price != edit.average_entry_price
            || !position.signed_quantity.is_finite()
            || position.signed_quantity == 0.0
        {
            return Err(PaperTradingError::InvalidTransition);
        }
        let position = position.clone();
        let Some(parent) = self
            .snapshot
            .orders
            .iter()
            .find(|order| {
                order.id == edit.parent_order_id
                    && order.account_id == edit.account_id
                    && order.instrument.key == edit.instrument_key
                    && order.role == PaperOrderRole::Entry
                    && order.filled_quantity > 0.0
                    && order.side
                        == if position.signed_quantity > 0.0 {
                            PaperOrderSide::Buy
                        } else {
                            PaperOrderSide::Sell
                        }
            })
            .cloned()
        else {
            return Err(PaperTradingError::InvalidTransition);
        };
        if creating_first_group
            && self.snapshot.orders.iter().any(|order| {
                order.account_id == edit.account_id
                    && order.instrument.key == edit.instrument_key
                    && order.status.is_working()
                    && matches!(
                        order.role,
                        PaperOrderRole::TakeProfit | PaperOrderRole::StopLoss
                    )
            })
        {
            return Err(PaperTradingError::InvalidTransition);
        }

        let current_leg = |role: PaperOrderRole,
                           expected: &Option<PaperBracketLeg>|
         -> Result<Option<PaperOrder>, PaperTradingError> {
            let mut matching = self.snapshot.orders.iter().filter(|order| {
                order.account_id == edit.account_id
                    && order.instrument.key == edit.instrument_key
                    && order.oco_group_id == Some(edit.oco_group_id)
                    && order.parent_order_id == Some(edit.parent_order_id)
                    && order.role == role
                    && order.status.is_working()
            });
            let actual = matching.next();
            if matching.next().is_some() {
                return Err(PaperTradingError::InvalidTransition);
            }
            match (expected, actual) {
                (None, None) => Ok(None),
                (Some(expected), Some(actual))
                    if actual.id == expected.order_id
                        && actual.updated_at == expected.updated_at
                        && actual.remaining_quantity() == expected.remaining_quantity
                        && actual.side
                            == if position.signed_quantity > 0.0 {
                                PaperOrderSide::Sell
                            } else {
                                PaperOrderSide::Buy
                            }
                        && match role {
                            PaperOrderRole::TakeProfit => {
                                actual.kind == PaperOrderType::Limit
                                    && actual.limit_price == Some(expected.price)
                            }
                            PaperOrderRole::StopLoss => {
                                actual.kind == PaperOrderType::Stop
                                    && actual.stop_price == Some(expected.price)
                            }
                            PaperOrderRole::Entry => false,
                        } =>
                {
                    Ok(Some(actual.clone()))
                }
                _ => Err(PaperTradingError::InvalidTransition),
            }
        };
        let mut take_profit = current_leg(PaperOrderRole::TakeProfit, &edit.take_profit)?;
        let mut stop_loss = current_leg(PaperOrderRole::StopLoss, &edit.stop_loss)?;
        if take_profit.is_none() && stop_loss.is_none() && !creating_first_group {
            return Err(PaperTradingError::InvalidTransition);
        }

        if take_profit
            .iter()
            .chain(stop_loss.iter())
            .any(|order| order.remaining_quantity() > position.quantity())
        {
            return Err(PaperTradingError::InvalidTransition);
        }
        let take_profit_changed = edit.take_profit_price.is_some_and(|price| {
            take_profit
                .as_ref()
                .is_none_or(|order| order.limit_price != Some(price))
        });
        let stop_loss_changed = edit.stop_loss_price.is_some_and(|price| {
            stop_loss
                .as_ref()
                .is_none_or(|order| order.stop_price != Some(price))
        });
        let protected = take_profit
            .iter()
            .chain(stop_loss.iter())
            .map(PaperOrder::remaining_quantity)
            .fold(position.quantity(), f64::min);
        if !protected.is_finite() || protected <= 0.0 {
            return Err(PaperTradingError::InvalidTransition);
        }
        let mut create_take_profit = None;
        let mut create_stop_loss = None;
        validate_protection_sides(
            if position.signed_quantity > 0.0 {
                PaperOrderSide::Buy
            } else {
                PaperOrderSide::Sell
            },
            position.average_entry_price,
            edit.take_profit_price,
            edit.stop_loss_price,
        )?;
        if let Some(price) = edit.take_profit_price {
            validate_price(price, &position.instrument)?;
            if let Some(order) = take_profit.as_mut() {
                order.limit_price = Some(price);
            } else {
                create_take_profit = Some(price);
            }
        }
        if let Some(price) = edit.stop_loss_price {
            validate_price(price, &position.instrument)?;
            if let Some(order) = stop_loss.as_mut() {
                order.stop_price = Some(price);
            } else {
                create_stop_loss = Some(price);
            }
        }

        let modified_at = self.now_ms();
        let mut changed = Vec::new();
        if take_profit_changed && let Some(mut order) = take_profit {
            order.updated_at = modified_at;
            changed.push(order);
        }
        if stop_loss_changed && let Some(mut order) = stop_loss {
            order.updated_at = modified_at;
            changed.push(order);
        }
        if changed.is_empty() && create_take_profit.is_none() && create_stop_loss.is_none() {
            return Ok(());
        }

        let mut changed_ids: Vec<u64> = changed.iter().map(|order| order.id).collect();
        for order in changed {
            self.replace(order.clone());
            self.event(
                order,
                PaperOrderEventKind::Modified,
                "PAPER bracket modified".to_owned(),
                PaperNote::OrderModified,
            );
        }
        let group_id = if creating_first_group {
            self.mint()
        } else {
            edit.oco_group_id
        };
        for (price, kind, role) in [
            (
                create_take_profit,
                PaperOrderType::Limit,
                PaperOrderRole::TakeProfit,
            ),
            (
                create_stop_loss,
                PaperOrderType::Stop,
                PaperOrderRole::StopLoss,
            ),
        ] {
            if let Some(price) = price {
                changed_ids.push(self.append_bracket_child(
                    &parent,
                    group_id,
                    kind,
                    price,
                    role,
                    protected,
                    PaperOrderStatus::Working,
                ));
            }
        }
        for order_id in changed_ids {
            self.evaluate(order_id)?;
        }
        Ok(())
    }

    /// `process_except` with no account skipped.
    #[cfg(test)]
    pub fn process(&mut self, quote: PaperQuote) -> Result<(), PaperTradingError> {
        self.process_except(quote, &HashSet::new())
    }

    /// Feed a live quote. Only quotes that could have moved an order are persisted. The orders of
    /// the accounts in `skip` are never filled: an account that another Mac runs is only shown
    /// here, so a working order is not filled twice.
    pub fn process_except(
        &mut self,
        quote: PaperQuote,
        skip: &HashSet<u64>,
    ) -> Result<(), PaperTradingError> {
        if let Some(previous) = self.snapshot.quotes.get(&quote.instrument_key)
            && quote.timestamp < previous.timestamp
        {
            return Ok(());
        }
        let key = quote.instrument_key.clone();
        self.snapshot.quotes.insert(key.clone(), quote);
        let ids: Vec<u64> = {
            let mut working: Vec<&PaperOrder> = self
                .snapshot
                .orders
                .iter()
                .filter(|order| {
                    order.instrument.key == key
                        && order.status.is_working()
                        && !skip.contains(&order.account_id)
                })
                .collect();
            working.sort_by_key(|order| order.created_at);
            working.iter().map(|order| order.id).collect()
        };
        // One order's failure must not leave the rest of the quote's orders unevaluated.
        let mut first_error = None;
        for id in ids {
            match self.evaluate(id) {
                Ok(()) => {}
                Err(error @ PaperTradingError::InsufficientFunds { .. }) => {
                    // Reserved at a better price than it filled at (a gap through a stop, slippage,
                    // a commission): the order is refused, not filled into a deficit.
                    self.reject_working(id, &error);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// Ends a working order that can no longer be afforded, with an audit row.
    fn reject_working(&mut self, order_id: u64, error: &PaperTradingError) {
        let Some(mut order) = self
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id && order.status.is_working())
            .cloned()
        else {
            return;
        };
        order.status = PaperOrderStatus::Rejected;
        order.rejection_reason = Some(error.message());
        order.reserved_margin = 0.0;
        order.updated_at = self.now_ms();
        self.replace(order.clone());
        if order.role == PaperOrderRole::Entry {
            self.cancel_awaiting_children(order.id);
        }
        self.event(
            order,
            PaperOrderEventKind::Rejected,
            error.message(),
            PaperNote::Rejected {
                error: error.clone(),
            },
        );
    }

    // MARK: Retired terms

    /// Whether the account holds a working order or a position booked on terms that do not hold:
    /// a market its currency cannot book, or a point of its price valued as it is not. Only
    /// earlier builds, which priced every market in dollars and every future at one a point,
    /// left such rows.
    pub fn has_unbookable(&self, account_id: u64) -> bool {
        let Ok(account) = self.account(account_id) else {
            return false;
        };
        self.snapshot.orders.iter().any(|order| {
            order.account_id == account_id
                && order.status.is_working()
                && !bookable(&account, &order.instrument)
        }) || self.snapshot.positions.iter().any(|position| {
            position.account_id == account_id && !bookable(&account, &position.instrument)
        })
    }

    /// Cancels those orders and removes those positions at their entry price, so neither profit
    /// nor loss is booked from numbers that do not hold. Both are written to the journal. Fills,
    /// closed trades and cash booked before stay as they were.
    pub fn retire_unbookable(&mut self, account_id: u64) {
        let Ok(account) = self.account(account_id) else {
            return;
        };
        let currency = account.base_currency;
        let orders: Vec<PaperOrder> = self
            .snapshot
            .orders
            .iter()
            .filter(|order| {
                order.account_id == account_id
                    && order.status.is_working()
                    && !bookable(&account, &order.instrument)
            })
            .cloned()
            .collect();
        for mut order in orders {
            order.status = PaperOrderStatus::Canceled;
            order.reserved_margin = 0.0;
            order.updated_at = self.now_ms();
            self.replace(order.clone());
            if order.role == PaperOrderRole::Entry {
                self.cancel_awaiting_children(order.id);
            }
            let symbol = order.instrument.written();
            let quote = order.instrument.money_currency();
            let (message, note) = if account.check_currency(&order.instrument).is_err() {
                (
                    format!(
                        "PAPER order for {symbol} canceled: it is priced in {quote}, which a {} account cannot book",
                        currency.code()
                    ),
                    PaperNote::OrderRetired {
                        symbol,
                        quote,
                        currency,
                    },
                )
            } else {
                (
                    format!(
                        "PAPER order for {symbol} canceled: it was not placed at the contract's size"
                    ),
                    PaperNote::OrderResized { symbol },
                )
            };
            self.event(order, PaperOrderEventKind::Canceled, message, note);
        }
        let (retired, kept): (Vec<PaperPosition>, Vec<PaperPosition>) =
            std::mem::take(&mut self.snapshot.positions)
                .into_iter()
                .partition(|position| {
                    position.account_id == account_id && !bookable(&account, &position.instrument)
                });
        self.snapshot.positions = kept;
        for position in retired {
            let quantity = position.quantity();
            let symbol = position.instrument.written();
            let quote = position.instrument.money_currency();
            let (message, note) = if account.check_currency(&position.instrument).is_err() {
                (
                    format!(
                        "PAPER position of {quantity} {symbol} removed with no profit or loss: it is priced in {quote}, which a {} account cannot book",
                        currency.code()
                    ),
                    PaperNote::PositionRetired {
                        quantity,
                        symbol,
                        quote,
                        currency,
                    },
                )
            } else {
                (
                    format!(
                        "PAPER position of {quantity} {symbol} removed with no profit or loss: it was not opened at the contract's size"
                    ),
                    PaperNote::PositionResized { quantity, symbol },
                )
            };
            self.journal(account_id, message, note);
        }
    }

    // MARK: Metrics

    pub fn metrics(&self, account_id: u64) -> PaperAccountMetrics {
        let Some(account) = self
            .snapshot
            .accounts
            .iter()
            .find(|account| account.id == account_id)
        else {
            return PaperAccountMetrics::default();
        };
        let positions: Vec<&PaperPosition> = self
            .snapshot
            .positions
            .iter()
            .filter(|position| position.account_id == account_id)
            .collect();
        let unrealized: f64 = positions
            .iter()
            .map(|position| self.unrealized_pnl(position))
            .sum();
        let position_margin: f64 = positions
            .iter()
            .map(|position| {
                let mark = self
                    .liquidation_price(position)
                    .unwrap_or(position.average_entry_price);
                let leverage = account
                    .settings
                    .leverage
                    .leverage(position.instrument.asset_class)
                    .max(1.0);
                position.quantity() * mark * position.instrument.contract_multiplier / leverage
            })
            .sum();
        let orders_margin: f64 = self
            .snapshot
            .orders
            .iter()
            .filter(|order| order.account_id == account_id && order.status.is_working())
            .map(|order| order.reserved_margin)
            .sum();
        let equity = account.cash_balance + unrealized;
        let available = (equity - position_margin - orders_margin).max(0.0);
        PaperAccountMetrics {
            balance: account.cash_balance,
            equity,
            realized_pnl: account.realized_pnl,
            unrealized_pnl: unrealized,
            position_margin,
            orders_margin,
            available_funds: available,
            margin_buffer: if equity == 0.0 {
                0.0
            } else {
                available / equity.abs()
            },
        }
    }

    pub fn unrealized_pnl(&self, position: &PaperPosition) -> f64 {
        let Some(liquidation) = self.liquidation_price(position) else {
            return 0.0;
        };
        let difference = if position.signed_quantity >= 0.0 {
            liquidation - position.average_entry_price
        } else {
            position.average_entry_price - liquidation
        };
        difference * position.quantity() * position.instrument.point_value
    }

    // MARK: Execution

    fn evaluate(&mut self, order_id: u64) -> Result<(), PaperTradingError> {
        let Some(mut order) = self
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id)
            .cloned()
        else {
            return Ok(());
        };
        if !order.status.is_working() {
            return Ok(());
        }
        // An order stored on terms that no longer hold never fills, retired or not.
        if !bookable(&self.account(order.account_id)?, &order.instrument) {
            return Ok(());
        }
        let Some(quote) = self
            .execution_quote(order.account_id, &order.instrument.key)
            .cloned()
        else {
            if order.kind == PaperOrderType::Market {
                return Err(PaperTradingError::NoMarketData);
            }
            return Ok(());
        };
        if !quote.is_market_open {
            return Ok(());
        }
        if self.quote_is_stale(order.account_id, &quote) {
            if order.kind == PaperOrderType::Market {
                return Err(PaperTradingError::StaleMarketData);
            }
            return Ok(());
        }
        let Some((executable, source)) = quote.executable_price(order.side) else {
            return Ok(());
        };

        let mut fill_price = None;
        match order.kind {
            PaperOrderType::Market => fill_price = Some(executable),
            PaperOrderType::Limit => {
                if limit_eligible(&order, executable) {
                    fill_price = Some(better_price(&order, executable));
                }
            }
            PaperOrderType::Stop => {
                if stop_eligible(&order, executable) {
                    fill_price = Some(executable);
                }
            }
            PaperOrderType::StopLimit => {
                if !order.stop_triggered && stop_eligible(&order, executable) {
                    order.stop_triggered = true;
                    order.updated_at = self.now_ms();
                    self.replace(order.clone());
                    self.event(
                        order.clone(),
                        PaperOrderEventKind::Modified,
                        "Stop triggered; PAPER stop-limit activated".to_owned(),
                        PaperNote::StopTriggered,
                    );
                }
                if order.stop_triggered && limit_eligible(&order, executable) {
                    fill_price = Some(better_price(&order, executable));
                }
            }
        }
        let Some(mut price) = fill_price else {
            return Ok(());
        };
        let ticks = self
            .account(order.account_id)
            .map(|account| account.settings.slippage_ticks)
            .unwrap_or(0.0);
        if ticks != 0.0 {
            let direction = if order.side == PaperOrderSide::Buy {
                1.0
            } else {
                -1.0
            };
            price += direction * ticks * order.instrument.tick_size;
        }
        let quantity = order.remaining_quantity();
        self.fill(&mut order, quantity, price, source)
    }

    fn fill(
        &mut self,
        order: &mut PaperOrder,
        quantity: f64,
        price: f64,
        source: PaperFillPriceSource,
    ) -> Result<(), PaperTradingError> {
        if quantity <= 0.0 || !order.status.is_working() {
            return Ok(());
        }
        let account = self.account(order.account_id)?;
        self.check_fill_funds(order, &account, quantity, price)?;
        let commission = commission(
            &account.settings.commission,
            quantity,
            price,
            &order.instrument,
        );
        let fill = PaperFill {
            id: self.mint(),
            order_id: order.id,
            account_id: order.account_id,
            instrument: order.instrument.clone(),
            side: order.side,
            quantity,
            price,
            commission,
            price_source: source,
            timestamp: self.now_ms(),
        };
        let prior_filled = order.filled_quantity;
        order.filled_quantity += quantity;
        order.average_fill_price = Some(
            (order.average_fill_price.unwrap_or(0.0) * prior_filled + price * quantity)
                / order.filled_quantity,
        );
        order.status = if order.remaining_quantity() == 0.0 {
            PaperOrderStatus::Filled
        } else {
            PaperOrderStatus::PartiallyFilled
        };
        order.reserved_margin = 0.0;
        order.updated_at = self.now_ms();
        self.replace(order.clone());
        self.snapshot.fills.push(fill.clone());

        let realized = self.apply_position(fill.clone());
        let account_index = self
            .account_index(order.account_id)
            .ok_or(PaperTradingError::AccountNotFound)?;
        self.snapshot.accounts[account_index].cash_balance += realized - commission;
        self.snapshot.accounts[account_index].realized_pnl += realized - commission;

        let kind = if order.status == PaperOrderStatus::Filled {
            PaperOrderEventKind::Filled
        } else {
            PaperOrderEventKind::PartiallyFilled
        };
        self.event(
            order.clone(),
            kind,
            format!(
                "Filled {} {} @ {} [{:?}]; commission {}",
                quantity,
                order.instrument.written(),
                price,
                source,
                commission
            ),
            PaperNote::Filled {
                quantity,
                symbol: order.instrument.written(),
                price,
                source,
                commission,
            },
        );
        if realized != 0.0 {
            self.journal(
                order.account_id,
                format!("Realized gross P&L {} before commission", realized),
                PaperNote::RealizedPnl { amount: realized },
            );
        }
        if order.status == PaperOrderStatus::Filled {
            let group = order.oco_group_id;
            self.cancel_oco_counterpart(order.id, group);
            if order.role == PaperOrderRole::Entry {
                self.activate_awaiting_children(order);
            }
        }
        Ok(())
    }

    /// Apply a fill to the position it touches, returning the realized gross P&L.
    fn apply_position(&mut self, fill: PaperFill) -> f64 {
        let delta = if fill.side == PaperOrderSide::Buy {
            fill.quantity
        } else {
            -fill.quantity
        };
        let Some(index) = self.snapshot.positions.iter().position(|position| {
            position.account_id == fill.account_id && position.instrument.key == fill.instrument.key
        }) else {
            self.snapshot.positions.push(PaperPosition {
                account_id: fill.account_id,
                entry_order_ids: Some(vec![fill.order_id]),
                instrument: fill.instrument.clone(),
                signed_quantity: delta,
                average_entry_price: fill.price,
                realized_gross_pnl: 0.0,
                commissions: fill.commission,
                opened_at: fill.timestamp,
                updated_at: fill.timestamp,
            });
            return 0.0;
        };

        let mut position = self.snapshot.positions[index].clone();
        let old_signed = position.signed_quantity;
        let same_direction =
            (old_signed >= 0.0 && delta > 0.0) || (old_signed <= 0.0 && delta < 0.0);
        if same_direction {
            if let Some(ids) = &mut position.entry_order_ids
                && !ids.contains(&fill.order_id)
            {
                ids.push(fill.order_id);
            }
            let total = old_signed.abs() + delta.abs();
            position.average_entry_price = (position.average_entry_price * old_signed.abs()
                + fill.price * delta.abs())
                / total;
            position.signed_quantity += delta;
            position.commissions += fill.commission;
            position.updated_at = fill.timestamp;
            self.snapshot.positions[index] = position;
            return 0.0;
        }

        let closed_quantity = old_signed.abs().min(delta.abs());
        let gross = (if old_signed > 0.0 {
            fill.price - position.average_entry_price
        } else {
            position.average_entry_price - fill.price
        }) * closed_quantity
            * position.instrument.point_value;
        let allocated_entry_commission = if position.quantity() == 0.0 {
            0.0
        } else {
            position.commissions * closed_quantity / position.quantity()
        };
        let closing_commission = if fill.quantity == 0.0 {
            0.0
        } else {
            fill.commission * closed_quantity / fill.quantity
        };
        let opening_commission = fill.commission - closing_commission;
        let trade_commission = allocated_entry_commission + closing_commission;

        let trade_id = self.mint();
        self.snapshot.closed_trades.push(PaperClosedTrade {
            id: trade_id,
            account_id: fill.account_id,
            entry_order_ids: position.entry_order_ids.clone(),
            instrument: fill.instrument.clone(),
            side: if old_signed > 0.0 {
                PaperPositionSide::Long
            } else {
                PaperPositionSide::Short
            },
            entry_timestamp: position.opened_at,
            exit_timestamp: fill.timestamp,
            entry_price: position.average_entry_price,
            exit_price: fill.price,
            quantity: closed_quantity,
            gross_pnl: gross,
            commission: trade_commission,
        });

        position.realized_gross_pnl += gross;
        position.commissions -= allocated_entry_commission;
        position.signed_quantity += delta;
        position.updated_at = fill.timestamp;
        if position.signed_quantity == 0.0 {
            self.snapshot.positions.remove(index);
        } else if (old_signed > 0.0) != (position.signed_quantity > 0.0) {
            position.entry_order_ids = Some(vec![fill.order_id]);
            position.average_entry_price = fill.price;
            position.opened_at = fill.timestamp;
            position.commissions = opening_commission;
            self.snapshot.positions[index] = position;
        } else {
            self.snapshot.positions[index] = position;
        }
        self.rebalance_protection(fill.account_id, &fill.instrument.key);
        gross
    }

    fn append_bracket_child(
        &mut self,
        parent: &PaperOrder,
        group: u64,
        kind: PaperOrderType,
        price: f64,
        role: PaperOrderRole,
        quantity: f64,
        status: PaperOrderStatus,
    ) -> u64 {
        let side = if parent.side == PaperOrderSide::Buy {
            PaperOrderSide::Sell
        } else {
            PaperOrderSide::Buy
        };
        let child = PaperOrder {
            id: self.mint(),
            account_id: parent.account_id,
            instrument: parent.instrument.clone(),
            side,
            kind,
            original_quantity: quantity,
            filled_quantity: 0.0,
            average_fill_price: None,
            limit_price: (kind == PaperOrderType::Limit).then_some(price),
            stop_price: (kind == PaperOrderType::Stop).then_some(price),
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            status,
            role,
            parent_order_id: Some(parent.id),
            oco_group_id: Some(group),
            stop_triggered: false,
            reserved_margin: 0.0,
            rejection_reason: None,
            created_at: self.now_ms(),
            updated_at: self.now_ms(),
        };
        let id = child.id;
        self.snapshot.orders.push(child.clone());
        if status == PaperOrderStatus::Working {
            self.event(
                child,
                PaperOrderEventKind::Accepted,
                format!("PAPER {role:?} protection activated"),
                PaperNote::ProtectionActivated { role },
            );
        }
        id
    }

    fn cancel_awaiting_children(&mut self, parent_id: u64) {
        let indices: Vec<usize> = self
            .snapshot
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.parent_order_id == Some(parent_id)
                    && order.status == PaperOrderStatus::AwaitingParent
            })
            .map(|(index, _)| index)
            .collect();
        for index in indices {
            self.snapshot.orders[index].status = PaperOrderStatus::Canceled;
            self.snapshot.orders[index].updated_at = self.now_ms();
            let child = self.snapshot.orders[index].clone();
            self.event(
                child,
                PaperOrderEventKind::Canceled,
                "PAPER order canceled".to_owned(),
                PaperNote::OrderCanceled,
            );
        }
    }

    fn activate_awaiting_children(&mut self, parent: &PaperOrder) {
        let protected = self
            .snapshot
            .positions
            .iter()
            .find(|position| {
                position.account_id == parent.account_id
                    && position.instrument.key == parent.instrument.key
                    && (position.signed_quantity > 0.0) == (parent.side == PaperOrderSide::Buy)
            })
            .map_or(0.0, |position| {
                position.quantity().min(parent.filled_quantity)
            });
        if protected <= 0.0 {
            self.cancel_awaiting_children(parent.id);
            return;
        }
        let indices: Vec<usize> = self
            .snapshot
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.parent_order_id == Some(parent.id)
                    && order.status == PaperOrderStatus::AwaitingParent
            })
            .map(|(index, _)| index)
            .collect();
        for index in indices {
            self.snapshot.orders[index].original_quantity = protected;
            self.snapshot.orders[index].status = PaperOrderStatus::Working;
            self.snapshot.orders[index].updated_at = self.now_ms();
            let child = self.snapshot.orders[index].clone();
            let role = child.role;
            self.event(
                child,
                PaperOrderEventKind::Accepted,
                format!("PAPER {role:?} protection activated"),
                PaperNote::ProtectionActivated { role },
            );
        }
    }

    fn cancel_oco_counterpart(&mut self, order_id: u64, group: Option<u64>) {
        let Some(group) = group else {
            return;
        };
        let indices: Vec<usize> = self
            .snapshot
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.oco_group_id == Some(group)
                    && order.id != order_id
                    && order.status.is_working()
            })
            .map(|(index, _)| index)
            .collect();
        for index in indices {
            self.snapshot.orders[index].status = PaperOrderStatus::Canceled;
            self.snapshot.orders[index].reserved_margin = 0.0;
            self.snapshot.orders[index].updated_at = self.now_ms();
            let order = self.snapshot.orders[index].clone();
            self.event(
                order,
                PaperOrderEventKind::Canceled,
                "PAPER OCO counterpart canceled".to_owned(),
                PaperNote::OcoCounterpartCanceled,
            );
        }
    }

    /// Keeps stops and take-profits honest after the position changed. Protection that no longer
    /// reduces the position (it was closed, or reversed so the old exit now adds to the new side)
    /// is canceled; protection larger than what is left is shrunk to it, never grown. Every
    /// change is audited. A protective order can therefore at worst close the position.
    fn rebalance_protection(&mut self, account_id: u64, instrument_key: &str) {
        let signed = self
            .snapshot
            .positions
            .iter()
            .find(|position| {
                position.account_id == account_id && position.instrument.key == instrument_key
            })
            .map_or(0.0, |position| position.signed_quantity);
        let size = signed.abs();
        let indices: Vec<usize> = self
            .snapshot
            .orders
            .iter()
            .enumerate()
            .filter(|(_, order)| {
                order.account_id == account_id
                    && order.instrument.key == instrument_key
                    && order.role != PaperOrderRole::Entry
                    && order.status.is_working()
            })
            .map(|(index, _)| index)
            .collect();
        for index in indices {
            let order = &self.snapshot.orders[index];
            let reduces = (signed > 0.0 && order.side == PaperOrderSide::Sell)
                || (signed < 0.0 && order.side == PaperOrderSide::Buy);
            if !reduces {
                let (message, note) = if size == 0.0 {
                    (
                        "PAPER protection canceled; the position is closed",
                        PaperNote::ProtectionClosed,
                    )
                } else {
                    (
                        "PAPER protection canceled; the position reversed",
                        PaperNote::ProtectionReversed,
                    )
                };
                self.snapshot.orders[index].status = PaperOrderStatus::Canceled;
                self.snapshot.orders[index].reserved_margin = 0.0;
                self.snapshot.orders[index].updated_at = self.now_ms();
                let order = self.snapshot.orders[index].clone();
                self.event(
                    order,
                    PaperOrderEventKind::Canceled,
                    message.to_owned(),
                    note,
                );
            } else if order.original_quantity > order.filled_quantity + size {
                self.snapshot.orders[index].original_quantity =
                    self.snapshot.orders[index].filled_quantity + size;
                self.snapshot.orders[index].updated_at = self.now_ms();
                let order = self.snapshot.orders[index].clone();
                self.event(
                    order,
                    PaperOrderEventKind::Modified,
                    format!("PAPER protection resized to the remaining {size}"),
                    PaperNote::ProtectionResized { size },
                );
            }
        }
    }

    // MARK: Validation / calculations

    fn validate(
        &self,
        request: &PaperOrderRequest,
        account: &PaperAccount,
    ) -> Result<(), PaperTradingError> {
        let instrument = &request.instrument;
        if !instrument.source.has_tradable_price_of(&instrument.symbol) {
            return Err(PaperTradingError::UnsupportedSymbol);
        }
        account.check_currency(&request.instrument)?;
        if request.quantity < request.instrument.minimum_quantity {
            return Err(PaperTradingError::InvalidQuantity(format!(
                "Quantity must be at least {}.",
                request.instrument.minimum_quantity
            )));
        }
        validate_step(
            request.quantity,
            request.instrument.quantity_increment,
            false,
        )?;
        match request.kind {
            PaperOrderType::Market => {}
            PaperOrderType::Limit => {
                let Some(price) = request.limit_price else {
                    return Err(PaperTradingError::InvalidPrice(
                        "A limit price is required.".to_owned(),
                    ));
                };
                validate_price(price, &request.instrument)?;
            }
            PaperOrderType::Stop => {
                let Some(price) = request.stop_price else {
                    return Err(PaperTradingError::InvalidPrice(
                        "A stop price is required.".to_owned(),
                    ));
                };
                validate_price(price, &request.instrument)?;
            }
            PaperOrderType::StopLimit => {
                let (Some(limit), Some(stop)) = (request.limit_price, request.stop_price) else {
                    return Err(PaperTradingError::InvalidPrice(
                        "Stop and limit prices are required.".to_owned(),
                    ));
                };
                validate_price(limit, &request.instrument)?;
                validate_price(stop, &request.instrument)?;
            }
        }
        if let Some(price) = request.take_profit {
            validate_price(price, &request.instrument)?;
        }
        if let Some(price) = request.stop_loss {
            validate_price(price, &request.instrument)?;
        }
        let reference = match request.kind {
            PaperOrderType::Limit | PaperOrderType::StopLimit => request.limit_price,
            PaperOrderType::Stop => request.stop_price,
            PaperOrderType::Market => self
                .snapshot
                .quotes
                .get(&request.instrument.key)
                .and_then(|quote| quote.executable_price(request.side))
                .map(|(price, _)| price),
        };
        if let Some(reference) = reference {
            validate_protection_sides(
                request.side,
                reference,
                request.take_profit,
                request.stop_loss,
            )?;
        }
        Ok(())
    }

    /// The price an entry order is sized at: its limit or stop, else what the quote offers.
    fn reference_price(&self, order: &PaperOrder) -> Result<f64, PaperTradingError> {
        if matches!(
            order.kind,
            PaperOrderType::Limit | PaperOrderType::StopLimit
        ) && let Some(limit) = order.limit_price
        {
            return Ok(limit);
        }
        if order.kind == PaperOrderType::Stop
            && let Some(stop) = order.stop_price
        {
            return Ok(stop);
        }
        self.snapshot
            .quotes
            .get(&order.instrument.key)
            .and_then(|quote| quote.executable_price(order.side))
            .map(|(price, _)| price)
            .ok_or(PaperTradingError::NoMarketData)
    }

    /// How much of the open position this order may count as reducing: the position, less what
    /// older working entry orders on the same side already counted. Without that, any number of
    /// one-unit exits against a one-unit position would each reserve nothing, and the second to
    /// fill would open an unfunded short.
    fn reducible_quantity(&self, order: &PaperOrder) -> f64 {
        let signed = self
            .snapshot
            .positions
            .iter()
            .find(|position| {
                position.account_id == order.account_id
                    && position.instrument.key == order.instrument.key
            })
            .map_or(0.0, |position| position.signed_quantity);
        let reduces = (signed > 0.0 && order.side == PaperOrderSide::Sell)
            || (signed < 0.0 && order.side == PaperOrderSide::Buy);
        if !reduces {
            return 0.0;
        }
        let claimed: f64 = self
            .snapshot
            .orders
            .iter()
            .filter(|other| {
                other.id != order.id
                    && other.account_id == order.account_id
                    && other.instrument.key == order.instrument.key
                    && other.side == order.side
                    && other.role == PaperOrderRole::Entry
                    && other.status.is_working()
                    && (other.created_at, other.id) < (order.created_at, order.id)
            })
            .map(PaperOrder::remaining_quantity)
            .sum();
        (signed.abs() - claimed).max(0.0)
    }

    fn leverage(account: &PaperAccount, instrument: &PaperInstrument) -> f64 {
        account
            .settings
            .leverage
            .leverage(instrument.asset_class)
            .max(1.0)
    }

    /// The margin an entry order reserves, and the funds it needs in all: the margin plus its
    /// commission, when it adds exposure. An order that only closes needs neither, so a fully
    /// invested account can always get out.
    fn funds_needed(
        &self,
        order: &PaperOrder,
        account: &PaperAccount,
    ) -> Result<(f64, f64), PaperTradingError> {
        if order.role != PaperOrderRole::Entry {
            return Ok((0.0, 0.0));
        }
        let price = self.reference_price(order)?;
        let increase = (order.remaining_quantity() - self.reducible_quantity(order)).max(0.0);
        let margin = increase * price * order.instrument.contract_multiplier
            / Self::leverage(account, &order.instrument);
        if increase == 0.0 {
            return Ok((margin, margin));
        }
        let fee = commission(
            &account.settings.commission,
            order.remaining_quantity(),
            price,
            &order.instrument,
        );
        Ok((margin, margin + fee))
    }

    /// Funds free for one order: equity less position margin and every other order's reservation.
    fn available_excluding(&self, account_id: u64, order_id: u64) -> f64 {
        let metrics = self.metrics(account_id);
        let own = self
            .snapshot
            .orders
            .iter()
            .find(|order| order.id == order_id && order.status.is_working())
            .map_or(0.0, |order| order.reserved_margin);
        (metrics.equity - metrics.position_margin - (metrics.orders_margin - own)).max(0.0)
    }

    /// The last check before a fill: the order was reserved at its limit or stop, but fills at the
    /// executable price, plus slippage and commission. A fill that adds exposure the account
    /// cannot carry is refused rather than booked into a deficit.
    fn check_fill_funds(
        &self,
        order: &PaperOrder,
        account: &PaperAccount,
        quantity: f64,
        price: f64,
    ) -> Result<(), PaperTradingError> {
        if order.role != PaperOrderRole::Entry {
            return Ok(());
        }
        let signed = self
            .snapshot
            .positions
            .iter()
            .find(|position| {
                position.account_id == order.account_id
                    && position.instrument.key == order.instrument.key
            })
            .map_or(0.0, |position| position.signed_quantity);
        let reduces = (signed > 0.0 && order.side == PaperOrderSide::Sell)
            || (signed < 0.0 && order.side == PaperOrderSide::Buy);
        let increase = (quantity - if reduces { signed.abs() } else { 0.0 }).max(0.0);
        if increase == 0.0 {
            return Ok(());
        }
        let margin = increase * price * order.instrument.contract_multiplier
            / Self::leverage(account, &order.instrument);
        let needed = margin
            + commission(
                &account.settings.commission,
                quantity,
                price,
                &order.instrument,
            );
        let available = self.available_excluding(account.id, order.id);
        // A fill within a cent of the funds is not a deficit worth refusing over.
        if needed > available + 0.005 {
            return Err(PaperTradingError::InsufficientFunds {
                required: needed,
                available,
            });
        }
        Ok(())
    }

    fn liquidation_price(&self, position: &PaperPosition) -> Option<f64> {
        let quote = self.snapshot.quotes.get(&position.instrument.key)?;
        if position.signed_quantity >= 0.0 {
            quote.bid.or(quote.last)
        } else {
            quote.ask.or(quote.last)
        }
    }

    fn account(&self, id: u64) -> Result<PaperAccount, PaperTradingError> {
        self.snapshot
            .accounts
            .iter()
            .find(|account| account.id == id)
            .cloned()
            .ok_or(PaperTradingError::AccountNotFound)
    }

    fn account_index(&self, id: u64) -> Option<usize> {
        self.snapshot
            .accounts
            .iter()
            .position(|account| account.id == id)
    }

    fn replace(&mut self, order: PaperOrder) {
        if let Some(index) = self
            .snapshot
            .orders
            .iter()
            .position(|candidate| candidate.id == order.id)
        {
            self.snapshot.orders[index] = order;
        }
    }

    fn event(
        &mut self,
        order: PaperOrder,
        kind: PaperOrderEventKind,
        message: String,
        note: PaperNote,
    ) {
        let account_id = order.account_id;
        let event_id = self.mint();
        self.snapshot.order_events.push(PaperOrderEvent {
            id: event_id,
            order_id: order.id,
            account_id,
            kind,
            timestamp: self.now_ms(),
            message: message.clone(),
            note: Some(note.clone()),
            order,
        });
        self.journal(account_id, message, note);
    }

    fn journal(&mut self, account_id: u64, message: String, note: PaperNote) {
        let entry_id = self.mint();
        self.snapshot.journal.push(PaperJournalEntry {
            id: entry_id,
            account_id,
            timestamp: self.now_ms(),
            message,
            note: Some(note),
        });
    }

    fn mint(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }
}

// MARK: Pure helpers

pub(super) fn validate_protection_sides(
    side: PaperOrderSide,
    entry: f64,
    take_profit: Option<f64>,
    stop_loss: Option<f64>,
) -> Result<(), PaperTradingError> {
    let buy = side == PaperOrderSide::Buy;
    if take_profit.is_some_and(|price| if buy { price <= entry } else { price >= entry })
        || stop_loss.is_some_and(|price| if buy { price >= entry } else { price <= entry })
    {
        return Err(PaperTradingError::InvalidBracketSide);
    }
    Ok(())
}

fn side_label(side: PaperOrderSide) -> &'static str {
    match side {
        PaperOrderSide::Buy => "BUY",
        PaperOrderSide::Sell => "SELL",
    }
}

/// The order with each of its prices read as its market reads a given one
/// ([`PaperInstrument::typed_price`]).
fn with_typed_prices(mut request: PaperOrderRequest) -> PaperOrderRequest {
    for price in [
        &mut request.limit_price,
        &mut request.stop_price,
        &mut request.take_profit,
        &mut request.stop_loss,
    ]
    .into_iter()
    .flatten()
    {
        *price = request.instrument.typed_price(*price);
    }
    request
}

fn validate_price(value: f64, instrument: &PaperInstrument) -> Result<(), PaperTradingError> {
    if value <= 0.0 {
        return Err(PaperTradingError::InvalidPrice(
            "Price must be greater than zero.".to_owned(),
        ));
    }
    validate_step(value, instrument.tick_size, true)
}

fn validate_step(value: f64, increment: f64, is_price: bool) -> Result<(), PaperTradingError> {
    if increment <= 0.0 {
        return Ok(());
    }
    if !crate::model::paper::ticket::is_aligned(value, increment) {
        return if is_price {
            Err(PaperTradingError::InvalidPrice(format!(
                "Price must align to tick size {increment}."
            )))
        } else {
            Err(PaperTradingError::InvalidQuantity(format!(
                "Quantity must align to increment {increment}."
            )))
        };
    }
    Ok(())
}

/// Whether an account can carry `instrument` as it is stored: in its own money, at the market's
/// point value.
fn bookable(account: &PaperAccount, instrument: &PaperInstrument) -> bool {
    account.check_currency(instrument).is_ok() && instrument.point_value_is_current()
}

pub(super) fn commission(
    config: &PaperCommissionConfiguration,
    quantity: f64,
    price: f64,
    instrument: &PaperInstrument,
) -> f64 {
    match config {
        PaperCommissionConfiguration::None => 0.0,
        PaperCommissionConfiguration::FixedPerOrder { value } => *value,
        PaperCommissionConfiguration::Percentage { value } => {
            quantity * price * instrument.contract_multiplier * value / 100.0
        }
        PaperCommissionConfiguration::PerContract { value } => quantity * value,
    }
}

fn stop_eligible(order: &PaperOrder, executable: f64) -> bool {
    order.stop_price.is_some_and(|stop| {
        if order.side == PaperOrderSide::Buy {
            executable >= stop
        } else {
            executable <= stop
        }
    })
}

fn limit_eligible(order: &PaperOrder, executable: f64) -> bool {
    order.limit_price.is_some_and(|limit| {
        if order.side == PaperOrderSide::Buy {
            executable <= limit
        } else {
            executable >= limit
        }
    })
}

fn better_price(order: &PaperOrder, executable: f64) -> f64 {
    match order.limit_price {
        Some(limit) if order.side == PaperOrderSide::Buy => executable.min(limit),
        Some(limit) => executable.max(limit),
        None => executable,
    }
}

#[cfg(test)]
mod step_tests {
    use super::*;

    #[test]
    fn a_large_price_on_a_tiny_tick_is_on_the_tick() {
        // The default crypto tick: 83,105.43 is 8.3 trillion steps, and its float noise is not a
        // fraction of a step.
        for price in [83_105.43, 118_150.99, 67_432.19] {
            assert!(validate_step(price, 0.000_000_01, true).is_ok(), "{price}");
        }
        assert!(matches!(
            validate_step(83_105.000_000_001, 0.000_000_01, true),
            Err(PaperTradingError::InvalidPrice(_))
        ));
        assert!(matches!(
            validate_step(0.0015, 0.001, false),
            Err(PaperTradingError::InvalidQuantity(_))
        ));
        assert!(validate_step(0.5, 0.000_000_01, false).is_ok());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn instrument(symbol: &str) -> PaperInstrument {
        PaperInstrument::chart(symbol, symbol, degenview_market_core::DataSource::Binance)
    }

    fn quote(key: &str, last: f64) -> PaperQuote {
        PaperQuote {
            instrument_key: key.to_owned(),
            bid: Some(last - 0.5),
            ask: Some(last + 0.5),
            last: Some(last),
            timestamp: now_ms(),
            is_market_open: true,
        }
    }

    fn request(account_id: u64, kind: PaperOrderType, quantity: f64) -> PaperOrderRequest {
        PaperOrderRequest {
            account_id,
            instrument: instrument("BTCUSDT"),
            side: PaperOrderSide::Buy,
            kind,
            quantity,
            limit_price: (kind == PaperOrderType::Limit).then_some(100.0),
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        }
    }

    fn engine_with_account() -> (PaperTradingEngine, u64) {
        let mut engine = PaperTradingEngine::new(PaperTradingSnapshot::default());
        let id = engine
            .create_account(
                "Test",
                PaperCurrency::Usd,
                100_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        (engine, id)
    }

    /// Its limit was allowed before futures had the exchange's tick, and it says which step it was
    /// placed on.
    #[test]
    fn a_future_is_priced_in_the_exchanges_tick_and_an_order_kept_from_before_in_its_own() {
        let (mut engine, account) = engine_with_account();
        let mut order = request(account, PaperOrderType::Limit, 1.0);
        order.instrument =
            PaperInstrument::chart("ES=F", "ES", degenview_market_core::DataSource::Yahoo);
        order.limit_price = Some(50.01);
        assert!(matches!(
            engine.submit(order.clone()),
            Err(PaperTradingError::InvalidPrice(_))
        ));
        order.limit_price = Some(50.25);
        assert!(engine.submit(order.clone()).is_ok());

        order.instrument.tick_size = 0.01;
        order.limit_price = Some(50.01);
        let kept = engine.submit(order).expect("the old step");
        let mut engine = PaperTradingEngine::new(engine.snapshot().clone());
        let change = |price| PaperOrderChanges {
            limit_price: Some(price),
            ..PaperOrderChanges::default()
        };
        assert!(engine.modify(kept, change(50.02)).is_ok());
        assert!(engine.modify(kept, change(50.25)).is_ok());
    }

    #[test]
    fn what_the_account_says_of_a_market_writes_its_name_not_its_id() {
        let (mut engine, account) = engine_with_account();
        let mut order = request(account, PaperOrderType::Limit, 1.0);
        order.instrument = PaperInstrument::chart(
            "eurusd",
            "EURUSD",
            degenview_market_core::DataSource::Tiingo,
        );
        engine.submit(order).unwrap();
        let said =
            engine
                .snapshot()
                .order_events
                .iter()
                .find_map(|event| match event.note.as_ref()? {
                    PaperNote::OrderSubmitted { symbol, .. } => Some(symbol.clone()),
                    _ => None,
                });
        assert_eq!(said.as_deref(), Some("EURUSD"));
    }

    #[test]
    fn a_currency_pair_is_counted_in_the_places_it_is_quoted_in() {
        let tick = |symbol, source| PaperInstrument::chart(symbol, symbol, source).tick_size;
        use degenview_market_core::DataSource::{Binance, Tiingo};
        assert_eq!(tick("eurusd", Tiingo), 0.000_01);
        assert_eq!(tick("usdjpy", Tiingo), 0.001);
        assert_eq!(tick("BTCUSDT", Binance), 0.000_000_01);
    }

    #[test]
    fn counter_ignores_ids_that_arrived_from_another_mac() {
        let (engine, _) = engine_with_account();
        let mut snapshot = engine.snapshot().clone();
        snapshot.accounts[0].id = crate::model::ids::GLOBAL_BASE | (7 << 24) | 3;
        let mut engine = PaperTradingEngine::new(snapshot);
        let local = engine
            .create_account(
                "Local",
                PaperCurrency::Usd,
                1_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        assert!(local < crate::model::ids::LEGACY_LIMIT, "minted {local}");
    }

    /// A price given as the app writes it (a client over MCP sends no ticket's) is its step, on a
    /// new order, its exits and a change to it; any other price off the step is refused.
    #[test]
    fn a_treasury_price_given_as_it_is_written_is_its_step() {
        let mut engine = PaperTradingEngine::new(PaperTradingSnapshot::default());
        let account = engine
            .create_account(
                "Test",
                PaperCurrency::Usd,
                1_000_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        let note = PaperInstrument::chart("ZN=F", "ZN", degenview_market_core::DataSource::Yahoo);
        engine.process(quote(&note.key, 112.5)).unwrap();

        // Exits, on an entry that fills at once.
        engine
            .submit(PaperOrderRequest {
                instrument: note.clone(),
                take_profit: Some(113.015_62),
                stop_loss: Some(111.015_62),
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        let exits: Vec<_> = working_protection(&engine)
            .iter()
            .filter_map(|o| o.limit_price.or(o.stop_price))
            .collect();
        assert_eq!(exits, [113.015_625, 111.015_625]);

        let order = PaperOrderRequest {
            instrument: note,
            limit_price: Some(112.015_62),
            ..request(account, PaperOrderType::Limit, 1.0)
        };
        let off = PaperOrderRequest {
            limit_price: Some(112.0156),
            ..order.clone()
        };
        assert!(matches!(
            engine.submit(off),
            Err(PaperTradingError::InvalidPrice(_))
        ));

        let id = engine.submit(order).unwrap();
        let limit = |engine: &PaperTradingEngine| {
            let orders = &engine.snapshot().orders;
            orders.iter().find(|o| o.id == id).unwrap().limit_price
        };
        assert_eq!(limit(&engine), Some(112.015_625));

        let change = |price| PaperOrderChanges {
            limit_price: Some(price),
            ..PaperOrderChanges::default()
        };
        assert!(engine.modify(id, change(112.0469)).is_err());
        engine.modify(id, change(112.046_87)).unwrap();
        assert_eq!(limit(&engine), Some(112.046_875));
    }

    #[test]
    fn market_order_fills_at_quote_price() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let order_id = engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();

        let order = engine
            .snapshot()
            .orders
            .iter()
            .find(|o| o.id == order_id)
            .unwrap();
        assert_eq!(order.status, PaperOrderStatus::Filled);
        assert_eq!(order.filled_quantity, 1.0);
        assert_eq!(order.average_fill_price, Some(100.5)); // ask, not last
        let position = engine
            .snapshot()
            .positions
            .iter()
            .find(|p| p.instrument.key == "Binance:BTCUSDT")
            .unwrap();
        assert_eq!(position.signed_quantity, 1.0);
    }

    #[test]
    fn limit_order_waits_for_a_crossing_price() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        // Buy limit at 100; executable 110.5 is above the limit → no fill.
        let order_id = engine
            .submit(request(account, PaperOrderType::Limit, 1.0))
            .unwrap();
        assert_eq!(
            engine
                .snapshot()
                .orders
                .iter()
                .find(|o| o.id == order_id)
                .unwrap()
                .status,
            PaperOrderStatus::Working
        );

        // Price drops to 99 → executable 99.5 crosses the buy limit → fills at 99.5.
        engine.process(quote("Binance:BTCUSDT", 99.0)).unwrap();
        let order = engine
            .snapshot()
            .orders
            .iter()
            .find(|o| o.id == order_id)
            .unwrap();
        assert_eq!(order.status, PaperOrderStatus::Filled);
        assert_eq!(order.average_fill_price, Some(99.5));
    }

    #[test]
    fn buy_then_sell_realizes_pnl() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 2.0))
            .unwrap();
        engine.process(quote("Binance:BTCUSDT", 150.0)).unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();

        let account = engine
            .snapshot()
            .accounts
            .iter()
            .find(|a| a.id == account)
            .unwrap();
        // Sold 1 at bid 149.5 (entry avg 100.5) → gross 49.0, no commission.
        assert!((account.realized_pnl - 49.0).abs() < 1e-9);
        let position = engine
            .snapshot()
            .positions
            .iter()
            .find(|p| p.instrument.key == "Binance:BTCUSDT")
            .unwrap();
        assert_eq!(position.signed_quantity, 1.0);
    }

    #[test]
    fn insufficient_funds_rejects_the_order() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let result = engine.submit(request(account, PaperOrderType::Market, 10_000.0));
        assert!(matches!(
            result,
            Err(PaperTradingError::InsufficientFunds { .. })
        ));
        assert!(
            engine.snapshot().orders.is_empty()
                || engine.snapshot().orders[0].status == PaperOrderStatus::Rejected
        );
    }

    #[test]
    fn cancel_only_works_on_a_live_order() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        let order_id = engine
            .submit(request(account, PaperOrderType::Limit, 1.0))
            .unwrap();
        engine.cancel(order_id).unwrap();
        assert_eq!(
            engine
                .snapshot()
                .orders
                .iter()
                .find(|o| o.id == order_id)
                .unwrap()
                .status,
            PaperOrderStatus::Canceled
        );
        assert!(matches!(
            engine.cancel(order_id),
            Err(PaperTradingError::InvalidTransition)
        ));
    }

    #[test]
    fn market_order_without_a_quote_is_rejected() {
        let (mut engine, account) = engine_with_account();
        assert!(matches!(
            engine.submit(request(account, PaperOrderType::Market, 1.0)),
            Err(PaperTradingError::NoMarketData)
        ));
    }

    // MARK: Funds and protection

    fn find(engine: &PaperTradingEngine, id: u64) -> &PaperOrder {
        engine
            .snapshot()
            .orders
            .iter()
            .find(|order| order.id == id)
            .unwrap()
    }

    fn sell_limit(account_id: u64, quantity: f64) -> PaperOrderRequest {
        PaperOrderRequest {
            side: PaperOrderSide::Sell,
            limit_price: Some(200.0),
            ..request(account_id, PaperOrderType::Limit, quantity)
        }
    }

    fn bracketed_buy(account_id: u64, quantity: f64) -> PaperOrderRequest {
        PaperOrderRequest {
            take_profit: Some(120.0),
            stop_loss: Some(50.0),
            ..request(account_id, PaperOrderType::Market, quantity)
        }
    }

    #[test]
    fn pending_entry_protection_survives_reload_and_activates_only_on_fill() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        let mut entry = request(account, PaperOrderType::Limit, 2.0);
        entry.take_profit = Some(120.0);
        entry.stop_loss = Some(50.0);
        let parent = engine.submit(entry).unwrap();
        let pending: Vec<_> = engine
            .snapshot()
            .orders
            .iter()
            .filter(|order| order.parent_order_id == Some(parent))
            .collect();
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .all(|order| order.status == PaperOrderStatus::AwaitingParent)
        );
        assert!(engine.snapshot().working_brackets(account).is_empty());
        assert!(engine.snapshot().integrity_issues().is_empty());
        let mut corrupt = engine.snapshot().clone();
        corrupt
            .orders
            .iter_mut()
            .find(|order| {
                order.parent_order_id == Some(parent) && order.role == PaperOrderRole::TakeProfit
            })
            .unwrap()
            .limit_price = Some(90.0);
        assert!(!corrupt.integrity_issues().is_empty());
        engine.process(quote("Binance:BTCUSDT", 125.0)).unwrap();
        assert_eq!(find(&engine, parent).status, PaperOrderStatus::Working);
        assert!(engine.snapshot().positions.is_empty());
        let stored = serde_json::to_string(engine.snapshot()).unwrap();
        assert!(stored.contains("\"awaiting_parent\""));
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum OlderStatus {
            Working,
            Filled,
            Canceled,
        }
        assert!(serde_json::from_str::<OlderStatus>("\"awaiting_parent\"").is_err());
        let snapshot: PaperTradingSnapshot = serde_json::from_str(&stored).unwrap();
        let mut engine = PaperTradingEngine::new(snapshot);
        engine.process(quote("Binance:BTCUSDT", 95.0)).unwrap();
        assert_eq!(find(&engine, parent).status, PaperOrderStatus::Filled);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(bracket.take_profit.as_ref().unwrap().price, 120.0);
        assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 50.0);
        assert_eq!(bracket.protected_quantity, 2.0);
        assert!(
            !serde_json::to_string(engine.snapshot())
                .unwrap()
                .contains("\"awaiting_parent\"")
        );
        engine.process(quote("Binance:BTCUSDT", 125.0)).unwrap();
        assert!(engine.snapshot().positions.is_empty());
        assert_eq!(
            find(&engine, bracket.stop_loss.unwrap().order_id).status,
            PaperOrderStatus::Canceled
        );
    }

    #[test]
    fn canceling_a_pending_entry_cancels_its_unarmed_protection() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        let mut entry = request(account, PaperOrderType::Limit, 1.0);
        entry.take_profit = Some(120.0);
        entry.stop_loss = Some(50.0);
        let parent = engine.submit(entry).unwrap();
        engine.cancel(parent).unwrap();
        assert!(
            engine
                .snapshot()
                .orders
                .iter()
                .filter(|order| order.parent_order_id == Some(parent))
                .all(|order| order.status == PaperOrderStatus::Canceled)
        );
        assert!(
            !serde_json::to_string(engine.snapshot())
                .unwrap()
                .contains("\"awaiting_parent\"")
        );
        assert!(engine.snapshot().integrity_issues().is_empty());
    }

    #[test]
    fn pending_protection_tracks_entry_quantity_and_is_retired_on_rejection() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        let mut entry = request(account, PaperOrderType::Limit, 1.0);
        entry.take_profit = Some(120.0);
        let parent = engine.submit(entry).unwrap();
        engine
            .modify(
                parent,
                PaperOrderChanges {
                    quantity: Some(2.0),
                    ..PaperOrderChanges::default()
                },
            )
            .unwrap();
        let child = engine
            .snapshot()
            .orders
            .iter()
            .find(|order| order.parent_order_id == Some(parent))
            .unwrap();
        assert_eq!(child.original_quantity, 2.0);
        engine.reject_working(parent, &PaperTradingError::NoMarketData);
        assert_eq!(
            engine
                .snapshot()
                .orders
                .iter()
                .find(|order| order.parent_order_id == Some(parent))
                .unwrap()
                .status,
            PaperOrderStatus::Canceled
        );
        assert!(engine.snapshot().integrity_issues().is_empty());
    }

    #[test]
    fn pending_bracket_edits_are_fingerprinted_and_remain_unarmed() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 140.0)).unwrap();
        let parent = engine
            .submit(request(account, PaperOrderType::Limit, 2.0))
            .unwrap();
        let empty = engine.snapshot().pending_brackets(account).remove(0);
        assert_eq!(empty.parent.id, parent);
        let add_tp = PaperPendingBracketEdit {
            expected: empty.clone(),
            role: PaperOrderRole::TakeProfit,
            price: Some(120.0),
        };
        engine.modify_pending_bracket(add_tp.clone()).unwrap();
        assert!(matches!(
            engine.modify_pending_bracket(add_tp),
            Err(PaperTradingError::InvalidTransition)
        ));
        let one = engine.snapshot().pending_brackets(account).remove(0);
        assert_eq!(
            one.take_profit.as_ref().unwrap().status,
            PaperOrderStatus::AwaitingParent
        );
        engine
            .modify_pending_bracket(PaperPendingBracketEdit {
                expected: one,
                role: PaperOrderRole::StopLoss,
                price: Some(50.0),
            })
            .unwrap();
        let both = engine.snapshot().pending_brackets(account).remove(0);
        assert_eq!(
            both.take_profit.as_ref().unwrap().oco_group_id,
            both.stop_loss.as_ref().unwrap().oco_group_id
        );
        let before = engine.snapshot().clone();
        assert!(matches!(
            engine.modify_pending_bracket(PaperPendingBracketEdit {
                expected: both.clone(),
                role: PaperOrderRole::StopLoss,
                price: Some(130.0),
            }),
            Err(PaperTradingError::InvalidBracketSide)
        ));
        assert_eq!(engine.snapshot(), &before);
        engine
            .modify_pending_bracket(PaperPendingBracketEdit {
                expected: both,
                role: PaperOrderRole::StopLoss,
                price: Some(60.0),
            })
            .unwrap();
        let changed = engine.snapshot().pending_brackets(account).remove(0);
        assert_eq!(changed.stop_loss.as_ref().unwrap().stop_price, Some(60.0));
        engine
            .modify_pending_bracket(PaperPendingBracketEdit {
                expected: changed,
                role: PaperOrderRole::TakeProfit,
                price: None,
            })
            .unwrap();
        let remaining = engine.snapshot().pending_brackets(account).remove(0);
        assert!(remaining.take_profit.is_none());
        assert!(remaining.stop_loss.is_some());
        assert!(engine.snapshot().positions.is_empty());
        engine.process(quote("Binance:BTCUSDT", 95.0)).unwrap();
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert!(bracket.take_profit.is_none());
        assert_eq!(bracket.stop_loss.unwrap().price, 60.0);
    }

    #[test]
    fn pending_bracket_edit_rejects_a_filled_or_partially_filled_parent() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 140.0)).unwrap();
        let parent = engine
            .submit(request(account, PaperOrderType::Limit, 2.0))
            .unwrap();
        let pending = engine.snapshot().pending_brackets(account).remove(0);
        let edit = PaperPendingBracketEdit {
            expected: pending,
            role: PaperOrderRole::TakeProfit,
            price: Some(120.0),
        };
        let order = engine
            .snapshot
            .orders
            .iter_mut()
            .find(|order| order.id == parent)
            .unwrap();
        order.status = PaperOrderStatus::PartiallyFilled;
        order.filled_quantity = 1.0;
        assert!(matches!(
            engine.modify_pending_bracket(edit),
            Err(PaperTradingError::InvalidTransition)
        ));
        let partial = engine.snapshot().pending_brackets(account).remove(0);
        assert!(matches!(
            engine.modify_pending_bracket(PaperPendingBracketEdit {
                expected: partial,
                role: PaperOrderRole::TakeProfit,
                price: Some(120.0),
            }),
            Err(PaperTradingError::InvalidTransition)
        ));
        assert!(
            engine
                .snapshot()
                .orders
                .iter()
                .all(|order| order.status != PaperOrderStatus::AwaitingParent)
        );
    }

    #[test]
    fn pending_market_bracket_edit_requires_a_fresh_executable_quote() {
        let (mut engine, account) = engine_with_account();
        let mut closed = quote("Binance:BTCUSDT", 100.0);
        closed.is_market_open = false;
        engine.process(closed.clone()).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let edit = PaperPendingBracketEdit {
            expected: engine.snapshot().pending_brackets(account).remove(0),
            role: PaperOrderRole::TakeProfit,
            price: Some(120.0),
        };
        assert!(matches!(
            engine.modify_pending_bracket(edit.clone()),
            Err(PaperTradingError::NoMarketData)
        ));
        engine.snapshot.quotes.clear();
        assert!(matches!(
            engine.modify_pending_bracket(edit.clone()),
            Err(PaperTradingError::NoMarketData)
        ));
        closed.is_market_open = true;
        closed.timestamp = now_ms() - QUOTE_MAX_AGE_MS - 1;
        engine
            .snapshot
            .quotes
            .insert(closed.instrument_key.clone(), closed.clone());
        assert!(matches!(
            engine.modify_pending_bracket(edit.clone()),
            Err(PaperTradingError::StaleMarketData)
        ));
        closed.timestamp = now_ms();
        closed.ask = Some(f64::NAN);
        engine
            .snapshot
            .quotes
            .insert(closed.instrument_key.clone(), closed.clone());
        assert!(matches!(
            engine.modify_pending_bracket(edit.clone()),
            Err(PaperTradingError::NoMarketData)
        ));
        closed.ask = Some(100.5);
        engine
            .snapshot
            .quotes
            .insert(closed.instrument_key.clone(), closed);
        engine.modify_pending_bracket(edit).unwrap();
    }

    #[test]
    fn pending_entry_cannot_move_across_its_protection() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 140.0)).unwrap();
        let mut entry = request(account, PaperOrderType::Limit, 1.0);
        entry.take_profit = Some(120.0);
        entry.stop_loss = Some(50.0);
        let parent = engine.submit(entry).unwrap();
        let before = engine.snapshot().clone();
        assert!(matches!(
            engine.modify(
                parent,
                PaperOrderChanges {
                    limit_price: Some(130.0),
                    ..PaperOrderChanges::default()
                }
            ),
            Err(PaperTradingError::InvalidBracketSide)
        ));
        assert_eq!(engine.snapshot(), &before);
    }

    #[test]
    fn market_entry_waiting_for_the_market_keeps_its_protection() {
        let (mut engine, account) = engine_with_account();
        let mut closed = quote("Binance:BTCUSDT", 100.0);
        closed.is_market_open = false;
        engine.process(closed).unwrap();
        let parent = engine.submit(bracketed_buy(account, 1.0)).unwrap();
        assert_eq!(find(&engine, parent).status, PaperOrderStatus::Working);
        assert_eq!(
            engine
                .snapshot()
                .orders
                .iter()
                .filter(|order| {
                    order.parent_order_id == Some(parent)
                        && order.status == PaperOrderStatus::AwaitingParent
                })
                .count(),
            2
        );
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        assert_eq!(find(&engine, parent).status, PaperOrderStatus::Filled);
        assert_eq!(engine.snapshot().working_brackets(account).len(), 1);
    }

    fn working_protection(engine: &PaperTradingEngine) -> Vec<&PaperOrder> {
        engine
            .snapshot()
            .orders
            .iter()
            .filter(|order| order.role != PaperOrderRole::Entry && order.status.is_working())
            .collect()
    }

    fn filled_bracket(quantity: f64) -> (PaperTradingEngine, u64) {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine.submit(bracketed_buy(account, quantity)).unwrap();
        (engine, account)
    }

    #[test]
    fn paper_snapshot_groups_working_bracket_legs_with_their_position() {
        let (engine, account) = filled_bracket(2.0);
        let brackets = engine.snapshot().working_brackets(account);
        assert_eq!(brackets.len(), 1);
        let bracket = &brackets[0];
        assert_eq!(bracket.side, PaperPositionSide::Long);
        assert_eq!(bracket.protected_quantity, 2.0);
        let take_profit = bracket.take_profit.as_ref().unwrap();
        let stop_loss = bracket.stop_loss.as_ref().unwrap();
        assert_eq!(take_profit.price, 120.0);
        assert_eq!(stop_loss.price, 50.0);
        let take_profit_order = find(&engine, take_profit.order_id);
        let stop_loss_order = find(&engine, stop_loss.order_id);
        assert_eq!(
            take_profit_order.parent_order_id,
            stop_loss_order.parent_order_id
        );
        assert_eq!(take_profit_order.oco_group_id, stop_loss_order.oco_group_id);
    }

    #[test]
    fn paper_snapshot_keeps_independent_bracket_groups_separate() {
        let (mut engine, account) = filled_bracket(1.0);
        engine.submit(bracketed_buy(account, 1.0)).unwrap();

        let brackets = engine.snapshot().working_brackets(account);
        assert_eq!(brackets.len(), 2);
        assert_ne!(brackets[0].parent_order_id, brackets[1].parent_order_id);
        assert_ne!(brackets[0].oco_group_id, brackets[1].oco_group_id);
    }

    #[test]
    fn paper_snapshot_keeps_single_leg_brackets_editable() {
        for (take_profit, stop_loss) in [(Some(120.0), None), (None, Some(50.0))] {
            let (mut engine, account) = engine_with_account();
            engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
            let mut request = bracketed_buy(account, 1.0);
            request.take_profit = take_profit;
            request.stop_loss = stop_loss;
            engine.submit(request).unwrap();
            let bracket = engine.snapshot().working_brackets(account).remove(0);
            assert_eq!(bracket.take_profit.is_some(), take_profit.is_some());
            assert_eq!(bracket.stop_loss.is_some(), stop_loss.is_some());
        }
    }

    #[test]
    fn first_bracket_on_an_unprotected_position_uses_the_whole_remaining_quantity() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 2.0))
            .unwrap();
        let mut reduce = request(account, PaperOrderType::Market, 0.75);
        reduce.side = PaperOrderSide::Sell;
        engine.submit(reduce).unwrap();

        assert!(engine.snapshot().working_brackets(account).is_empty());
        let unprotected = engine.snapshot().unprotected_brackets(account).remove(0);
        assert!(unprotected.is_unprotected_position());
        assert_eq!(unprotected.protected_quantity, 1.25);
        assert!(unprotected.take_profit.is_none());
        assert!(unprotected.stop_loss.is_none());
        engine
            .modify_bracket(unprotected.edit(Some(125.0), Some(80.0)).unwrap())
            .unwrap();

        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_ne!(bracket.oco_group_id, UNPROTECTED_BRACKET_GROUP_ID);
        assert_eq!(bracket.protected_quantity, 1.25);
        assert_eq!(
            bracket.take_profit.as_ref().unwrap().remaining_quantity,
            1.25
        );
        assert_eq!(bracket.stop_loss.as_ref().unwrap().remaining_quantity, 1.25);
        assert!(engine.snapshot().unprotected_brackets(account).is_empty());
        assert!(engine.snapshot().integrity_issues().is_empty());
    }

    #[test]
    fn a_stale_first_bracket_proposal_cannot_create_a_second_group() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let stale = engine.snapshot().unprotected_brackets(account).remove(0);
        let edit = stale.edit(Some(125.0), Some(80.0)).unwrap();
        engine.modify_bracket(edit.clone()).unwrap();

        let before = engine.snapshot().clone();
        assert_eq!(
            engine.modify_bracket(edit),
            Err(PaperTradingError::InvalidTransition)
        );
        assert_eq!(engine.snapshot(), &before);
        assert_eq!(engine.snapshot().working_brackets(account).len(), 1);
    }

    #[test]
    fn an_existing_single_leg_group_is_not_mistaken_for_an_unprotected_position() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let mut entry = request(account, PaperOrderType::Market, 1.0);
        entry.take_profit = Some(120.0);
        engine.submit(entry).unwrap();

        assert_eq!(engine.snapshot().working_brackets(account).len(), 1);
        assert!(engine.snapshot().unprotected_brackets(account).is_empty());
    }

    #[test]
    fn a_missing_bracket_leg_can_be_added_at_the_remaining_protected_size() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let mut entry = bracketed_buy(account, 2.0);
        entry.stop_loss = None;
        engine.submit(entry).unwrap();
        let mut reduce = request(account, PaperOrderType::Market, 1.0);
        reduce.side = PaperOrderSide::Sell;
        engine.submit(reduce).unwrap();
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(bracket.protected_quantity, 1.0);
        engine
            .modify_bracket(bracket.edit(None, Some(50.0)).unwrap())
            .unwrap();
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 50.0);
        assert_eq!(bracket.stop_loss.as_ref().unwrap().remaining_quantity, 1.0);
        assert_eq!(
            bracket.take_profit.as_ref().unwrap().remaining_quantity,
            1.0
        );
    }

    #[test]
    fn a_bracket_edit_rolls_back_if_evaluation_fails_after_changing_a_leg() {
        let (mut engine, account) = filled_bracket(1.0);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        let edit = bracket.edit(Some(130.0), None).unwrap();
        engine.snapshot.accounts.clear();
        let before = engine.snapshot().clone();
        assert!(matches!(
            engine.modify_bracket(edit),
            Err(PaperTradingError::AccountNotFound)
        ));
        assert_eq!(engine.snapshot(), &before);
    }

    #[test]
    fn paper_snapshot_omits_brackets_with_a_wrong_sided_child() {
        let (mut engine, account) = filled_bracket(1.0);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        let stop_loss_id = bracket.stop_loss.unwrap().order_id;
        let stop_loss = engine
            .snapshot
            .orders
            .iter_mut()
            .find(|order| order.id == stop_loss_id)
            .unwrap();
        stop_loss.side = PaperOrderSide::Buy;

        assert!(engine.snapshot().working_brackets(account).is_empty());
    }

    #[test]
    fn bracket_edit_updates_both_legs_as_one_engine_operation() {
        let (mut engine, account) = filled_bracket(1.0);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        let events_before = engine.snapshot().order_events.len();
        engine
            .modify_bracket(bracket.edit(Some(130.0), Some(45.0)).unwrap())
            .unwrap();

        let updated = engine.snapshot().working_brackets(account).remove(0);
        let take_profit = updated.take_profit.as_ref().unwrap();
        let stop_loss = updated.stop_loss.as_ref().unwrap();
        assert_eq!(take_profit.price, 130.0);
        assert_eq!(stop_loss.price, 45.0);
        assert_eq!(take_profit.updated_at, stop_loss.updated_at);
        assert_eq!(engine.snapshot().order_events.len(), events_before + 2);
        assert!(
            engine
                .snapshot()
                .order_events
                .iter()
                .rev()
                .take(2)
                .all(|event| event.kind == PaperOrderEventKind::Modified)
        );
    }

    #[test]
    fn short_bracket_edits_keep_target_and_stop_on_their_correct_sides() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                take_profit: Some(80.0),
                stop_loss: Some(120.0),
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(bracket.side, PaperPositionSide::Short);
        assert!(bracket.estimated_pnl(80.0).unwrap() > 0.0);
        assert!(bracket.estimated_pnl(120.0).unwrap() < 0.0);

        engine
            .modify_bracket(bracket.edit(Some(75.0), Some(125.0)).unwrap())
            .unwrap();
        let updated = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(
            updated.take_profit.as_ref().map(|leg| leg.price),
            Some(75.0)
        );
        assert_eq!(updated.stop_loss.as_ref().map(|leg| leg.price), Some(125.0));
    }

    #[test]
    fn invalid_or_stale_bracket_edit_leaves_both_legs_unchanged() {
        let (mut engine, account) = filled_bracket(1.0);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        let invalid = bracket.edit(Some(130.0), Some(105.0)).unwrap();
        assert!(matches!(
            engine.modify_bracket(invalid),
            Err(PaperTradingError::InvalidBracketSide)
        ));
        assert_eq!(
            engine.snapshot().working_brackets(account)[0]
                .take_profit
                .as_ref()
                .unwrap()
                .price,
            120.0
        );

        let stale = bracket.edit(Some(130.0), Some(45.0)).unwrap();
        engine
            .modify(
                bracket.take_profit.as_ref().unwrap().order_id,
                PaperOrderChanges {
                    limit_price: Some(125.0),
                    ..PaperOrderChanges::default()
                },
            )
            .unwrap();
        assert!(matches!(
            engine.modify_bracket(stale),
            Err(PaperTradingError::InvalidTransition)
        ));
        let current = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(
            current.take_profit.as_ref().map(|leg| leg.price),
            Some(125.0)
        );
        assert_eq!(current.stop_loss.as_ref().map(|leg| leg.price), Some(50.0));
    }

    #[test]
    fn a_bracket_fill_invalidates_a_proposal_before_it_can_be_applied() {
        let (mut engine, account) = filled_bracket(1.0);
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        let proposal = bracket.edit(Some(130.0), Some(45.0)).unwrap();

        engine.process(quote("Binance:BTCUSDT", 121.0)).unwrap();

        assert!(
            engine.snapshot().working_brackets(account).is_empty(),
            "a filled OCO group must not remain editable: {:#?}",
            engine.snapshot().orders
        );
        assert_eq!(
            engine.modify_bracket(proposal),
            Err(PaperTradingError::InvalidTransition)
        );
    }

    #[test]
    fn bracket_outcome_estimate_includes_paper_slippage_and_commission() {
        let settings = PaperAccountSettings {
            commission: PaperCommissionConfiguration::FixedPerOrder { value: 2.0 },
            slippage_ticks: 2.0,
            ..PaperAccountSettings::default()
        };
        let (mut engine, account) = small_engine(100_000.0, settings);
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let mut request = bracketed_buy(account, 1.0);
        request.instrument.tick_size = 0.5;
        engine.submit(request).unwrap();
        let bracket = engine.snapshot().working_brackets(account).remove(0);
        assert_eq!(bracket.estimated_pnl(120.0), Some(13.5));
    }

    fn small_engine(balance: f64, settings: PaperAccountSettings) -> (PaperTradingEngine, u64) {
        let mut engine = PaperTradingEngine::new(PaperTradingSnapshot::default());
        let id = engine
            .create_account("Small", PaperCurrency::Usd, balance, settings)
            .unwrap();
        (engine, id)
    }

    #[test]
    fn a_modification_cannot_grow_an_order_past_the_funds() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 110.0)).unwrap();
        let id = engine
            .submit(request(account, PaperOrderType::Limit, 1.0))
            .unwrap();
        let result = engine.modify(
            id,
            PaperOrderChanges {
                quantity: Some(2_000.0),
                ..PaperOrderChanges::default()
            },
        );
        assert!(matches!(
            result,
            Err(PaperTradingError::InsufficientFunds { .. })
        ));
        assert_eq!(find(&engine, id).original_quantity, 1.0);
        assert_eq!(find(&engine, id).reserved_margin, 100.0);
        // A modification that still fits goes through, and is not charged against itself.
        engine
            .modify(
                id,
                PaperOrderChanges {
                    quantity: Some(1_000.0),
                    ..PaperOrderChanges::default()
                },
            )
            .unwrap();
        assert_eq!(find(&engine, id).reserved_margin, 100_000.0);
    }

    #[test]
    fn exits_beyond_the_position_reserve_margin_for_the_short_they_could_open() {
        let (mut engine, account) = small_engine(1_000.0, PaperAccountSettings::default());
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 5.0))
            .unwrap();
        let first = engine.submit(sell_limit(account, 5.0)).unwrap();
        assert_eq!(find(&engine, first).reserved_margin, 0.0);
        // The position is already spoken for by the first exit, so a second one opens a short.
        let second = engine.submit(sell_limit(account, 5.0));
        assert!(matches!(
            second,
            Err(PaperTradingError::InsufficientFunds { .. })
        ));
    }

    #[test]
    fn overlapping_exits_on_a_funded_account_each_reserve_what_they_could_open() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let first = engine.submit(sell_limit(account, 1.0)).unwrap();
        let second = engine.submit(sell_limit(account, 1.0)).unwrap();
        let third = engine.submit(sell_limit(account, 1.0)).unwrap();
        assert_eq!(find(&engine, first).reserved_margin, 0.0);
        assert_eq!(find(&engine, second).reserved_margin, 200.0);
        assert_eq!(find(&engine, third).reserved_margin, 200.0);
    }

    #[test]
    fn a_fill_that_gaps_past_the_reserved_price_is_refused() {
        let (mut engine, account) = small_engine(1_000.0, PaperAccountSettings::default());
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let id = engine
            .submit(PaperOrderRequest {
                stop_price: Some(101.0),
                ..request(account, PaperOrderType::Stop, 9.0)
            })
            .unwrap();
        assert_eq!(find(&engine, id).status, PaperOrderStatus::Working);

        // The stop reserved 9 x 101; the market gaps to 200.5 and the fill would cost twice that.
        engine.process(quote("Binance:BTCUSDT", 200.0)).unwrap();
        let order = find(&engine, id);
        assert_eq!(order.status, PaperOrderStatus::Rejected);
        assert!(order.rejection_reason.is_some());
        assert!(engine.snapshot().positions.is_empty());
        assert!(
            engine
                .snapshot()
                .order_events
                .iter()
                .any(|event| event.order_id == id && event.kind == PaperOrderEventKind::Rejected)
        );
    }

    #[test]
    fn commission_counts_toward_the_funds_an_opening_order_needs() {
        let settings = PaperAccountSettings {
            commission: PaperCommissionConfiguration::FixedPerOrder { value: 50.0 },
            ..PaperAccountSettings::default()
        };
        let (mut engine, account) = small_engine(1_000.0, settings);
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        // 9.9 x 100.5 = 994.95 fits 1,000 alone; with the 50 fee it does not.
        let result = engine.submit(request(account, PaperOrderType::Market, 9.9));
        assert!(matches!(
            result,
            Err(PaperTradingError::InsufficientFunds { .. })
        ));
    }

    #[test]
    fn closing_is_never_refused_for_its_commission() {
        let settings = PaperAccountSettings {
            commission: PaperCommissionConfiguration::FixedPerOrder { value: 50.0 },
            ..PaperAccountSettings::default()
        };
        let (mut engine, account) = small_engine(1_000.0, settings);
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 9.0))
            .unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                ..request(account, PaperOrderType::Market, 9.0)
            })
            .unwrap();
        assert!(engine.snapshot().positions.is_empty());
    }

    #[test]
    fn reversing_a_position_cancels_the_protection_that_would_now_add_to_it() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine.submit(bracketed_buy(account, 1.0)).unwrap();
        assert_eq!(working_protection(&engine).len(), 2);

        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                ..request(account, PaperOrderType::Market, 2.0)
            })
            .unwrap();
        assert_eq!(engine.snapshot().positions[0].signed_quantity, -1.0);
        assert!(working_protection(&engine).is_empty());
        let canceled = engine
            .snapshot()
            .order_events
            .iter()
            .filter(|event| {
                event.kind == PaperOrderEventKind::Canceled && event.message.contains("reversed")
            })
            .count();
        assert_eq!(canceled, 2, "both exits are audited");
    }

    #[test]
    fn a_take_profit_fill_audits_the_cancel_of_its_stop() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine.submit(bracketed_buy(account, 1.0)).unwrap();
        let stop = engine
            .snapshot()
            .orders
            .iter()
            .find(|order| order.role == PaperOrderRole::StopLoss)
            .unwrap()
            .id;

        engine.process(quote("Binance:BTCUSDT", 125.0)).unwrap();
        assert!(engine.snapshot().positions.is_empty());
        assert_eq!(find(&engine, stop).status, PaperOrderStatus::Canceled);
        assert!(
            engine
                .snapshot()
                .order_events
                .iter()
                .any(|event| event.order_id == stop && event.kind == PaperOrderEventKind::Canceled)
        );
    }

    #[test]
    fn a_partial_close_shrinks_protection_to_what_is_left() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine.submit(bracketed_buy(account, 2.0)).unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        let protection = working_protection(&engine);
        assert_eq!(protection.len(), 2);
        assert!(
            protection
                .iter()
                .all(|order| order.original_quantity == 1.0)
        );
    }

    #[test]
    fn entry_lineage_follows_scale_ins_partial_closes_and_reversals() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        let first = engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let second = engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let sell = |quantity| PaperOrderRequest {
            side: PaperOrderSide::Sell,
            ..request(account, PaperOrderType::Market, quantity)
        };
        engine.submit(sell(1.0)).unwrap();
        assert_eq!(
            engine.snapshot().closed_trades[0].entry_order_ids,
            Some(vec![first, second])
        );
        assert_eq!(
            engine.snapshot().positions[0].entry_order_ids,
            Some(vec![first, second])
        );
        let reversal = engine.submit(sell(2.0)).unwrap();
        assert_eq!(
            engine.snapshot().closed_trades[1].entry_order_ids,
            Some(vec![first, second])
        );
        assert_eq!(
            engine.snapshot().positions[0].entry_order_ids,
            Some(vec![reversal])
        );
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        assert_eq!(
            engine.snapshot().closed_trades[2].entry_order_ids,
            Some(vec![reversal])
        );
    }

    #[test]
    fn a_legacy_position_does_not_invent_its_entry_orders_after_a_scale_in() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        let mut old = engine.snapshot().clone();
        old.positions[0].entry_order_ids = None;
        let mut engine = PaperTradingEngine::new(old);
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        assert_eq!(engine.snapshot().positions[0].entry_order_ids, None);
        assert_eq!(engine.snapshot().closed_trades[0].entry_order_ids, None);
    }

    #[test]
    fn repeated_partial_fills_do_not_duplicate_an_entry_order() {
        let (mut engine, account) = engine_with_account();
        let id = engine
            .submit(request(account, PaperOrderType::Limit, 2.0))
            .unwrap();
        let mut order = engine
            .snapshot()
            .orders
            .iter()
            .find(|order| order.id == id)
            .unwrap()
            .clone();
        engine
            .fill(&mut order, 1.0, 100.0, PaperFillPriceSource::BidAsk)
            .unwrap();
        engine
            .fill(&mut order, 1.0, 100.0, PaperFillPriceSource::BidAsk)
            .unwrap();
        assert_eq!(
            engine.snapshot().positions[0].entry_order_ids,
            Some(vec![id])
        );
    }

    #[test]
    fn an_entry_that_only_reduces_arms_no_protection() {
        let (mut engine, account) = engine_with_account();
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(request(account, PaperOrderType::Market, 1.0))
            .unwrap();
        engine
            .submit(PaperOrderRequest {
                side: PaperOrderSide::Sell,
                take_profit: Some(90.0),
                stop_loss: Some(150.0),
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        assert!(engine.snapshot().positions.is_empty());
        assert!(working_protection(&engine).is_empty());
    }
    /// The table writes each line from its note, so the note must say what the stored English
    /// sentence says: a sentence and its note that drift apart would show two different stories.
    #[test]
    fn every_line_of_the_history_has_a_note_that_says_what_the_sentence_says() {
        let (mut engine, account) = small_engine(1_000.0, PaperAccountSettings::default());
        engine.process(quote("Binance:BTCUSDT", 100.0)).unwrap();
        engine
            .submit(PaperOrderRequest {
                take_profit: Some(120.0),
                stop_loss: Some(90.0),
                ..request(account, PaperOrderType::Market, 1.0)
            })
            .unwrap();
        let resting = engine.submit(sell_limit(account, 1.0)).unwrap();
        engine.cancel(resting).unwrap();
        // Too big for the account: refused, and the refusal is a line too.
        assert!(
            engine
                .submit(request(account, PaperOrderType::Market, 500.0))
                .is_err()
        );
        // The market takes the position out through its take-profit.
        engine.process(quote("Binance:BTCUSDT", 130.0)).unwrap();

        let snapshot = engine.snapshot();
        assert!(
            snapshot.order_events.len() >= 6,
            "the scenario writes lines"
        );
        for event in &snapshot.order_events {
            let note = event.note.as_ref().expect("every event has a note");
            assert_eq!(note.text(), event.message, "{:?}", event.kind);
        }
        for entry in &snapshot.journal {
            let note = entry.note.as_ref().expect("every journal line has a note");
            assert_eq!(note.text(), entry.message);
        }
    }

    #[test]
    fn a_line_written_before_notes_existed_shows_its_sentence() {
        let old = r#"{"id":1,"account_id":1,"timestamp":5,"message":"PAPER account created with 1000 Usd"}"#;
        let entry: PaperJournalEntry = serde_json::from_str(old).expect("old rows still read");
        assert_eq!(entry.note, None);
        assert_eq!(entry.text(), "PAPER account created with 1000 Usd");
        // A new line stores its note, and an old build skips what it does not know.
        let written = serde_json::to_value(PaperJournalEntry {
            note: Some(PaperNote::OrderAccepted),
            ..entry
        })
        .unwrap();
        assert_eq!(written["note"]["note"], "order_accepted");
    }
}
