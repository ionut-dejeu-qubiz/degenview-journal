//! The paper account, as a trading venue.
//!
//! Reads the paper host (the engine and its store stay as they are: saves, iCloud Sync and the MCP
//! tools all go through it) and turns its `f64` state into the venue vocabulary, rounded to the
//! market's increments.

use std::sync::{Arc, Mutex, MutexGuard};

use degenview_brokers::{Decimal, MarketRef, Side};

use crate::host::paper::PaperHost;
use crate::i18n::{tr, tr_c};
use crate::model::broker::ticket::display;
use crate::model::broker::venue::TradingVenue;
use crate::model::paper::replay::{ReplayPaperProfileId, ReplayPaperRunId};
use crate::model::paper::ticket::{TicketDraft as PaperTicket, TicketField};
use crate::model::paper::{
    PaperCurrency, PaperInstrument, PaperOrder, PaperOrderRole, PaperOrderSide, PaperOrderStatus,
    PaperOrderType, PaperTimeInForce, PaperTradingSnapshot,
};
use crate::trading::backend::TradingBackend;
use crate::trading::draft::{
    CancelResult, DraftCheck, DraftField, DraftIssue, Estimate, PreviewResult, SubmitResult,
    Submitted, TradeDraft,
};
use crate::trading::model::{
    AccountStats, AccountStrip, Amount, BackendState, Binding, MarketAccess, MarketRules,
    OrderClass, OrderRow, QuoteView, RowStatus, TicketCaps, TimeInForce, Tone, Unavailable,
    UnavailableKind, VenueInfo, VenueKind,
};
use crate::trading::task::Task;
use degenview_market_core::DataSource;
use degenview_market_core::lock::lock;

#[derive(Clone)]
pub struct PaperBackend {
    host: Arc<Mutex<PaperHost>>,
    replay: Option<(ReplayPaperRunId, Vec<ReplayPaperProfileId>)>,
}

impl PaperBackend {
    pub fn new(host: Arc<Mutex<PaperHost>>) -> Self {
        Self { host, replay: None }
    }

    pub fn replay(
        host: Arc<Mutex<PaperHost>>,
        run_id: ReplayPaperRunId,
        profiles: Vec<ReplayPaperProfileId>,
    ) -> Self {
        Self {
            host,
            replay: Some((run_id, profiles)),
        }
    }

    fn host(&self) -> MutexGuard<'_, PaperHost> {
        lock(&self.host)
    }

    fn snapshot(&self, host: &PaperHost) -> Option<PaperTradingSnapshot> {
        let Some((run_id, profiles)) = &self.replay else {
            return Some(host.snapshot().clone());
        };
        let profile_id = *profiles.first()?;
        host.replay_paper()
            .ok()?
            .state()
            .runs
            .iter()
            .find(|run| run.context.id == *run_id)?
            .ledgers
            .iter()
            .find(|ledger| ledger.profile_id == profile_id)
            .map(|ledger| ledger.snapshot.clone())
    }

    fn metrics(
        &self,
        host: &PaperHost,
        snapshot: &PaperTradingSnapshot,
        account_id: u64,
    ) -> crate::model::paper::PaperAccountMetrics {
        if self.replay.is_some() {
            crate::model::paper::engine::PaperTradingEngine::new(snapshot.clone())
                .metrics(account_id)
        } else {
            host.metrics(account_id)
        }
    }

    fn ticket(
        &self,
        host: &PaperHost,
        market: &MarketRef,
        draft: &TradeDraft,
    ) -> Option<(PaperTicket, u64)> {
        if self.replay.is_none() {
            return paper_ticket(host, market, draft);
        }
        let snapshot = self.snapshot(host)?;
        let account = snapshot
            .selected_account_id
            .and_then(|id| snapshot.accounts.iter().find(|account| account.id == id))
            .or_else(|| snapshot.accounts.first())?;
        let instrument = instrument(market).ok()?;
        let mut ticket = PaperTicket::new(instrument.clone());
        ticket.leverage = account.settings.leverage.leverage(instrument.asset_class);
        ticket.commission = account.settings.commission;
        let quote = snapshot.quotes.get(&instrument.key);
        ticket.bid = quote.and_then(|quote| quote.bid);
        ticket.ask = quote.and_then(|quote| quote.ask);
        ticket.last = quote.and_then(|quote| quote.last);
        ticket.available_funds = Some(self.metrics(host, &snapshot, account.id).available_funds);
        ticket.existing_signed_quantity = snapshot
            .positions
            .iter()
            .find(|position| {
                position.account_id == account.id && position.instrument.key == instrument.key
            })
            .map_or(0.0, |position| position.signed_quantity);
        ticket.side = match draft.side {
            Side::Buy => PaperOrderSide::Buy,
            Side::Sell => PaperOrderSide::Sell,
        };
        ticket.kind = match draft.class {
            OrderClass::Market => PaperOrderType::Market,
            OrderClass::Limit => PaperOrderType::Limit,
            OrderClass::Stop => PaperOrderType::Stop,
            OrderClass::StopLimit => PaperOrderType::StopLimit,
        };
        ticket.time_in_force = match draft.tif {
            TimeInForce::Day => PaperTimeInForce::Day,
            _ => PaperTimeInForce::GoodTilCanceled,
        };
        ticket.quantity_text = draft.size_text.clone();
        ticket.limit_price_text = draft.price_text.clone();
        ticket.stop_price_text = draft.stop_text.clone();
        if draft.bracket {
            ticket.take_profit_text = draft.take_profit_text.clone();
            ticket.stop_loss_text = draft.stop_loss_text.clone();
        }
        Some((ticket, account.id))
    }
}

impl PaperBackend {
    fn submit_order(
        &self,
        market: &MarketRef,
        draft: &TradeDraft,
        binding: &Binding,
        description: Option<&str>,
        image: Option<&crate::model::paper::trade_journal::DraftImage>,
    ) -> Task<SubmitResult> {
        let mut host = self.host();
        let Some((ticket, account)) = self.ticket(&host, market, draft) else {
            return Task::ready(Err(no_account().to_owned()));
        };
        // Another paper account was chosen since the order was reviewed: not sent to that one.
        if binding.account != account.to_string() {
            return Task::ready(Err(account_changed().to_owned()));
        }
        let Some(request) = ticket.request(account) else {
            return Task::ready(Err(tr!("The order is not complete.").to_owned()));
        };
        let submitted = if let Some((run_id, profiles)) = &self.replay {
            let mut first = None;
            let mut rejection = None;
            for profile in profiles {
                match host
                    .replay_paper_mut()
                    .and_then(|replay| replay.submit(*run_id, *profile, request.clone()))
                {
                    Ok(id) => {
                        first.get_or_insert(id);
                    }
                    Err(error) => {
                        rejection.get_or_insert_with(|| error.to_string());
                    }
                };
            }
            first
                .map(|id| Submitted { id: id.to_string() })
                .ok_or_else(|| rejection.unwrap_or_else(|| no_account().to_owned()))
        } else {
            let description = description
                .filter(|text| !text.trim().is_empty())
                .map(str::to_owned);
            let result = if description.is_some() || image.is_some() {
                let change = image.map_or(
                    crate::model::paper::trade_journal::JournalImageChange::Keep,
                    |image| crate::model::paper::trade_journal::JournalImageChange::Replace {
                        png: &image.png,
                        captured_at: image.captured_at,
                    },
                );
                host.submit_with_reflection(request, description, change)
            } else {
                host.submit(request)
            };
            result
                .map(|id| Submitted { id: id.to_string() })
                .map_err(|error| error.to_string())
        };
        Task::ready(submitted)
    }
}

/// A paper figure as an exact decimal, to the eighth place (the finest increment paper uses).
fn dec(value: f64) -> Decimal {
    if !value.is_finite() {
        return Decimal::ZERO;
    }
    // `f64`'s Display never uses an exponent, and prints the shortest text that reads back as the
    // same number, so `0.1` is `0.1` and not `0.1000000000000000055…`.
    value
        .to_string()
        .parse::<Decimal>()
        .unwrap_or_default()
        .round_dp(8)
}

fn code(currency: PaperCurrency) -> &'static str {
    match currency {
        PaperCurrency::Usd => "USD",
        PaperCurrency::Eur => "EUR",
        PaperCurrency::Gbp => "GBP",
        PaperCurrency::Jpy => "JPY",
        PaperCurrency::Vnd => "VND",
        PaperCurrency::Usdt => "USDT",
        PaperCurrency::Usdc => "USDC",
    }
}

fn side(side: PaperOrderSide) -> Side {
    match side {
        PaperOrderSide::Buy => Side::Buy,
        PaperOrderSide::Sell => Side::Sell,
    }
}

fn status(status: PaperOrderStatus) -> RowStatus {
    let (label, tone) = match status {
        PaperOrderStatus::PendingSubmission => (tr_c!("order status", "Pending"), Tone::Neutral),
        PaperOrderStatus::AwaitingParent => (tr_c!("order status", "Pending"), Tone::Neutral),
        PaperOrderStatus::Working => (tr_c!("order status", "Open"), Tone::Good),
        PaperOrderStatus::PartiallyFilled => (tr_c!("order status", "Partly filled"), Tone::Good),
        PaperOrderStatus::Filled => (tr_c!("order status", "Filled"), Tone::Good),
        PaperOrderStatus::PendingCancel => (tr_c!("order status", "Cancelling"), Tone::Warning),
        PaperOrderStatus::Canceled => (tr_c!("order status", "Cancelled"), Tone::Neutral),
        PaperOrderStatus::Rejected => (tr_c!("order status", "Rejected"), Tone::Bad),
        PaperOrderStatus::Expired => (tr_c!("order status", "Expired"), Tone::Neutral),
    };
    RowStatus { label, tone }
}

fn kind_label(kind: PaperOrderType) -> &'static str {
    match kind {
        PaperOrderType::Market => tr_c!("order type", "Market"),
        PaperOrderType::Limit => tr_c!("order type", "Limit"),
        PaperOrderType::Stop => tr_c!("order type", "Stop"),
        PaperOrderType::StopLimit => tr_c!("order type", "Stop-limit"),
    }
}

pub(crate) fn order_row(order: &PaperOrder) -> OrderRow {
    let working = order.status.is_working();
    OrderRow {
        id: order.id.to_string(),
        market: order.instrument.symbol.clone(),
        name: order.instrument.written(),
        side: side(order.side),
        kind: kind_label(order.kind).to_owned(),
        market_order: order.kind == PaperOrderType::Market,
        price: order.limit_price.or(order.stop_price).map(dec),
        trigger: order.limit_price.and(order.stop_price).map(dec),
        filled: dec(order.filled_quantity),
        size: Some(dec(order.original_quantity)),
        spend: None,
        status: status(order.status),
        created_ms: Some(order.created_at),
        working,
        can_cancel: working,
        can_edit: working,
        note: order.rejection_reason.clone(),
        edit_hint: None,
        source: Some(order.instrument.source),
        tag: match order.role {
            PaperOrderRole::Entry => None,
            PaperOrderRole::TakeProfit => Some(RowStatus {
                label: order.role.badge_text(),
                tone: Tone::Good,
            }),
            PaperOrderRole::StopLoss => Some(RowStatus {
                label: order.role.badge_text(),
                tone: Tone::Bad,
            }),
        },
        unconfirmed: false,
        pending: false,
        fees: Decimal::ZERO,
    }
}

/// The market a chart shows as a paper instrument, if paper can trade it.
fn instrument(market: &MarketRef) -> Result<PaperInstrument, Unavailable> {
    let not_here = |text: &str| Unavailable {
        kind: UnavailableKind::NotThisVenue,
        text: text.to_owned(),
    };
    let source = DataSource::from_watchlist_slug(&market.source)
        .ok_or_else(|| not_here(tr!("Paper trading has no price for this chart.")))?;
    if !source.has_tradable_price_of(&market.symbol) {
        return Err(not_here(match source {
            DataSource::CryptoCap => {
                tr!("Crypto market caps have no tradable price, so paper trading skips them.")
            }
            DataSource::Custom => {
                tr!("Your own data series cannot be traded, so paper trading skips them.")
            }
            DataSource::Formula => {
                tr!("Formulas have no tradable price, so paper trading skips them.")
            }
            _ => tr!("CoinMarketCap charts have no tradable price, so paper trading skips them."),
        }));
    }
    Ok(PaperInstrument::chart(
        market.symbol.clone(),
        market.symbol.clone(),
        source,
    ))
}

/// The sheet's draft as the paper ticket reads it, with the account's figures filled in: the free
/// funds, the leverage and commission, the open position, and the market's prices.
pub(super) fn paper_ticket(
    host: &PaperHost,
    market: &MarketRef,
    draft: &TradeDraft,
) -> Option<(PaperTicket, u64)> {
    let instrument = instrument(market).ok()?;
    let snapshot = host.snapshot();
    let account = snapshot
        .selected_account_id
        .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
        .or_else(|| snapshot.accounts.first())?;
    let quote = snapshot.quotes.get(&instrument.key);
    let existing = snapshot
        .positions
        .iter()
        .find(|p| p.account_id == account.id && p.instrument.key == instrument.key)
        .map_or(0.0, |p| p.signed_quantity);
    let mut ticket = PaperTicket::new(instrument);
    ticket.leverage = account
        .settings
        .leverage
        .leverage(ticket.instrument.asset_class);
    ticket.commission = account.settings.commission;
    ticket.bid = quote.and_then(|q| q.bid);
    ticket.ask = quote.and_then(|q| q.ask);
    ticket.last = quote.and_then(|q| q.last);
    ticket.available_funds = Some(host.metrics(account.id).available_funds);
    ticket.existing_signed_quantity = existing;
    ticket.side = match draft.side {
        Side::Buy => PaperOrderSide::Buy,
        Side::Sell => PaperOrderSide::Sell,
    };
    ticket.kind = match draft.class {
        OrderClass::Market => PaperOrderType::Market,
        OrderClass::Limit => PaperOrderType::Limit,
        OrderClass::Stop => PaperOrderType::Stop,
        OrderClass::StopLimit => PaperOrderType::StopLimit,
    };
    ticket.time_in_force = match draft.tif {
        TimeInForce::Day => PaperTimeInForce::Day,
        _ => PaperTimeInForce::GoodTilCanceled,
    };
    ticket.quantity_text = draft.size_text.clone();
    ticket.limit_price_text = draft.price_text.clone();
    ticket.stop_price_text = draft.stop_text.clone();
    if draft.bracket {
        ticket.take_profit_text = draft.take_profit_text.clone();
        ticket.stop_loss_text = draft.stop_loss_text.clone();
    }
    Some((ticket, account.id))
}

fn field_of(field: TicketField) -> DraftField {
    match field {
        TicketField::Quantity => DraftField::Size,
        TicketField::LimitPrice => DraftField::Price,
        TicketField::StopPrice => DraftField::StopPrice,
        TicketField::TakeProfit => DraftField::TakeProfit,
        TicketField::StopLoss => DraftField::StopLoss,
    }
}

fn no_account() -> &'static str {
    tr!("There is no paper account yet.")
}

fn account_changed() -> &'static str {
    tr!("The account changed since the order was set up. Nothing was sent. Check the order again.")
}

impl TradingBackend for PaperBackend {
    fn info(&self) -> VenueInfo {
        VenueInfo {
            venue: TradingVenue::Paper,
            name: tr!("Paper trading").to_owned(),
            kind: VenueKind::Simulated,
            summary: tr!("Practice with pretend money. Nothing leaves this computer.").to_owned(),
            needs_no_credentials: true,
        }
    }

    fn state(&self) -> BackendState {
        let host = self.host();
        if host.load_failed() {
            return BackendState::NeedsAttention(
                tr!("The paper account could not be read from this computer's database.")
                    .to_owned(),
            );
        }
        if self
            .snapshot(&host)
            .is_none_or(|snapshot| snapshot.accounts.is_empty())
        {
            BackendState::NotConnected
        } else {
            BackendState::Ready
        }
    }

    fn account(&self) -> Option<AccountStrip> {
        let host = self.host();
        let Some(snapshot) = self.snapshot(&host) else {
            return None;
        };
        let account = snapshot
            .selected_account_id
            .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
            .or_else(|| snapshot.accounts.first())?;
        let metrics = self.metrics(&host, &snapshot, account.id);
        Some(AccountStrip {
            id: "paper".to_owned(),
            label: account.name.clone(),
            equity: Some(Amount::new(
                dec(metrics.equity),
                code(account.base_currency),
            )),
        })
    }

    fn stats(&self) -> Option<AccountStats> {
        let host = self.host();
        let Some(snapshot) = self.snapshot(&host) else {
            return None;
        };
        let account = snapshot
            .selected_account_id
            .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
            .or_else(|| snapshot.accounts.first())?;
        let metrics = self.metrics(&host, &snapshot, account.id);
        Some(super::stats::stats(Some(&metrics), account.base_currency))
    }

    fn available(&self, _market: &MarketRef, _side: Side) -> Option<Amount> {
        let host = self.host();
        let Some(snapshot) = self.snapshot(&host) else {
            return None;
        };
        let account = snapshot
            .selected_account_id
            .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
            .or_else(|| snapshot.accounts.first())?;
        let metrics = self.metrics(&host, &snapshot, account.id);
        Some(Amount::new(
            dec(metrics.available_funds),
            code(account.base_currency),
        ))
    }

    fn market(&self, market: &MarketRef) -> MarketAccess {
        let mut instrument = match instrument(market) {
            Ok(instrument) => instrument,
            Err(reason) => return MarketAccess::Unavailable(reason),
        };
        if self.state() != BackendState::Ready {
            return MarketAccess::Unavailable(Unavailable {
                kind: UnavailableKind::Waiting,
                text: no_account().to_owned(),
            });
        }
        let refused = {
            let host = self.host();
            // The sheet names a market by id alone: a DEX pair's unit is read from its name.
            host.give_name(&mut instrument);
            let Some(snapshot) = self.snapshot(&host) else {
                return MarketAccess::Unavailable(Unavailable {
                    kind: UnavailableKind::Waiting,
                    text: no_account().to_owned(),
                });
            };
            snapshot
                .selected_account_id
                .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
                .or_else(|| snapshot.accounts.first())
                .and_then(|account| account.check_currency(&instrument).err())
        };
        if let Some(error) = refused {
            return MarketAccess::Unavailable(Unavailable {
                kind: UnavailableKind::NotThisVenue,
                text: error.text(),
            });
        }
        MarketAccess::Ready(Box::new(MarketRules {
            name: instrument.display_name.clone(),
            base_asset: crate::model::paper::ticket::base_symbol(&instrument),
            quote_asset: instrument.money_currency(),
            price_unit: instrument.price_unit(),
            price_increment: dec(instrument.tick_size),
            price_precision: dec(crate::model::paper::format::price_precision(&instrument)),
            size_increment: dec(instrument.quantity_increment),
            min_size: dec(instrument.minimum_quantity),
            min_notional: Decimal::ZERO,
            caps: TicketCaps {
                order_classes: vec![
                    OrderClass::Market,
                    OrderClass::Limit,
                    OrderClass::Stop,
                    OrderClass::StopLimit,
                ],
                time_in_force: vec![TimeInForce::GoodTilCancelled, TimeInForce::Day],
                stop_limit_time_in_force: vec![TimeInForce::GoodTilCancelled, TimeInForce::Day],
                post_only: false,
                reduce_only: false,
                brackets: true,
                bracket_requires_both_legs: false,
                quote_sized_market: false,
                shorting: true,
                edit_in_place: true,
            },
        }))
    }

    fn quote(&self, market: &MarketRef) -> Option<QuoteView> {
        let instrument = instrument(market).ok()?;
        let host = self.host();
        let snapshot = self.snapshot(&host)?;
        let quote = snapshot.quotes.get(&instrument.key)?;
        Some(QuoteView {
            bid: quote.bid.map(dec),
            ask: quote.ask.map(dec),
            last: quote.last.map(dec),
        })
    }

    fn orders(&self) -> Vec<OrderRow> {
        let host = self.host();
        let Some(snapshot) = self.snapshot(&host) else {
            return Vec::new();
        };
        let Some(account) = snapshot
            .selected_account_id
            .or_else(|| snapshot.accounts.first().map(|a| a.id))
        else {
            return Vec::new();
        };
        let mut rows: Vec<OrderRow> = snapshot
            .orders
            .iter()
            .filter(|order| order.account_id == account)
            .map(order_row)
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.created_ms));
        rows
    }

    fn check(&self, market: &MarketRef, draft: &TradeDraft) -> DraftCheck {
        let missing = draft.missing();
        let host = self.host();
        let Some((ticket, _)) = self.ticket(&host, market, draft) else {
            return DraftCheck {
                issues: vec![DraftIssue::new(DraftField::Order, no_account())],
                missing,
                estimate: Estimate::default(),
            };
        };
        let mut issues: Vec<DraftIssue> = ticket
            .issues()
            .into_iter()
            .map(|(field, text)| DraftIssue::new(field_of(field), text))
            .collect();
        // The same order of fields every frame.
        issues.sort_by_key(|issue| format!("{:?}", issue.field));
        if let (Some(short), true) = (ticket.shortfall(), ticket.quantity().is_some()) {
            issues.push(DraftIssue::new(
                DraftField::Size,
                tr!(
                    "This needs {short} more than the {free} free.",
                    short = display(dec(short)),
                    free = display(dec(ticket.available_funds.unwrap_or_default()))
                ),
            ));
        }
        DraftCheck {
            issues,
            missing,
            estimate: Estimate {
                reference: ticket
                    .valuation_price()
                    .or_else(|| ticket.market_price())
                    .map(dec),
                notional: ticket.notional().map(dec),
                fee: ticket.estimated_fee().map(dec),
                margin: ticket.required_margin().map(dec),
            },
        }
    }

    fn max_size(&self, market: &MarketRef, side: Side, price: Option<Decimal>) -> Option<Decimal> {
        let host = self.host();
        let mut draft = TradeDraft::new(side);
        draft.class = OrderClass::Limit;
        if let Some(price) = price {
            draft.price_text = price.to_string();
        }
        let (mut ticket, _) = self.ticket(&host, market, &draft)?;
        if price.is_none() {
            ticket.kind = PaperOrderType::Market;
        }
        ticket.quantity_for_funds_fraction(1.0).map(dec)
    }

    fn binding(&self) -> Binding {
        let host = self.host();
        let Some(snapshot) = self.snapshot(&host) else {
            return Binding {
                account: String::new(),
                generation: 0,
            };
        };
        let account = snapshot
            .selected_account_id
            .and_then(|id| snapshot.accounts.iter().find(|a| a.id == id))
            .or_else(|| snapshot.accounts.first());
        Binding {
            account: account.map(|a| a.id.to_string()).unwrap_or_default(),
            generation: 0,
        }
    }

    fn preview(
        &self,
        market: &MarketRef,
        draft: &TradeDraft,
        binding: &Binding,
    ) -> Task<Result<PreviewResult, String>> {
        let host = self.host();
        let Some((ticket, account)) = self.ticket(&host, market, draft) else {
            return Task::ready(Err(no_account().to_owned()));
        };
        if binding.account != account.to_string() {
            return Task::ready(Err(account_changed().to_owned()));
        }
        let Some(request) = ticket.request(account) else {
            return Task::ready(Err(tr!("The order is not complete.").to_owned()));
        };
        // The engine decides on a throwaway copy: nothing is saved or recorded.
        let result = match self.replay.as_ref() {
            Some((run_id, profiles)) => {
                let result = profiles
                    .first()
                    .ok_or_else(|| tr!("There is no paper account yet.").to_owned())
                    .and_then(|profile| {
                        host.replay_paper()
                            .map_err(|error| error.to_string())?
                            .state()
                            .runs
                            .iter()
                            .find(|run| run.context.id == *run_id)
                            .and_then(|run| {
                                run.ledgers
                                    .iter()
                                    .find(|ledger| ledger.profile_id == *profile)
                            })
                            .ok_or_else(|| account_changed().to_owned())
                    })
                    .and_then(|ledger| {
                        let mut engine = crate::model::paper::engine::PaperTradingEngine::new(
                            ledger.snapshot.clone(),
                        );
                        engine.set_execution_time(Some(
                            ledger
                                .snapshot
                                .quotes
                                .values()
                                .map(|quote| quote.timestamp)
                                .max()
                                .unwrap_or_default(),
                        ));
                        engine
                            .submit(request.clone())
                            .map(|_| ())
                            .map_err(|error| error.text())
                    });
                result
            }
            None => host.check_order(request).map_err(|error| error.to_string()),
        };
        let answer = match result {
            Ok(()) => PreviewResult {
                accepted: true,
                total: ticket.notional().map(dec),
                fee: ticket.estimated_fee().map(dec),
                average_price: ticket.market_price().map(dec),
                problems: Vec::new(),
                warnings: Vec::new(),
            },
            Err(error) => PreviewResult {
                accepted: false,
                problems: vec![error],
                ..PreviewResult::default()
            },
        };
        Task::ready(Ok(answer))
    }

    fn submit(
        &self,
        market: &MarketRef,
        draft: &TradeDraft,
        binding: &Binding,
    ) -> Task<SubmitResult> {
        self.submit_order(market, draft, binding, None, None)
    }

    fn supports_order_reflections(&self) -> bool {
        self.replay.is_none()
    }

    fn submit_with_reflection(
        &self,
        market: &MarketRef,
        draft: &TradeDraft,
        binding: &Binding,
        description: &str,
        image: Option<&crate::model::paper::trade_journal::DraftImage>,
    ) -> Task<SubmitResult> {
        if self.replay.is_some() {
            return Task::ready(Err(tr!("Orders unavailable").to_owned()));
        }
        if let Some(image) = image {
            let backend = self.clone();
            let (market, draft, binding, description, image) = (
                market.clone(),
                draft.clone(),
                binding.clone(),
                description.to_owned(),
                image.clone(),
            );
            let mut pending = crate::service::work_queue::start(None, move || {
                backend
                    .submit_order(&market, &draft, &binding, Some(&description), Some(&image))
                    .poll()
                    .cloned()
                    .unwrap_or_else(|| Err(tr!("Orders unavailable").to_owned()))
            });
            Task::new(move || pending.poll_or(|| Err(tr!("Orders unavailable").to_owned())))
        } else {
            self.submit_order(market, draft, binding, Some(description), None)
        }
    }

    fn cancel(&self, order_id: &str) -> Task<CancelResult> {
        let Ok(id) = order_id.parse::<u64>() else {
            return Task::ready(Err(tr!("That is not a paper order.").to_owned()));
        };
        let mut host = self.host();
        let result = if let Some((run_id, profiles)) = &self.replay {
            profiles
                .first()
                .ok_or_else(|| no_account().to_owned())
                .and_then(|profile| {
                    host.replay_paper_mut()
                        .and_then(|replay| replay.cancel(*run_id, *profile, id))
                        .map_err(|error| error.to_string())
                })
        } else {
            host.cancel(id).map_err(|error| error.to_string())
        };
        Task::ready(result)
    }
}
