//! The Paper Trading panel under a chart window: header, notices, tables and footer over the
//! app-wide `PaperHost`, plus the account sheets. The panel keeps only presentation state; every
//! change to an account goes through the host.

use crate::host::paper::{PaperHost, PaperHostError, owner_text, replay::ReplayPaperHost};
use crate::i18n::{tr, tr_n};
use crate::model::paper;
use crate::model::paper::{
    PaperAccount, PaperClosedTrade, PaperCurrency, PaperJournalEntry, PaperOrder, PaperOrderEvent,
    PaperPosition,
};
use crate::store::sync::Elsewhere;
use crate::ui::icons::{self, Icon};
use crate::ui::kit;
use crate::ui::paper::account_sheet::{
    AccountSheetOutcome, PaperAccountSheetState, show as show_account_sheet,
};
use crate::ui::paper::header::{
    self, AccountChoice, PaperFooterAction, PaperFooterState, PaperHeaderAction, PaperHeaderInput,
    PaperHeaderState,
};
use crate::ui::paper::tables::{
    self, Context as TableContext, FooterFacts, PaperTab, PaperTableAction, PositionsInput,
    PositionsState,
};
use crate::ui::trade::panel_header::{
    self, ChipPick, Header, HeaderEvent, MoreItem, PanelEvent, VenueBar,
};
use crate::ui::trade::stats_strip;
use eframe::egui;

mod order_detail;
mod trade_detail;

#[derive(Default)]
struct TradeHover {
    candidate: Option<((u64, u64), f64)>,
    last_inside: f64,
    pinned: bool,
    dismissed: Option<(u64, u64)>,
}

impl TradeHover {
    const OPEN_DELAY: f64 = 0.4;
    const LEAVE_DELAY: f64 = 0.3;

    fn update(
        &mut self,
        now: f64,
        row: Option<(u64, u64)>,
        inside: bool,
    ) -> (Option<(u64, u64)>, bool) {
        if self.pinned {
            return (None, false);
        }
        if self.dismissed.is_some() && self.dismissed == row {
            return (None, false);
        }
        self.dismissed = None;
        if let Some(id) = row {
            self.last_inside = now;
            if self.candidate.is_none_or(|(candidate, _)| candidate != id) {
                self.candidate = Some((id, now));
            }
            if let Some((id, since)) = self.candidate
                && now - since >= Self::OPEN_DELAY
            {
                return (Some(id), false);
            }
        } else {
            self.candidate = None;
            if inside {
                self.last_inside = now;
            }
        }
        (
            None,
            !inside && row.is_none() && now - self.last_inside >= Self::LEAVE_DELAY,
        )
    }
}

pub(crate) struct JournalCaptureRequest {
    pub account_id: u64,
    pub trade_id: u64,
    pub anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    pub source: degenview_market_core::DataSource,
    pub symbol: String,
}

/// What a finished export tells the panel: the folder it wrote to, or why it did not.
type ExportOutcome = Result<Option<(std::path::PathBuf, String)>, String>;

/// What the panel lists for the selected account. Crate-visible for the host's timing test.
pub(crate) struct PanelView {
    revision: u64,
    account_id: Option<u64>,
    account: Option<PaperAccount>,
    accounts: Vec<AccountChoice>,
    positions: Vec<PaperPosition>,
    working_orders: Vec<PaperOrder>,
    pub(crate) events: Vec<PaperOrderEvent>,
    trades: Vec<PaperClosedTrade>,
    journal: Vec<PaperJournalEntry>,
}

impl PanelView {
    pub(crate) fn build(host: &PaperHost) -> Self {
        let snapshot = host.snapshot();
        let account_id = snapshot.selected_account_id;
        let mine = |owner: u64| Some(owner) == account_id;
        Self {
            revision: host.revision(),
            account_id,
            account: account_id
                .and_then(|id| snapshot.accounts.iter().find(|item| item.id == id))
                .cloned(),
            accounts: snapshot
                .accounts
                .iter()
                .map(|account| AccountChoice {
                    id: account.id,
                    name: account.name.clone(),
                })
                .collect(),
            positions: snapshot
                .positions
                .iter()
                .filter(|position| mine(position.account_id))
                .cloned()
                .collect(),
            working_orders: snapshot
                .orders
                .iter()
                .filter(|order| mine(order.account_id) && order.status.is_working())
                .cloned()
                .collect(),
            events: snapshot
                .order_events
                .iter()
                .filter(|event| mine(event.account_id))
                .cloned()
                .collect(),
            trades: snapshot
                .closed_trades
                .iter()
                .filter(|trade| mine(trade.account_id))
                .cloned()
                .collect(),
            journal: snapshot
                .journal
                .iter()
                .filter(|entry| mine(entry.account_id))
                .cloned()
                .collect(),
        }
    }
}

/// A line under the header that says what an action did (or why it did nothing), until it is
/// dismissed or, for good news and plain facts, a few seconds pass.
struct PanelNotice {
    text: String,
    is_error: bool,
    since: std::time::Instant,
}

impl PanelNotice {
    const LINGER: std::time::Duration = std::time::Duration::from_secs(8);

    fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
            since: std::time::Instant::now(),
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            ..Self::info(text)
        }
    }

    fn expired(&self) -> bool {
        !self.is_error && self.since.elapsed() >= Self::LINGER
    }
}

/// Per-chart-window presentation state over the app-wide `PaperHost`.
pub struct PaperPanel {
    header: PaperHeaderState,
    footer: PaperFooterState,
    positions: PositionsState,
    /// The working orders ticked in the table, by id.
    selected_orders: std::collections::BTreeSet<String>,
    account_sheet: Option<PaperAccountSheetState>,
    /// The account whose deletion is waiting for confirmation.
    pending_delete: Option<u64>,
    show_trading_on_charts: bool,
    notice: Option<PanelNotice>,
    /// The lists the panel shows for the selected account, rebuilt only when the host's data
    /// changed. Filtering and cloning the whole history every frame cost far more than drawing it.
    cached_view: Option<std::sync::Arc<PanelView>>,
    /// The folder dialog and the writing behind it, on a worker thread.
    export_job: Option<crate::service::work_queue::Pending<ExportOutcome>>,
    /// Set by the header menu and the footer; taken at the end of the frame.
    export_requested: bool,
    /// Profile shown by the Paper tabs while reviewing a replay run.
    replay_profile_id: Option<u64>,
    trade_detail: Option<trade_detail::TradeDetail>,
    order_detail: Option<order_detail::OrderDetail>,
    trade_preview: Option<trade_detail::TradeDetail>,
    trade_hover: TradeHover,
    journal_market: Option<(degenview_market_core::DataSource, String)>,
    journal_capture_request: Option<JournalCaptureRequest>,
}

impl Default for PaperPanel {
    fn default() -> Self {
        Self {
            header: PaperHeaderState::default(),
            footer: PaperFooterState::default(),
            positions: PositionsState::default(),
            selected_orders: std::collections::BTreeSet::new(),
            account_sheet: None,
            pending_delete: None,
            show_trading_on_charts: true,
            notice: None,
            cached_view: None,
            export_job: None,
            export_requested: false,
            replay_profile_id: None,
            trade_detail: None,
            order_detail: None,
            trade_preview: None,
            trade_hover: TradeHover::default(),
            journal_market: None,
            journal_capture_request: None,
        }
    }
}

impl PaperPanel {
    pub(crate) fn set_journal_market(
        &mut self,
        market: Option<(degenview_market_core::DataSource, String)>,
    ) {
        self.journal_market = market;
    }

    pub(crate) fn take_journal_capture_request(&mut self) -> Option<JournalCaptureRequest> {
        self.journal_capture_request.take()
    }

    pub(crate) fn begin_journal_capture(
        &mut self,
        request: &JournalCaptureRequest,
        scene: crate::service::snapshot::raster::Scene,
        ctx: &egui::Context,
    ) {
        if let Some(detail) = &mut self.trade_detail
            && detail.trade().account_id == request.account_id
            && detail.trade().id == request.trade_id
        {
            detail.begin_capture(request.anchor, scene, ctx);
        }
    }

    pub(crate) fn journal_capture_failed(
        &mut self,
        request: &JournalCaptureRequest,
        message: String,
    ) {
        if let Some(detail) = &mut self.trade_detail
            && detail.trade().account_id == request.account_id
            && detail.trade().id == request.trade_id
        {
            detail.capture_failed(message);
        }
    }
    pub(crate) fn focus_position(&mut self, selected: Option<(u64, String)>) {
        if selected.is_some() && self.positions.selected != selected {
            self.header.tab = PaperTab::Positions;
        }
        self.positions.selected = selected;
    }

    pub fn show_trading_on_charts(&self) -> bool {
        self.show_trading_on_charts
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        host: &mut PaperHost,
        bar: &VenueBar,
    ) -> Vec<PanelEvent> {
        let mut panel_actions = Vec::new();
        ui.spacing_mut().item_spacing = egui::vec2(0.0, 0.0);
        let view = self.view(host);
        let account_id = view.account_id;
        let account = view.account.as_ref();
        let currency = account.map_or(PaperCurrency::Usd, |account| account.base_currency);
        let accounts = &view.accounts;
        let positions = &view.positions;
        let working_orders = &view.working_orders;
        let events = &view.events;
        let trades = &view.trades;
        let journal = &view.journal;
        let metrics = account_id.map(|id| host.metrics(id));
        let unrealized_total = positions
            .iter()
            .map(|position| host.unrealized_pnl(position))
            .sum();

        let input = PaperHeaderInput {
            accounts,
            selected: account_id,
            currency: account.map(|account| account.base_currency),
            position_count: positions.len(),
            working_order_count: working_orders.len(),
        };
        let parts = header::header_parts(&input);
        let header_events = panel_header::show(
            ui,
            &Header {
                bar,
                chip: &parts.chip,
                tabs: &parts.tabs,
                overlay: Some(self.show_trading_on_charts),
                can_order: account.is_some(),
                more: &parts.more,
                settings_tip: tr!("Paper trading settings"),
            },
            &mut self.header.tab,
        );
        let mut header_actions = Vec::new();
        for event in header_events {
            match event {
                HeaderEvent::Panel(event) => panel_actions.push(event),
                HeaderEvent::Chip(ChipPick::Row(index)) => {
                    if let Some(choice) = accounts.get(index) {
                        header_actions.push(PaperHeaderAction::SelectAccount(choice.id));
                    }
                }
                HeaderEvent::Chip(ChipPick::Add) => {
                    header_actions.push(PaperHeaderAction::NewAccount)
                }
                HeaderEvent::ToggleOverlay => {
                    header_actions.push(PaperHeaderAction::ToggleShowOnCharts);
                }
                HeaderEvent::More(index) => {
                    header_actions.extend(parts.more_actions.get(index).cloned())
                }
            }
        }
        kit::panel_divider(ui);
        self.poll_export();
        self.show_notice(ui);
        if let Some(elsewhere) = account_id.and_then(|id| host.owned_elsewhere(id)) {
            owner_note(ui, elsewhere);
        }
        if let Some(error) = host.last_error() {
            error_banner(ui, &error.to_string());
        }

        let mut table_actions = Vec::new();
        let mut footer_actions = Vec::new();
        if self.header.tab != PaperTab::Trades
            || self.trade_preview.as_ref().is_some_and(|preview| {
                Some(preview.trade().account_id) != account_id
                    || !trades.iter().any(|trade| {
                        trade.account_id == preview.trade().account_id
                            && trade.id == preview.trade().id
                    })
            })
        {
            self.trade_preview = None;
            self.trade_hover = TradeHover::default();
        }
        if account.is_none() {
            if header::no_account_state(ui) {
                self.account_sheet = Some(PaperAccountSheetState::create());
            }
        } else {
            let strip = crate::trading::paper::stats::stats(metrics.as_ref(), currency);
            stats_strip::show(ui, Some(&strip));
            kit::panel_divider(ui);
            let context = TableContext {
                currency,
                // The offset now, as the portfolio tables use: rows from the other side of a
                // daylight-saving change show an hour off.
                utc_offset_secs: crate::service::system::timezone::local_utc_offset_secs(
                    crate::clock::now_ms(),
                ),
            };
            match self.header.tab {
                PaperTab::Positions => {
                    table_actions = tables::positions_table(
                        ui,
                        &mut self.positions,
                        &PositionsInput {
                            positions,
                            ctx: context,
                            mark: &|position| host.mark(position),
                            unrealized_pnl: &|position| host.unrealized_pnl(position),
                            return_ratio: &|position| host.return_ratio(position),
                        },
                    );
                }
                PaperTab::Orders => {
                    let rows: Vec<crate::trading::model::OrderRow> = working_orders
                        .iter()
                        .map(crate::trading::paper::backend::order_row)
                        .collect();
                    let asked = crate::ui::trade::tables::orders(
                        ui,
                        "paper-orders",
                        &rows,
                        &mut self.selected_orders,
                        false,
                        None,
                    );
                    table_actions = asked
                        .into_iter()
                        .filter_map(|action| match action {
                            crate::ui::trade::tables::OrderAction::Cancel(id) => {
                                id.parse().ok().map(PaperTableAction::CancelOrder)
                            }
                            _ => None,
                        })
                        .collect();
                }
                PaperTab::History => {
                    if let Some((account, order)) = tables::history_table(ui, events, context, true)
                    {
                        self.order_detail = Some(order_detail::OrderDetail::open(
                            host,
                            account,
                            order,
                            ui.ctx(),
                        ));
                    }
                }
                PaperTab::Trades => {
                    let wide = ui.available_width() >= 800.0;
                    if !wide {
                        if self.trade_hover.pinned && self.trade_detail.is_none() {
                            self.trade_detail = self.trade_preview.take();
                        } else {
                            self.trade_preview = None;
                        }
                        self.trade_hover = TradeHover::default();
                    }
                    let mut hovered = None;
                    let mut inside = false;
                    let selected = if wide && self.trade_preview.is_some() {
                        let height = kit::table::table_height(ui);
                        let (area, _) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width(), height),
                            egui::Sense::hover(),
                        );
                        let preview_width = 300.0_f32.min(area.width() * 0.4);
                        let table_rect = egui::Rect::from_min_max(
                            area.min,
                            egui::pos2(
                                area.right() - preview_width,
                                area.bottom() + kit::table::FOOTER_HEIGHT,
                            ),
                        );
                        let mut table_ui =
                            ui.new_child(egui::UiBuilder::new().max_rect(table_rect));
                        let selected = tables::trades_table(
                            &mut table_ui,
                            trades,
                            context,
                            true,
                            &mut hovered,
                        );
                        let preview_rect = egui::Rect::from_min_max(
                            egui::pos2(table_rect.right(), area.top()),
                            area.max,
                        );
                        let separator_rect = egui::Rect::from_min_size(
                            preview_rect.min,
                            egui::vec2(1.0, preview_rect.height()),
                        );
                        let mut separator =
                            ui.new_child(egui::UiBuilder::new().max_rect(separator_rect));
                        separator.add_sized(
                            separator_rect.size(),
                            egui::Separator::default().vertical(),
                        );
                        inside = ui.rect_contains_pointer(preview_rect);
                        let mut preview_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(preview_rect.shrink2(egui::vec2(10.0, 0.0))),
                        );
                        preview_ui.set_clip_rect(preview_rect.intersect(ui.clip_rect()));
                        if let Some(preview) = &mut self.trade_preview
                            && preview.preview(&mut preview_ui, host)
                        {
                            self.trade_detail = self.trade_preview.take();
                            self.trade_hover = TradeHover::default();
                        }
                        selected
                    } else {
                        tables::trades_table(ui, trades, context, true, &mut hovered)
                    };
                    if let Some(id) = selected {
                        if let Some(trade) = trades
                            .iter()
                            .find(|trade| (trade.account_id, trade.id) == id)
                        {
                            if wide {
                                if self.trade_preview.as_ref().is_none_or(|preview| {
                                    (preview.trade().account_id, preview.trade().id) != id
                                }) {
                                    self.trade_preview = Some(trade_detail::TradeDetail::open(
                                        host,
                                        trade.clone(),
                                        context.utc_offset_secs,
                                        ui.ctx(),
                                    ));
                                }
                                self.trade_hover.pinned = true;
                            } else {
                                self.trade_detail = Some(trade_detail::TradeDetail::open(
                                    host,
                                    trade.clone(),
                                    context.utc_offset_secs,
                                    ui.ctx(),
                                ));
                            }
                        }
                    } else if wide && self.trade_detail.is_none() {
                        let now = ui.input(|input| input.time);
                        let (open, close) = self.trade_hover.update(now, hovered, inside);
                        if let Some(id) = open
                            && self.trade_preview.as_ref().is_none_or(|preview| {
                                (preview.trade().account_id, preview.trade().id) != id
                            })
                            && let Some(trade) = trades
                                .iter()
                                .find(|trade| (trade.account_id, trade.id) == id)
                        {
                            self.trade_preview = Some(trade_detail::TradeDetail::open(
                                host,
                                trade.clone(),
                                context.utc_offset_secs,
                                ui.ctx(),
                            ));
                        } else if close {
                            self.trade_preview = None;
                        }
                        if !self.trade_hover.pinned
                            && ((hovered.is_some() && self.trade_hover.dismissed != hovered)
                                || (self.trade_preview.is_some() && !inside))
                        {
                            ui.ctx()
                                .request_repaint_after(std::time::Duration::from_millis(50));
                        }
                    }
                    if self.trade_preview.is_some()
                        && self.trade_detail.is_none()
                        && ui.input_mut(|input| {
                            input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                        })
                    {
                        let dismissed = self
                            .trade_preview
                            .as_ref()
                            .map(|detail| (detail.trade().account_id, detail.trade().id));
                        self.trade_preview = None;
                        self.trade_hover = TradeHover {
                            dismissed,
                            ..TradeHover::default()
                        };
                    }
                }
                PaperTab::Journal => tables::journal_table(ui, journal, context),
            }
            footer_actions = header::footer(
                ui,
                &mut self.footer,
                self.header.tab,
                &FooterFacts {
                    positions,
                    unrealized_total,
                    working_orders: working_orders.len(),
                    events: events.len(),
                    trades,
                    journal_entries: journal.len(),
                    currency,
                },
                self.selected_orders.len(),
            );
        }

        self.apply_header_actions(header_actions, host, account);
        table_actions.retain(|action| {
            if let PaperTableAction::EditPosition {
                account_id,
                instrument_key,
            } = action
            {
                panel_actions.push(PanelEvent::EditPaperPosition {
                    account_id: *account_id,
                    instrument_key: instrument_key.clone(),
                });
                false
            } else {
                true
            }
        });
        self.apply_table_actions(table_actions, host);
        self.apply_footer_actions(footer_actions, host, account_id);
        if std::mem::take(&mut self.export_requested) {
            self.begin_export(ui.ctx(), host, account_id);
        }
        self.show_account_sheet(ui.ctx(), host, account_id);
        self.show_delete_confirm(ui.ctx(), host);
        if self
            .order_detail
            .as_mut()
            .is_some_and(|detail| detail.show(ui.ctx()))
        {
            self.order_detail = None;
        }
        if let Some(detail) = &mut self.trade_detail {
            let instrument = &detail.trade().instrument;
            let matching = self
                .journal_market
                .as_ref()
                .is_some_and(|(source, symbol)| {
                    degenview_market_core::InstrumentId::new(*source, symbol).is_same_market(
                        &degenview_market_core::InstrumentId::new(
                            instrument.source,
                            &instrument.symbol,
                        ),
                    )
                });
            let closed = detail.show(ui.ctx(), host, matching);
            if let Some(anchor) = detail.take_capture_request() {
                let trade = detail.trade();
                self.journal_capture_request = Some(JournalCaptureRequest {
                    account_id: trade.account_id,
                    trade_id: trade.id,
                    anchor,
                    source: trade.instrument.source,
                    symbol: trade.instrument.symbol.clone(),
                });
            }
            if closed {
                self.trade_detail = None;
            }
        }
        panel_actions
    }

    /// Draws a replay ledger with the same Paper panel header, metrics, tables and footer used by
    /// the live Paper account. Selecting a profile changes only which independent replay ledger
    /// these tabs inspect.
    pub fn replay_ui(
        &mut self,
        ui: &mut egui::Ui,
        host: &mut ReplayPaperHost,
        run_id: crate::model::paper::replay::ReplayPaperRunId,
        can_order: bool,
        bar: &VenueBar,
    ) -> Vec<PanelEvent> {
        let Some(run) = host
            .state()
            .runs
            .iter()
            .find(|run| run.context.id == run_id)
            .cloned()
        else {
            ui.label(tr!("The replay paper run was not found."));
            return Vec::new();
        };
        let choices: Vec<AccountChoice> = run
            .context
            .profiles
            .iter()
            .map(|profile| AccountChoice {
                id: profile.id.0,
                name: profile.name.clone(),
            })
            .collect();
        let selected = self
            .replay_profile_id
            .filter(|id| choices.iter().any(|choice| choice.id == *id))
            .or_else(|| choices.first().map(|choice| choice.id));
        self.replay_profile_id = selected;
        let Some(profile_id) = selected else {
            ui.label(tr!(
                "Choose at least one replay paper profile for this run."
            ));
            return Vec::new();
        };
        let Some(ledger) = run
            .ledgers
            .iter()
            .find(|ledger| ledger.profile_id.0 == profile_id)
        else {
            ui.label(tr!(
                "The replay paper profile was not selected for this run."
            ));
            return Vec::new();
        };

        let snapshot = ledger.snapshot.clone();
        let account = snapshot
            .accounts
            .iter()
            .find(|account| account.id == profile_id);
        let currency = account.map_or(PaperCurrency::Usd, |account| account.base_currency);
        let account_id = Some(profile_id);
        let positions: Vec<_> = snapshot
            .positions
            .iter()
            .filter(|position| position.account_id == profile_id)
            .cloned()
            .collect();
        let working_orders: Vec<_> = snapshot
            .orders
            .iter()
            .filter(|order| order.account_id == profile_id && order.status.is_working())
            .cloned()
            .collect();
        let events: Vec<_> = snapshot
            .order_events
            .iter()
            .filter(|event| event.account_id == profile_id)
            .cloned()
            .collect();
        let trades: Vec<_> = snapshot
            .closed_trades
            .iter()
            .filter(|trade| trade.account_id == profile_id)
            .cloned()
            .collect();
        let journal: Vec<_> = snapshot
            .journal
            .iter()
            .filter(|entry| entry.account_id == profile_id)
            .cloned()
            .collect();
        let engine = crate::model::paper::engine::PaperTradingEngine::new(snapshot.clone());
        let metrics = engine.metrics(profile_id);
        let unrealized_total: f64 = positions
            .iter()
            .map(|position| engine.unrealized_pnl(position))
            .sum();
        let context = TableContext {
            currency,
            utc_offset_secs: crate::service::system::timezone::local_utc_offset_secs(
                crate::clock::now_ms(),
            ),
        };
        let input = PaperHeaderInput {
            accounts: &choices,
            selected: account_id,
            currency: Some(currency),
            position_count: positions.len(),
            working_order_count: working_orders.len(),
        };
        let mut parts = header::header_parts(&input);
        parts.chip.add = None;
        parts.more = vec![MoreItem {
            icon: Icon::ShareUp,
            label: tr!("Export Trading Data\u{2026}").to_owned(),
            danger: false,
            rule_above: false,
        }];
        parts.more_actions = vec![PaperHeaderAction::ExportData];
        let header_events = panel_header::show(
            ui,
            &Header {
                bar,
                chip: &parts.chip,
                tabs: &parts.tabs,
                overlay: Some(self.show_trading_on_charts),
                can_order: can_order && account.is_some(),
                more: &parts.more,
                settings_tip: tr!("Paper trading settings"),
            },
            &mut self.header.tab,
        );
        let mut panel_events = Vec::new();
        for event in header_events {
            match event {
                HeaderEvent::Panel(event) => panel_events.push(event),
                HeaderEvent::Chip(ChipPick::Row(index)) => {
                    self.replay_profile_id = choices.get(index).map(|choice| choice.id);
                }
                HeaderEvent::Chip(ChipPick::Add) => {}
                HeaderEvent::ToggleOverlay => {
                    self.show_trading_on_charts = !self.show_trading_on_charts;
                }
                HeaderEvent::More(0) => {
                    self.begin_export_snapshot(ui.ctx(), &snapshot, account_id);
                }
                HeaderEvent::More(_) => {}
            }
        }
        kit::panel_divider(ui);
        self.poll_export();
        self.show_notice(ui);
        let stats = crate::trading::paper::stats::stats(Some(&metrics), currency);
        stats_strip::show(ui, Some(&stats));
        kit::panel_divider(ui);

        let mut table_actions = Vec::new();
        match self.header.tab {
            PaperTab::Positions => {
                table_actions = tables::positions_table(
                    ui,
                    &mut self.positions,
                    &PositionsInput {
                        positions: &positions,
                        ctx: context,
                        mark: &|position| {
                            snapshot
                                .quotes
                                .get(&position.instrument.key)
                                .and_then(|quote| {
                                    if position.signed_quantity >= 0.0 {
                                        quote.bid.or(quote.last)
                                    } else {
                                        quote.ask.or(quote.last)
                                    }
                                })
                        },
                        unrealized_pnl: &|position| engine.unrealized_pnl(position),
                        return_ratio: &|position| {
                            let cost = position.average_entry_price
                                * position.quantity()
                                * position.instrument.point_value;
                            (cost > 0.0).then(|| engine.unrealized_pnl(position) / cost)
                        },
                    },
                );
            }
            PaperTab::Orders => {
                let rows: Vec<crate::trading::model::OrderRow> = working_orders
                    .iter()
                    .map(crate::trading::paper::backend::order_row)
                    .collect();
                table_actions = crate::ui::trade::tables::orders(
                    ui,
                    "paper-orders",
                    &rows,
                    &mut self.selected_orders,
                    false,
                    None,
                )
                .into_iter()
                .filter_map(|action| match action {
                    crate::ui::trade::tables::OrderAction::Cancel(id) => {
                        id.parse().ok().map(PaperTableAction::CancelOrder)
                    }
                    _ => None,
                })
                .collect();
            }
            PaperTab::History => {
                tables::history_table(ui, &events, context, false);
            }
            PaperTab::Trades => {
                tables::trades_table(ui, &trades, context, false, &mut None);
            }
            PaperTab::Journal => tables::journal_table(ui, &journal, context),
        }
        let footer_actions = header::footer(
            ui,
            &mut self.footer,
            self.header.tab,
            &FooterFacts {
                positions: &positions,
                unrealized_total,
                working_orders: working_orders.len(),
                events: events.len(),
                trades: &trades,
                journal_entries: journal.len(),
                currency,
            },
            self.selected_orders.len(),
        );

        for action in table_actions {
            let result = match action {
                PaperTableAction::EditPosition { .. } => continue,
                PaperTableAction::ClosePosition { instrument_key, .. } => host.close_position(
                    run_id,
                    crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                    &instrument_key,
                ),
                PaperTableAction::ReversePosition { instrument_key, .. } => host.reverse_position(
                    run_id,
                    crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                    &instrument_key,
                ),
                PaperTableAction::CancelOrder(id) => host.cancel(
                    run_id,
                    crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                    id,
                ),
            };
            if let Err(error) = result {
                self.notice = Some(PanelNotice::error(error.to_string()));
            }
        }
        for action in footer_actions {
            match action {
                PaperFooterAction::CloseAllPositions => {
                    for position in &positions {
                        if let Err(error) = host.close_position(
                            run_id,
                            crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                            &position.instrument.key,
                        ) {
                            self.notice = Some(PanelNotice::error(error.to_string()));
                        }
                    }
                }
                PaperFooterAction::CancelAllOrders => {
                    for order in &working_orders {
                        if let Err(error) = host.cancel(
                            run_id,
                            crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                            order.id,
                        ) {
                            self.notice = Some(PanelNotice::error(error.to_string()));
                        }
                    }
                }
                PaperFooterAction::CancelSelectedOrders => {
                    for id in std::mem::take(&mut self.selected_orders) {
                        if let Ok(id) = id.parse() {
                            if let Err(error) = host.cancel(
                                run_id,
                                crate::model::paper::replay::ReplayPaperProfileId(profile_id),
                                id,
                            ) {
                                self.notice = Some(PanelNotice::error(error.to_string()));
                            }
                        }
                    }
                }
                PaperFooterAction::Export => {
                    self.begin_export_snapshot(ui.ctx(), &snapshot, account_id);
                }
            }
        }
        panel_events
    }

    /// "Export Trading Data": with nothing to write, say so instead of opening a dialog; otherwise
    /// ask for a folder and write the three CSV files there, off the UI thread.
    fn begin_export(&mut self, ctx: &egui::Context, host: &PaperHost, account_id: Option<u64>) {
        self.begin_export_snapshot(ctx, host.snapshot(), account_id);
    }

    fn begin_export_snapshot(
        &mut self,
        ctx: &egui::Context,
        snapshot: &paper::PaperTradingSnapshot,
        account_id: Option<u64>,
    ) {
        if self.export_job.is_some() {
            return;
        }
        let Some(account_id) = account_id else {
            self.notice = Some(PanelNotice::info(tr!(
                "Create a paper account first; there is nothing to export yet."
            )));
            return;
        };
        let export = paper::export::export_account(snapshot, account_id);
        if export.is_empty() {
            self.notice = Some(PanelNotice::info(tr!(
                "Nothing to export yet. Orders, fills and closed trades show up here once you trade."
            )));
            return;
        }
        let dialog_title = tr!("Export");
        let job = crate::service::work_queue::SNAPSHOTS.start(Some(ctx.into()), move || {
            crate::service::system::file_dialog::choose_folder(dialog_title).and_then(|folder| {
                let Some(folder) = folder else {
                    return Ok(None);
                };
                for (name, text) in export.files() {
                    crate::service::system::file_dialog::write_text(&folder.join(name), text)?;
                }
                Ok(Some((folder, export.summary())))
            })
        });
        self.export_job = Some(job);
        self.notice = None;
    }

    fn poll_export(&mut self) {
        let Some(job) = &mut self.export_job else {
            return;
        };
        match job.poll() {
            Some(Ok(Some((folder, summary)))) => {
                let name = folder.file_name().map_or_else(
                    || folder.display().to_string(),
                    |n| n.to_string_lossy().into(),
                );
                self.notice = Some(PanelNotice::info(tr!(
                    "Exported {summary} to \u{201c}{name}\u{201d}.",
                    summary = summary,
                    name = name
                )));
                self.export_job = None;
            }
            Some(Ok(None)) => self.export_job = None,
            Some(Err(message)) => {
                self.notice = Some(PanelNotice::error(message));
                self.export_job = None;
            }
            // Still open: the job repaints when it ends.
            None if job.is_pending() => {}
            None => self.export_job = None,
        }
    }

    /// The selected account's lists, from the cache while the host's data has not changed.
    fn view(&mut self, host: &PaperHost) -> std::sync::Arc<PanelView> {
        let selected = host.snapshot().selected_account_id;
        if let Some(view) = &self.cached_view
            && view.revision == host.revision()
            && view.account_id == selected
        {
            return std::sync::Arc::clone(view);
        }
        let view = std::sync::Arc::new(PanelView::build(host));
        self.cached_view = Some(std::sync::Arc::clone(&view));
        view
    }

    /// Puts what failed in a notice that stays until dismissed. The host's own banner holds only
    /// the last error and a later success clears it, so a failure in a batch would be lost.
    fn report_failures(&mut self, host: &mut PaperHost, failures: &[PaperHostError]) {
        let Some(first) = failures.first() else {
            return;
        };
        let text = match failures.len() {
            1 => first.to_string(),
            more => tr_n!(
                more - 1,
                "{total} failed: {first} (and {count} more)",
                "{total} failed: {first} (and {count} more)",
                total = more,
                first = first
            ),
        };
        self.notice = Some(PanelNotice::error(text));
        host.clear_error();
    }

    /// Failures from actions taken on a chart, shown the next time the panel is.
    pub fn report_messages(&mut self, messages: &[String]) {
        let Some(first) = messages.first() else {
            return;
        };
        let text = match messages.len() {
            1 => first.clone(),
            more => tr_n!(
                more - 1,
                "{total} failed: {first} (and {count} more)",
                "{total} failed: {first} (and {count} more)",
                total = more,
                first = first
            ),
        };
        self.notice = Some(PanelNotice::error(text));
    }

    fn show_notice(&mut self, ui: &mut egui::Ui) {
        if self.notice.as_ref().is_some_and(PanelNotice::expired) {
            self.notice = None;
        }
        let Some(notice) = &self.notice else {
            return;
        };
        if !notice.is_error {
            ui.ctx()
                .request_repaint_after(PanelNotice::LINGER.saturating_sub(notice.since.elapsed()));
        }
        let (tint, icon) = if notice.is_error {
            (crate::ui::theme::down(), Icon::TriangleFill)
        } else {
            (crate::ui::theme::text_secondary(), Icon::InfoCircle)
        };
        let mut dismissed = false;
        egui::Frame::new()
            .fill(if notice.is_error {
                tint.gamma_multiply(0.14)
            } else {
                crate::ui::theme::quaternary(0.5)
            })
            .inner_margin(egui::Margin::symmetric(12, 7))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    icons::inline(ui, icon, 12.0, tint);
                    ui.label(crate::ui::kit::text(
                        &notice.text,
                        12.0,
                        crate::ui::kit::REGULAR,
                        if notice.is_error {
                            tint
                        } else {
                            crate::ui::theme::text_primary()
                        },
                    ));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                        dismissed = crate::ui::kit::hover_button(
                            ui,
                            rect,
                            egui::Id::unique("paper-notice-dismiss"),
                            Icon::Xmark,
                            tr!("Dismiss"),
                            true,
                            true,
                        )
                        .clicked();
                    });
                });
            });
        if dismissed {
            self.notice = None;
        }
    }

    fn apply_header_actions(
        &mut self,
        actions: Vec<PaperHeaderAction>,
        host: &mut PaperHost,
        account: Option<&crate::model::paper::PaperAccount>,
    ) {
        for action in actions {
            match action {
                PaperHeaderAction::SelectAccount(id) => {
                    if let Err(error) = host.select_account(id) {
                        self.report_failures(host, &[error]);
                    }
                }
                PaperHeaderAction::NewAccount => {
                    self.account_sheet = Some(PaperAccountSheetState::create());
                }
                PaperHeaderAction::ExportData => self.export_requested = true,
                PaperHeaderAction::ResetAccount => {
                    if let Some(account) = account {
                        self.account_sheet = Some(PaperAccountSheetState::reset(account));
                    }
                }
                PaperHeaderAction::DeleteAccount => {
                    self.pending_delete = account.map(|account| account.id);
                }
                PaperHeaderAction::ToggleShowOnCharts => {
                    self.show_trading_on_charts = !self.show_trading_on_charts;
                }
            }
        }
    }

    fn apply_table_actions(&mut self, actions: Vec<PaperTableAction>, host: &mut PaperHost) {
        let mut failures = Vec::new();
        for action in actions {
            let result = match action {
                PaperTableAction::EditPosition { .. } => continue,
                PaperTableAction::ClosePosition {
                    account_id,
                    instrument_key,
                } => host.close_position(account_id, &instrument_key).map(drop),
                PaperTableAction::ReversePosition {
                    account_id,
                    instrument_key,
                } => host.reverse_position(account_id, &instrument_key).map(drop),
                PaperTableAction::CancelOrder(id) => host.cancel(id),
            };
            failures.extend(result.err());
        }
        self.report_failures(host, &failures);
    }

    fn apply_footer_actions(
        &mut self,
        actions: Vec<PaperFooterAction>,
        host: &mut PaperHost,
        account_id: Option<u64>,
    ) {
        for action in actions {
            match (action, account_id) {
                (PaperFooterAction::CloseAllPositions, Some(id)) => {
                    let results = host.close_all_positions(id);
                    if let Some(text) = bulk_failure_text(BulkAction::ClosePositions, &results) {
                        self.notice = Some(PanelNotice::error(text));
                        host.clear_error();
                    }
                }
                (PaperFooterAction::CancelAllOrders, Some(id)) => {
                    let results = host.cancel_all_orders(id);
                    if let Some(text) = bulk_failure_text(BulkAction::CancelOrders, &results) {
                        self.notice = Some(PanelNotice::error(text));
                        host.clear_error();
                    }
                }
                (PaperFooterAction::CancelSelectedOrders, _) => {
                    let ids = std::mem::take(&mut self.selected_orders);
                    let failures: Vec<PaperHostError> = ids
                        .iter()
                        .filter_map(|id| id.parse::<u64>().ok())
                        .filter_map(|id| host.cancel(id).err())
                        .collect();
                    self.report_failures(host, &failures);
                }
                (PaperFooterAction::Export, _) => self.export_requested = true,
                _ => {}
            }
        }
    }

    fn show_account_sheet(
        &mut self,
        context: &egui::Context,
        host: &mut PaperHost,
        selected_account_id: Option<u64>,
    ) {
        let Some(sheet) = self.account_sheet.as_mut() else {
            return;
        };
        let is_reset = sheet.is_reset;
        match show_account_sheet(context, sheet) {
            Some(AccountSheetOutcome::Submit(result)) => {
                let outcome = if is_reset {
                    match selected_account_id {
                        Some(id) => {
                            host.reset_account(id, result.currency, result.balance, result.settings)
                        }
                        None => Ok(()),
                    }
                } else {
                    host.create_account(
                        &result.name,
                        result.currency,
                        result.balance,
                        result.settings,
                    )
                    .map(drop)
                };
                match outcome {
                    Ok(()) => self.account_sheet = None,
                    // Nothing was saved: the sheet stays, with what went wrong, so the user can
                    // retry or cancel instead of losing what they typed.
                    Err(error) => {
                        if let Some(sheet) = self.account_sheet.as_mut() {
                            sheet.submit_error = Some(error.to_string());
                        }
                        host.clear_error();
                    }
                }
            }
            Some(AccountSheetOutcome::Cancel) => self.account_sheet = None,
            None => {}
        }
    }

    fn show_delete_confirm(&mut self, context: &egui::Context, host: &mut PaperHost) {
        let Some(id) = self.pending_delete else {
            return;
        };
        let Some(name) = host
            .snapshot()
            .accounts
            .iter()
            .find(|account| account.id == id)
            .map(|account| account.name.clone())
        else {
            self.pending_delete = None;
            return;
        };
        match crate::ui::paper::header::delete_confirm(context, &name) {
            Some(crate::ui::kit::ConfirmOutcome::Confirmed) => {
                self.pending_delete = None;
                if let Err(error) = host.delete_account(id) {
                    self.report_failures(host, &[error]);
                }
            }
            Some(crate::ui::kit::ConfirmOutcome::Cancelled) => self.pending_delete = None,
            None => {}
        }
    }
}

fn owner_note(ui: &mut egui::Ui, elsewhere: &Elsewhere) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(12, 6))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(owner_text(elsewhere))
                    .small()
                    .color(crate::ui::theme::text_secondary()),
            );
        });
}

/// The bulk action whose failures are being reported.
#[derive(Clone, Copy)]
enum BulkAction {
    ClosePositions,
    CancelOrders,
}

/// What a bulk action did not manage, or `None` when every item went through.
fn bulk_failure_text<T>(
    action: BulkAction,
    results: &[Result<T, PaperHostError>],
) -> Option<String> {
    let failures: Vec<&PaperHostError> = results.iter().filter_map(|r| r.as_ref().err()).collect();
    let first = failures.first()?;
    let done = results.len() - failures.len();
    let total = results.len();
    let others = failures.len() - 1;
    Some(match (action, others) {
        (BulkAction::ClosePositions, 0) => tr!(
            "Closed {done} of {total} positions. {error}",
            done = done,
            total = total,
            error = first
        ),
        (BulkAction::ClosePositions, _) => tr_n!(
            others,
            "Closed {done} of {total} positions. {error} (and {count} more)",
            "Closed {done} of {total} positions. {error} (and {count} more)",
            done = done,
            total = total,
            error = first
        ),
        (BulkAction::CancelOrders, 0) => tr!(
            "Canceled {done} of {total} orders. {error}",
            done = done,
            total = total,
            error = first
        ),
        (BulkAction::CancelOrders, _) => tr_n!(
            others,
            "Canceled {done} of {total} orders. {error} (and {count} more)",
            "Canceled {done} of {total} orders. {error} (and {count} more)",
            done = done,
            total = total,
            error = first
        ),
    })
}

fn error_banner(ui: &mut egui::Ui, message: &str) {
    egui::Frame::new()
        .fill(crate::ui::theme::down().gamma_multiply(0.14))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(message)
                    .small()
                    .color(crate::ui::theme::down()),
            );
        });
}

#[cfg(test)]
mod tests;
