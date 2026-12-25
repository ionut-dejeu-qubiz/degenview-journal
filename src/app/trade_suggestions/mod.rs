//! Connects suggestion commits to the live tab and its current execution context.

use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use eframe::egui;

use super::DegenViewApp;
use super::tabs::TabContent;
use crate::host::tab::window::{TabWindowHost, VisibleTabError};
use crate::host::trade_suggestion::{CommitPermit, CommitPurpose, MonitorError};
use crate::service::chart_series::ChartFence;
use crate::service::snapshot::raster;
use crate::service::work_queue::SNAPSHOTS;
use crate::store::scripts::registry::{LibraryRegistry, RevisionError};
use crate::store::trade_suggestion::ScreenshotStatus;
use crate::workspace::CaptureError;
use crate::workspace::trade_suggestions::{CommitContext, SuggestionAlertRequest};
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_SUGGESTION_SCREENSHOT_JOBS: usize = 8;
static SUGGESTION_SCREENSHOT_JOBS: AtomicUsize = AtomicUsize::new(0);

fn save_toast_image(key: &crate::model::trade_suggestion::SignalKey, png: &[u8]) -> Option<String> {
    const LIMIT: u64 = 128 * 1024 * 1024;
    const RETENTION: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 60 * 60);
    let directory = std::env::temp_dir().join("degenview-alert-screenshots");
    std::fs::create_dir_all(&directory).ok()?;
    let digest = crate::model::encoding::sha256_hex(&serde_json::to_vec(key).ok()?);
    let destination = directory.join(format!("{digest}.png"));
    let cutoff = std::time::SystemTime::now().checked_sub(RETENTION)?;
    let mut files = std::fs::read_dir(&directory)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() || entry.path() == destination {
                return None;
            }
            let modified = metadata.modified().ok()?;
            Some((entry.path(), metadata.len(), modified))
        })
        .collect::<Vec<_>>();
    for (path, _, modified) in &files {
        if *modified < cutoff {
            let _ = std::fs::remove_file(path);
        }
    }
    files.retain(|(_, _, modified)| *modified >= cutoff);
    files.sort_by_key(|(_, _, modified)| *modified);
    let mut total = files.iter().map(|(_, size, _)| *size).sum::<u64>();
    for (path, size, _) in files {
        if total.saturating_add(png.len() as u64) <= LIMIT {
            break;
        }
        let _ = std::fs::remove_file(path);
        total = total.saturating_sub(size);
    }
    std::fs::write(&destination, png).ok()?;
    Some(destination.to_string_lossy().into_owned())
}

fn capture_suggestion_screenshot(
    store: crate::store::SharedStore,
    tab_id: u64,
    request: SuggestionAlertRequest,
    captured_at_ms: i64,
    scene: Result<raster::Scene, CaptureError>,
    notify: Option<crate::service::notify::Notify>,
    delivery: Option<(
        Arc<dyn crate::service::alert::macos_notifications::Notifier>,
        crate::model::alert::notification::NotificationContent,
    )>,
) -> bool {
    let mut active = SUGGESTION_SCREENSHOT_JOBS.load(Ordering::Acquire);
    loop {
        if active >= MAX_SUGGESTION_SCREENSHOT_JOBS {
            break;
        }
        match SUGGESTION_SCREENSHOT_JOBS.compare_exchange_weak(
            active,
            active + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => break,
            Err(current) => active = current,
        }
    }
    if active >= MAX_SUGGESTION_SCREENSHOT_JOBS {
        let failed_key = request.suggestion.key.clone();
        let chart_id = request.chart_id;
        let chart_generation = request.chart_generation;
        SNAPSHOTS.submit(move || {
            let shared_store = store.clone();
            let store_guard = degenview_market_core::lock::lock(&store);
            let _ = store_guard.begin_suggestion_screenshot(
                &failed_key,
                tab_id,
                chart_id,
                chart_generation,
                captured_at_ms,
            );
            let _ = store_guard.fail_suggestion_screenshot(
                &failed_key,
                ScreenshotStatus::Unavailable,
                Some("Screenshot worker queue is full."),
            );
            drop(store_guard);
            if let Some((notifier, mut content)) = delivery {
                content.image_path = None;
                let key = failed_key.clone();
                crate::service::alert::macos_notifications::notify_async(
                    notifier,
                    content,
                    move |_, outcome| {
                        let store = degenview_market_core::lock::lock(&shared_store);
                        let _ = store.finish_suggestion_notification(
                            &key,
                            Some(outcome.as_ref().map(|_| ()).map_err(String::as_str)),
                        );
                    },
                );
            }
        });
        return false;
    }
    SNAPSHOTS.submit(move || {
        struct JobSlot;
        impl Drop for JobSlot {
            fn drop(&mut self) {
                SUGGESTION_SCREENSHOT_JOBS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _slot = JobSlot;
        let key = request.suggestion.key;
        let begin = {
            let store = degenview_market_core::lock::lock(&store);
            store.begin_suggestion_screenshot(
                &key,
                tab_id,
                request.chart_id,
                request.chart_generation,
                captured_at_ms,
            )
        };
        let can_record = begin.is_ok();
        let source_unavailable = matches!(
            &scene,
            Err(CaptureError::NoChart | CaptureError::NoMarketChart | CaptureError::NotLaidOut)
        );
        let result = match scene {
            Ok(scene) => crate::service::snapshot::rasterize_png(&scene),
            Err(error) => Err(error.to_string()),
        };
        let store_guard = degenview_market_core::lock::lock(&store);
        let image_path = if can_record {
            match result {
                Ok((width, height, png)) => {
                    let saved = store_guard
                        .save_suggestion_screenshot(&key, width, height, &png)
                        .ok()
                        == Some(ScreenshotStatus::Captured);
                    if saved {
                        save_toast_image(&key, &png)
                    } else {
                        None
                    }
                }
                Err(error) => {
                    let status = if source_unavailable {
                        ScreenshotStatus::Unavailable
                    } else if error.contains("size limit") || error.contains("dimensions") {
                        ScreenshotStatus::TooLarge
                    } else {
                        ScreenshotStatus::Failed
                    };
                    let _ = store_guard.fail_suggestion_screenshot(&key, status, Some(&error));
                    None
                }
            }
        } else {
            None
        };
        drop(store_guard);
        if delivery.is_none() {
            let store = degenview_market_core::lock::lock(&store);
            let _ = store.finish_suggestion_notification(&key, None);
        }
        if let Some((notifier, mut content)) = delivery {
            content.image_path = image_path;
            let store = store.clone();
            let key = key.clone();
            crate::service::alert::macos_notifications::notify_async(
                notifier,
                content,
                move |_, outcome| {
                    let store = degenview_market_core::lock::lock(&store);
                    let _ = store.finish_suggestion_notification(
                        &key,
                        Some(outcome.as_ref().map(|_| ()).map_err(String::as_str)),
                    );
                },
            );
        }
        if let Some(notify) = notify {
            notify.notify();
        }
    });
    true
}

struct WorkspacePermit {
    tab_id: u64,
    tab: Weak<Mutex<TabContent>>,
    windows: TabWindowHost,
    context: CommitContext,
    chart_fence: ChartFence,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl CommitPermit for WorkspacePermit {
    fn with_permit(
        &self,
        purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError> {
        let tab = self.tab.upgrade();
        let mut visible = None;
        let mut content = None;
        let mut library = None;
        let mut chart_fence = None;
        let mut acquire = || {
            visible = Some(self.windows.try_hold_visible(self.tab_id).map_err(
                |error| match error {
                    VisibleTabError::Busy => MonitorError::WorkspaceBusy,
                    VisibleTabError::Hidden => MonitorError::Obsolete,
                },
            )?);
            let tab = tab.as_ref().ok_or(MonitorError::Obsolete)?;
            let guard = match tab.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(MonitorError::WorkspaceBusy);
                }
                // A poisoned workspace cannot prove that its state is still sound.
                Err(std::sync::TryLockError::Poisoned(_)) => return Err(MonitorError::Obsolete),
            };
            let TabContent::Chart(workspace) = &*guard else {
                return Err(MonitorError::Obsolete);
            };
            if !workspace.suggestion_context_is_current(&self.context) {
                return Err(MonitorError::Obsolete);
            }
            library = Some(
                LibraryRegistry::try_hold_revision(self.context.library_revision()).map_err(
                    |error| match error {
                        RevisionError::Busy => MonitorError::WorkspaceBusy,
                        RevisionError::Changed => MonitorError::Obsolete,
                    },
                )?,
            );
            if let CommitPurpose::Paper(ref ticket) = purpose {
                if !workspace.suggestion_ticket_matches(ticket) {
                    return Err(MonitorError::Obsolete);
                }
            }
            if matches!(purpose, CommitPurpose::Acceptance | CommitPurpose::Paper(_)) {
                let fence = self
                    .chart_fence
                    .try_hold()
                    .ok_or(MonitorError::WorkspaceBusy)?;
                let snapshot = fence
                    .chart(Instant::now())
                    .map_err(|()| MonitorError::WorkspaceBusy)?;
                if !workspace.suggestion_acceptance_feed_current(
                    &self.context,
                    snapshot.as_ref(),
                    (self.clock)(),
                ) {
                    return Err(MonitorError::Obsolete);
                }
                chart_fence = Some(fence);
            }
            content = Some(guard);
            Ok(())
        };
        let result = transaction(&mut acquire);
        drop(acquire);
        drop(chart_fence);
        drop(library);
        drop(content);
        drop(visible);
        result
    }
}

impl DegenViewApp {
    /// Drives only session-confirmed runs; their worker checks the same tab again at commit.
    pub(super) fn tick_trade_suggestions(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        let now_ms = crate::clock::now_ms();
        let generation = self.session.generation();
        let mut needs_save = false;
        let notification_settings = degenview_market_core::lock::lock(self.alerts.host())
            .settings()
            .clone();
        for slot in self.tabs.slots() {
            let tab_id = slot.id();
            let windows = self.tabs.windows().clone();
            let visible = windows.is_tab_visible(tab_id);
            let weak = Arc::downgrade(&slot.content);
            if let Ok(mut content) = slot.content.lock()
                && let TabContent::Chart(workspace) = &mut *content
            {
                needs_save |= workspace.tick_suggestions(
                    now,
                    now_ms,
                    visible,
                    generation,
                    |snapshot, chart, script| {
                        self.session.suggestion_state_saved(snapshot, chart, script)
                    },
                    |context| {
                        let chart_fence = ChartFence::new(context.market(), context.timeframe());
                        Arc::new(WorkspacePermit {
                            tab_id,
                            tab: weak.clone(),
                            windows: windows.clone(),
                            context,
                            chart_fence,
                            clock: Arc::new(crate::clock::now_ms),
                        })
                    },
                    Some(ctx.into()),
                );
                for request in workspace.take_suggestion_alert_requests() {
                    let scene = workspace.freeze_suggestion_scene(
                        ctx,
                        request.chart_id,
                        request.chart_generation,
                    );
                    let delivery = if crate::model::alert::notification::notifications_enabled(
                        &notification_settings,
                    ) && self.notifier.available()
                    {
                        Some((
                            Arc::clone(&self.notifier),
                            crate::model::alert::notification::trade_suggestion_content(
                                &request.suggestion,
                                &notification_settings,
                                tab_id,
                                request.chart_id,
                                request.chart_generation,
                            ),
                        ))
                    } else {
                        None
                    };
                    capture_suggestion_screenshot(
                        self.store.clone(),
                        tab_id,
                        request.clone(),
                        now_ms,
                        scene,
                        Some(ctx.into()),
                        delivery,
                    );
                }
            }
        }
        if needs_save {
            self.session.request_save();
        }
    }
}

#[cfg(test)]
mod tests;
