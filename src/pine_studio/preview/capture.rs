//! Capture the open script's preview using the chart snapshot renderer.

use super::super::PineStudio;
use crate::i18n::tr;
use crate::model::chart::snapshot::{SnapshotDimensions, SnapshotScale};
use crate::model::pine::script::{ScriptId, ScriptType};
use crate::model::{IndicatorConfig, chart::price_scale::PriceScaleMode};
use crate::service::{snapshot, work_queue::SNAPSHOTS};
use crate::ui::{SnapshotInput, theme};
use degenview_market_core::lock::lock;
use eframe::egui;
use std::time::{Duration, Instant};

pub(in crate::pine_studio) struct Screenshot {
    script: ScriptId,
    source: String,
    png: Vec<u8>,
}

impl PineStudio {
    pub(in crate::pine_studio) fn capture_saved_preview_when_ready(&mut self, ctx: &egui::Context) {
        let Some(id) = self.gallery_capture_requested.as_ref() else {
            return;
        };
        if self.open.as_ref().is_none_or(|open| &open.id != id) {
            self.gallery_capture_requested = None;
        } else if self.can_capture_gallery_preview() {
            self.capture_gallery_preview(ctx);
        }
    }

    pub(in crate::pine_studio) fn can_capture_gallery_preview(&self) -> bool {
        self.gallery_capture.is_none()
            && self.prefs.chart_visible
            && self.open.as_ref().is_some_and(|open| {
                open.script_type != ScriptType::Library
                    && !open.editor.is_dirty()
                    && self.preview.script_id.as_deref() == Some(open.id.as_str())
                    && self.preview.applied_source.as_deref() == Some(open.editor.source.as_str())
                    && self.preview.card.pine_preview_finished(&open.editor.source)
            })
            && !self.preview.candles.is_empty()
            && self
                .preview
                .card
                .pine_instances()
                .iter()
                .any(|instance| instance.visible)
    }

    pub(in crate::pine_studio) fn capture_gallery_preview(&mut self, ctx: &egui::Context) {
        if !self.can_capture_gallery_preview() {
            return;
        }
        let Some(open) = &self.open else { return };
        self.gallery_capture_requested = None;
        let preview = &self.preview;
        let size = preview.card.snapshot_size();
        let scene =
            SnapshotDimensions::fit_bounded(size.x, size.y, SnapshotScale::X1, 960, 960 * 540)
                .and_then(|dimensions| {
                    preview
                        .card
                        .snapshot_scene(
                            &SnapshotInput {
                                symbol: &preview.market.ticker,
                                source: preview.market.source,
                                candles: &preview.candles,
                                scale_mode: PriceScaleMode::Regular,
                                scale_inverted: false,
                                indicators: &IndicatorConfig::default(),
                                drawings: &[],
                                open_notes: &[],
                                images: None,
                                hide_all_drawings: false,
                                replay_active: false,
                                countdown: None,
                                extended: None,
                                include_trading: false,
                                frame: Default::default(),
                            },
                            dimensions,
                            theme::background(),
                        )
                        .ok()
                });
        if let Some(scene) = scene {
            self.gallery_saved_at = None;
            let id = open.id.clone();
            let source = open.editor.source.clone();
            self.gallery_capture = Some(SNAPSHOTS.start(Some(ctx.into()), move || {
                snapshot::rasterize_png(&scene)
                    .ok()
                    .map(|(_, _, png)| Screenshot {
                        script: id,
                        source,
                        png,
                    })
            }));
        } else {
            self.error = Some(tr!("Could not save the indicator screenshot.").to_owned());
        }
    }

    pub(in crate::pine_studio) fn poll_gallery_capture(&mut self, ctx: &egui::Context) {
        let Some(result) = self
            .gallery_capture
            .as_mut()
            .and_then(|job| job.poll_or(|| None))
        else {
            return;
        };
        self.gallery_capture = None;
        let saved = if let Some(shot) = result {
            if self
                .script_named(&shot.script)
                .is_none_or(|script| script.source != shot.source)
            {
                return;
            }
            lock(&self.shared)
                .save_script_chart_preview(&shot.script, &shot.png)
                .is_ok()
        } else {
            false
        };
        if saved {
            self.gallery_saved_at = Some(Instant::now());
            ctx.request_repaint_after(Duration::from_secs(3));
        } else {
            self.error = Some(tr!("Could not save the indicator screenshot.").to_owned());
        }
    }
}
