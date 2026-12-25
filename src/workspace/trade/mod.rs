//! The tab's trading side: the order sheet beside the charts, the orders panel under them, and the
//! venue they trade on. `broker`, `paper` and `sheet` act on it; the rest of the workspace opens and
//! closes it and passes it what a chart asked for.

use crate::host::paper::PaperHost;
use crate::host::trading::TradingHub;
use crate::i18n::tr;
use crate::model::broker::venue::TradingVenue;
use crate::ui;
use crate::ui::broker::panel::BrokerPanelState;
use crate::ui::paper::panel::PaperPanel;
use crate::ui::trade::order_sheet::SheetState;
use crate::workspace::{ChartWorkspace, WorkspaceAction};
use degenview_market_core::lock::lock;
use eframe::egui;
use std::sync::{Arc, Mutex};

pub(in crate::workspace) mod broker;
pub(in crate::workspace) mod paper;
pub(in crate::workspace) mod sheet;

pub(in crate::workspace) struct TradeSide {
    /// The venues this tab can trade on, handed in by the window.
    hub: Option<Arc<TradingHub>>,
    /// The orders panel under the charts.
    panel_visible: bool,
    /// The order sheet beside the chart. Open and closed with the orders panel, and by its own ✕.
    sheet_visible: bool,
    sheet: SheetState,
    /// Retains the immutable suggestion binding while its draft is open.
    suggestion: Option<crate::trading::paper::suggestion::SuggestionTicket>,
    suggestion_entry: Option<crate::model::trade_suggestion::Suggestion>,
    suggestion_review: Option<crate::trading::paper::suggestion::SuggestionReview>,
    suggestion_sending: Option<crate::model::trade_suggestion::SignalKey>,
    suggestion_generation: u64,
    queued_suggestion: Option<crate::host::trade_suggestion::PaperCommitGuard>,
    /// Where this tab's trading happens: paper, or a connected broker with real money. Not
    /// saved: a tab always starts on paper.
    venue: TradingVenue,
    broker_panel: BrokerPanelState,
    paper_panel: PaperPanel,
    replay_profile_name: String,
    replay_profile_balance: String,
    replay_profile_edit: Option<crate::model::paper::replay::ReplayPaperProfileId>,
    replay_profile_remove: Option<crate::model::paper::replay::ReplayPaperProfileId>,
    replay_profile_error: Option<String>,
    replay_profile_currency: crate::model::paper::PaperCurrency,
    replay_profile_commission_kind: u8,
    replay_profile_commission_value: String,
    replay_profile_slippage_ticks: String,
    replay_profile_leverage: [String; 5],
    replay_run_delete_confirm: Option<crate::model::paper::replay::ReplayPaperRunId>,
    replay_history_run_id: Option<crate::model::paper::replay::ReplayPaperRunId>,
}

impl Default for TradeSide {
    fn default() -> Self {
        Self {
            hub: None,
            panel_visible: false,
            sheet_visible: false,
            sheet: SheetState::default(),
            suggestion: None,
            suggestion_entry: None,
            suggestion_review: None,
            suggestion_sending: None,
            suggestion_generation: 0,
            queued_suggestion: None,
            venue: TradingVenue::Paper,
            broker_panel: BrokerPanelState::default(),
            paper_panel: PaperPanel::default(),
            replay_profile_name: String::new(),
            replay_profile_balance: "100000".to_owned(),
            replay_profile_edit: None,
            replay_profile_remove: None,
            replay_profile_error: None,
            replay_profile_currency: crate::model::paper::PaperCurrency::Usd,
            replay_profile_commission_kind: 0,
            replay_profile_commission_value: "0".to_owned(),
            replay_profile_slippage_ticks: "0".to_owned(),
            replay_profile_leverage: std::array::from_fn(|_| "1".to_owned()),
            replay_run_delete_confirm: None,
            replay_history_run_id: None,
        }
    }
}

impl TradeSide {
    pub(in crate::workspace) fn paper_enabled(&self) -> bool {
        self.hub
            .as_ref()
            .is_some_and(|hub| hub.is_enabled(TradingVenue::Paper))
    }
    /// Gives the tab the venues it can trade on; the first hub handed in stays.
    pub(in crate::workspace) fn set_hub(&mut self, hub: &Arc<TradingHub>) {
        if self.hub.is_none() {
            self.hub = Some(Arc::clone(hub));
        }
    }

    pub(in crate::workspace) fn is_panel_open(&self) -> bool {
        self.panel_visible
    }

    #[cfg(test)]
    pub(in crate::workspace) fn is_sheet_open(&self) -> bool {
        self.sheet_visible
    }

    /// Opens the orders panel and the order sheet beside it.
    pub(in crate::workspace) fn open_panel(&mut self) {
        self.panel_visible = true;
        self.sheet_visible = true;
    }

    /// The tool rail's trading button: the orders and the order sheet open and close together.
    pub(in crate::workspace) fn toggle_panel(&mut self) {
        self.panel_visible = !self.panel_visible;
        self.sheet_visible = self.panel_visible;
        if !self.panel_visible {
            self.invalidate_suggestion();
        }
    }

    fn invalidate_suggestion(&mut self) {
        self.suggestion_generation = self.suggestion_generation.wrapping_add(1);
        self.suggestion = None;
        self.suggestion_entry = None;
        self.suggestion_review = None;
        self.queued_suggestion = None;
    }

    /// Shows what paper orders placed from a chart had to say (why they failed) in the panel.
    pub(in crate::workspace) fn report_paper_messages(&mut self, messages: &[String]) {
        self.paper_panel.report_messages(messages);
    }

    #[cfg(test)]
    pub(in crate::workspace) fn sheet(&self) -> &SheetState {
        &self.sheet
    }
}

impl ChartWorkspace {
    fn poll_suggestion_ticket_submission(&mut self) {
        let Some(key) = self.trade.suggestion_sending.clone() else {
            return;
        };
        if let Some(result) = self.poll_suggestion_paper(&key) {
            self.trade.suggestion_sending = None;
            let success = matches!(
                result,
                Ok(crate::store::trade_suggestion::PaperCommit::Linked(_)
                    | crate::store::trade_suggestion::PaperCommit::AlreadyLinked(_))
            );
            if self.trade.sheet.is_suggestion(&key) {
                self.trade.sheet.finish_suggestion_send(
                    if success {
                        crate::i18n::tr!("Order placed.")
                    } else {
                        crate::i18n::tr!("This suggestion is not available.")
                    },
                    !success,
                );
            }
        }
    }
    /// The order sheet at the right and the orders panel at the bottom, while they are open. The
    /// paper host is locked only while the paper panel draws (see `ChartWorkspace::ui`).
    pub(in crate::workspace) fn show_trade_panels(
        &mut self,
        ui: &mut egui::Ui,
        paper: &Arc<Mutex<PaperHost>>,
    ) -> Vec<WorkspaceAction> {
        let mut actions = Vec::new();
        self.poll_suggestion_ticket_submission();
        if self.trade.sheet_visible {
            let sheet_actions = egui::Panel::right(egui::Id::unique(("trade_sheet", self.id)))
                .resizable(true)
                .default_size(340.0)
                .min_size(300.0)
                .max_size(460.0)
                .frame(
                    egui::Frame::new()
                        .fill(ui::kit::window())
                        .inner_margin(egui::Margin::ZERO),
                )
                .show(ui, |ui| self.show_trade_sheet(ui))
                .inner;
            actions.extend(sheet_actions);
        }

        if self.trade.panel_visible {
            let mut panel_actions: Vec<WorkspaceAction> = Vec::new();
            let events = egui::Panel::bottom(egui::Id::unique(("paper_panel", self.id)))
                .resizable(true)
                .default_size(340.0)
                .min_size(280.0)
                .frame(egui::Frame::new().fill(ui::kit::window()))
                .show(ui, |ui| {
                    let Some((venue, bar)) = self.panel_venue(ui, &mut panel_actions) else {
                        return Vec::new();
                    };
                    let hub = self.trade.hub.clone();
                    let context = self.broker_panel_context();
                    match (venue.broker(), hub, context) {
                        (Some(_), Some(hub), Some(context)) => {
                            let Some(backend) = hub.backend(venue) else {
                                return Vec::new();
                            };
                            let stats = backend.stats();
                            crate::ui::broker::panel::ui(
                                ui,
                                &mut self.trade.broker_panel,
                                &*backend,
                                context,
                                &bar,
                                stats.as_ref(),
                            )
                        }
                        _ => {
                            let mut paper = lock(paper);
                            if let Some(run_id) = self.replay.paper_run_id() {
                                self.show_replay_paper_panel(ui, &mut paper, run_id, &bar)
                            } else {
                                let runs = paper
                                    .replay_paper()
                                    .map(|replay| replay.state().runs.clone())
                                    .unwrap_or_default();
                                if !runs.is_empty() {
                                    ui.horizontal(|ui| {
                                        egui::ComboBox::from_id_salt((
                                            "replay_paper_history",
                                            self.id,
                                        ))
                                        .selected_text(
                                            self.trade
                                                .replay_history_run_id
                                                .and_then(|id| {
                                                    runs.iter().find(|run| run.context.id == id)
                                                })
                                                .map(|run| {
                                                    format!(
                                                        "#{} · {}",
                                                        run.context.id.0, run.context.symbol
                                                    )
                                                })
                                                .unwrap_or_else(|| tr!("Paper trading").to_owned()),
                                        )
                                        .show_ui(
                                            ui,
                                            |ui| {
                                                ui.selectable_value(
                                                    &mut self.trade.replay_history_run_id,
                                                    None,
                                                    tr!("Paper trading"),
                                                );
                                                for run in &runs {
                                                    ui.selectable_value(
                                                        &mut self.trade.replay_history_run_id,
                                                        Some(run.context.id),
                                                        format!(
                                                            "#{} · {}",
                                                            run.context.id.0, run.context.symbol
                                                        ),
                                                    );
                                                }
                                            },
                                        );
                                    });
                                }
                                if let Some(run_id) = self.trade.replay_history_run_id {
                                    self.show_replay_paper_panel(ui, &mut paper, run_id, &bar)
                                } else {
                                    self.trade.paper_panel.ui(ui, &mut paper, &bar)
                                }
                            }
                        }
                    }
                })
                .inner;
            actions.extend(panel_actions);
            for event in events {
                self.apply_panel_event(event, &mut actions);
            }
        }
        actions
    }
}
