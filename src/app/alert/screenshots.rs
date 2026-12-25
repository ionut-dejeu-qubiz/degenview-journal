//! Captures and stores chart images requested by price-alert trigger events.

use crate::service::snapshot::raster;
use crate::service::work_queue::SNAPSHOTS;
use crate::store::alert::AlertScreenshotStatus;
use crate::workspace::CaptureError;
use std::sync::atomic::{AtomicUsize, Ordering};

const MAX_ALERT_SCREENSHOT_JOBS: usize = 8;
static ALERT_SCREENSHOT_JOBS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn capture(
    store: crate::store::SharedStore,
    event_id: String,
    source: Option<(u64, u64, u64)>,
    captured_at_ms: i64,
    scene: Result<raster::Scene, CaptureError>,
    notify: Option<crate::service::notify::Notify>,
) {
    let active = ALERT_SCREENSHOT_JOBS.fetch_add(1, Ordering::AcqRel);
    if active >= MAX_ALERT_SCREENSHOT_JOBS {
        ALERT_SCREENSHOT_JOBS.fetch_sub(1, Ordering::AcqRel);
        SNAPSHOTS.submit(move || {
            let store = degenview_market_core::lock::lock(&store);
            let _ = store.begin_alert_screenshot(&event_id, source, captured_at_ms);
            let _ = store.fail_alert_screenshot(
                &event_id,
                AlertScreenshotStatus::Unavailable,
                Some("Screenshot worker queue is full."),
            );
        });
        return;
    }
    SNAPSHOTS.submit(move || {
        struct JobSlot;
        impl Drop for JobSlot {
            fn drop(&mut self) {
                ALERT_SCREENSHOT_JOBS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _slot = JobSlot;
        {
            let store = degenview_market_core::lock::lock(&store);
            if store
                .begin_alert_screenshot(&event_id, source, captured_at_ms)
                .is_err()
            {
                return;
            }
        }
        let source_unavailable = matches!(
            &scene,
            Err(CaptureError::NoChart | CaptureError::NoMarketChart | CaptureError::NotLaidOut)
        );
        let result = match scene {
            Ok(scene) => crate::service::snapshot::rasterize_png(&scene),
            Err(error) => Err(error.to_string()),
        };
        let store = degenview_market_core::lock::lock(&store);
        match result {
            Ok((width, height, png)) => {
                match store.save_alert_screenshot(&event_id, width, height, &png) {
                    Ok(AlertScreenshotStatus::Captured) => {}
                    Ok(status) => {
                        let _ = store.fail_alert_screenshot(&event_id, status, None);
                    }
                    Err(error) => {
                        let _ = store.fail_alert_screenshot(
                            &event_id,
                            AlertScreenshotStatus::Failed,
                            Some(&error.to_string()),
                        );
                    }
                }
            }
            Err(error) => {
                let status = if source_unavailable {
                    AlertScreenshotStatus::Unavailable
                } else if error.contains("size limit") || error.contains("dimensions") {
                    AlertScreenshotStatus::TooLarge
                } else {
                    AlertScreenshotStatus::Failed
                };
                let _ = store.fail_alert_screenshot(&event_id, status, Some(&error));
            }
        }
        drop(store);
        if let Some(notify) = notify {
            notify.notify();
        }
    });
}
