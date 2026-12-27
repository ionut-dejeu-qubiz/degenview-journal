//! On-demand access to the journal attached to an order in history.

use crate::host::paper::trade_journal::{JournalImage, LoadedReflection};
use crate::host::paper::{PaperHost, PaperHostError};
use crate::i18n::tr;
use crate::service::work_queue::Pending;
use crate::ui::{kit, theme};
use eframe::egui::{self, Id};

pub(super) struct OrderDetail {
    account: u64,
    order: u64,
    pending: Option<Pending<Result<Vec<LoadedReflection>, PaperHostError>>>,
    description: Option<String>,
    image: Option<egui::TextureHandle>,
    image_unavailable: bool,
    error: Option<String>,
}

impl OrderDetail {
    pub fn open(host: &PaperHost, account: u64, order: u64, ctx: &egui::Context) -> Self {
        let (pending, error) = match host.load_order_reflection(account, order, Some(ctx.into())) {
            Ok(pending) => (Some(pending), None),
            Err(error) => (None, Some(error.to_string())),
        };
        Self {
            account,
            order,
            pending,
            description: None,
            image: None,
            image_unavailable: false,
            error,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if let Some(result) = self
            .pending
            .as_mut()
            .and_then(|pending| pending.poll_or(|| Err(PaperHostError::StoreUnavailable)))
        {
            self.pending = None;
            match result {
                Ok(mut entries) => {
                    if let Some(entry) = entries.pop() {
                        self.description = entry.entry.description;
                        match entry.image {
                            JournalImage::Ready(image) => {
                                let size = [image.width() as usize, image.height() as usize];
                                self.image = Some(ctx.load_texture(
                                    format!("paper-order-{}-{}", self.account, self.order),
                                    egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()),
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                            JournalImage::Missing | JournalImage::Corrupt => {
                                self.image_unavailable = true
                            }
                            JournalImage::None => {}
                        }
                    }
                }
                Err(error) => self.error = Some(error.to_string()),
            }
        }
        let mut close = false;
        let width = (ctx.content_rect().width() - 48.0).clamp(240.0, 520.0);
        let (_, escaped) = kit::sheet::show_escapable(
            ctx,
            kit::sheet::window_id(
                ctx,
                Id::unique(("paper-order-journal", self.account, self.order)),
            ),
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
                        ui.horizontal(|ui| {
                            ui.label(tr!("Order"));
                            ui.label(self.order.to_string());
                        });
                        egui::ScrollArea::vertical()
                            .max_height((ctx.content_rect().height() - 180.0).max(100.0))
                            .show(ui, |ui| {
                                if self.pending.is_some() {
                                    ui.add(kit::loading::LoadingIndicator::new().size(16.0));
                                    ui.label(tr!("Loading…"));
                                } else if let Some(error) = &self.error {
                                    ui.colored_label(theme::down(), error);
                                } else {
                                    if let Some(image) = &self.image {
                                        let size = image.size_vec2();
                                        let scale = (ui.available_width() / size.x)
                                            .min(300.0 / size.y)
                                            .min(1.0);
                                        ui.image((image.id(), size * scale));
                                    }
                                    if self.image_unavailable {
                                        ui.label(tr!("Image unavailable"));
                                    }
                                    if let Some(description) = &self.description {
                                        ui.label(description);
                                    }
                                    if self.description.is_none()
                                        && self.image.is_none()
                                        && !self.image_unavailable
                                    {
                                        ui.label(tr!("The journal is empty"));
                                    }
                                }
                            });
                        ui.add_space(12.0);
                        if kit::sheet_button(ui, tr!("Close"), false, true).clicked() {
                            close = true;
                        }
                    });
            },
        );
        escaped || close
    }
}
