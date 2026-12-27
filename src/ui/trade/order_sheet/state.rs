//! What the sheet holds between frames: the typed order, the stage it is in, the message under the
//! button, and how a send, a review or a cancel moves it on.

use std::time::Instant;

use degenview_brokers::{Decimal, MarketRef, Side};
#[cfg(test)]
use eframe::egui;

use crate::i18n::tr;
use crate::model::broker::venue::TradingVenue;
use crate::trading::backend::TradingBackend;
use crate::trading::draft::{CancelResult, DraftField, SubmitResult, TradeDraft};
use crate::trading::model::{Binding, OrderClass};
use crate::trading::preview::PreviewSlot;
use crate::trading::task::Task;
use degenview_brokers::model::preview::PreviewGate;

fn new_order_draft(side: Side) -> TradeDraft {
    let mut draft = TradeDraft::new(side);
    draft.bracket = true;
    draft
}

pub(super) enum Stage {
    Editing,
    /// The review dialog is open, for the account and connection the figures in it were worked
    /// out against. The order goes only there.
    Confirming(Binding),
    SuggestionReviewRequested(Binding),
    SuggestionSending,
    Sending(Task<SubmitResult>),
}

pub struct SheetState {
    pub draft: TradeDraft,
    /// Local Paper reflection for this order, independent of the venue's order draft.
    pub(super) reflection: String,
    pub(super) journal_open: bool,
    pub(super) image: Option<crate::model::paper::trade_journal::DraftImage>,
    pub(super) image_preview: Option<eframe::egui::TextureHandle>,
    pub(super) capture: Option<
        crate::service::work_queue::Pending<
            Result<
                crate::service::snapshot::trade_journal::Capture,
                crate::service::snapshot::trade_journal::CaptureError,
            >,
        >,
    >,
    pub(super) capture_error: Option<String>,
    /// One dictation under way for the description field.
    pub(super) voice: Option<crate::service::speech::Session>,
    pub(super) voice_error: Option<String>,
    /// The user asked to stop listening; the transcript is still on its way.
    pub(super) voice_stopping: bool,
    /// A suggestion-bound draft must never use the generic venue submission path.
    pub(super) suggestion: Option<crate::model::trade_suggestion::SignalKey>,
    pub(super) suggestion_done: bool,
    pub(super) historical_suggestion: bool,
    /// The market the typed prices were for; a different chart starts the prices over.
    pub(super) market: Option<MarketRef>,
    pub(super) venue: Option<TradingVenue>,
    pub(super) prefilled: bool,
    /// The prices in the draft came from a click and have not been put on the tick yet.
    pub(super) snap_prices: bool,
    pub(super) preview: PreviewSlot,
    pub(super) stage: Stage,
    pub(super) notice: Option<(String, bool, Instant)>,
    pub(super) cancels: Vec<Task<CancelResult>>,
    /// Whether the open-orders list is unfolded; none until the user folds it either way.
    pub(super) orders_open: Option<bool>,
    /// Where the Buy/Sell button was drawn last frame, for the tests that press it.
    #[cfg(test)]
    pub(crate) button: Option<egui::Rect>,
    #[cfg(test)]
    pub(super) button_enabled: bool,
}

impl Default for SheetState {
    fn default() -> Self {
        Self {
            draft: new_order_draft(Side::Buy),
            reflection: String::new(),
            journal_open: false,
            image: None,
            image_preview: None,
            capture: None,
            capture_error: None,
            voice: None,
            voice_error: None,
            voice_stopping: false,
            suggestion: None,
            suggestion_done: false,
            historical_suggestion: false,
            market: None,
            venue: None,
            prefilled: false,
            snap_prices: false,
            preview: PreviewSlot::default(),
            stage: Stage::Editing,
            notice: None,
            cancels: Vec::new(),
            orders_open: None,
            #[cfg(test)]
            button: None,
            #[cfg(test)]
            button_enabled: false,
        }
    }
}

impl SheetState {
    pub(super) fn submit(
        &self,
        backend: &dyn TradingBackend,
        market: &MarketRef,
        binding: &Binding,
    ) -> Task<SubmitResult> {
        if self.reflection.trim().is_empty() && self.image.is_none() {
            backend.submit(market, &self.draft, binding)
        } else {
            backend.submit_with_reflection(
                market,
                &self.draft,
                binding,
                &self.reflection,
                self.image.as_ref(),
            )
        }
    }

    pub(crate) fn begin_capture(
        &mut self,
        scene: crate::service::snapshot::raster::Scene,
        ctx: &eframe::egui::Context,
    ) {
        self.capture_error = None;
        self.capture = Some(crate::service::snapshot::trade_journal::start(
            scene,
            crate::clock::now_ms(),
            Some(ctx.into()),
        ));
    }

    pub(crate) fn capture_failed(&mut self, message: String) {
        self.capture = None;
        self.capture_error = Some(message);
    }

    pub(crate) fn clear_capture(&mut self) {
        self.capture = None;
        self.image = None;
        self.image_preview = None;
        self.capture_error = None;
        self.cancel_voice();
    }

    /// Starts dictating into the description field. The system may ask for the microphone here,
    /// because the user chose Speak.
    pub(super) fn start_voice(&mut self, ctx: &eframe::egui::Context) {
        self.cancel_voice();
        self.voice = Some(crate::service::speech::start(Some(ctx.into())));
    }

    /// Stops listening; the transcript heard so far still arrives.
    pub(super) fn stop_voice(&mut self) {
        if let Some(session) = &self.voice {
            session.stop();
            self.voice_stopping = true;
        }
    }

    /// Ends the dictation and forgets its answer.
    pub(super) fn cancel_voice(&mut self) {
        if let Some(session) = &self.voice {
            session.stop();
        }
        self.voice = None;
        self.voice_stopping = false;
        self.voice_error = None;
    }

    /// Takes the transcript when the dictation ends and adds it to the description.
    pub(super) fn poll_voice(&mut self) {
        let Some(result) = self.voice.as_mut().and_then(|session| session.poll()) else {
            return;
        };
        self.voice = None;
        self.voice_stopping = false;
        match result {
            Ok(text) => {
                crate::service::speech::append_transcript(&mut self.reflection, &text);
                self.voice_error = None;
            }
            Err(crate::service::speech::SpeechError::Cancelled) => {}
            Err(error) => self.voice_error = Some(error.message().to_owned()),
        }
    }

    pub(super) fn poll_capture(&mut self, ctx: &eframe::egui::Context) {
        use crate::service::snapshot::trade_journal::CaptureError;
        let Some(result) = self.capture.as_mut().and_then(|job| {
            job.poll_or(|| {
                Err(CaptureError::Raster(
                    crate::service::snapshot::raster::RasterError::Empty,
                ))
            })
        }) else {
            return;
        };
        self.capture = None;
        match result {
            Ok(capture) => {
                let preview = eframe::egui::ColorImage::from_rgba_unmultiplied(
                    [
                        capture.preview.width() as usize,
                        capture.preview.height() as usize,
                    ],
                    capture.preview.as_raw(),
                );
                self.image_preview = Some(ctx.load_texture(
                    "paper-trade-capture",
                    preview,
                    eframe::egui::TextureOptions::LINEAR,
                ));
                self.image = Some(crate::model::paper::trade_journal::DraftImage {
                    png: capture.png.into(),
                    captured_at: capture.captured_at,
                });
                self.capture_error = None;
            }
            Err(error) => self.capture_error = Some(error.message()),
        }
    }

    pub(crate) fn resolve_suggestion_review(&mut self, accepted: bool) {
        if let Stage::SuggestionReviewRequested(binding) = &self.stage {
            self.stage = if accepted {
                Stage::Confirming(binding.clone())
            } else {
                Stage::Editing
            };
        }
    }

    pub(crate) fn finish_suggestion_send(&mut self, text: &str, error: bool) {
        self.stage = Stage::Editing;
        self.suggestion_done = !error;
        self.say(text, error);
    }
    /// Starts an order from somewhere else (a header pill, a click on the chart): the side, and a
    /// price where there is one. What was typed for another order is replaced.
    pub fn start(&mut self, side: Side, class: Option<OrderClass>, price: Option<Decimal>) {
        self.reflection.clear();
        self.journal_open = false;
        self.clear_capture();
        self.suggestion = None;
        self.suggestion_done = false;
        self.historical_suggestion = false;
        let class = class.unwrap_or(self.draft.class);
        self.draft = match price {
            Some(price) => TradeDraft::at_price(side, class, price),
            None => new_order_draft(side),
        };
        self.draft.bracket = true;
        self.draft.class = class;
        self.prefilled = price.is_some();
        // A clicked price is a raw float: it goes onto the market's tick once the market is known.
        self.snap_prices = price.is_some();
        self.stage = Stage::Editing;
    }

    /// Stage the exact suggested prices without the chart-click price snapping path.
    pub(crate) fn start_suggestion(
        &mut self,
        ticket: &crate::trading::paper::suggestion::SuggestionTicket,
    ) {
        self.reflection.clear();
        self.clear_capture();
        self.draft = ticket.draft.clone();
        self.market = Some(ticket.market().clone());
        self.venue = Some(TradingVenue::Paper);
        self.suggestion = Some(ticket.key().clone());
        self.suggestion_done = false;
        self.historical_suggestion = false;
        self.prefilled = true;
        self.snap_prices = false;
        self.stage = Stage::Editing;
    }

    /// Historical signals are manually reviewed Paper drafts, not live suggestion bindings.
    pub(crate) fn start_historical_suggestion(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        market: MarketRef,
    ) {
        self.reflection.clear();
        self.clear_capture();
        use crate::model::trade_suggestion::{EntryType, Side as SuggestionSide};
        let side = match entry.terms.side {
            SuggestionSide::Long => Side::Buy,
            SuggestionSide::Short => Side::Sell,
        };
        let mut draft = TradeDraft::new(side);
        draft.class = match entry.terms.entry_type {
            EntryType::Limit => OrderClass::Limit,
            EntryType::Market => OrderClass::Market,
        };
        if draft.class == OrderClass::Limit {
            draft.price_text = entry.terms.prices.entry.to_string();
        }
        draft.bracket = true;
        draft.stop_loss_text = entry.terms.prices.stop_loss.to_string();
        draft.take_profit_text = entry.terms.prices.take_profit.to_string();
        self.draft = draft;
        self.market = Some(market);
        self.venue = Some(TradingVenue::Paper);
        self.suggestion = None;
        self.suggestion_done = false;
        self.historical_suggestion = true;
        self.prefilled = true;
        self.snap_prices = false;
        self.stage = Stage::Editing;
    }

    pub(crate) fn permits_generic_submission(&self) -> bool {
        self.suggestion.is_none()
    }

    pub(crate) fn is_suggestion(&self, key: &crate::model::trade_suggestion::SignalKey) -> bool {
        self.suggestion.as_ref() == Some(key)
    }

    #[cfg(test)]
    pub(crate) fn bind_suggestion_for_test(
        &mut self,
        key: crate::model::trade_suggestion::SignalKey,
    ) {
        self.suggestion = Some(key);
    }

    pub fn chart_bracket_draft_market(&self, venue: TradingVenue) -> Option<MarketRef> {
        self.draft
            .bracket
            .then(|| self.chart_draft_market(venue))
            .flatten()
    }

    pub fn chart_draft_market(&self, venue: TradingVenue) -> Option<MarketRef> {
        (self.venue == Some(venue))
            .then(|| self.market.clone())
            .flatten()
    }

    /// Whether the button was pressable when it was last drawn.
    #[cfg(test)]
    pub(crate) fn button_enabled_for_test(&self) -> bool {
        self.button_enabled
    }

    /// The prices are typed, so the sheet need not fill one in from the market.
    #[cfg(test)]
    pub(crate) fn mark_prefilled_for_test(&mut self) {
        self.prefilled = true;
    }

    /// Whether the venue's preview failed (it could not be asked, or it errored).
    #[cfg(test)]
    pub(crate) fn preview_failed(&self) -> bool {
        matches!(self.preview.gate(Instant::now()), PreviewGate::Failed(_))
    }

    /// Asks the venue again (the "Try again" button).
    #[cfg(test)]
    pub(crate) fn retry_preview(&mut self) {
        self.preview.retry(Instant::now());
    }

    /// Whether the review dialog is open.
    #[cfg(test)]
    pub(crate) fn is_reviewing(&self) -> bool {
        matches!(self.stage, Stage::Confirming(_))
    }

    /// Whether an order is on its way to the venue.
    #[cfg(test)]
    pub(crate) fn is_sending(&self) -> bool {
        matches!(self.stage, Stage::Sending(_))
    }

    #[cfg(test)]
    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|(text, _, _)| text.as_str())
    }

    /// Closes the review dialog without sending (a replay began). True when one was open.
    pub fn close_review(&mut self) -> bool {
        let open = matches!(self.stage, Stage::Confirming(_));
        if open {
            self.stage = Stage::Editing;
        }
        open
    }

    pub fn can_edit_chart_bracket_draft(
        &self,
        market: &MarketRef,
        venue: TradingVenue,
        draft_key: &str,
    ) -> bool {
        self.draft.bracket && self.can_edit_chart_draft(market, venue, draft_key)
    }

    pub fn can_edit_chart_draft(
        &self,
        market: &MarketRef,
        venue: TradingVenue,
        draft_key: &str,
    ) -> bool {
        self.market.as_ref() == Some(market)
            && self.venue == Some(venue)
            && self.draft.key() == draft_key
            && matches!(self.stage, Stage::Editing)
    }

    pub fn set_chart_bracket_price(
        &mut self,
        field: DraftField,
        price: Decimal,
        draft_key: &str,
    ) -> bool {
        if self.draft.key() != draft_key || !matches!(self.stage, Stage::Editing) {
            return false;
        }
        let text = price.normalize().to_string();
        let target = match field {
            DraftField::Price if self.draft.uses_limit_price() => &mut self.draft.price_text,
            DraftField::StopPrice if self.draft.uses_stop_price() => &mut self.draft.stop_text,
            DraftField::TakeProfit if self.draft.bracket => &mut self.draft.take_profit_text,
            DraftField::StopLoss if self.draft.bracket => &mut self.draft.stop_loss_text,
            _ => return false,
        };
        if *target == text {
            return false;
        }
        *target = text;
        self.notice = None;
        true
    }

    pub fn clear_chart_bracket_price(&mut self, field: DraftField, draft_key: &str) -> bool {
        if !self.draft.bracket
            || self.draft.key() != draft_key
            || !matches!(self.stage, Stage::Editing)
        {
            return false;
        }
        let text = match field {
            DraftField::TakeProfit => &mut self.draft.take_profit_text,
            DraftField::StopLoss => &mut self.draft.stop_loss_text,
            _ => return false,
        };
        if text.is_empty() {
            return false;
        }
        text.clear();
        self.notice = None;
        true
    }

    /// Closes the review dialog because what it describes is no longer there (not connected).
    pub(super) fn drop_review(&mut self) {
        if matches!(self.stage, Stage::Confirming(_)) {
            self.stage = Stage::Editing;
        }
    }

    /// Points the sheet at `market` on `venue`. Prices typed for another market or venue mean
    /// nothing here, so they are dropped; the same market and venue leave it as it is.
    pub(super) fn follow(&mut self, market: &MarketRef, venue: TradingVenue) {
        if self.market.as_ref() == Some(market) && self.venue == Some(venue) {
            return;
        }
        if self.market.is_some() {
            self.reflection.clear();
            self.clear_capture();
            self.draft.price_text.clear();
            self.draft.stop_text.clear();
            self.draft.size_text.clear();
            self.draft.take_profit_text.clear();
            self.draft.stop_loss_text.clear();
        }
        self.historical_suggestion = false;
        self.market = Some(market.clone());
        self.venue = Some(venue);
        self.prefilled = false;
        self.stage = Stage::Editing;
    }

    pub(super) fn say(&mut self, text: impl Into<String>, error: bool) {
        self.notice = Some((text.into(), error, Instant::now()));
    }

    /// Ends a review that no longer describes the order. It stands only while the order would still
    /// go where it was reviewed (if the account or the connection changed, the figures are for
    /// somewhere else), and on an answer that is still good (one that went stale while the dialog
    /// was open is not).
    pub(super) fn expire_review(&mut self, backend: &dyn TradingBackend, gate: &PreviewGate) {
        let Stage::Confirming(reviewed) = &self.stage else {
            return;
        };
        let text = if backend.binding() != *reviewed {
            tr!(
                "The account changed since you set this order up. Nothing was sent. Check the order again."
            )
        } else if !gate.allows_review() {
            tr!("The check of this order is out of date. Nothing was sent. Check the order again.")
        } else {
            return;
        };
        self.stage = Stage::Editing;
        self.say(text, true);
    }

    /// Takes the venue's answer to a send, when it has one.
    pub(super) fn take_send_result(&mut self) -> Option<Option<String>> {
        let Stage::Sending(task) = &mut self.stage else {
            return None;
        };
        let result = task.poll().cloned()?;
        self.stage = Stage::Editing;
        match result {
            Ok(submitted) => {
                // The order is on its way: what was typed for it is done with, the side and prices stay.
                self.draft.size_text.clear();
                self.reflection.clear();
                self.clear_capture();
                self.journal_open = false;
                self.draft.take_profit_text.clear();
                self.draft.stop_loss_text.clear();
                self.say(tr!("Order placed."), false);
                Some(Some(submitted.id))
            }
            Err(text) => {
                self.say(text, true);
                Some(None)
            }
        }
    }

    /// Takes the answers to cancels that have one, and says the ones that failed.
    pub(super) fn poll_cancels(&mut self) {
        let mut said = Vec::new();
        self.cancels.retain_mut(|task| match task.poll() {
            Some(Err(text)) => {
                said.push(text.clone());
                false
            }
            Some(Ok(())) => false,
            None => true,
        });
        for text in said {
            self.say(text, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trading::draft::DraftField;

    #[test]
    fn a_new_order_enables_blank_bracket_fields_without_reusing_the_previous_ticket() {
        let mut state = SheetState::default();
        assert!(state.draft.bracket);
        assert!(state.draft.take_profit_text.is_empty());
        assert!(state.draft.stop_loss_text.is_empty());

        state.draft.size_text = "10".to_owned();
        state.reflection = "previous note".into();
        state.draft.take_profit_text = "120".to_owned();
        state.start(Side::Sell, Some(OrderClass::Market), None);

        assert_eq!(state.draft.side, Side::Sell);
        assert_eq!(state.draft.class, OrderClass::Market);
        assert!(state.draft.bracket);
        assert!(state.draft.size_text.is_empty());
        assert!(state.reflection.is_empty());
        assert!(state.draft.take_profit_text.is_empty());
        assert!(state.draft.stop_loss_text.is_empty());

        let market = MarketRef {
            source: "binance".to_owned(),
            symbol: "BTCUSDT".to_owned(),
        };
        state.follow(&market, TradingVenue::Paper);
        assert_eq!(
            state.chart_bracket_draft_market(TradingVenue::Paper),
            Some(market.clone())
        );
        assert!(state.can_edit_chart_bracket_draft(
            &market,
            TradingVenue::Paper,
            &state.draft.key()
        ));
    }

    #[test]
    fn a_failed_send_keeps_the_reflection_and_a_success_clears_it() {
        use crate::trading::draft::Submitted;
        let mut state = SheetState {
            reflection: "my plan".into(),
            stage: Stage::Sending(Task::ready(Err("failed".into()))),
            ..SheetState::default()
        };
        assert_eq!(state.take_send_result(), Some(None));
        assert_eq!(state.reflection, "my plan");
        state.stage = Stage::Sending(Task::ready(Ok(Submitted { id: "1".into() })));
        assert_eq!(state.take_send_result(), Some(Some("1".into())));
        assert!(state.reflection.is_empty());
    }

    #[test]
    fn a_capture_is_discarded_when_the_ticket_changes_market() {
        use crate::service::snapshot::raster::Scene;
        let ctx = eframe::egui::Context::default();
        let mut state = SheetState::default();
        let market = MarketRef {
            source: "binance".into(),
            symbol: "BTCUSDT".into(),
        };
        let other = MarketRef {
            source: "binance".into(),
            symbol: "ETHUSDT".into(),
        };
        state.follow(&market, TradingVenue::Paper);
        let scene = Scene::new(
            Vec::new(),
            eframe::egui::TexturesDelta::default(),
            1.0,
            (12, 8),
            eframe::egui::Color32::BLACK,
        );
        state.begin_capture(scene, &ctx);
        crate::service::work_queue::wait_until("capture did not finish", || {
            state.poll_capture(&ctx);
            state.capture.is_none()
        });
        assert!(state.image.is_some());
        assert!(state.image_preview.is_some());
        state.follow(&other, TradingVenue::Paper);
        assert!(state.image.is_none());
        assert!(state.image_preview.is_none());
    }

    #[test]
    fn chart_bracket_price_updates_only_the_draft_it_was_built_from() {
        let market = MarketRef {
            source: "binance".to_owned(),
            symbol: "BTCUSDT".to_owned(),
        };
        let mut state = SheetState::default();
        state.start(Side::Buy, Some(OrderClass::Limit), None);
        state.follow(&market, TradingVenue::Paper);
        state.draft.bracket = true;
        state.draft.price_text = "100".to_owned();
        let draft_key = state.draft.key();

        assert!(state.can_edit_chart_bracket_draft(&market, TradingVenue::Paper, &draft_key));
        assert!(state.set_chart_bracket_price(
            DraftField::TakeProfit,
            Decimal::new(120, 0),
            &draft_key
        ));
        assert_eq!(state.draft.take_profit_text, "120");
        assert!(
            !state.can_edit_chart_bracket_draft(&market, TradingVenue::Paper, &draft_key),
            "a chart event from the previous draft fingerprint is stale"
        );
    }

    #[test]
    fn historical_order_state_ends_when_the_sheet_changes_market() {
        let market = MarketRef {
            source: "binance".into(),
            symbol: "BTCUSDT".into(),
        };
        let other = MarketRef {
            source: "binance".into(),
            symbol: "ETHUSDT".into(),
        };
        let mut state = SheetState::default();
        state.follow(&market, TradingVenue::Paper);
        state.historical_suggestion = true;
        state.follow(&market, TradingVenue::Paper);
        assert!(state.historical_suggestion);
        state.follow(&other, TradingVenue::Paper);
        assert!(!state.historical_suggestion);
    }

    #[test]
    fn a_transcript_is_added_to_the_description_and_an_error_is_shown() {
        use crate::service::speech::{Session, SpeechError};
        use std::sync::atomic::{AtomicBool, Ordering};
        let (sender, receiver) = std::sync::mpsc::channel();
        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&stopped);
        let mut state = SheetState {
            reflection: "typed".into(),
            voice: Some(Session::from_parts(
                crate::service::work_queue::Pending::from_receiver(receiver),
                std::sync::Arc::new(move || flag.store(true, Ordering::SeqCst)),
            )),
            ..SheetState::default()
        };
        state.poll_voice();
        assert!(state.voice.is_some());
        sender.send(Ok("spoken".into())).unwrap();
        state.poll_voice();
        assert!(state.voice.is_none());
        assert_eq!(state.reflection, "typed spoken");
        assert!(state.voice_error.is_none());

        let (sender, receiver) = std::sync::mpsc::channel();
        state.voice = Some(Session::from_parts(
            crate::service::work_queue::Pending::from_receiver(receiver),
            std::sync::Arc::new(|| {}),
        ));
        sender.send(Err(SpeechError::NoSpeech)).unwrap();
        state.poll_voice();
        assert!(state.voice.is_none());
        assert_eq!(
            state.voice_error.as_deref(),
            Some(SpeechError::NoSpeech.message())
        );
        assert_eq!(state.reflection, "typed spoken");
    }

    #[test]
    fn a_new_ticket_or_a_market_change_stops_the_dictation() {
        use crate::service::speech::Session;
        use std::sync::atomic::{AtomicBool, Ordering};
        let market = MarketRef {
            source: "binance".into(),
            symbol: "BTCUSDT".into(),
        };
        let other = MarketRef {
            source: "binance".into(),
            symbol: "ETHUSDT".into(),
        };
        let mut state = SheetState::default();
        state.follow(&market, TradingVenue::Paper);
        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&stopped);
        let (_, receiver) = std::sync::mpsc::channel();
        state.voice = Some(Session::from_parts(
            crate::service::work_queue::Pending::from_receiver(receiver),
            std::sync::Arc::new(move || flag.store(true, Ordering::SeqCst)),
        ));
        state.follow(&other, TradingVenue::Paper);
        assert!(state.voice.is_none());
        assert!(stopped.load(Ordering::SeqCst));

        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&stopped);
        let (_, receiver) = std::sync::mpsc::channel();
        state.voice = Some(Session::from_parts(
            crate::service::work_queue::Pending::from_receiver(receiver),
            std::sync::Arc::new(move || flag.store(true, Ordering::SeqCst)),
        ));
        state.start(Side::Buy, None, None);
        assert!(state.voice.is_none());
        assert!(stopped.load(Ordering::SeqCst));
    }
}
