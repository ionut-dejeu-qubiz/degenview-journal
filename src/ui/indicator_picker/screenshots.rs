//! Device-local screenshots, loaded only when a saved script's preview is visible.

use super::IndicatorPicker;
use crate::model::indicators::catalog::EntryKey;
use crate::service::work_queue::{self, Pending};
use degenview_market_core::lock::lock;
use eframe::egui::{self, ColorImage, Painter, Rect, TextureHandle};

pub(super) enum Screenshot {
    Loading(Pending<Option<ColorImage>>),
    Ready(Option<TextureHandle>),
}

impl IndicatorPicker {
    pub(super) fn screenshot(
        &mut self,
        ctx: &egui::Context,
        key: &EntryKey,
    ) -> Option<TextureHandle> {
        let EntryKey::Script(id) = key else {
            return None;
        };
        let shot = self.screenshots.entry(id.clone()).or_insert_with(|| {
            let store = self.store.clone();
            let id = id.clone();
            Screenshot::Loading(work_queue::start(Some(ctx.into()), move || {
                let png = lock(&store).script_chart_preview(&id).ok()??;
                let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                    .ok()?
                    .into_rgba8();
                Some(ColorImage::from_rgba_unmultiplied(
                    [decoded.width() as usize, decoded.height() as usize],
                    decoded.as_raw(),
                ))
            }))
        });
        if let Screenshot::Loading(job) = shot
            && let Some(result) = job.poll_or(|| None)
        {
            *shot = Screenshot::Ready(result.map(|image| {
                ctx.load_texture(
                    format!("indicator-preview-{id}"),
                    image,
                    egui::TextureOptions::LINEAR,
                )
            }));
        }
        match shot {
            Screenshot::Ready(texture) => texture.clone(),
            Screenshot::Loading(_) => None,
        }
    }
}

pub(super) fn paint(painter: &Painter, art: Rect, screenshot: &TextureHandle) {
    let size = screenshot.size_vec2();
    let scale = (art.width() / size.x).min(art.height() / size.y);
    painter.image(
        screenshot.id(),
        Rect::from_center_size(art.center(), size * scale),
        Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}
