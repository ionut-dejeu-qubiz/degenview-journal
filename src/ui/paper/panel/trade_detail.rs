//! On-demand details for one closed Paper trade.

use crate::host::paper::trade_journal::{JournalImage, LoadedReflection};
use crate::host::paper::{PaperHost, PaperHostError};
use crate::i18n::tr;
use crate::model::paper::PaperClosedTrade;
use crate::model::paper::format as fmt;
use crate::model::paper::trade_journal::{DraftImage, JournalImageChange, TradeJournalAnchor};
use crate::service::work_queue::Pending;
use crate::ui::icons::Icon;
use crate::ui::{kit, paper, theme};
use eframe::egui::{self, Id};

struct Entry {
    anchor: TradeJournalAnchor,
    description: String,
    image: Option<egui::TextureHandle>,
    image_unavailable: bool,
}

struct Replacement {
    anchor: TradeJournalAnchor,
    image: DraftImage,
    preview: egui::TextureHandle,
}

pub(super) struct TradeDetail {
    trade: PaperClosedTrade,
    utc_offset_secs: i64,
    pending: Option<Pending<Result<Vec<LoadedReflection>, PaperHostError>>>,
    entries: Vec<Entry>,
    loaded: bool,
    error: Option<String>,
    editing: Option<(TradeJournalAnchor, String)>,
    enlarged: Option<usize>,
    capture_request: Option<TradeJournalAnchor>,
    capture: Option<(
        TradeJournalAnchor,
        Pending<
            Result<
                crate::service::snapshot::trade_journal::Capture,
                crate::service::snapshot::trade_journal::CaptureError,
            >,
        >,
    )>,
    replacement: Option<Replacement>,
    saving_image: Option<Pending<Result<(), PaperHostError>>>,
    voice: Option<crate::service::speech::Session>,
    voice_error: Option<String>,
    voice_stopping: bool,
}

impl TradeDetail {
    pub fn open(
        host: &PaperHost,
        trade: PaperClosedTrade,
        utc_offset_secs: i64,
        ctx: &egui::Context,
    ) -> Self {
        let mut detail = Self {
            trade,
            utc_offset_secs,
            pending: None,
            entries: Vec::new(),
            loaded: false,
            error: None,
            editing: None,
            enlarged: None,
            capture_request: None,
            capture: None,
            replacement: None,
            saving_image: None,
            voice: None,
            voice_error: None,
            voice_stopping: false,
        };
        detail.reload(host, ctx);
        detail
    }

    fn reload(&mut self, host: &PaperHost, ctx: &egui::Context) {
        self.cancel_voice();
        match host.load_trade_reflections(self.trade.account_id, self.trade.id, Some(ctx.into())) {
            Ok(pending) => {
                self.pending = Some(pending);
                self.error = None;
            }
            Err(error) => {
                self.loaded = false;
                self.error = Some(error.to_string());
            }
        }
    }

    pub fn take_capture_request(&mut self) -> Option<TradeJournalAnchor> {
        self.capture_request.take()
    }

    pub fn begin_capture(
        &mut self,
        anchor: TradeJournalAnchor,
        scene: crate::service::snapshot::raster::Scene,
        ctx: &egui::Context,
    ) {
        self.error = None;
        self.capture = Some((
            anchor,
            crate::service::snapshot::trade_journal::start(
                scene,
                crate::clock::now_ms(),
                Some(ctx.into()),
            ),
        ));
    }

    pub fn capture_failed(&mut self, message: String) {
        self.error = Some(message);
    }

    pub fn trade(&self) -> &PaperClosedTrade {
        &self.trade
    }

    /// Starts dictating into the open description editor.
    fn start_voice(&mut self, ctx: &egui::Context) {
        self.cancel_voice();
        self.voice = Some(crate::service::speech::start(Some(ctx.into())));
    }

    fn stop_voice(&mut self) {
        if let Some(session) = &self.voice {
            session.stop();
            self.voice_stopping = true;
        }
    }

    fn cancel_voice(&mut self) {
        if let Some(session) = &self.voice {
            session.stop();
        }
        self.voice = None;
        self.voice_stopping = false;
        self.voice_error = None;
    }

    fn poll_voice(&mut self) {
        let Some(result) = self.voice.as_mut().and_then(|session| session.poll()) else {
            return;
        };
        self.voice = None;
        self.voice_stopping = false;
        match result {
            Ok(text) => {
                if let Some((_, editing)) = &mut self.editing {
                    crate::service::speech::append_transcript(editing, &text);
                }
                self.voice_error = None;
            }
            Err(crate::service::speech::SpeechError::Cancelled) => {}
            Err(error) => self.voice_error = Some(error.message().to_owned()),
        }
    }

    /// Compact docked preview. Editing and image enlargement use the full detail sheet.
    pub fn preview(&mut self, ui: &mut egui::Ui, host: &mut PaperHost) -> bool {
        self.poll(ui.ctx(), host);
        let mut open = false;
        ui.add_space(8.0);
        ui.label(kit::text(
            tr!("Trade journal"),
            kit::size::HEADLINE,
            kit::MEDIUM,
            theme::text_primary(),
        ));
        ui.label(format!(
            "{} · {}",
            self.trade.instrument.symbol,
            self.trade.side.badge_text()
        ));
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Entry"));
            ui.label(fmt::price(self.trade.entry_price, &self.trade.instrument));
            ui.label(tr!("Exit"));
            ui.label(fmt::price(self.trade.exit_price, &self.trade.instrument));
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Closed"));
            ui.label(fmt::timestamp(
                self.trade.exit_timestamp,
                self.utc_offset_secs,
            ));
        });
        ui.add_space(8.0);
        egui::ScrollArea::vertical()
            .id_salt(("trade-preview", self.trade.account_id, self.trade.id))
            .show(ui, |ui| {
                if self.pending.is_some() {
                    ui.add(kit::loading::LoadingIndicator::new().size(16.0));
                    ui.label(tr!("Loading…"));
                } else {
                    if let Some(error) = &self.error {
                        ui.colored_label(theme::down(), error);
                    }
                    if self.loaded && self.entries.is_empty() {
                        ui.label(tr!("The journal is empty"));
                    }
                    for entry in &self.entries {
                        ui.horizontal(|ui| match entry.anchor {
                            TradeJournalAnchor::Order(id) => {
                                ui.label(tr!("Order"));
                                ui.label(id.to_string());
                            }
                            TradeJournalAnchor::ClosedTrade(_) => {
                                ui.label(tr!("Trade"));
                            }
                        });
                        if let Some(texture) = &entry.image {
                            let size = texture.size_vec2();
                            let scale =
                                (ui.available_width() / size.x).min(160.0 / size.y).min(1.0);
                            ui.image((texture.id(), size * scale));
                        }
                        if entry.image_unavailable {
                            ui.label(tr!("Image unavailable"));
                        }
                        if !entry.description.is_empty() {
                            ui.label(&entry.description);
                        }
                        ui.add_space(8.0);
                    }
                    if self.loaded
                        && kit::push_button(
                            ui,
                            None,
                            if self.entries.is_empty() {
                                tr!("Add journal entry")
                            } else {
                                tr!("Edit journal")
                            },
                            true,
                        )
                        .clicked()
                    {
                        open = true;
                    }
                }
            });
        open
    }

    fn poll(&mut self, ctx: &egui::Context, host: &mut PaperHost) {
        self.poll_voice();
        if let Some(result) = self
            .pending
            .as_mut()
            .and_then(|pending| pending.poll_or(|| Err(PaperHostError::StoreUnavailable)))
        {
            self.pending = None;
            match result {
                Ok(entries) => {
                    self.loaded = true;
                    self.entries = entries
                        .into_iter()
                        .enumerate()
                        .map(|(index, loaded)| {
                            let (image, image_unavailable) = match loaded.image {
                                JournalImage::Ready(image) => {
                                    let size = [image.width() as usize, image.height() as usize];
                                    let image = egui::ColorImage::from_rgba_unmultiplied(
                                        size,
                                        image.as_raw(),
                                    );
                                    (
                                        Some(ctx.load_texture(
                                            format!("paper-trade-{}-{index}", self.trade.id),
                                            image,
                                            egui::TextureOptions::LINEAR,
                                        )),
                                        false,
                                    )
                                }
                                JournalImage::Missing | JournalImage::Corrupt => (None, true),
                                JournalImage::None => (None, false),
                            };
                            Entry {
                                anchor: loaded.entry.anchor,
                                description: loaded.entry.description.unwrap_or_default(),
                                image,
                                image_unavailable,
                            }
                        })
                        .collect()
                }
                Err(error) => {
                    self.loaded = false;
                    self.error = Some(error.to_string());
                }
            }
        }
        if let Some((anchor, result)) = self.capture.as_mut().and_then(|(anchor, pending)| {
            pending
                .poll_or(|| {
                    Err(
                        crate::service::snapshot::trade_journal::CaptureError::Raster(
                            crate::service::snapshot::raster::RasterError::Empty,
                        ),
                    )
                })
                .map(|result| (*anchor, result))
        }) {
            self.capture = None;
            match result {
                Ok(capture) => {
                    let preview = egui::ColorImage::from_rgba_unmultiplied(
                        [
                            capture.preview.width() as usize,
                            capture.preview.height() as usize,
                        ],
                        capture.preview.as_raw(),
                    );
                    let preview = ctx.load_texture(
                        "paper-trade-replacement",
                        preview,
                        egui::TextureOptions::LINEAR,
                    );
                    self.replacement = Some(Replacement {
                        anchor,
                        image: DraftImage {
                            png: capture.png.into(),
                            captured_at: capture.captured_at,
                        },
                        preview,
                    });
                    self.error = None;
                }
                Err(error) => self.error = Some(error.message()),
            }
        }
        if let Some(result) = self
            .saving_image
            .as_mut()
            .and_then(|pending| pending.poll_or(|| Err(PaperHostError::StoreUnavailable)))
        {
            self.saving_image = None;
            match result {
                Ok(()) => {
                    self.replacement = None;
                    host.reflection_write_completed();
                    self.reload(host, ctx);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        host: &mut PaperHost,
        capture_available: bool,
    ) -> bool {
        self.poll(ctx, host);
        if let Some(index) = self.enlarged {
            self.show_enlarged(ctx, index);
            return false;
        }
        let mut save = None;
        let mut remove_image = None;
        let mut enlarge = None;
        let mut request_capture = None;
        let mut save_image = false;
        let mut cancel_image = false;
        let mut close = false;
        let mut cancel = false;
        let mut start_voice = false;
        let mut stop_voice = false;
        let mut cancel_dictation = false;
        let mut edit_journal: Option<(TradeJournalAnchor, String)> = None;
        let voice_active = self.voice.is_some();
        let voice_stopping = self.voice_stopping;
        let voice_error = self.voice_error.clone();
        let image_busy =
            self.capture.is_some() || self.replacement.is_some() || self.saving_image.is_some();
        let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 520.0);
        let (_, escaped) = kit::sheet::show_escapable(
            ctx,
            kit::sheet::window_id(ctx, Id::unique(("paper-trade-detail", self.trade.id))),
            width,
            |ui| {
                egui::Frame::new().inner_margin(egui::Margin::same(20)).show(ui, |ui| {
                ui.label(kit::text(tr!("Trade journal"), kit::size::HEADLINE, kit::MEDIUM, theme::text_primary()));
                ui.label(format!("{} · {}", self.trade.instrument.symbol, self.trade.side.badge_text()));
                ui.horizontal(|ui| {
                    ui.label(tr!("Entry"));
                    ui.label(fmt::price(self.trade.entry_price, &self.trade.instrument));
                    ui.label(tr!("Exit"));
                    ui.label(fmt::price(self.trade.exit_price, &self.trade.instrument));
                });
                ui.horizontal(|ui| {
                    ui.label(tr!("Closed"));
                    ui.label(fmt::timestamp(self.trade.exit_timestamp, self.utc_offset_secs));
                });
                ui.add_space(12.0);
                egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 220.0).max(100.0)).show(ui, |ui| {
                    if self.pending.is_some() {
                        ui.add(kit::loading::LoadingIndicator::new().size(16.0));
                        ui.label(tr!("Loading…"));
                    } else {
                        if let Some(error) = &self.error { ui.colored_label(theme::down(), error); }
                        if !image_busy {
                        if self.entries.is_empty() && self.editing.is_none() {
                            ui.label(tr!("The journal is empty"));
                        }
                        for (index, entry) in self.entries.iter().enumerate() {
                            ui.push_id(("journal-entry", entry.anchor), |ui| {
                            ui.horizontal(|ui| match entry.anchor {
                                TradeJournalAnchor::Order(id) => { ui.label(tr!("Order")); ui.label(id.to_string()); }
                                TradeJournalAnchor::ClosedTrade(_) => { ui.label(tr!("Trade")); }
                            });
                            if let Some(texture) = &entry.image {
                                let size = texture.size_vec2();
                                let scale = (ui.available_width() / size.x).min(220.0 / size.y).min(1.0);
                                ui.image((texture.id(), size * scale));
                            }
                            if entry.image_unavailable { ui.label(tr!("Image unavailable")); }
                            ui.horizontal_wrapped(|ui| {
                            if entry.image.is_some() && kit::push_button(ui, None, tr!("View snapshot"), true).clicked() {
                                enlarge = Some(index);
                            }
                            if self.loaded && (entry.image.is_some() || entry.image_unavailable) && self.editing.is_none() && !image_busy
                                && kit::push_button(ui, None, tr!("Remove snapshot"), true).clicked() {
                                remove_image = Some(entry.anchor);
                            }
                            if self.editing.is_none() {
                                let title = if entry.image.is_some() || entry.image_unavailable { tr!("Recapture") } else { tr!("Capture chart snapshot") };
                                if kit::push_button(ui, None, title, self.loaded && capture_available && self.capture.is_none() && self.replacement.is_none() && self.saving_image.is_none()).clicked() {
                                    request_capture = Some(entry.anchor);
                                }
                            }
                            });
                            if !entry.description.is_empty() { ui.label(&entry.description); }
                            if self.loaded && self.editing.is_none() && !image_busy && kit::push_button(ui, None, tr!("Edit journal"), true).clicked() {
                                edit_journal = Some((entry.anchor, entry.description.clone()));
                            }
                            ui.add_space(8.0);
                            });
                        }
                        if !self.entries.is_empty() && !self.entries.iter().any(|entry| entry.anchor == TradeJournalAnchor::ClosedTrade(self.trade.id)) && self.editing.is_none() {
                            ui.label(tr!("Trade"));
                        }
                        ui.horizontal_wrapped(|ui| {
                        if self.loaded && self.editing.is_none() && !image_busy && !self.entries.iter().any(|entry| entry.anchor == TradeJournalAnchor::ClosedTrade(self.trade.id)) && kit::push_button(ui, None, tr!("Add journal entry"), true).clicked() {
                            edit_journal = Some((TradeJournalAnchor::ClosedTrade(self.trade.id), String::new()));
                        }
                        if self.editing.is_none() && !self.entries.iter().any(|entry| entry.anchor == TradeJournalAnchor::ClosedTrade(self.trade.id))
                            && kit::push_button(ui, None, tr!("Capture chart snapshot"), self.loaded && capture_available && self.capture.is_none() && self.replacement.is_none() && self.saving_image.is_none()).clicked() {
                            request_capture = Some(TradeJournalAnchor::ClosedTrade(self.trade.id));
                        }
                        });
                        if !capture_available && self.editing.is_none() {
                            ui.label(tr!("Close this panel and focus a matching chart to capture a snapshot."));
                        }
                        }
                        if self.capture.is_some() || self.saving_image.is_some() {
                            ui.add(kit::loading::LoadingIndicator::new().size(16.0));
                            ui.label(if self.saving_image.is_some() { tr!("Saving snapshot…") } else { tr!("Capturing snapshot…") });
                            if self.capture.is_some() && kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() { cancel_image = true; }
                        }
                        if let Some(replacement) = &self.replacement {
                            let size = replacement.preview.size_vec2();
                            let scale = (ui.available_width() / size.x).min(220.0 / size.y).min(1.0);
                            ui.image((replacement.preview.id(), size * scale));
                            ui.horizontal(|ui| {
                                if kit::sheet_button(ui, tr!("Save"), true, self.saving_image.is_none()).clicked() { save_image = true; }
                                if kit::sheet_button(ui, tr!("Cancel"), false, self.saving_image.is_none()).clicked() { cancel_image = true; }
                            });
                        }
                        if let Some((anchor, text)) = &mut self.editing {
                            ui.add(kit::TextEdit::multiline(text).id_salt("paper-trade-reflection-editor").desired_width(f32::INFINITY).desired_rows(4).char_limit(crate::model::paper::trade_journal::MAX_DESCRIPTION_BYTES / 4));
                            ui.add_space(6.0);
                            let supported = crate::service::speech::supported();
                            ui.horizontal_wrapped(|ui| {
                                if !supported {
                                    kit::push_button(ui, Some(Icon::Microphone), tr!("Speak"), false);
                                } else if voice_active {
                                    ui.label(kit::text(
                                        if voice_stopping { tr!("Transcribing…") } else { tr!("Listening…") },
                                        kit::size::BODY,
                                        kit::REGULAR,
                                        theme::text_secondary(),
                                    ));
                                    if kit::push_button(ui, None, tr!("Stop dictation"), !voice_stopping).clicked() {
                                        stop_voice = true;
                                    }
                                    if kit::push_button(ui, None, tr!("Cancel dictation"), true).clicked() {
                                        cancel_dictation = true;
                                    }
                                } else if kit::push_button(ui, Some(Icon::Microphone), tr!("Speak"), true).clicked() {
                                    start_voice = true;
                                }
                            });
                            if !supported {
                                paper::form::field_footer(ui, None, Some(tr!("Dictation is available only on Windows.")));
                            } else if let Some(error) = &voice_error {
                                paper::form::field_footer(ui, Some(error), None);
                            }
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                if kit::sheet_button(ui, tr!("Save"), true, true).clicked() { save = Some((*anchor, text.clone())); }
                                if !text.is_empty() && kit::sheet_button(ui, tr!("Remove description"), false, true).clicked() { save = Some((*anchor, String::new())); }
                                if kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() { cancel = true; }
                            });
                        }
                    }
                });
                ui.add_space(12.0);
                if kit::sheet_button(ui, tr!("Close"), false, true).clicked() { close = true; }
            });
            },
        );
        if let Some((anchor, text)) = edit_journal {
            self.cancel_voice();
            self.editing = Some((anchor, text));
        }
        if let Some((anchor, text)) = save {
            self.cancel_voice();
            match host.save_trade_reflection(
                self.trade.account_id,
                anchor,
                Some(text),
                JournalImageChange::Keep,
            ) {
                Ok(()) => {
                    self.editing = None;
                    self.reload(host, ctx);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(index) = enlarge {
            self.cancel_voice();
            self.enlarged = Some(index);
        }
        if let Some(anchor) = request_capture {
            self.capture_request = Some(anchor);
        }
        if cancel_image {
            self.capture = None;
            self.replacement = None;
            self.error = None;
        }
        if save_image && let Some(replacement) = &self.replacement {
            match host.replace_trade_reflection_image(
                self.trade.account_id,
                replacement.anchor,
                replacement.image.clone(),
                Some(ctx.into()),
            ) {
                Ok(pending) => {
                    self.error = None;
                    self.saving_image = Some(pending);
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if let Some(anchor) = remove_image {
            match host.remove_trade_reflection_image(self.trade.account_id, anchor) {
                Ok(()) => self.reload(host, ctx),
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        if cancel {
            self.cancel_voice();
            self.editing = None;
            self.error = None;
            return false;
        }
        if start_voice {
            self.start_voice(ctx);
        }
        if stop_voice {
            self.stop_voice();
        }
        if cancel_dictation {
            self.cancel_voice();
        }
        if escaped || close {
            self.cancel_voice();
        }
        escaped || close
    }

    fn show_enlarged(&mut self, ctx: &egui::Context, index: usize) {
        let Some(texture) = self
            .entries
            .get(index)
            .and_then(|entry| entry.image.as_ref())
        else {
            self.enlarged = None;
            return;
        };
        let mut back = false;
        let available = ctx.content_rect().size();
        let width = (available.x - 48.0).clamp(240.0, 1000.0);
        let (_, escaped) = kit::sheet::show_escapable(
            ctx,
            kit::sheet::window_id(ctx, Id::unique(("paper-trade-detail", self.trade.id))),
            width,
            |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(20))
                    .show(ui, |ui| {
                        ui.label(kit::text(
                            tr!("Trade journal"),
                            kit::size::HEADLINE,
                            kit::MEDIUM,
                            theme::text_primary(),
                        ));
                        ui.add_space(12.0);
                        let size = texture.size_vec2();
                        let scale = (ui.available_width() / size.x)
                            .min((available.y - 150.0).max(80.0) / size.y)
                            .min(4.0);
                        ui.vertical_centered(|ui| {
                            ui.image((texture.id(), size * scale));
                        });
                        ui.add_space(12.0);
                        if kit::sheet_button(ui, tr!("Back"), false, true).clicked() {
                            back = true;
                        }
                    });
            },
        );
        if back || escaped {
            self.enlarged = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::paper::{PaperInstrument, PaperPositionSide};
    use crate::store::Store;
    use crate::ui::render_tests::Screen;
    use degenview_market_core::DataSource;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_snapshot_can_be_enlarged_and_returned_to_its_journal() {
        use crate::ui::render_tests::Clicker;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        let mut screen = Clicker::new(egui::vec2(760.0, 620.0));
        let texture = screen.context().load_texture(
            "trade-detail-test",
            egui::ColorImage::new([2, 2], vec![egui::Color32::WHITE; 4]),
            egui::TextureOptions::LINEAR,
        );
        let mut detail = TradeDetail {
            trade: PaperClosedTrade {
                id: 5,
                account_id: 1,
                entry_order_ids: Some(vec![2]),
                instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
                side: PaperPositionSide::Long,
                entry_timestamp: 0,
                exit_timestamp: 0,
                entry_price: 100.0,
                exit_price: 110.0,
                quantity: 1.0,
                gross_pnl: 10.0,
                commission: 0.0,
            },
            pending: None,
            utc_offset_secs: 0,
            error: None,
            editing: None,
            enlarged: None,
            capture_request: None,
            capture: None,
            replacement: None,
            saving_image: None,
            voice: None,
            voice_error: None,
            voice_stopping: false,
            loaded: true,
            entries: vec![Entry {
                anchor: TradeJournalAnchor::Order(2),
                description: "note".into(),
                image: Some(texture),
                image_unavailable: false,
            }],
        };
        let mut draw = |ui: &mut egui::Ui| {
            detail.show(ui.ctx(), &mut host, true);
        };
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        screen.frame(vec![], &mut draw);
        screen.click("View snapshot", &mut draw);
        assert!(screen.words().iter().any(|text| text == "Back"));
        screen.click("Back", &mut draw);
        assert!(screen.words().iter().any(|text| text == "View snapshot"));
    }

    #[test]
    fn a_replacement_is_previewed_and_can_be_cancelled_before_saving() {
        use crate::ui::render_tests::Clicker;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        let mut screen = Clicker::new(egui::vec2(760.0, 620.0));
        let mut detail = TradeDetail {
            trade: PaperClosedTrade {
                id: 5,
                account_id: 1,
                entry_order_ids: None,
                instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
                side: PaperPositionSide::Long,
                entry_timestamp: 0,
                exit_timestamp: 0,
                entry_price: 100.0,
                exit_price: 110.0,
                quantity: 1.0,
                gross_pnl: 10.0,
                commission: 0.0,
            },
            pending: None,
            utc_offset_secs: 0,
            error: None,
            editing: None,
            enlarged: None,
            capture_request: None,
            capture: None,
            replacement: None,
            saving_image: None,
            voice: None,
            voice_error: None,
            voice_stopping: false,
            loaded: true,
            entries: Vec::new(),
        };
        {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.frame(vec![], &mut draw);
            screen.frame(vec![], &mut draw);
            screen.click("Capture chart snapshot", &mut draw);
        }
        let anchor = detail.take_capture_request().unwrap();
        assert_eq!(anchor, TradeJournalAnchor::ClosedTrade(5));
        let scene = crate::service::snapshot::raster::Scene::new(
            Vec::new(),
            egui::TexturesDelta::default(),
            1.0,
            (12, 8),
            egui::Color32::BLACK,
        );
        detail.begin_capture(anchor, scene, &screen.context());
        crate::service::work_queue::wait_until("replacement preview", || {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.frame(vec![], &mut draw);
            drop(draw);
            detail.replacement.is_some()
        });
        {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.click("Cancel", &mut draw);
        }
        assert!(detail.replacement.is_none());
        assert!(detail.saving_image.is_none());
    }

    #[test]
    fn a_dictated_transcript_goes_into_the_open_editor() {
        use crate::service::speech::Session;
        use crate::ui::render_tests::Clicker;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        let mut screen = Clicker::new(egui::vec2(760.0, 620.0));
        let trade = PaperClosedTrade {
            id: 5,
            account_id: 1,
            entry_order_ids: None,
            instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
            side: PaperPositionSide::Long,
            entry_timestamp: 0,
            exit_timestamp: 0,
            entry_price: 100.0,
            exit_price: 110.0,
            quantity: 1.0,
            gross_pnl: 10.0,
            commission: 0.0,
        };
        let mut detail = TradeDetail {
            trade,
            utc_offset_secs: 0,
            pending: None,
            entries: Vec::new(),
            loaded: true,
            error: None,
            editing: None,
            enlarged: None,
            capture_request: None,
            capture: None,
            replacement: None,
            saving_image: None,
            voice: None,
            voice_error: None,
            voice_stopping: false,
        };
        {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.frame(vec![], &mut draw);
            screen.frame(vec![], &mut draw);
            screen.click("Add journal entry", &mut draw);
        }
        assert!(detail.editing.is_some());
        let (sender, receiver) = std::sync::mpsc::channel();
        detail.voice = Some(Session::from_parts(
            crate::service::work_queue::Pending::from_receiver(receiver),
            Arc::new(|| {}),
        ));
        sender.send(Ok("waited for the breakout".into())).unwrap();
        {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.frame(vec![], &mut draw);
        }
        assert!(detail.voice.is_none());
        assert_eq!(
            detail.editing.as_ref().map(|(_, text)| text.as_str()),
            Some("waited for the breakout")
        );
    }

    #[test]
    fn a_failed_load_does_not_offer_to_overwrite_an_unknown_entry() {
        use crate::ui::render_tests::Clicker;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        let mut screen = Clicker::new(egui::vec2(760.0, 620.0));
        let trade = PaperClosedTrade {
            id: 5,
            account_id: 1,
            entry_order_ids: None,
            instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
            side: PaperPositionSide::Long,
            entry_timestamp: 0,
            exit_timestamp: 0,
            entry_price: 100.0,
            exit_price: 110.0,
            quantity: 1.0,
            gross_pnl: 10.0,
            commission: 0.0,
        };
        let mut detail = TradeDetail::open(&host, trade, 0, &screen.context());
        {
            let mut draw = |ui: &mut egui::Ui| {
                detail.show(ui.ctx(), &mut host, true);
            };
            screen.frame(vec![], &mut draw);
            screen.frame(vec![], &mut draw);
            assert!(
                !screen
                    .words()
                    .iter()
                    .any(|text| text == "Add journal entry")
            );
            screen.click("Capture chart snapshot", &mut draw);
        }
        assert!(detail.take_capture_request().is_none());
    }

    #[test]
    #[ignore = "writes pictures"]
    fn gallery_of_trade_detail() {
        let _restore = crate::ui::theme::RestoreDefaultTheme;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        for light in [false, true] {
            let mut screen = Screen::new(egui::vec2(760.0, 620.0));
            screen.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let mut detail = TradeDetail {
                trade: PaperClosedTrade {
                    id: 5,
                    account_id: 1,
                    entry_order_ids: Some(vec![2]),
                    instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
                    side: PaperPositionSide::Long,
                    entry_timestamp: 0,
                    exit_timestamp: 0,
                    entry_price: 100.0,
                    exit_price: 110.0,
                    quantity: 1.0,
                    gross_pnl: 10.0,
                    commission: 0.0,
                },
                pending: None,
                utc_offset_secs: 0,
                error: None,
                editing: None,
                enlarged: None,
                capture_request: None,
                capture: None,
                replacement: None,
                saving_image: None,
                voice: None,
                voice_error: None,
                voice_stopping: false,
                loaded: true,
                entries: vec![Entry {
                    anchor: TradeJournalAnchor::Order(2),
                    description: "I waited for the breakout and planned the exit before entering."
                        .into(),
                    image: None,
                    image_unavailable: false,
                }],
            };
            let mut output = None;
            for _ in 0..4 {
                output = Some(screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    let ctx = ui.ctx().clone();
                    detail.show(&ctx, &mut host, true);
                }));
            }
            screen.save(
                if light {
                    "paper-trade-detail-light"
                } else {
                    "paper-trade-detail-dark"
                },
                output.unwrap(),
            );
            detail.entries[0].image = Some(screen.ctx.load_texture(
                "sample-trade-snapshot",
                egui::ColorImage::example(),
                egui::TextureOptions::LINEAR,
            ));
            let mut output = None;
            for _ in 0..4 {
                output = Some(screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    let ctx = ui.ctx().clone();
                    detail.show(&ctx, &mut host, true);
                }));
            }
            screen.save(
                if light {
                    "paper-trade-image-light"
                } else {
                    "paper-trade-image-dark"
                },
                output.unwrap(),
            );
            detail.enlarged = Some(0);
            let mut output = None;
            for _ in 0..4 {
                output = Some(screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    let ctx = ui.ctx().clone();
                    detail.show(&ctx, &mut host, true);
                }));
            }
            screen.save(
                if light {
                    "paper-trade-large-light"
                } else {
                    "paper-trade-large-dark"
                },
                output.unwrap(),
            );
            detail.enlarged = None;
            detail.replacement = Some(Replacement {
                anchor: TradeJournalAnchor::Order(2),
                image: DraftImage {
                    png: std::sync::Arc::from(&[][..]),
                    captured_at: 0,
                },
                preview: detail.entries[0].image.as_ref().unwrap().clone(),
            });
            let mut output = None;
            for _ in 0..4 {
                output = Some(screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    let ctx = ui.ctx().clone();
                    detail.show(&ctx, &mut host, true);
                }));
            }
            screen.save(
                if light {
                    "paper-trade-replacement-light"
                } else {
                    "paper-trade-replacement-dark"
                },
                output.unwrap(),
            );
            detail.replacement = None;
            let mut output = None;
            for _ in 0..4 {
                output = Some(screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    ui.allocate_ui_with_layout(
                        egui::vec2(280.0, 400.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            detail.preview(ui, &mut host);
                        },
                    );
                }));
            }
            screen.save(
                if light {
                    "paper-trade-preview-light"
                } else {
                    "paper-trade-preview-dark"
                },
                output.unwrap(),
            );
            if light {
                crate::i18n::with_locale(crate::i18n::Locale::PSEUDO, || {
                    let mut output = None;
                    for _ in 0..4 {
                        output = Some(screen.run(vec![], |ui| {
                            crate::ui::theme::sync(ui.ctx());
                            ui.allocate_ui_with_layout(
                                egui::vec2(280.0, 400.0),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    detail.preview(ui, &mut host);
                                },
                            );
                        }));
                    }
                    screen.save("paper-trade-preview-pseudo", output.unwrap());
                });
            }
        }
    }

    /// The detail sheet's editor with its dictation controls, at a narrow and a wide window, in
    /// both themes and in the pseudo-locale.
    #[test]
    #[ignore = "writes pictures"]
    fn gallery_of_trade_detail_editor() {
        let _restore = crate::ui::theme::RestoreDefaultTheme;
        let mut host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
        for (shape, size) in [
            ("narrow", egui::vec2(360.0, 620.0)),
            ("wide", egui::vec2(900.0, 620.0)),
        ] {
            for light in [false, true] {
                let tag = if light { "light" } else { "dark" };
                let mut screen = Screen::new(size);
                screen.ctx.set_theme(if light {
                    egui::ThemePreference::Light
                } else {
                    egui::ThemePreference::Dark
                });
                let mut detail = TradeDetail {
                    trade: PaperClosedTrade {
                        id: 5,
                        account_id: 1,
                        entry_order_ids: Some(vec![2]),
                        instrument: PaperInstrument::chart(
                            "BTCUSDT",
                            "Bitcoin",
                            DataSource::Binance,
                        ),
                        side: PaperPositionSide::Long,
                        entry_timestamp: 0,
                        exit_timestamp: 0,
                        entry_price: 100.0,
                        exit_price: 110.0,
                        quantity: 1.0,
                        gross_pnl: 10.0,
                        commission: 0.0,
                    },
                    pending: None,
                    utc_offset_secs: 0,
                    error: None,
                    editing: Some((
                        TradeJournalAnchor::Order(2),
                        "I waited for the breakout and planned the exit before entering.".into(),
                    )),
                    enlarged: None,
                    capture_request: None,
                    capture: None,
                    replacement: None,
                    saving_image: None,
                    voice: None,
                    voice_error: None,
                    voice_stopping: false,
                    loaded: true,
                    entries: vec![Entry {
                        anchor: TradeJournalAnchor::Order(2),
                        description:
                            "I waited for the breakout and planned the exit before entering.".into(),
                        image: None,
                        image_unavailable: false,
                    }],
                };
                let mut output = None;
                for _ in 0..4 {
                    output = Some(screen.run(vec![], |ui| {
                        crate::ui::theme::sync(ui.ctx());
                        let ctx = ui.ctx().clone();
                        detail.show(&ctx, &mut host, true);
                    }));
                }
                screen.save(
                    &format!("paper-trade-editor-{shape}-{tag}"),
                    output.unwrap(),
                );
                if light {
                    crate::i18n::with_locale(crate::i18n::Locale::PSEUDO, || {
                        let mut output = None;
                        for _ in 0..4 {
                            output = Some(screen.run(vec![], |ui| {
                                crate::ui::theme::sync(ui.ctx());
                                let ctx = ui.ctx().clone();
                                detail.show(&ctx, &mut host, true);
                            }));
                        }
                        screen.save(
                            &format!("paper-trade-editor-{shape}-pseudo"),
                            output.unwrap(),
                        );
                    });
                }
            }
        }
    }
}
