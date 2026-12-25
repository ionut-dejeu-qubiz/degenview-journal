//! The app's alert coordinator: the alert host, the runtime this window runs when the login-item
//! agent does not, the FX rates sheets and alerts are priced with, the Alerts window and the
//! banner that shows what fired.

mod fx;
mod registration;
mod screenshots;
#[cfg(test)]
mod tests;
mod window;

pub(super) use fx::SharedFxRates;

use super::DegenViewApp;
use super::now_ms;
use super::tabs::TabContent;
use crate::host::alert::AlertHost;
use crate::host::alert::activity::AlertActivity;
use crate::host::alert::runtime::{AlertRuntimeEvents, AlertRuntimeRunner, GuiRuntimeDecision};
use crate::model::alert::{AlertCurrency, AlertRuntimeOwner, AlertServiceState, AlertState};

use crate::service::alert::background_service::BackgroundAlertService;
use crate::service::alert::macos_notifications::Notifier;
use crate::service::fx::FxRateService;
use crate::service::sound::SystemSounder;
use crate::service::watchlist_quotes::{WatchlistQuoteBook, WatchlistQuoteCoordinator};
use crate::store::SharedStore;
use crate::ui::alert::banner::{self, SharedAlertBanner};
use degenview_market_core::lock::lock;
use eframe::egui;
use fx::AlertFxFeed;
use registration::{AlertRegistration, AlertRuntimeControl};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use window::{AlertsWindow, AlertsWindowEnv};

/// Price and script alerts at the app level. The alert host and the registration are shared with
/// the windows; the rest is the app thread's own.
pub(super) struct AlertCoordinator {
    host: Arc<Mutex<AlertHost>>,
    runner: AlertRuntimeRunner,
    registration: AlertRegistration,
    fx: AlertFxFeed,
    window: AlertsWindow,
    banner: SharedAlertBanner,
    rectangle_banner_started_at_ms: i64,
    rectangle_bannered_ids: HashSet<u64>,
    script_cursor: Option<(i64, i64)>,
    last_script_poll: i64,
    /// Keeps the system from napping this app while it has price alerts to judge.
    activity: AlertActivity,
    screenshot_requests: Vec<crate::model::alert::AlertTriggerEvent>,
    pine_screenshot_requests: Vec<crate::store::pine::PineAlertHistoryEvent>,
}

impl AlertCoordinator {
    /// Registers the background service now if any alert exists (else only asks how it
    /// stands), so the login-item agent can run alerts while the app is closed.
    pub(super) fn new(
        host: AlertHost,
        notifier: Arc<dyn Notifier>,
        fx_rates: Arc<FxRateService>,
        has_rectangle_alerts: bool,
        has_script_alerts: bool,
    ) -> Self {
        let runtime_started_at = now_ms();
        let has_alerts = !host.snapshot().alerts.is_empty() || has_rectangle_alerts;
        let mut service = BackgroundAlertService::default();
        let service_state = if has_alerts || has_script_alerts {
            service.ensure_registered()
        } else {
            service.status()
        };
        let control = AlertRuntimeControl::new(service_state, runtime_started_at);
        Self {
            host: Arc::new(Mutex::new(host)),
            runner: AlertRuntimeRunner::new(AlertRuntimeOwner::App),
            registration: AlertRegistration::new(notifier, service, control),
            fx: AlertFxFeed::new(fx_rates),
            window: AlertsWindow::default(),
            banner: SharedAlertBanner::default(),
            rectangle_banner_started_at_ms: runtime_started_at,
            rectangle_bannered_ids: HashSet::new(),
            script_cursor: None,
            last_script_poll: i64::MIN / 2,
            activity: AlertActivity::default(),
            screenshot_requests: Vec::new(),
            pine_screenshot_requests: Vec::new(),
        }
    }

    pub(super) fn host(&self) -> &Arc<Mutex<AlertHost>> {
        &self.host
    }

    pub(super) fn registration(&self) -> &AlertRegistration {
        &self.registration
    }

    /// The FX rates as the app thread last took them.
    pub(super) fn fx_rates(&self) -> &HashMap<AlertCurrency, f64> {
        self.fx.rates()
    }

    /// The FX rates for the windows' price-alert sheets.
    pub(super) fn fx_shared(&self) -> &SharedFxRates {
        self.fx.shared()
    }

    pub(super) fn open_window(&self, ctx: &egui::Context) {
        self.window.open(ctx);
    }

    pub(super) fn show_save_error(&self, ctx: &egui::Context, error: rusqlite::Error) {
        self.window.set_error(crate::i18n::tr!(
            "Could not save alert. {error}",
            error = error.to_string()
        ));
        self.window.open(ctx);
    }

    /// The banner slot every workspace window paints.
    pub(super) fn banner(&self) -> &SharedAlertBanner {
        &self.banner
    }

    /// An active alert is converted from its market's quote.
    fn alerts_need_fx_rates(&self) -> bool {
        self.runner.rectangle_needs_fx_rates()
            || self.host.lock().is_ok_and(|host| {
                host.snapshot()
                    .alerts
                    .iter()
                    .any(|alert| alert.state == AlertState::Active && alert.unit.needs_rates())
            })
    }

    /// One turn of the alerts: new FX rates, a fetch when an alert or a sheet (`charts_need_fx`
    /// for the chart windows') needs them, then the runtime when this window runs it, or a reload
    /// of what the agent did. What fired shows in the banner.
    pub(super) fn tick(
        &mut self,
        store: &SharedStore,
        quote_book: &WatchlistQuoteBook,
        quote_coordinator: &WatchlistQuoteCoordinator,
        charts_need_fx: impl FnOnce() -> bool,
    ) {
        if self.fx.poll() {
            self.runner.invalidate_quotes();
        }
        if self.alerts_need_fx_rates() || charts_need_fx() || self.window.editor_needs_fx_rates() {
            self.fx.refresh_if_stale();
        }
        let now = now_ms();
        let health = self
            .host
            .lock()
            .map(|host| host.health().clone())
            .unwrap_or_default();
        let turn = self.registration.decide(&health, now);

        let events = if turn.decision == GuiRuntimeDecision::Foreground
            && let Some(lease) = turn.lease.as_ref()
        {
            let mut host = lock(&self.host);
            let runtime_state = if turn.service_state == AlertServiceState::Enabled {
                AlertServiceState::Disabled
            } else {
                turn.service_state
            };
            let events = self.runner.tick(
                &mut host,
                store,
                quote_book,
                quote_coordinator,
                Arc::clone(self.registration.notifier()),
                &SystemSounder,
                self.fx.rates(),
                runtime_state,
                now,
                lease,
            );
            self.activity.sync(host.active_instruments().len());
            events
        } else {
            // The agent judges them, and holds an activity of its own.
            self.activity.sync(0);
            self.runner.suspend_quotes(quote_coordinator);
            let store = lock(store);
            AlertRuntimeEvents {
                price: lock(&self.host).reload_from_store(&store, now),
                rectangles: Vec::new(),
            }
        };
        self.screenshot_requests.extend(
            events
                .price
                .iter()
                .filter(|event| event.include_screenshot)
                .cloned(),
        );
        let recent_rectangles = match lock(store).recent_rectangle_events_cached(now) {
            Ok(events) => events,
            Err(error) => {
                if let Ok(mut host) = self.host.lock() {
                    host.set_rectangle_error(Some(format!(
                        "Rectangle notification events could not be read: {error}"
                    )));
                }
                Vec::new()
            }
        };
        let recent_ids: HashSet<_> = recent_rectangles.iter().map(|event| event.id).collect();
        self.rectangle_bannered_ids
            .retain(|event_id| recent_ids.contains(event_id));

        // The login item can have delivered events while the GUI was away. Only recent
        // deliveries get a banner; older unseen events still contribute to the bell.
        if now.saturating_sub(self.last_script_poll) >= 500 {
            self.last_script_poll = now;
            let db = lock(store);
            let (at, rowid) = *self
                .script_cursor
                .get_or_insert_with(|| (db.last_seen_at().unwrap_or(now), i64::MAX));
            if let Ok(rows) = db.pine_since(at, rowid)
                && !rows.is_empty()
            {
                let mut host = lock(&self.host);
                for (id, event) in rows {
                    self.script_cursor = Some((event.timestamp_ms, id));
                    if event.include_screenshot
                        && event.realtime
                        && now.abs_diff(event.timestamp_ms) <= 2_000
                    {
                        self.pine_screenshot_requests.push(event.clone());
                    }
                    host.receive_script(&db, event.id, event.timestamp_ms);
                    if now.saturating_sub(event.timestamp_ms) < banner::AUTO_DISMISS_MS
                        && crate::model::alert::notification::banners_enabled(host.settings())
                    {
                        self.banner.show_script(
                            event.id,
                            &event.name,
                            &event.message,
                            event.timestamp_ms,
                        );
                    }
                }
            }
        }
        if (!events.price.is_empty()
            || !events.rectangles.is_empty()
            || !recent_rectangles.is_empty())
            && let Ok(host) = self.host.lock()
        {
            for event in &events.price {
                self.banner.show_price(event, host.settings(), now);
            }
            for event in events
                .rectangles
                .iter()
                .chain(recent_rectangles.iter())
                .filter(|event| event.detected_at_ms >= self.rectangle_banner_started_at_ms)
            {
                if self.rectangle_bannered_ids.insert(event.id) {
                    self.banner.show_rectangle(event, host.settings(), now);
                }
            }
        }
    }

    fn take_screenshot_requests(&mut self) -> Vec<crate::model::alert::AlertTriggerEvent> {
        std::mem::take(&mut self.screenshot_requests)
    }

    fn take_pine_screenshot_requests(&mut self) -> Vec<crate::store::pine::PineAlertHistoryEvent> {
        std::mem::take(&mut self.pine_screenshot_requests)
    }
}

impl DegenViewApp {
    pub(super) fn tick_alerts(&mut self, ctx: &egui::Context) {
        let tabs = &self.tabs;
        self.alerts.tick(
            &self.store,
            &self.quote_book,
            &self.quote_coordinator,
            || {
                tabs.slots().iter().any(|tab| {
                    tab.content.lock().is_ok_and(|content| {
                        matches!(&*content, TabContent::Chart(workspace) if workspace.alert_editor_needs_fx_rates())
                    })
                })
            },
        );
        let requests = self.alerts.take_screenshot_requests();
        for event in requests {
            let recent_live_event = event.origin == crate::model::alert::AlertEventOrigin::Live
                && now_ms().abs_diff(event.timestamp_ms) <= 2_000;
            let mut matches = Vec::new();
            for slot in self.tabs.slots().iter().filter(|_| recent_live_event) {
                let Ok(content) = slot.content.lock() else {
                    continue;
                };
                let TabContent::Chart(workspace) = &*content else {
                    continue;
                };
                for chart in workspace
                    .chart_summaries()
                    .into_iter()
                    .filter(|chart| chart.instrument.is_same_market(&event.asset.instrument))
                {
                    matches.push((workspace.id(), Arc::clone(&slot.content), chart.id));
                }
            }
            let (source, scene) = if matches.len() == 1 {
                let (tab_id, content, chart_id) = &matches[0];
                let frozen = content.lock().ok().and_then(|content| {
                    let TabContent::Chart(workspace) = &*content else {
                        return None;
                    };
                    Some(workspace.freeze_alert_scene(ctx, *chart_id))
                });
                match frozen {
                    Some(Ok((generation, scene))) => {
                        (Some((*tab_id, *chart_id, generation)), Ok(scene))
                    }
                    Some(Err(error)) => (None, Err(error)),
                    None => (None, Err(crate::workspace::CaptureError::NoChart)),
                }
            } else {
                (None, Err(crate::workspace::CaptureError::NoChart))
            };
            screenshots::capture(
                Arc::clone(&self.store),
                event.id.to_string(),
                source,
                event.timestamp_ms,
                scene,
                Some(ctx.into()),
            );
        }
        for event in self.alerts.take_pine_screenshot_requests() {
            let (source, scene) = match (
                event.source_tab_id,
                event.source_chart_id,
                event.source_chart_generation,
                event.source_chart_process_id,
                event.source_instance_id,
                event.source_instance_hash.as_deref(),
            ) {
                (
                    Some(tab_id),
                    Some(chart_id),
                    Some(generation),
                    Some(process_id),
                    Some(instance_id),
                    Some(source_hash),
                ) if process_id == std::process::id() => {
                    let mut frozen = None;
                    for slot in self.tabs.slots() {
                        let Ok(content) = slot.content.lock() else {
                            continue;
                        };
                        let TabContent::Chart(workspace) = &*content else {
                            continue;
                        };
                        if workspace.id() == tab_id {
                            frozen = Some(workspace.freeze_pine_alert_scene(
                                ctx,
                                chart_id,
                                generation,
                                instance_id,
                                source_hash,
                            ));
                            break;
                        }
                    }
                    match frozen {
                        Some(Ok(scene)) => (Some((tab_id, chart_id, generation)), Ok(scene)),
                        Some(Err(error)) => (None, Err(error)),
                        None => (None, Err(crate::workspace::CaptureError::NoChart)),
                    }
                }
                _ => (None, Err(crate::workspace::CaptureError::NoChart)),
            };
            screenshots::capture(
                Arc::clone(&self.store),
                format!("pine:{}", event.id),
                source,
                event.timestamp_ms,
                scene,
                Some(ctx.into()),
            );
        }
        // The banner is painted by the tab windows, which have nothing else to wake them: keep
        // them drawing while it is up, so it appears, expires and is dismissed in all of them.
        if !self.alerts.banner().is_empty() {
            self.tabs.repaint_windows(ctx);
        }
    }

    /// Shows the Alerts window while it is open.
    pub(super) fn sync_alerts_viewport(&self, ctx: &egui::Context) {
        let alerts = &self.alerts;
        if !alerts.window.is_open() {
            return;
        }
        window::sync_viewport(
            ctx,
            AlertsWindowEnv {
                window: alerts.window.clone(),
                market: self.focused_pine_target().map(|target| {
                    crate::ui::alert::pine_editor::PineAlertMarket {
                        symbol_key: target.symbol_key,
                        timeframe: target.timeframe.interval().to_owned(),
                        construction: target.construction,
                        chart_generation: None,
                        chart_process_id: None,
                    }
                }),
                alert_host: Arc::clone(&alerts.host),
                registration: alerts.registration.clone(),
                fx: alerts.fx.shared().clone(),
                store: Arc::clone(&self.store),
                quote_book: self.quote_book.clone(),
                quote_coordinator: self.quote_coordinator.clone(),
                settings_host: Arc::clone(&self.settings_host),
                pine_host: Arc::clone(&self.pine_host),
                app_actions: Arc::clone(&self.actions),
            },
        );
    }
}
