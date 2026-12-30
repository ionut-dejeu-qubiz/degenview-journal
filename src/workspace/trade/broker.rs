//! Live trading in a workspace: which broker a tab trades at, what each chart may do there, and what
//! the charts' live lines and pills ask for.
//!
//! The rules (which chart is a broker's market, when orders are refused and why) are pure
//! (`model::broker::chart`); this file reads the broker's snapshot and fills each chart card with what
//! it should draw, then acts on what the card reports. Nothing here places or changes an order: it
//! opens the ticket, the edit sheet or the cancel question, each of which shows what will be sent.

use crate::i18n::tr;
use std::sync::Arc;

use degenview_brokers::{Decimal, MarketRef, Side};
use eframe::egui;

use crate::model::broker::chart::Unavailable;
use crate::model::broker::prefs::BrokerPrefs;
use crate::model::broker::ticket::{self as rules};
use crate::model::broker::venue::TradingVenue;
use crate::model::chart::context::{LiveFacts, LiveOrderRequest, PaperAccess};
use crate::model::chart::kind::ChartType;
use crate::trading::backend::TradingBackend;
#[cfg(broker_brackets_api)]
use crate::trading::model::BracketLeg;
use crate::trading::model::{MarketAccess, OrderClass};
use crate::ui::broker::chart_trading::{BrokerOverlayAction, OrderLine, position_lines};
use crate::ui::broker::panel::{self, PanelContext};
use crate::ui::theme;
use crate::workspace::ChartWorkspace;
use crate::workspace::chart::Chart;
use degenview_brokers::model::ticket::TicketKind;

impl ChartWorkspace {
    pub(super) fn open_broker_position(&mut self, parent: &str) {
        self.open_linked_broker_position(parent, false);
    }

    fn open_linked_broker_position(&mut self, id: &str, child_id: bool) {
        #[cfg(not(broker_brackets_api))]
        let _ = (id, child_id);
        #[cfg(broker_brackets_api)]
        if self.trade.panel_visible
            && !self.replay_blocks_trading()
            && let Some((backend, _)) = self.active_broker()
            && let Some((chart_id, bracket)) = self.charts.iter().find_map(|chart| {
                let market = Self::broker_market(chart)?;
                let bracket =
                    backend
                        .chart_lines(&market)?
                        .brackets
                        .into_iter()
                        .find(|bracket| {
                            bracket.can_edit
                                && if child_id {
                                    bracket.order_id == id
                                } else {
                                    bracket.parent_order_id == id
                                }
                        })?;
                Some((chart.id, bracket))
            })
        {
            self.focus_broker_bracket(chart_id, &*backend, &bracket);
        }
    }

    #[cfg(broker_brackets_api)]
    fn focus_broker_bracket(
        &mut self,
        chart_id: u64,
        backend: &dyn TradingBackend,
        bracket: &crate::trading::model::ChartBracket,
    ) {
        self.focus_chart(chart_id);
        self.trade.clear_position_editor();
        self.trade.sheet_visible = false;
        self.trade.broker_position_context = self.trade_context(bracket.binding.clone());
        self.trade
            .broker_panel
            .focus_position(Some(bracket.parent_order_id.clone()));
        self.begin_broker_bracket_edit(backend, &bracket.order_id, None, None);
    }

    pub(super) fn poll_broker_trade_position(&mut self, chart_id: u64) {
        let Some((backend, _)) = self.active_broker() else {
            return;
        };
        let Some((market, order_id)) = self.broker_submission() else {
            return;
        };
        let bracket = backend.chart_lines(market).and_then(|lines| {
            lines
                .brackets
                .into_iter()
                .find(|bracket| bracket.parent_order_id == order_id && bracket.can_edit)
        });
        if let Some(bracket) = bracket {
            self.complete_broker_position_handoff();
            #[cfg(broker_brackets_api)]
            self.focus_broker_bracket(chart_id, &*backend, &bracket);
            #[cfg(not(broker_brackets_api))]
            let _ = (chart_id, bracket);
        } else if backend.orders().iter().any(|order| {
            order.id == order_id
                && !order.pending
                && !order.working
                && order.filled == Decimal::ZERO
        }) {
            self.complete_broker_position_handoff();
        }
    }

    /// The venue of the broker this tab trades at, and how the user trades there.
    fn active_broker(&self) -> Option<(Arc<dyn TradingBackend>, BrokerPrefs)> {
        let hub = self.trade.hub.as_ref()?;
        let prefs = hub.prefs(self.trade.venue)?;
        Some((hub.backend(self.trade.venue)?, prefs))
    }

    /// What the orders panel is told about the tab's broker besides the venue itself.
    pub(in crate::workspace) fn broker_panel_context(&self) -> Option<PanelContext> {
        let (_, prefs) = self.active_broker()?;
        Some(PanelContext {
            confirm_single_cancel: prefs.confirm_single_cancel,
        })
    }

    /// A replay's prices are history: no live order may be started, changed or sent from one.
    pub(in crate::workspace) fn replay_blocks_trading(&self) -> bool {
        self.replay.is_engaged()
    }

    fn broker_market(chart: &Chart) -> Option<MarketRef> {
        chart.is_market().then(|| MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        })
    }

    /// Whether a click on this chart's prices would be a market price: not on a chart type whose
    /// bars are constructed.
    fn prices_are_constructed(chart: &Chart) -> bool {
        let chart_type = chart.chart.effective_chart_type(chart.source);
        chart_type.is_synthetic() || chart_type == ChartType::HeikinAshi
    }

    /// Fills each chart card's live inputs: the header pills, the broker's bid and ask, and a line for
    /// each working order. Runs every frame; costs nothing when the tab is on paper.
    pub(in crate::workspace) fn configure_broker_cards(&mut self) {
        let Some((backend, prefs)) = self.active_broker() else {
            for chart in &mut self.charts {
                let live = &mut chart.chart.live;
                if live.show_lines
                    || live.order_entry.is_some()
                    || live.bracket_notice.is_some()
                    || !live.lines.is_empty()
                    || !live.brackets.is_empty()
                    || live.ticket_bracket_draft.is_some()
                {
                    live.show_lines = false;
                    live.order_entry = None;
                    live.bracket_notice = None;
                    live.lines.clear();
                    live.set_brackets(Vec::new());
                    live.set_ticket_bracket_draft(None);
                    live.positions.clear();
                    live.bid = None;
                    live.ask = None;
                }
            }
            return;
        };
        let show_lines = prefs.show_on_charts;
        let focused_chart = self.focused_market_chart_id();
        let broker_name = backend.info().name;
        let replay = self.replay_blocks_trading();
        let review_closed = replay && self.trade.sheet.close_review();
        if (replay && self.trade.broker_panel.close_order_entry()) || review_closed {
            self.say(
                tr!("A replay started, so the live order was closed unsent."),
                true,
            );
        }
        for chart in &mut self.charts {
            let market = Self::broker_market(chart);
            let reason = backend.chart_unavailable(market.as_ref(), replay);
            let lines = market
                .as_ref()
                .and_then(|market| backend.chart_lines(market));
            let quote = if self.trade.panel_visible {
                market.as_ref().and_then(|market| backend.quote(market))
            } else {
                None
            };
            let bracket_supported = market.as_ref().is_some_and(|market| {
                matches!(
                    backend.market(market),
                    MarketAccess::Ready(rules) if rules.caps.brackets
                )
            });
            let ticket_bracket_draft = market.as_ref().and_then(|market| {
                if replay
                    || !self.trade.panel_visible
                    || !self.trade.sheet_visible
                    || focused_chart != Some(chart.id)
                    || !bracket_supported
                {
                    return None;
                }
                let sheet_market = self
                    .trade
                    .sheet
                    .chart_bracket_draft_market(self.trade.venue)?;
                if &sheet_market != market {
                    return None;
                }
                let key = self.trade.sheet.draft.key();
                if !self
                    .trade
                    .sheet
                    .can_edit_chart_bracket_draft(market, self.trade.venue, &key)
                {
                    return None;
                }
                let rules = match backend.market(market) {
                    MarketAccess::Ready(rules) => rules,
                    MarketAccess::Unavailable(_) => return None,
                };
                if rules.caps.bracket_requires_both_legs
                    && !matches!(
                        self.trade.sheet.draft.class,
                        OrderClass::Market | OrderClass::Limit
                    )
                {
                    return None;
                }
                let binding = backend.binding();
                if binding.account.is_empty() {
                    return None;
                }
                let draft = &self.trade.sheet.draft;
                let parse = |text: &str| {
                    degenview_brokers::model::ticket::parse_decimal(text)
                        .ok()
                        .flatten()
                };
                let size = parse(&draft.size_text).filter(|size| *size > Decimal::ZERO)?;
                if (draft.spend_in_quote && size < rules.min_notional)
                    || (!draft.spend_in_quote
                        && (size < rules.min_size
                            || crate::trading::draft::floor_to_increment(
                                size,
                                rules.size_increment,
                            ) != size))
                {
                    return None;
                }
                Some(crate::trading::model::ChartTicketBracketDraft {
                    market: market.clone(),
                    venue: self.trade.venue,
                    binding,
                    draft_key: key,
                    side: draft.side,
                    size_text: draft.size_text.clone(),
                    size_base: (!draft.spend_in_quote).then_some(size),
                    reference_price: quote
                        .as_ref()
                        .and_then(|quote| match draft.side {
                            Side::Buy => quote
                                .ask
                                .filter(|price| *price > Decimal::ZERO)
                                .or_else(|| quote.last.filter(|price| *price > Decimal::ZERO)),
                            Side::Sell => quote
                                .bid
                                .filter(|price| *price > Decimal::ZERO)
                                .or_else(|| quote.last.filter(|price| *price > Decimal::ZERO)),
                        })
                        .or_else(|| {
                            chart
                                .candles
                                .last()
                                .map(|candle| candle.close)
                                .filter(|price| price.is_finite() && *price > 0.0)
                                .and_then(|price| price.to_string().parse().ok())
                        }),
                    entry: (draft.class == OrderClass::Limit)
                        .then(|| parse(&draft.price_text))
                        .flatten(),
                    take_profit: parse(&draft.take_profit_text),
                    stop_loss: parse(&draft.stop_loss_text),
                    quote_asset: rules.quote_asset.clone(),
                })
            });
            let live = &mut chart.chart.live;
            live.broker_name.clone_from(&broker_name);
            // Pills appear on the broker's own markets, greyed with the reason when orders are not
            // possible right now; a chart of anything else is left alone.
            live.order_entry = if self.trade.panel_visible {
                match reason {
                    None => Some(Ok(())),
                    Some(
                        Unavailable::NotAMarket
                        | Unavailable::OtherSource
                        | Unavailable::UnknownMarket
                        | Unavailable::ReadOnly,
                    ) => None,
                    Some(reason) => Some(Err(reason)),
                }
            } else {
                None
            };
            live.bracket_notice = (self.trade.panel_visible
                && live.order_entry.as_ref().is_some_and(Result::is_ok)
                && !bracket_supported)
                .then(|| {
                    tr!("Attached take-profit and stop-loss editing is not supported for this market.")
                        .to_owned()
                });
            let (Some(_), Some(lines)) = (market.as_ref(), lines) else {
                live.show_lines = false;
                live.bracket_notice = None;
                live.lines.clear();
                live.set_brackets(Vec::new());
                live.set_ticket_bracket_draft(None);
                live.positions.clear();
                live.bid = None;
                live.ask = None;
                continue;
            };
            live.price_increment = lines.price_increment;
            let format = |price: Decimal| {
                lines.price_increment.map_or_else(
                    || rules::display(price),
                    |increment| rules::price_at(price, increment),
                )
            };
            if live.order_entry.is_some() {
                live.bid = quote.as_ref().and_then(|q| q.bid).map(format);
                live.ask = quote.as_ref().and_then(|q| q.ask).map(format);
            } else {
                live.bid = None;
                live.ask = None;
            }
            live.show_lines = show_lines;
            live.positions = lines
                .positions
                .into_iter()
                .flat_map(position_lines)
                .collect();
            live.lines = lines
                .orders
                .into_iter()
                .filter_map(|order| {
                    let edit_hint = if replay {
                        Some(Unavailable::InReplay.text().to_owned())
                    } else {
                        order.edit_hint
                    };
                    Some(OrderLine {
                        price: order.price.to_string().parse().ok()?,
                        id: order.id,
                        side: order.side,
                        tag: order.tag.to_owned(),
                        price_text: order.price_text,
                        remaining_text: order.remaining_text,
                        tint: match order.side {
                            Side::Buy => theme::up(),
                            Side::Sell => theme::down(),
                        },
                        note: order.note,
                        can_edit: order.can_edit && !replay,
                        edit_hint,
                        can_cancel: order.can_cancel,
                    })
                })
                .collect();
            let brackets = lines
                .brackets
                .into_iter()
                .map(|mut bracket| {
                    if replay {
                        bracket.can_edit = false;
                        bracket.edit_hint = Some(Unavailable::InReplay.text().to_owned());
                    }
                    bracket
                })
                .collect();
            live.set_brackets(brackets);
            live.set_ticket_bracket_draft(ticket_bracket_draft);
        }
    }

    /// Whether the menu offers paper orders on this chart: never on a live venue's tab, which
    /// includes one that is only read and so offers no live orders either.
    pub(in crate::workspace) fn menu_paper_access(&self, chart: &Chart) -> PaperAccess {
        if matches!(self.trade.venue, TradingVenue::Broker(_)) {
            PaperAccess::Unsupported
        } else {
            Self::paper_access(chart)
        }
    }

    /// What the context menu needs to offer live orders on this chart, when a broker is active.
    pub(in crate::workspace) fn live_facts(&self, chart: &Chart) -> Option<LiveFacts> {
        let (backend, _) = self.active_broker()?;
        // Nothing is ordered through a venue that is only read, so the menu offers nothing.
        if backend.read_only() {
            return None;
        }
        let market = Self::broker_market(chart);
        let unavailable = backend.chart_unavailable(market.as_ref(), self.replay_blocks_trading());
        let rules = market
            .as_ref()
            .and_then(|market| match backend.market(market) {
                MarketAccess::Ready(rules) => Some(*rules),
                MarketAccess::Unavailable(_) => None,
            });
        let allows = |class| rules.as_ref().is_none_or(|rules| rules.caps.allows(class));
        Some(LiveFacts {
            broker_name: backend.info().name,
            unavailable,
            price_increment: rules.as_ref().map(|rules| rules.price_increment),
            market: allows(OrderClass::Market),
            limit: allows(OrderClass::Limit),
            stop_limit: allows(OrderClass::StopLimit),
            constructed: Self::prices_are_constructed(chart),
        })
    }

    /// Starts an order in the sheet for this chart's market, filled in as the menu or a pill asks.
    /// Refused, with the reason, whenever an order could not be placed from this chart.
    pub(in crate::workspace) fn open_live_ticket(
        &mut self,
        chart_index: usize,
        request: LiveOrderRequest,
    ) {
        let Some((backend, prefs)) = self.active_broker() else {
            self.say(tr!("Choose a broker in the trading panel first."), true);
            return;
        };
        let market = Self::broker_market(&self.charts[chart_index]);
        if let Some(reason) =
            backend.chart_unavailable(market.as_ref(), self.replay_blocks_trading())
        {
            self.say(reason.text(), true);
            return;
        }
        let class = match request.kind {
            TicketKind::Market => OrderClass::Market,
            TicketKind::Limit => OrderClass::Limit,
            TicketKind::StopLimit => OrderClass::StopLimit,
        };
        let chart_id = self.charts[chart_index].id;
        self.focus_chart(chart_id);
        self.start_order(request.side, Some(class), request.price);
        if request.kind == TicketKind::Market && request.side == Side::Buy {
            self.trade.sheet.draft.spend_in_quote = prefs.spend_in_quote_by_default;
        }
    }

    /// Acts on what the charts' live lines reported: ask to cancel, or open the edit sheet. Neither
    /// changes anything until the user has confirmed it there.
    pub(in crate::workspace) fn apply_broker_overlay_actions(
        &mut self,
        actions: Vec<BrokerOverlayAction>,
    ) {
        let Some((backend, prefs)) = self.active_broker() else {
            return;
        };
        for action in actions {
            match action {
                BrokerOverlayAction::Cancel(order) => {
                    self.trade.broker_panel.cancel_one(
                        backend.broker_commands(),
                        prefs.confirm_single_cancel,
                        order,
                    );
                }
                #[cfg(broker_brackets_api)]
                BrokerOverlayAction::CancelBracket {
                    id: order,
                    venue,
                    binding,
                } => {
                    if self.trade.venue != venue || backend.binding() != binding {
                        continue;
                    }
                    self.trade.broker_panel.cancel_one(
                        backend.broker_commands(),
                        prefs.confirm_single_cancel,
                        order,
                    );
                }
                BrokerOverlayAction::ProposeEdit { id: order, price } => {
                    self.begin_broker_edit(&*backend, &order, Some(price));
                }
                #[cfg(broker_brackets_api)]
                BrokerOverlayAction::ProposeBracketEdit {
                    id: order,
                    leg,
                    price,
                    venue,
                    binding,
                } => {
                    if self.trade.venue != venue || backend.binding() != binding {
                        continue;
                    }
                    self.begin_broker_bracket_edit(&*backend, &order, Some(leg), Some(price));
                }
                BrokerOverlayAction::Open(order) => self.begin_broker_edit(&*backend, &order, None),
                #[cfg(broker_brackets_api)]
                BrokerOverlayAction::OpenBracket {
                    id: order,
                    venue,
                    binding,
                } => {
                    if self.trade.venue != venue || backend.binding() != binding {
                        continue;
                    }
                    self.open_linked_broker_position(&order, true);
                }
                #[cfg(not(broker_brackets_api))]
                BrokerOverlayAction::CancelBracket { .. }
                | BrokerOverlayAction::ProposeBracketEdit { .. }
                | BrokerOverlayAction::OpenBracket { .. } => {}
                BrokerOverlayAction::UpdateDraftPrice {
                    market,
                    venue,
                    binding,
                    draft_key,
                    field,
                    price,
                } => {
                    if !self.replay_blocks_trading()
                        && self.trade.venue == venue
                        && backend.binding() == binding
                        && self.trade.sheet_visible
                        && matches!(
                            backend.market(&market),
                            MarketAccess::Ready(rules)
                                if rules.caps.brackets
                                    && (!rules.caps.bracket_requires_both_legs
                                        || matches!(
                                            self.trade.sheet.draft.class,
                                            OrderClass::Market | OrderClass::Limit
                                        ))
                        )
                        && self
                            .trade
                            .sheet
                            .can_edit_chart_bracket_draft(&market, venue, &draft_key)
                    {
                        self.trade
                            .sheet
                            .set_chart_bracket_price(field, price, &draft_key);
                    }
                }
                BrokerOverlayAction::RemoveDraft {
                    market,
                    venue,
                    binding,
                    draft_key,
                    field,
                } => {
                    let current = !self.replay_blocks_trading()
                        && self.trade.panel_visible
                        && self.trade.sheet_visible
                        && self.trade.venue == venue
                        && backend.binding() == binding
                        && matches!(
                            backend.market(&market),
                            MarketAccess::Ready(rules)
                                if rules.caps.brackets
                                    && (!rules.caps.bracket_requires_both_legs
                                        || matches!(
                                            self.trade.sheet.draft.class,
                                            OrderClass::Market | OrderClass::Limit
                                        ))
                        )
                        && self
                            .trade
                            .sheet
                            .can_edit_chart_bracket_draft(&market, venue, &draft_key);
                    if !current {
                        self.say(
                            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again."),
                            true,
                        );
                        continue;
                    }
                    match field {
                        None => {
                            self.trade.sheet_visible = false;
                            self.trade.invalidate_suggestion();
                        }
                        Some(field) => {
                            if !self
                                .trade
                                .sheet
                                .clear_chart_bracket_price(field, &draft_key)
                            {
                                self.say(
                                    tr!("The order changed while you were reviewing it. Nothing was sent. Review it again."),
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn begin_broker_edit(
        &mut self,
        backend: &dyn TradingBackend,
        order: &str,
        price: Option<Decimal>,
    ) {
        if self.replay_blocks_trading() {
            self.say(Unavailable::InReplay.text(), true);
            return;
        }
        if !self
            .trade
            .broker_panel
            .begin_edit(backend.broker_commands(), order, price)
        {
            self.say(tr!("That order is no longer working."), true);
        }
    }

    #[cfg(broker_brackets_api)]
    fn begin_broker_bracket_edit(
        &mut self,
        backend: &dyn TradingBackend,
        order: &str,
        leg: Option<BracketLeg>,
        price: Option<Decimal>,
    ) {
        if self.replay_blocks_trading() {
            self.say(Unavailable::InReplay.text(), true);
            return;
        }
        if !self
            .trade
            .broker_panel
            .begin_bracket_edit(backend.broker_commands(), order, leg, price)
        {
            self.say(tr!("That bracket is no longer working."), true);
        }
    }

    /// Draws the ticket, the edit sheet and the cancel question when the panel (which normally does)
    /// is closed, and passes on what it has to say.
    pub(in crate::workspace) fn show_broker_dialogs(&mut self, ctx: &egui::Context) {
        let Some((backend, _)) = self.active_broker() else {
            return;
        };
        if !self.trade.panel_visible && self.trade.broker_panel.has_dialog() {
            panel::dialogs_only(ctx, &mut self.trade.broker_panel, &*backend);
        }
        // The panel shows its own message; with it closed the tab's notice does.
        if !self.trade.panel_visible
            && let Some((text, error)) = self.trade.broker_panel.take_notice()
        {
            self.say(text, error);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::service::work_queue::wait_until;
    use std::sync::{Mutex, OnceLock};

    #[cfg(broker_brackets_api)]
    use degenview_brokers::AttachedBracket;
    use degenview_brokers::coinbase::fake::{CoinbaseExchange, credentials, generate_key_pem};
    use degenview_brokers::{
        BrokerId, MemorySecretStore, OrderDraft, OrderKind, ProductId, Status, TimeInForce,
    };
    use eframe::egui;

    use super::*;
    use crate::host::broker::{BrokerHost, store_journal, test_support};
    use crate::host::paper::PaperHost;
    use crate::host::trading::TradingHub;
    use crate::model::broker::venue::TradingVenue;
    use crate::workspace::test_support::empty_workspace;
    use degenview_market_core::lock::lock;
    use degenview_market_core::{DataSource, InstrumentId};

    const ID: BrokerId = BrokerId::new("coinbase");

    /// The host every test here shares, the mock exchange it talks to, and the hub over it.
    type Shared = (Arc<BrokerHost>, CoinbaseExchange, Arc<TradingHub>);

    /// One mock exchange and one host for every test here (the host is process-wide by design),
    /// so the tests take turns.
    fn shared() -> (&'static Shared, std::sync::MutexGuard<'static, ()>) {
        static HOST: OnceLock<Shared> = OnceLock::new();
        static TURN: Mutex<()> = Mutex::new(());
        let turn = lock(&TURN);
        let pair = HOST.get_or_init(|| {
            let exchange = CoinbaseExchange::start();
            let store = Arc::new(Mutex::new(crate::store::Store::open_in_memory().unwrap()));
            let env = test_support::env(&exchange);
            let host = BrokerHost::new(
                Arc::new(MemorySecretStore::new()),
                Arc::new(store_journal(store.clone())),
                Some(store.clone()),
                env,
                test_support::runtime,
            );
            host.adopt(ID, credentials(&generate_key_pem()))
                .wait()
                .unwrap();
            let paper = Arc::new(Mutex::new(PaperHost::load(store.clone())));
            let hub = TradingHub::new(host.clone(), paper, Some(store));
            (host, exchange, hub)
        });
        wait("live", || {
            pair.0
                .snapshot(ID)
                .is_some_and(|s| s.status == Status::Live)
        });
        (pair, turn)
    }

    #[track_caller]
    fn wait(what: &str, ready: impl FnMut() -> bool) {
        wait_until(&format!("timed out waiting for {what}"), ready);
    }

    fn limit(side: Side, price: &str) -> OrderDraft {
        OrderDraft {
            product: ProductId::new("BTC-USD"),
            side,
            kind: OrderKind::Limit {
                base_size: "0.001".parse().unwrap(),
                price: price.parse().unwrap(),
                tif: TimeInForce::GoodTilCancelled,
                post_only: false,
            },
            #[cfg(broker_brackets_api)]
            attached_bracket: None,
        }
    }

    /// A workspace with a broker's chart and another source's, trading at the broker.
    fn workspace(hub: &Arc<TradingHub>) -> ChartWorkspace {
        let ctx = egui::Context::default();
        let mut workspace = empty_workspace(1);
        workspace.add_chart_for(&InstrumentId::new(DataSource::Coinbase, "BTC-USD"), &ctx);
        workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
        workspace.trade.venue = TradingVenue::Broker(ID);
        workspace.trade.panel_visible = true;
        workspace.set_trading_hub(hub);
        workspace
    }

    #[test]
    fn a_tab_on_paper_draws_no_live_trading_and_a_live_tab_draws_only_its_brokers_markets() {
        let ((host, _, hub), _turn) = shared();
        let mut workspace = workspace(hub);
        workspace.trade.venue = TradingVenue::Paper;
        workspace.configure_broker_cards();
        assert!(
            workspace
                .charts
                .iter()
                .all(|c| !c.chart.live.show_lines && c.chart.live.order_entry.is_none())
        );

        workspace.trade.venue = TradingVenue::Broker(ID);
        let runtime = host.runtime(ID).unwrap();
        let placed = runtime
            .submit(
                limit(Side::Buy, "87654.32"),
                crate::host::broker::account_of(&runtime),
            )
            .wait()
            .unwrap();
        wait("the order in the snapshot", || {
            host.snapshot(ID)
                .unwrap()
                .orders
                .iter()
                .any(|v| v.order.id == placed.order_id)
        });
        workspace.configure_broker_cards();
        let coinbase = &workspace.charts[0].chart.live;
        assert_eq!(
            coinbase.order_entry,
            Some(Ok(())),
            "orders can be placed from the broker's own chart"
        );
        #[cfg(broker_brackets_api)]
        assert!(
            coinbase.bracket_notice.is_none(),
            "the selected market's explicit capability supports attached brackets"
        );
        #[cfg(not(broker_brackets_api))]
        assert!(
            coinbase
                .bracket_notice
                .as_deref()
                .is_some_and(|notice| notice.contains("not supported")),
            "the pinned broker crate does not expose bracket support"
        );
        assert!(coinbase.show_lines);
        let line = coinbase
            .lines
            .iter()
            .find(|l| l.id == placed.order_id.as_str())
            .expect("the order is a line");
        assert_eq!(line.price_text, "87,654.32");
        assert_eq!(line.remaining_text, "0.001");
        assert_eq!(line.side, Side::Buy);
        assert!(line.can_edit && line.can_cancel);
        // A chart of another source is left alone: no pills, no lines.
        let other = &workspace.charts[1].chart.live;
        assert_eq!(other.order_entry, None);
        assert!(other.lines.is_empty());
        assert!(other.brackets.is_empty());

        workspace.trade.panel_visible = false;
        workspace.configure_broker_cards();
        assert_eq!(
            workspace.charts[0].chart.live.order_entry, None,
            "chart entry controls are hidden when the Trading panel is closed"
        );
        assert!(workspace.charts[0].chart.live.bracket_notice.is_none());
    }

    #[test]
    #[cfg(broker_brackets_api)]
    fn a_filled_parent_and_linked_bracket_show_on_chart_and_drag_opens_the_review_sheet() {
        let ((host, exchange, hub), _turn) = shared();
        let runtime = host.runtime(ID).unwrap();
        let draft = OrderDraft {
            attached_bracket: Some(AttachedBracket {
                take_profit: Some("95000.00".parse().unwrap()),
                stop_loss: Some("85000.00".parse().unwrap()),
            }),
            ..limit(Side::Buy, "90000.00")
        };
        let placed = runtime
            .submit(draft, crate::host::broker::account_of(&runtime))
            .wait()
            .unwrap();
        wait("the bracketed entry order", || {
            host.snapshot(ID).is_some_and(|snapshot| {
                snapshot.orders.iter().any(|view| {
                    view.order.id == placed.order_id && view.order.attached_order_id.is_some()
                })
            })
        });
        let parent = host
            .snapshot(ID)
            .unwrap()
            .orders
            .iter()
            .find(|view| view.order.id == placed.order_id)
            .unwrap()
            .order
            .clone();
        let child_id = parent.attached_order_id.unwrap();
        let mut workspace = workspace(hub);
        workspace.configure_broker_cards();
        let entry_line = workspace.charts[0]
            .chart
            .live
            .lines
            .iter()
            .find(|line| line.id == placed.order_id.as_str())
            .expect("the pending entry remains a chart line");
        assert!(!entry_line.can_edit);
        assert!(
            entry_line
                .edit_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("attached bracket"))
        );

        exchange
            .rest
            .set_order(placed.order_id.as_str(), "FILLED", "0.001");
        wait("the filled parent and workable attached exit", || {
            host.snapshot(ID).is_some_and(|snapshot| {
                snapshot
                    .orders
                    .iter()
                    .any(|view| view.order.id == child_id && view.order.workable_size.is_some())
            })
        });

        workspace.configure_broker_cards();
        let live = &workspace.charts[0].chart.live;
        assert_eq!(live.brackets.len(), 1);
        assert_eq!(live.brackets[0].order_id, child_id.as_str());
        assert_eq!(live.brackets[0].parent_order_id, placed.order_id.as_str());
        assert_eq!(live.brackets[0].protected_size, "0.001".parse().unwrap());
        let bracket_venue = live.brackets[0].venue;
        let bracket_binding = live.brackets[0].binding.clone();
        assert!(
            live.lines.iter().all(|line| line.id != child_id.as_str()),
            "an attached OCO child is rendered as one grouped bracket, not a plain order line"
        );

        let edits_before = exchange.rest.with_state(|state| {
            state
                .requests_seen
                .iter()
                .filter(|request| request.contains("/orders/edit"))
                .count()
        });
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::ProposeBracketEdit {
            id: child_id.as_str().to_owned(),
            leg: BracketLeg::TakeProfit,
            price: "96000.00".parse().unwrap(),
            venue: bracket_venue,
            binding: bracket_binding.clone(),
        }]);
        assert!(workspace.trade.broker_panel.edit_open());
        assert_eq!(
            exchange.rest.with_state(|state| {
                state
                    .requests_seen
                    .iter()
                    .filter(|request| request.contains("/orders/edit"))
                    .count()
            }),
            edits_before,
            "a chart drag only opens the normal preview/review flow"
        );

        workspace.replay.start(1, "BTC-USD", vec![1, 2, 3], None);
        workspace.configure_broker_cards();
        let replay_bracket = &workspace.charts[0].chart.live.brackets[0];
        assert!(!replay_bracket.can_edit);
        assert!(replay_bracket.can_cancel);
        assert!(
            replay_bracket
                .edit_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("replay"))
        );
        assert!(!workspace.trade.broker_panel.edit_open());
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::ProposeBracketEdit {
            id: child_id.as_str().to_owned(),
            leg: BracketLeg::TakeProfit,
            price: "96000.00".parse().unwrap(),
            venue: bracket_venue,
            binding: bracket_binding,
        }]);
        assert!(
            !workspace.trade.broker_panel.edit_open(),
            "replay rejects opening an edit sheet for a live bracket"
        );
    }

    #[test]
    #[cfg(broker_brackets_api)]
    fn an_open_live_bracket_ticket_projects_a_draft_and_chart_drag_updates_only_the_sheet() {
        let ((_, exchange, hub), _turn) = shared();
        hub.enable(TradingVenue::Broker(ID));
        let mut workspace = workspace(hub);
        workspace.open_live_ticket(
            0,
            LiveOrderRequest {
                side: Side::Buy,
                kind: TicketKind::Limit,
                price: Some("90000.00".parse().unwrap()),
            },
        );
        workspace.charts[0].candles = vec![crate::workspace::test_support::candle(1, 90_000.0)];
        workspace.trade.sheet.draft.size_text = "0.001".to_owned();

        let ctx = egui::Context::default();
        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                workspace.show_trade_sheet(ui);
            });
            output.textures_delta.clear();
        }
        assert!(workspace.trade.sheet.draft.bracket);
        assert!(
            workspace
                .trade
                .sheet
                .chart_bracket_draft_market(TradingVenue::Broker(ID))
                .is_some()
        );
        let market = workspace
            .trade
            .sheet
            .chart_bracket_draft_market(TradingVenue::Broker(ID))
            .unwrap();
        let key = workspace.trade.sheet.draft.key();
        assert!(workspace.trade.sheet.can_edit_chart_bracket_draft(
            &market,
            TradingVenue::Broker(ID),
            &key
        ));
        let backend = hub.backend(TradingVenue::Broker(ID)).unwrap();
        let market_access = backend.market(&market);
        assert!(
            matches!(
                &market_access,
                MarketAccess::Ready(rules) if rules.caps.brackets
            ),
            "{market_access:?}"
        );
        workspace.configure_broker_cards();
        let draft = workspace.charts[0]
            .chart
            .live
            .ticket_bracket_draft
            .clone()
            .expect("the active live bracket ticket is previewed on its chart");
        assert_eq!(draft.entry, Some("90000.00".parse().unwrap()));
        assert!(draft.reference_price.is_some());
        assert_eq!(draft.take_profit, None);
        assert_eq!(draft.stop_loss, None);

        let writes_before = exchange.rest.with_state(|state| {
            state
                .requests_seen
                .iter()
                .filter(|request| request.as_str() == "POST /api/v3/brokerage/orders")
                .count()
        });
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::UpdateDraftPrice {
            market: draft.market,
            venue: draft.venue,
            binding: draft.binding,
            draft_key: draft.draft_key,
            field: crate::trading::draft::DraftField::TakeProfit,
            price: "96000.00".parse().unwrap(),
        }]);
        assert_eq!(workspace.trade.sheet.draft.take_profit_text, "96000");
        assert_eq!(
            exchange.rest.with_state(|state| {
                state
                    .requests_seen
                    .iter()
                    .filter(|request| request.as_str() == "POST /api/v3/brokerage/orders")
                    .count()
            }),
            writes_before,
            "editing the chart projection never submits the ticket"
        );
    }

    #[test]
    fn a_replay_greys_the_pills_refuses_a_ticket_and_closes_one_that_is_open() {
        let ((_, _, hub), _turn) = shared();
        let mut workspace = workspace(hub);
        workspace.configure_broker_cards();
        assert_eq!(workspace.charts[0].chart.live.order_entry, Some(Ok(())));
        let request = || LiveOrderRequest {
            side: Side::Buy,
            kind: TicketKind::Market,
            price: None,
        };
        workspace.open_live_ticket(0, request());
        assert!(
            workspace.trade.sheet_visible,
            "outside replay the order starts in the sheet"
        );
        assert_eq!(workspace.trade.sheet.draft.side, Side::Buy);
        assert_eq!(workspace.trade.sheet.draft.class, OrderClass::Market);

        workspace.replay.start(1, "BTC-USD", vec![1, 2, 3], None);
        assert!(workspace.replay.is_active());
        workspace.configure_broker_cards();
        assert_eq!(
            workspace.charts[0].chart.live.order_entry,
            Some(Err(Unavailable::InReplay)),
            "the pills stay, greyed, with the reason"
        );
        workspace.trade.sheet_visible = false;
        workspace.open_live_ticket(0, request());
        assert!(
            !workspace.trade.sheet_visible,
            "and no order can be started during one"
        );
        // Editing from a line is refused too.
        let order = OrderId::new("anything");
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::Open(
            order.as_str().to_owned(),
        )]);
        assert!(!workspace.trade.broker_panel.has_dialog());
    }

    use degenview_brokers::OrderId;

    #[test]
    fn a_line_cancelled_or_dragged_asks_first_and_the_line_stays_until_the_broker_answers() {
        let ((host, exchange, hub), _turn) = shared();
        let mut workspace = workspace(hub);
        let runtime = host.runtime(ID).unwrap();
        let placed = runtime
            .submit(
                limit(Side::Sell, "99999.00"),
                crate::host::broker::account_of(&runtime),
            )
            .wait()
            .unwrap();
        wait("the order", || {
            host.snapshot(ID)
                .unwrap()
                .orders
                .iter()
                .any(|v| v.order.id == placed.order_id)
        });
        let cancels = || {
            exchange.rest.with_state(|s| {
                s.requests_seen
                    .iter()
                    .filter(|r| r.contains("batch_cancel"))
                    .count()
            })
        };
        let edits = || {
            exchange.rest.with_state(|s| {
                s.requests_seen
                    .iter()
                    .filter(|r| r.ends_with("/orders/edit"))
                    .count()
            })
        };
        let (before_cancels, before_edits) = (cancels(), edits());

        // Dragging a line proposes: the edit sheet opens and nothing is sent.
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::ProposeEdit {
            id: placed.order_id.as_str().to_owned(),
            price: "99000.00".parse().unwrap(),
        }]);
        assert!(
            workspace.trade.broker_panel.has_dialog(),
            "the proposed change is shown for approval"
        );
        assert_eq!(
            edits(),
            before_edits,
            "nothing is changed by dropping a line"
        );
        workspace.trade.broker_panel.close_order_entry();

        // ✕ cancels (single cancels do not ask by default): the request goes out, the line stays.
        workspace.apply_broker_overlay_actions(vec![BrokerOverlayAction::Cancel(
            placed.order_id.as_str().to_owned(),
        )]);
        wait("the cancel request", || cancels() == before_cancels + 1);
        wait("the broker's answer", || {
            host.snapshot(ID).unwrap().orders.iter().any(|v| {
                v.order.id == placed.order_id
                    && v.order.status == degenview_brokers::OrderStatus::CancelQueued
            })
        });
        workspace.configure_broker_cards();
        let line = workspace.charts[0]
            .chart
            .live
            .lines
            .iter()
            .find(|l| l.id == placed.order_id.as_str())
            .expect("the line stays until the broker confirms");
        assert_eq!(line.note, Some("cancel requested"));
        assert!(
            !line.can_cancel && !line.can_edit,
            "nothing more can be asked of it"
        );
    }

    #[test]
    fn a_venue_that_only_reads_offers_neither_live_nor_paper_orders_in_the_menu() {
        let ((_, _, hub), _turn) = shared();
        let mut workspace = workspace(hub);
        workspace.trade.venue = TradingVenue::Broker(degenview_brokers::bingx::perp::ID);
        assert!(workspace.live_facts(&workspace.charts[0]).is_none());
        assert_eq!(
            workspace.menu_paper_access(&workspace.charts[0]),
            PaperAccess::Unsupported
        );
    }

    #[test]
    fn the_menu_sees_live_facts_only_on_a_live_tab() {
        let ((_, _, hub), _turn) = shared();
        let mut workspace = workspace(hub);
        workspace.trade.venue = TradingVenue::Paper;
        assert!(workspace.live_facts(&workspace.charts[0]).is_none());
        workspace.trade.venue = TradingVenue::Broker(ID);
        let facts = workspace.live_facts(&workspace.charts[0]).unwrap();
        assert_eq!(facts.broker_name, "Coinbase");
        assert_eq!(facts.unavailable, None);
        assert_eq!(facts.price_increment, Some("0.01".parse().unwrap()));
        let other = workspace.live_facts(&workspace.charts[1]).unwrap();
        assert_eq!(
            other.unavailable,
            Some(Unavailable::OtherSource),
            "never traded on a similar market"
        );
    }
}
