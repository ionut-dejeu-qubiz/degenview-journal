//! The order sheet beside the chart: which venue this tab trades on, what the sheet is given, and
//! what its actions do. The sheet itself is `ui::trade::order_sheet`; it knows no venue.

use degenview_brokers::{Decimal, MarketRef, Side};
use eframe::egui;

use crate::host::trading::TradingHub;
use crate::i18n::tr;
use crate::model::broker::venue::TradingVenue;
use crate::trading::model::{OrderClass, VenueInfo};
use crate::ui::trade::order_sheet::{self, MarketFace, SheetAction, SheetInput};
use crate::ui::trade::panel_header::{PanelEvent, VenueBar};
use crate::ui::trade::venue_pill::PillAction;
use crate::workspace::{ChartWorkspace, WorkspaceAction};

impl ChartWorkspace {
    pub(crate) fn stage_historical_suggestion_ticket(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        paper: &crate::host::paper::PaperHost,
    ) -> Result<(), crate::trading::paper::suggestion::SuggestionTicketError> {
        use crate::trading::paper::suggestion::SuggestionTicketError;
        if self.replay_blocks_trading()
            || !self.trade.paper_enabled()
            || paper.load_failed()
            || paper.snapshot().selected_account_id.is_none()
            || !entry.terms.prices.valid_for(entry.terms.side)
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let chart = self
            .focused_market_chart()
            .ok_or(SuggestionTicketError::ContextChanged)?;
        if degenview_market_core::InstrumentId::new(chart.source, &chart.symbol).key()
            != entry.key.run.listing
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let market = MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        };
        self.trade.capture_origin = Some((
            chart.id,
            chart.generation,
            chart.source,
            chart.symbol.clone(),
        ));
        self.trade.capture_origin_set = true;
        self.trade.invalidate_suggestion();
        self.trade.sheet.start_historical_suggestion(entry, market);
        self.trade.venue = TradingVenue::Paper;
        self.trade.open_panel();
        Ok(())
    }
    /// Validate the draft currently visible in the order sheet before showing its review.
    pub(crate) fn review_suggestion_ticket(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        paper: &crate::host::paper::PaperHost,
        now_ms: i64,
    ) -> Result<
        crate::trading::paper::suggestion::SuggestionReview,
        crate::trading::paper::suggestion::SuggestionTicketError,
    > {
        use crate::trading::paper::suggestion::{SuggestionTicketError, TicketContext};
        if !self.trade.sheet_visible
            || !self.trade.panel_visible
            || self.trade.suggestion_sending.is_some()
            || !self.suggestion_can_open_ticket(&entry.key, now_ms)
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let chart = self
            .focused_market_chart()
            .ok_or(SuggestionTicketError::ContextChanged)?;
        let chart_id = chart.id;
        let market = MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        };
        let account_id = paper
            .snapshot()
            .selected_account_id
            .ok_or(SuggestionTicketError::ContextChanged)?;
        let context = TicketContext {
            venue: self.trade.venue,
            market: &market,
            chart_id,
            account_id,
            now_ms,
        };
        let ticket = self
            .trade
            .suggestion
            .as_mut()
            .ok_or(SuggestionTicketError::ContextChanged)?;
        ticket.draft = self.trade.sheet.draft.clone();
        ticket.review(entry, &context, paper)
    }

    /// Recheck the reviewed draft and queue only the suggestion-linked Paper submission.
    pub(crate) fn submit_suggestion_ticket(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        review: &crate::trading::paper::suggestion::SuggestionReview,
        paper: &std::sync::Arc<std::sync::Mutex<crate::host::paper::PaperHost>>,
        now_ms: i64,
        notify: Option<crate::service::notify::Notify>,
    ) -> Result<(), crate::trading::paper::suggestion::SuggestionTicketError> {
        use crate::trading::paper::suggestion::{SuggestionTicketError, TicketContext};
        if !self.trade.sheet_visible
            || !self.trade.panel_visible
            || self.trade.suggestion_sending.is_some()
            || !self.suggestion_can_open_ticket(&entry.key, now_ms)
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        let chart = self
            .focused_market_chart()
            .ok_or(SuggestionTicketError::ContextChanged)?;
        let chart_id = chart.id;
        let market = MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        };
        let request = {
            let paper = degenview_market_core::lock::lock(paper);
            let account_id = paper
                .snapshot()
                .selected_account_id
                .ok_or(SuggestionTicketError::ContextChanged)?;
            let context = TicketContext {
                venue: self.trade.venue,
                market: &market,
                chart_id,
                account_id,
                now_ms,
            };
            let ticket = self
                .trade
                .suggestion
                .as_mut()
                .ok_or(SuggestionTicketError::ContextChanged)?;
            ticket.draft = self.trade.sheet.draft.clone();
            ticket.submission_request(review, entry, &context, &paper)?
        };
        let guard = crate::host::trade_suggestion::PaperCommitGuard {
            key: entry.key.clone(),
            chart_id,
            generation: self.trade.suggestion_generation,
            draft: self.trade.sheet.draft.clone(),
        };
        self.start_suggestion_paper(
            paper.clone(),
            entry.key.clone(),
            request,
            Some(guard.clone()),
            now_ms,
            notify,
        )
        .map_err(|_| SuggestionTicketError::ContextChanged)?;
        self.trade.queued_suggestion = Some(guard);
        Ok(())
    }

    /// Once the user changes the queued ticket or its context, restoring the old values must not
    /// resurrect the earlier review. Run after the sheet and chart have processed their input.
    pub(crate) fn revoke_changed_suggestion_ticket(&mut self) {
        if self
            .trade
            .queued_suggestion
            .as_ref()
            .is_some_and(|guard| !self.suggestion_ticket_matches(guard))
        {
            self.trade.invalidate_suggestion();
        }
    }

    pub(crate) fn finish_suggestion_ticket_submission(
        &mut self,
        key: &crate::model::trade_suggestion::SignalKey,
    ) {
        if self
            .trade
            .queued_suggestion
            .as_ref()
            .is_some_and(|guard| &guard.key == key)
        {
            self.trade.queued_suggestion = None;
        }
    }

    pub(crate) fn suggestion_ticket_matches(
        &self,
        guard: &crate::host::trade_suggestion::PaperCommitGuard,
    ) -> bool {
        self.trade.sheet_visible
            && self.trade.panel_visible
            && !self.replay.is_engaged()
            && self.trade.venue == TradingVenue::Paper
            && self
                .trade
                .hub
                .as_ref()
                .is_some_and(|hub| hub.is_enabled(TradingVenue::Paper))
            && self
                .focused_market_chart()
                .is_some_and(|chart| chart.id == guard.chart_id)
            && self.trade.suggestion_generation == guard.generation
            && self
                .trade
                .suggestion
                .as_ref()
                .is_some_and(|ticket| ticket.key() == &guard.key)
            && self.trade.sheet.draft == guard.draft
    }

    #[cfg(test)]
    pub(crate) fn set_suggestion_ticket_size_for_test(&mut self, size: &str) {
        self.trade.sheet.draft.size_text = size.to_owned();
    }
    #[cfg(test)]
    pub(crate) fn suggestion_ticket_draft_for_test(
        &self,
    ) -> Option<&crate::trading::draft::TradeDraft> {
        self.trade
            .suggestion
            .as_ref()
            .map(|_| &self.trade.sheet.draft)
    }
    #[cfg(test)]
    pub(crate) fn trade_panel_visibility_for_test(&self) -> (bool, bool) {
        (self.trade.is_panel_open(), self.trade.is_sheet_open())
    }
    #[cfg(test)]
    pub(crate) fn historical_draft_for_test(&self) -> Option<&crate::trading::draft::TradeDraft> {
        self.trade
            .sheet
            .permits_generic_submission()
            .then_some(&self.trade.sheet.draft)
    }
    /// Stage only a still-monitored suggestion on its focused chart and the selected Paper account.
    pub(crate) fn stage_suggestion_ticket(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        paper: &crate::host::paper::PaperHost,
        now_ms: i64,
    ) -> Result<(), crate::trading::paper::suggestion::SuggestionTicketError> {
        use crate::trading::paper::suggestion::{SuggestionTicket, SuggestionTicketError};
        if !self.suggestion_can_open_ticket(&entry.key, now_ms)
            || !self
                .trade
                .hub
                .as_ref()
                .is_some_and(|hub| hub.is_enabled(TradingVenue::Paper))
        {
            return Err(SuggestionTicketError::ContextChanged);
        }
        if paper.load_failed() {
            return Err(paper
                .last_error()
                .cloned()
                .unwrap_or(crate::host::paper::PaperHostError::StoreUnavailable)
                .into());
        }
        let account = paper
            .snapshot()
            .selected_account_id
            .ok_or(SuggestionTicketError::ContextChanged)?;
        let chart = self
            .focused_market_chart()
            .ok_or(SuggestionTicketError::ContextChanged)?;
        let market = MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        };
        let ticket = SuggestionTicket::prepare(entry, market, chart.id, account, now_ms)?;
        self.trade.invalidate_suggestion();
        self.trade.sheet.start_suggestion(&ticket);
        self.trade.suggestion = Some(ticket);
        self.trade.suggestion_entry = Some(entry.clone());
        self.trade.venue = TradingVenue::Paper;
        self.trade.open_panel();
        Ok(())
    }
    /// The venue this tab trades on: the one it chose while that is still enabled, else the one
    /// used last, else none (the sheet then offers the list to choose from).
    fn resolved_venue(&mut self, hub: &TradingHub) -> Option<TradingVenue> {
        if self.replay.paper_run_id().is_some() || self.replay.challenge_replay_active() {
            return Some(TradingVenue::Paper);
        }
        let venue = if hub.is_enabled(self.trade.venue) {
            Some(self.trade.venue)
        } else {
            hub.default_venue()
        };
        if let Some(venue) = venue {
            self.trade.venue = venue;
        }
        venue
    }

    /// Opens the sheet (and the orders under it) with an order started: its side, its type and a
    /// price where something was clicked.
    pub(in crate::workspace) fn start_order(
        &mut self,
        side: Side,
        class: Option<OrderClass>,
        price: Option<Decimal>,
    ) {
        self.trade.capture_origin = self.focused_market_chart().map(|chart| {
            (
                chart.id,
                chart.generation,
                chart.source,
                chart.symbol.clone(),
            )
        });
        self.trade.capture_origin_set = true;
        self.trade.invalidate_suggestion();
        self.trade.open_panel();
        self.trade.sheet.start(side, class, price);
    }

    pub(in crate::workspace) fn show_trade_sheet(
        &mut self,
        ui: &mut egui::Ui,
    ) -> Vec<WorkspaceAction> {
        let mut actions = Vec::new();
        let Some(hub) = self.trade.hub.clone() else {
            return actions;
        };
        let all: Vec<VenueInfo> = hub.infos();
        let enabled: Vec<VenueInfo> = all
            .iter()
            .filter(|info| hub.is_enabled(info.venue))
            .cloned()
            .collect();
        let venue = self.resolved_venue(&hub);
        let backend = venue.and_then(|venue| {
            if venue == TradingVenue::Paper {
                match self.replay.paper_run_id() {
                    Some(run_id) => hub.replay_backend(run_id),
                    None => hub.backend(venue),
                }
            } else {
                hub.backend(venue)
            }
        });
        let current = venue
            .and_then(|venue| all.iter().find(|info| info.venue == venue))
            .zip(backend.as_deref());
        let focused_origin = self.focused_market_chart().map(|chart| {
            (
                chart.id,
                chart.generation,
                chart.source,
                chart.symbol.clone(),
            )
        });
        if !self.trade.capture_origin_set {
            self.trade.capture_origin = focused_origin.clone();
            self.trade.capture_origin_set = true;
        }
        let capture_available =
            self.trade.capture_origin.is_some() && self.trade.capture_origin == focused_origin;
        if !capture_available {
            self.trade.sheet.clear_capture();
        }
        let chart = self.focused_market_chart();
        let market = chart.map(|chart| MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        });
        let face = chart.map(|chart| MarketFace {
            source: chart.source,
            name: chart.market_name(),
            last: chart.market_close(),
            change: chart.chart.visible_move(&chart.candles),
        });
        let confirm_resting = venue
            .and_then(|venue| hub.prefs(venue))
            .is_some_and(|prefs| prefs.confirm_resting_orders);
        let input = SheetInput {
            enabled: &enabled,
            all: &all,
            current,
            market,
            face,
            confirm_resting,
            capture_available,
            replay: self.replay_blocks_trading()
                && !(venue == Some(TradingVenue::Paper)
                    && (self.replay.paper_run_id().is_some()
                        || self.replay.challenge_replay_active())),
        };
        for action in order_sheet::show(ui, &mut self.trade.sheet, &input) {
            if action == SheetAction::CaptureJournal {
                if let Some((id, generation, _, _)) = &self.trade.capture_origin {
                    match self.freeze_trade_journal_scene(ui.ctx(), *id, *generation) {
                        Ok(scene) => self.trade.sheet.begin_capture(scene, ui.ctx()),
                        Err(_) => self
                            .trade
                            .sheet
                            .capture_failed(tr!("Could not draw the image.").to_owned()),
                    }
                }
                continue;
            }
            self.apply_sheet_action(&hub, &all, action, &mut actions);
        }
        actions
    }

    /// What the sheet's and the panel's venue controls ask for.
    fn apply_sheet_action(
        &mut self,
        hub: &std::sync::Arc<TradingHub>,
        all: &[VenueInfo],
        action: SheetAction,
        actions: &mut Vec<WorkspaceAction>,
    ) {
        match action {
            SheetAction::PickVenue(venue) => {
                self.trade.clear_position_editor();
                self.trade.venue = venue;
                hub.set_last_used(venue);
            }
            SheetAction::AddBroker | SheetAction::OpenSettings => {
                actions.push(WorkspaceAction::OpenBrokerSettings);
            }
            SheetAction::Connect(venue) => {
                let needs_no_key = all
                    .iter()
                    .find(|info| info.venue == venue)
                    .is_some_and(|info| info.needs_no_credentials);
                if needs_no_key {
                    hub.enable(venue);
                    self.trade.venue = venue;
                    hub.set_last_used(venue);
                } else {
                    actions.push(WorkspaceAction::OpenBrokerSettings);
                }
            }
            SheetAction::Close => {
                self.trade.sheet_visible = false;
                self.trade.capture_origin = None;
                self.trade.capture_origin_set = false;
                self.trade.sheet.clear_capture();
                self.trade.submission = None;
                self.trade.invalidate_suggestion();
            }
            SheetAction::SubmissionStarted(binding) => self.track_trade_submission(binding),
            SheetAction::CaptureJournal => {
                unreachable!("capture requests are handled by the sheet")
            }
            SheetAction::SubmissionFinished(order_id) => self.finish_trade_submission(order_id),
            SheetAction::ReviewSuggestion => {
                let entry = self.trade.suggestion_entry.clone();
                let paper = hub.paper_host().clone();
                let review = entry.as_ref().and_then(|entry| {
                    let paper = paper.try_lock().ok()?;
                    self.review_suggestion_ticket(entry, &paper, crate::clock::now_ms())
                        .ok()
                });
                self.trade.sheet.resolve_suggestion_review(review.is_some());
                self.trade.suggestion_review = review;
                if self.trade.suggestion_review.is_none() {
                    self.trade
                        .sheet
                        .finish_suggestion_send(tr!("This suggestion is not available."), true);
                }
            }
            SheetAction::SubmitSuggestion => {
                let entry = self.trade.suggestion_entry.clone();
                let review = self.trade.suggestion_review.take();
                let paper = hub.paper_host().clone();
                let submitted =
                    entry
                        .as_ref()
                        .zip(review.as_ref())
                        .is_some_and(|(entry, review)| {
                            self.submit_suggestion_ticket(
                                entry,
                                review,
                                &paper,
                                crate::clock::now_ms(),
                                None,
                            )
                            .is_ok()
                        });
                if submitted {
                    self.trade.suggestion_sending = entry.map(|entry| entry.key);
                    if let Some(backend) = hub.backend(TradingVenue::Paper) {
                        self.track_trade_submission(backend.binding());
                    }
                } else {
                    self.trade
                        .sheet
                        .finish_suggestion_send(tr!("This suggestion is not available."), true);
                }
            }
        }
    }

    /// What the trading panel needs to know about its venue: the venue it trades on and the
    /// pieces the shared header draws. When nothing is enabled the list to choose from is drawn
    /// instead and there is nothing else to show: `None`.
    pub(in crate::workspace) fn panel_venue(
        &mut self,
        ui: &mut egui::Ui,
        actions: &mut Vec<WorkspaceAction>,
    ) -> Option<(TradingVenue, VenueBar)> {
        if self.trade.replay_history_is_open()
            || self.replay.paper_run_id().is_some()
            || self.replay.challenge_replay_active()
            || self.trade.hub.is_none()
        {
            return Some((
                TradingVenue::Paper,
                VenueBar {
                    info: crate::trading::model::VenueInfo {
                        venue: TradingVenue::Paper,
                        name: "Paper".to_owned(),
                        kind: crate::trading::model::VenueKind::Simulated,
                        summary: String::new(),
                        needs_no_credentials: true,
                    },
                    state: crate::trading::model::BackendState::Ready,
                    enabled: Vec::new(),
                },
            ));
        }
        let hub = self.trade.hub.clone()?;
        let all: Vec<VenueInfo> = hub.infos();
        let enabled: Vec<VenueInfo> = all
            .iter()
            .filter(|info| hub.is_enabled(info.venue))
            .cloned()
            .collect();
        let venue = self.resolved_venue(&hub);
        let Some(venue) = venue else {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let width = ui.available_width();
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(24, 0))
                        .show(ui, |ui| {
                            ui.set_width(width - 48.0);
                            if let Some(venue) = crate::ui::trade::connect_list::show(ui, &all) {
                                self.apply_sheet_action(
                                    &hub,
                                    &all,
                                    SheetAction::Connect(venue),
                                    actions,
                                );
                            }
                        });
                });
            return None;
        };
        let info = all.iter().find(|info| info.venue == venue)?.clone();
        let state = hub.backend(venue)?.state();
        Some((
            venue,
            VenueBar {
                info,
                state,
                enabled,
            },
        ))
    }

    /// Applies what the panel's header asked for, whichever venue drew it.
    pub(in crate::workspace) fn apply_panel_event(
        &mut self,
        event: PanelEvent,
        actions: &mut Vec<WorkspaceAction>,
    ) {
        match event {
            PanelEvent::Close => {
                self.trade.panel_visible = false;
                self.trade.sheet_visible = false;
                self.trade.capture_origin = None;
                self.trade.capture_origin_set = false;
                self.trade.sheet.clear_capture();
                self.trade.clear_position_editor();
                self.trade.invalidate_suggestion();
            }
            PanelEvent::NewOrder => self.start_order(degenview_brokers::Side::Buy, None, None),
            PanelEvent::EditPaperPosition { .. } | PanelEvent::DeletePaperAccount(_) => {}
            PanelEvent::EditBrokerPosition(id) => self.open_broker_position(&id),
            PanelEvent::OpenSettings => actions.push(WorkspaceAction::OpenBrokerSettings),
            PanelEvent::Venue(action) => {
                let Some(hub) = self.trade.hub.clone() else {
                    return;
                };
                let all = hub.infos();
                match action {
                    PillAction::Pick(venue) => {
                        self.apply_sheet_action(&hub, &all, SheetAction::PickVenue(venue), actions);
                    }
                    PillAction::AddBroker => {
                        self.apply_sheet_action(&hub, &all, SheetAction::AddBroker, actions);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use degenview_brokers::{Env, MemorySecretStore, Side};
    use eframe::egui;

    use crate::host::broker::{BrokerHost, store_journal, test_support};
    use crate::host::paper::PaperHost;
    use crate::host::trading::TradingHub;
    use crate::model::broker::venue::TradingVenue;
    use crate::store::{SharedStore, Store};
    use crate::trading::draft::DraftField;
    use crate::trading::model::OrderClass;
    use crate::workspace::test_support::empty_workspace;
    use degenview_market_core::{DataSource, InstrumentId};

    #[test]
    fn a_ticket_keeps_the_chart_that_started_it_when_focus_changes() {
        let ctx = egui::Context::default();
        let mut workspace = empty_workspace(1);
        let first = workspace
            .add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx)
            .chart_id;
        let second = workspace
            .add_chart_for(&InstrumentId::new(DataSource::Binance, "ETHUSDT"), &ctx)
            .chart_id;
        workspace.focus_chart(first);
        workspace.start_order(Side::Buy, Some(OrderClass::Market), None);
        let origin = workspace.trade.capture_origin.clone().unwrap();
        assert_eq!(origin.0, first);
        workspace.focus_chart(second);
        assert_eq!(workspace.trade.capture_origin.as_ref(), Some(&origin));
        let focused = workspace.focused_market_chart().unwrap();
        assert_ne!(
            (
                focused.id,
                focused.generation,
                focused.source,
                focused.symbol.clone()
            ),
            origin
        );
        workspace.start_order(Side::Buy, Some(OrderClass::Market), None);
        assert_eq!(workspace.trade.capture_origin.as_ref().unwrap().0, second);
    }

    /// The app used to hold the paper host's lock for the whole frame, and the paper venue reads
    /// the same host through the trading hub: opening the trading panel locked a mutex its own
    /// thread already held, and the window froze. The frame must run to the end with the sheet and
    /// the orders panel open on paper.
    #[test]
    fn opening_the_trading_panel_on_paper_does_not_wait_on_a_lock_the_frame_holds() {
        let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let brokers = BrokerHost::new(
            Arc::new(MemorySecretStore::new()),
            Arc::new(store_journal(store.clone())),
            Some(store.clone()),
            Env::default(),
            test_support::runtime,
        );
        let paper = Arc::new(Mutex::new(PaperHost::load(store.clone())));
        let hub = TradingHub::new(brokers, paper.clone(), Some(store.clone()));
        paper
            .lock()
            .unwrap()
            .ensure_default_account()
            .expect("default account");
        hub.enable(TradingVenue::Paper);

        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let mut workspace = empty_workspace(1);
            workspace.set_trading_hub(&hub);
            workspace.trade.venue = TradingVenue::Paper;
            workspace.trade.sheet_visible = true;
            workspace.trade.panel_visible = true;
            let ctx = egui::Context::default();
            for _ in 0..3 {
                let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                    workspace.ui(ui, &paper);
                });
                output.textures_delta.clear();
            }
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(20))
            .expect("the frame never finished: the trading panel waits on a lock the frame holds");
    }

    #[test]
    fn chart_ticket_preview_updates_only_the_current_paper_draft() {
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            chart_ticket_preview_updates_only_the_current_paper_draft_inner();
            let _ = done.send(());
        });
        finished
            .recv_timeout(Duration::from_secs(20))
            .expect("dropping a chart handle waited on the already-locked Paper host");
    }

    fn chart_ticket_preview_updates_only_the_current_paper_draft_inner() {
        let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let brokers = BrokerHost::new(
            Arc::new(MemorySecretStore::new()),
            Arc::new(store_journal(store.clone())),
            Some(store.clone()),
            Env::default(),
            |config| config.fast(),
        );
        let paper = Arc::new(Mutex::new(PaperHost::load(store.clone())));
        paper
            .lock()
            .unwrap()
            .ensure_default_account()
            .expect("default account");
        let hub = TradingHub::new(brokers, paper.clone(), Some(store));
        hub.enable(TradingVenue::Paper);

        let mut workspace = empty_workspace(2);
        workspace.set_trading_hub(&hub);
        workspace.trade.venue = TradingVenue::Paper;
        workspace.trade.panel_visible = true;
        workspace.trade.sheet_visible = true;
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
        workspace
            .trade
            .sheet
            .start(Side::Buy, Some(OrderClass::Limit), None);
        workspace.trade.sheet.draft.bracket = true;
        workspace.trade.sheet.draft.size_text = "2".to_owned();
        workspace.trade.sheet.draft.price_text = "100".to_owned();
        workspace.trade.sheet.draft.take_profit_text = "120".to_owned();
        workspace.trade.sheet.draft.stop_loss_text = "90".to_owned();

        for _ in 0..2 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                workspace.show_trade_sheet(ui);
            });
            output.textures_delta.clear();
        }
        workspace.configure_paper_cards(&paper.lock().unwrap());
        let ticket_preview = workspace.charts[0]
            .chart
            .paper
            .ticket_bracket_draft
            .as_ref()
            .expect("the open paper bracket ticket is previewed on its chart");
        assert!(workspace.charts[0].chart.paper.ticket_draft_edit_allowed);
        assert_eq!(
            ticket_preview
                .levels
                .iter()
                .find(|level| level.field == Some(DraftField::TakeProfit))
                .map(|level| level.price),
            Some(120.0)
        );
        workspace.trade.sheet.draft.size_text.clear();
        workspace.configure_paper_cards(&paper.lock().unwrap());
        assert!(
            workspace.charts[0]
                .chart
                .paper
                .ticket_bracket_draft
                .is_none()
        );
        assert_eq!(workspace.trade.sheet.draft.take_profit_text, "120");
        workspace.trade.sheet.draft.size_text = "2".to_owned();
        workspace.configure_paper_cards(&paper.lock().unwrap());
        let chart_id = workspace.charts[0].id;
        let account_id = paper
            .lock()
            .unwrap()
            .snapshot()
            .selected_account_id
            .unwrap();
        let old_key = workspace.trade.sheet.draft.key();

        {
            let paper_host = paper.lock().unwrap();
            workspace
                .update_paper_ticket_draft_price(
                    &paper_host,
                    chart_id,
                    account_id,
                    &old_key,
                    DraftField::TakeProfit,
                    130.0,
                )
                .unwrap();
        }
        assert_eq!(workspace.trade.sheet.draft.take_profit_text, "130");
        workspace.configure_paper_cards(&paper.lock().unwrap());
        assert_eq!(
            workspace.charts[0]
                .chart
                .paper
                .ticket_bracket_draft
                .as_ref()
                .and_then(|draft| {
                    draft
                        .levels
                        .iter()
                        .find(|level| level.field == Some(DraftField::TakeProfit))
                })
                .map(|level| level.price),
            Some(130.0)
        );
        assert!(
            workspace
                .update_paper_ticket_draft_price(
                    &paper.lock().unwrap(),
                    chart_id,
                    account_id,
                    &old_key,
                    DraftField::TakeProfit,
                    140.0,
                )
                .is_err(),
            "a stale chart action cannot overwrite the updated draft"
        );
        let updated_key = workspace.trade.sheet.draft.key();
        {
            let paper_host = paper.lock().unwrap();
            workspace
                .update_paper_ticket_draft_price(
                    &paper_host,
                    chart_id,
                    account_id,
                    &updated_key,
                    DraftField::StopLoss,
                    80.0,
                )
                .unwrap();
        }
        assert_eq!(workspace.trade.sheet.draft.stop_loss_text, "80");
        workspace.configure_paper_cards(&paper.lock().unwrap());
        let current_key = workspace.trade.sheet.draft.key();
        assert!(
            workspace
                .update_paper_ticket_draft_price(
                    &paper.lock().unwrap(),
                    chart_id,
                    account_id,
                    &current_key,
                    DraftField::TakeProfit,
                    80.0,
                )
                .is_err(),
            "an invalid take-profit cannot replace the last valid value"
        );
        assert_eq!(workspace.trade.sheet.draft.take_profit_text, "130");
        {
            let mut host = paper.lock().unwrap();
            let second = host
                .create_account(
                    "Second",
                    crate::model::paper::PaperCurrency::Usd,
                    100_000.0,
                    crate::model::paper::PaperAccountSettings::default(),
                )
                .unwrap();
            host.select_account(second).unwrap();
            assert!(
                workspace
                    .update_paper_ticket_draft_price(
                        &host,
                        chart_id,
                        account_id,
                        &current_key,
                        DraftField::TakeProfit,
                        140.0,
                    )
                    .is_err(),
                "a gesture on the previous account cannot change the new account's ticket"
            );
        }
        assert_eq!(workspace.trade.sheet.draft.take_profit_text, "130");
        paper.lock().unwrap().select_account(account_id).unwrap();
        workspace.configure_paper_cards(&paper.lock().unwrap());
        let current_key = workspace.trade.sheet.draft.key();
        workspace
            .remove_paper_ticket_draft(
                &paper.lock().unwrap(),
                chart_id,
                account_id,
                &current_key,
                Some(DraftField::TakeProfit),
            )
            .unwrap();
        assert!(workspace.trade.sheet.draft.take_profit_text.is_empty());
        assert_eq!(workspace.trade.sheet.draft.stop_loss_text, "80");
        assert!(workspace.trade.sheet_visible);
        workspace.configure_paper_cards(&paper.lock().unwrap());
        assert!(
            workspace.charts[0]
                .chart
                .paper
                .ticket_bracket_draft
                .as_ref()
                .unwrap()
                .levels
                .iter()
                .any(|level| level.field == Some(DraftField::TakeProfit) && level.placeholder)
        );
        let key = workspace.trade.sheet.draft.key();
        workspace
            .remove_paper_ticket_draft(&paper.lock().unwrap(), chart_id, account_id, &key, None)
            .unwrap();
        assert!(!workspace.trade.sheet_visible);
        assert!(paper.lock().unwrap().snapshot().orders.is_empty());
    }
}
