//! Connects the suggestions dock to its background reader and decision workers.

use super::*;
use crate::host::trade_suggestion::history::HistoryHost;
use crate::host::trade_suggestion::{MonitorError, runner::Status};
use crate::i18n::tr;
use crate::service::work_queue::{self, Pending};
use crate::store::trade_suggestion::{HistoryQuery, HistoryView};
use crate::ui::trade_suggestions::{self as view, Action, Script, ScriptStatus};
use degenview_market_core::lock::lock;
use eframe::egui;

#[derive(Default)]
pub(in crate::workspace) struct Pane {
    pub visible: bool,
    pub save_requested: bool,
    pub alert_requests: Vec<super::SuggestionAlertRequest>,
    state: view::State,
    history: HistoryHost,
    base: Option<HistoryQuery>,
    before: Option<SignalKey>,
    accepting: Option<crate::model::trade_suggestion::Suggestion>,
    waiting_acceptance: Option<crate::model::trade_suggestion::Suggestion>,
    accepting_scan: Option<Pending<rusqlite::Result<crate::model::trade_suggestion::Suggestion>>>,
    opening_scan_ticket: Option<crate::model::trade_suggestion::Suggestion>,
    opening_ticket: Option<crate::model::trade_suggestion::Suggestion>,
    dismissing: Option<Pending<Result<DecisionOutcome, MonitorError>>>,
    notice: Option<Notice>,
    scan: Option<super::scan::ChartScan>,
    scan_status: view::ScanStatus,
    scan_entries: Vec<crate::model::trade_suggestion::Suggestion>,
    scan_offset: usize,
    screenshot_key: Option<crate::model::trade_suggestion::SignalKey>,
    focused_key: Option<crate::model::trade_suggestion::SignalKey>,
    screenshot_detail: Option<crate::store::trade_suggestion::SuggestionScreenshot>,
    screenshot_pending: Option<(
        crate::model::trade_suggestion::SignalKey,
        Pending<rusqlite::Result<Option<crate::store::trade_suggestion::SuggestionScreenshot>>>,
    )>,
    screenshot_texture: Option<(
        crate::model::trade_suggestion::SignalKey,
        egui::TextureHandle,
    )>,
}

#[derive(Clone, Copy)]
enum Notice {
    EnableFailed,
    Unavailable,
    SaveFailed,
}

impl ChartWorkspace {
    pub(crate) fn focus_suggestion_notification(
        &mut self,
        key: crate::model::trade_suggestion::SignalKey,
    ) {
        self.suggestion_pane.visible = true;
        self.suggestion_pane.state.view = view::View::History;
        self.suggestion_pane.state.scan_bars = 0;
        self.suggestion_pane.focused_key = Some(key);
        self.suggestion_pane.base = None;
        self.suggestion_pane.before = None;
    }

    pub(in crate::workspace) fn show_suggestions_panel(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        paper: &Arc<Mutex<PaperHost>>,
    ) {
        self.poll_suggestion_panel(paper, ctx);
        self.poll_suggestion_screenshot(ctx);
        self.poll_chart_scan();
        if !self.suggestion_pane.visible {
            return;
        }
        let listing = if self.suggestion_pane.state.view == view::View::Active
            && !self.suggestion_pane.state.all_charts
        {
            self.focused_market_chart().map(|chart| {
                degenview_market_core::InstrumentId::new(chart.source, &chart.symbol).key()
            })
        } else {
            None
        };
        let focused_chart = self.focused_market_chart().map(|chart| chart.id);
        let instance_ids = if self.suggestion_pane.state.view == view::View::Active {
            let mut ids: Vec<_> = self
                .charts
                .iter()
                .filter(|chart| {
                    self.suggestion_pane.state.all_charts || Some(chart.id) == focused_chart
                })
                .flat_map(|chart| {
                    chart
                        .chart
                        .pine_instances()
                        .iter()
                        .filter_map(|script| script.suggestion_instance_id.clone())
                })
                .collect();
            ids.sort();
            Some(ids)
        } else {
            None
        };
        let base = HistoryQuery {
            view: if self.suggestion_pane.state.view == view::View::Active {
                HistoryView::Active
            } else {
                HistoryView::History
            },
            listing,
            instance_ids,
            signal_key: (self.suggestion_pane.state.view == view::View::History)
                .then(|| self.suggestion_pane.focused_key.clone())
                .flatten(),
            ..Default::default()
        };
        if self.suggestion_pane.base.as_ref() != Some(&base) {
            self.suggestion_pane.before = None;
            self.suggestion_pane.base = Some(base.clone());
        }
        let mut query = base;
        query.before = self.suggestion_pane.before.clone();
        self.suggestion_pane.history.tick(
            self.store.clone(),
            query,
            Instant::now(),
            Some(ctx.into()),
        );
        let scripts: Vec<_> = self
            .focused_market_chart()
            .map(|chart| {
                chart
                    .chart
                    .pine_instances()
                    .iter()
                    .map(|script| {
                        let slot = self.suggestion_runs.slots.get(&(chart.id, script.id));
                        let status = if !script.suggestion_enabled {
                            ScriptStatus::Disabled
                        } else if slot.is_some_and(|slot| {
                            !slot.signature.tradable || !slot.signature.standard_ohlc
                        }) {
                            ScriptStatus::Unsupported
                        } else if slot.is_some_and(|slot| slot.error.is_some()) {
                            ScriptStatus::Error
                        } else {
                            match slot
                                .and_then(|slot| slot.runner.as_ref())
                                .map(|runner| &runner.status)
                            {
                                Some(Status::Monitoring) => ScriptStatus::Monitoring,
                                Some(Status::Unavailable) => ScriptStatus::Paused,
                                Some(
                                    Status::ScriptFailed
                                    | Status::ExecutionFailed
                                    | Status::StoreFailed,
                                ) => ScriptStatus::Error,
                                _ => ScriptStatus::Loading,
                            }
                        };
                        Script {
                            chart: chart.id,
                            id: script.id,
                            name: script.name.clone(),
                            enabled: script.suggestion_enabled,
                            alerts_enabled: script.suggestion_alerts_enabled,
                            status,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let page = self.suggestion_pane.history.page();
        let historical = self.suggestion_pane.state.scan_bars != 0;
        let entries = if historical {
            self.suggestion_pane
                .scan_entries
                .iter()
                .skip(self.suggestion_pane.scan_offset)
                .take(50)
                .cloned()
                .collect()
        } else {
            page.map(|page| page.entries.clone()).unwrap_or_default()
        };
        let next = page.and_then(|page| page.next.clone());
        let now = crate::clock::now_ms();
        let rows: Vec<_> = entries
            .iter()
            .map(|entry| view::Row {
                suggestion: entry,
                can_accept: self
                    .suggestion_runs
                    .slots
                    .values()
                    .filter_map(|slot| slot.runner.as_ref())
                    .any(|runner| {
                        runner.run_key() == &entry.key.run
                            && runner.acceptance_request_available(now)
                    }),
                can_paper: self.trade.paper_enabled()
                    && entry.window.expiry.is_none()
                    && entry
                        .window
                        .deadline_ms
                        .is_none_or(|deadline| now < deadline)
                    && self.suggestion_can_open_ticket(&entry.key, now),
            })
            .collect();
        let input = view::Input {
            scripts: &scripts,
            rows: &rows,
            loading: !historical && self.suggestion_pane.history.loading(),
            error: !historical && self.suggestion_pane.history.error().is_some(),
            notice: self.suggestion_pane.notice.map(|notice| match notice {
                Notice::EnableFailed => tr!("Could not enable suggestions."),
                Notice::Unavailable => tr!("This suggestion is not available."),
                Notice::SaveFailed => tr!("Could not save your decision."),
            }),
            busy: self.suggestion_pane.accepting.is_some()
                || self.suggestion_pane.waiting_acceptance.is_some()
                || self.suggestion_pane.accepting_scan.is_some()
                || self.suggestion_pane.opening_scan_ticket.is_some()
                || self.suggestion_pane.opening_ticket.is_some()
                || self.suggestion_pane.dismissing.is_some(),
            has_next: if historical {
                self.suggestion_pane.scan_offset + 50 < self.suggestion_pane.scan_entries.len()
            } else {
                next.is_some()
            },
            has_previous: if historical {
                self.suggestion_pane.scan_offset > 0
            } else {
                self.suggestion_pane.before.is_some()
            },
            scan_status: self.suggestion_pane.scan_status,
            screenshot_key: self.suggestion_pane.screenshot_key.as_ref(),
            screenshot_status: self
                .suggestion_pane
                .screenshot_detail
                .as_ref()
                .map(|detail| detail.status),
            screenshot_notification_status: self
                .suggestion_pane
                .screenshot_detail
                .as_ref()
                .map(|detail| detail.notification_status.as_str()),
            screenshot_loading: self.suggestion_pane.screenshot_pending.is_some(),
            screenshot_texture: self
                .suggestion_pane
                .screenshot_texture
                .as_ref()
                .map(|(_, texture)| texture),
        };
        let previous_range = self.suggestion_pane.state.scan_bars;
        let actions = egui::Panel::right(egui::Id::unique(("trade_suggestions", self.id)))
            .resizable(true)
            .default_size(320.0)
            .min_size(260.0)
            .max_size(560.0)
            .frame(
                egui::Frame::new()
                    .fill(crate::ui::theme::chrome())
                    .inner_margin(egui::Margin::symmetric(12, 0)),
            )
            .show(ui, |ui| {
                view::show(ui, &mut self.suggestion_pane.state, input)
            })
            .inner;
        if previous_range != self.suggestion_pane.state.scan_bars {
            self.suggestion_pane.scan = None;
            self.suggestion_pane.scan_entries.clear();
            self.suggestion_pane.scan_offset = 0;
            self.suggestion_pane.scan_status = view::ScanStatus::Idle;
        }
        for action in actions {
            match action {
                Action::Close => self.suggestion_pane.visible = false,
                Action::Enable {
                    chart,
                    script,
                    enabled,
                } => {
                    if self
                        .set_suggestions_enabled(chart, script, enabled)
                        .is_err()
                    {
                        self.suggestion_pane.notice = Some(Notice::EnableFailed);
                    } else {
                        self.suggestion_pane.notice = None;
                    }
                }
                Action::Alerts {
                    chart,
                    script,
                    enabled,
                } => {
                    if !self.set_suggestion_alerts_enabled(chart, script, enabled) {
                        self.suggestion_pane.notice = Some(Notice::SaveFailed);
                    } else {
                        self.suggestion_pane.save_requested = true;
                    }
                }
                Action::Accept(key) => {
                    let entry = entries.iter().find(|entry| entry.key == key).cloned();
                    if let Some(entry) = entry
                        && self
                            .suggestion_runs
                            .slots
                            .values()
                            .filter_map(|slot| slot.runner.as_ref())
                            .any(|runner| {
                                runner.run_key() == &key.run
                                    && runner.acceptance_request_available(now)
                            })
                    {
                        self.suggestion_pane.waiting_acceptance = Some(entry);
                        self.suggestion_pane.notice = None;
                        ctx.request_repaint();
                    } else {
                        self.suggestion_pane.notice = Some(Notice::Unavailable);
                    }
                }
                Action::Dismiss(key) => {
                    let store = self.store.clone();
                    self.suggestion_pane.dismissing =
                        Some(work_queue::start(Some(ctx.into()), move || {
                            Ok(lock(&store).decide_suggestion(
                                &key,
                                DecisionCommand::Dismiss,
                                None,
                                crate::clock::now_ms(),
                            )?)
                        }));
                    self.suggestion_pane.notice = None;
                }
                Action::Paper(key) => {
                    let result = entries
                        .iter()
                        .find(|entry| entry.key == key)
                        .and_then(|entry| {
                            let host = paper.try_lock().ok()?;
                            self.stage_suggestion_ticket(entry, &host, now).ok()
                        });
                    self.suggestion_pane.notice = if result.is_some() {
                        None
                    } else {
                        Some(Notice::Unavailable)
                    };
                }
                Action::Next if historical => self.suggestion_pane.scan_offset += 50,
                Action::First if historical => self.suggestion_pane.scan_offset = 0,
                Action::Next => self.suggestion_pane.before = next.clone(),
                Action::First => self.suggestion_pane.before = None,
                Action::Scan => {
                    self.suggestion_pane.scan_entries.clear();
                    self.suggestion_pane.scan_offset = 0;
                    match super::scan::ChartScan::start(
                        self,
                        self.suggestion_pane.state.scan_bars,
                        Instant::now(),
                        now,
                        Some(ctx.into()),
                    ) {
                        Ok(scan) => {
                            self.suggestion_pane.scan = Some(scan);
                            self.suggestion_pane.scan_status = view::ScanStatus::Running;
                        }
                        Err(_) => {
                            self.suggestion_pane.scan = None;
                            self.suggestion_pane.scan_status = view::ScanStatus::Failed;
                        }
                    }
                }
                Action::CancelScan => {
                    self.suggestion_pane.scan = None;
                    self.suggestion_pane.scan_entries.clear();
                    self.suggestion_pane.scan_offset = 0;
                    self.suggestion_pane.scan_status = view::ScanStatus::Idle;
                }
                Action::Preview(key) => {
                    self.suggestion_pane.screenshot_key = Some(key.clone());
                    self.suggestion_pane.screenshot_detail = None;
                    self.suggestion_pane.screenshot_texture = None;
                    let store = self.store.clone();
                    self.suggestion_pane.screenshot_pending = Some((
                        key.clone(),
                        work_queue::start(Some(ctx.into()), move || {
                            lock(&store).suggestion_screenshot(&key)
                        }),
                    ));
                }
                Action::AcceptScanned(key) => {
                    if let Some(entry) = entries.iter().find(|entry| entry.key == key).cloned() {
                        let store = self.store.clone();
                        self.suggestion_pane.accepting_scan =
                            Some(work_queue::start(Some(ctx.into()), move || {
                                lock(&store)
                                    .accept_scanned_suggestion(&entry, crate::clock::now_ms())
                            }));
                        self.suggestion_pane.notice = None;
                    }
                }
            }
        }
    }

    fn poll_chart_scan(&mut self) {
        let Some(mut scan) = self.suggestion_pane.scan.take() else {
            return;
        };
        if !scan.is_current(self) {
            self.suggestion_pane.scan_entries.clear();
            self.suggestion_pane.scan_offset = 0;
            self.suggestion_pane.scan_status = view::ScanStatus::Failed;
            return;
        }
        if matches!(self.suggestion_pane.scan_status, view::ScanStatus::Running)
            && let Some(result) = scan.poll(self)
        {
            match result {
                Ok(results) => {
                    let requested = results
                        .iter()
                        .map(|result| result.requested_bars)
                        .min()
                        .unwrap_or(self.suggestion_pane.state.scan_bars);
                    let available = results
                        .iter()
                        .map(|result| result.available_bars)
                        .min()
                        .unwrap_or(0);
                    let rejected = results.iter().map(|result| result.rejected.len()).sum();
                    self.suggestion_pane.scan_entries = results
                        .into_iter()
                        .flat_map(|result| result.suggestions)
                        .collect();
                    self.suggestion_pane
                        .scan_entries
                        .sort_by_key(|entry| std::cmp::Reverse(entry.key.close_ms));
                    self.suggestion_pane.scan_status = view::ScanStatus::Complete {
                        requested,
                        available,
                        rejected,
                    };
                }
                Err(_) => {
                    self.suggestion_pane.scan_entries.clear();
                    self.suggestion_pane.scan_status = view::ScanStatus::Failed;
                    return;
                }
            }
        }
        self.suggestion_pane.scan = Some(scan);
    }

    fn poll_suggestion_screenshot(&mut self, ctx: &egui::Context) {
        let Some((key, pending)) = &mut self.suggestion_pane.screenshot_pending else {
            return;
        };
        let key = key.clone();
        let Some(answer) = pending.poll_or(|| Err(rusqlite::Error::QueryReturnedNoRows)) else {
            return;
        };
        self.suggestion_pane.screenshot_pending = None;
        if self.suggestion_pane.screenshot_key.as_ref() != Some(&key) {
            return;
        }
        let Ok(Some(screenshot)) = answer else {
            return;
        };
        self.suggestion_pane.screenshot_detail = Some(screenshot.clone());
        if screenshot.status != crate::store::trade_suggestion::ScreenshotStatus::Captured {
            return;
        }
        let Some(png) = screenshot.png else {
            return;
        };
        let Ok(image) = image::load_from_memory_with_format(&png, image::ImageFormat::Png) else {
            return;
        };
        let image = image.to_rgba8();
        let size = [image.width() as usize, image.height() as usize];
        let color_image = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
        self.suggestion_pane.screenshot_texture = Some((
            key,
            ctx.load_texture(
                "trade-suggestion-screenshot",
                color_image,
                egui::TextureOptions::LINEAR,
            ),
        ));
    }

    fn poll_suggestion_panel(&mut self, paper: &Arc<Mutex<PaperHost>>, ctx: &egui::Context) {
        if let Some(pending) = &mut self.suggestion_pane.accepting_scan
            && let Some(result) = pending.poll_or(|| Err(rusqlite::Error::QueryReturnedNoRows))
        {
            self.suggestion_pane.accepting_scan = None;
            match result {
                Ok(entry) => {
                    if let Some(row) = self
                        .suggestion_pane
                        .scan_entries
                        .iter_mut()
                        .find(|row| row.key == entry.key)
                    {
                        *row = entry.clone();
                    }
                    self.suggestion_pane.opening_scan_ticket = Some(entry);
                }
                Err(_) => self.suggestion_pane.notice = Some(Notice::SaveFailed),
            }
        }
        if let Some(entry) = self.suggestion_pane.opening_scan_ticket.clone() {
            if !self
                .suggestion_pane
                .scan
                .as_ref()
                .is_some_and(|scan| scan.is_current(self))
            {
                self.suggestion_pane.opening_scan_ticket = None;
                self.suggestion_pane.notice = Some(Notice::Unavailable);
            } else {
                match paper.try_lock() {
                    Ok(host) => {
                        self.suggestion_pane.opening_scan_ticket = None;
                        self.suggestion_pane.notice = self
                            .stage_historical_suggestion_ticket(&entry, &host)
                            .err()
                            .map(|_| Notice::Unavailable);
                    }
                    Err(std::sync::TryLockError::WouldBlock) => {
                        ctx.request_repaint_after(Duration::from_millis(50))
                    }
                    Err(std::sync::TryLockError::Poisoned(error)) => {
                        self.suggestion_pane.opening_scan_ticket = None;
                        self.suggestion_pane.notice = self
                            .stage_historical_suggestion_ticket(&entry, &error.into_inner())
                            .err()
                            .map(|_| Notice::Unavailable);
                    }
                }
            }
        }
        if let Some(entry) = self.suggestion_pane.waiting_acceptance.clone() {
            let now = crate::clock::now_ms();
            let available = entry.window.expiry.is_none()
                && entry
                    .window
                    .deadline_ms
                    .is_none_or(|deadline| now < deadline)
                && self
                    .suggestion_runs
                    .slots
                    .values()
                    .filter_map(|slot| slot.runner.as_ref())
                    .any(|runner| {
                        runner.run_key() == &entry.key.run
                            && runner.acceptance_request_available(now)
                    });
            if !available {
                self.suggestion_pane.waiting_acceptance = None;
                self.suggestion_pane.notice = Some(Notice::Unavailable);
            } else if self
                .start_suggestion_acceptance(entry.key.clone(), now, Some(ctx.into()))
                .is_ok()
            {
                self.suggestion_pane.waiting_acceptance = None;
                self.suggestion_pane.accepting = Some(entry);
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        if let Some(entry) = self.suggestion_pane.accepting.clone() {
            let key = entry.key.clone();
            let present = self
                .suggestion_runs
                .slots
                .values()
                .filter_map(|slot| slot.runner.as_ref())
                .any(|runner| runner.run_key() == &key.run);
            if let Some(result) = self.poll_suggestion_decision(&key) {
                self.suggestion_pane.accepting = None;
                self.suggestion_pane.notice = match result {
                    Ok(DecisionOutcome::Accepted { at_ms }) => {
                        let mut accepted = entry;
                        accepted.window.decision =
                            crate::model::trade_suggestion::Decision::Accepted { at_ms };
                        self.suggestion_pane.opening_ticket = Some(accepted);
                        None
                    }
                    Err(
                        MonitorError::Storage(_)
                        | MonitorError::Ledger(_)
                        | MonitorError::WorkerStopped,
                    ) => Some(Notice::SaveFailed),
                    _ => Some(Notice::Unavailable),
                };
            } else if !present {
                self.suggestion_pane.accepting = None;
                self.suggestion_pane.notice = Some(Notice::Unavailable);
            }
        }
        if let Some(entry) = self.suggestion_pane.opening_ticket.clone() {
            match paper.try_lock() {
                Ok(host) => {
                    self.suggestion_pane.opening_ticket = None;
                    self.suggestion_pane.notice = if self
                        .open_accepted_suggestion_ticket(&entry, &host, crate::clock::now_ms())
                        .is_ok()
                    {
                        None
                    } else {
                        Some(Notice::Unavailable)
                    };
                }
                Err(std::sync::TryLockError::WouldBlock) => {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                Err(std::sync::TryLockError::Poisoned(error)) => {
                    self.suggestion_pane.opening_ticket = None;
                    self.suggestion_pane.notice = if self
                        .open_accepted_suggestion_ticket(
                            &entry,
                            &error.into_inner(),
                            crate::clock::now_ms(),
                        )
                        .is_ok()
                    {
                        None
                    } else {
                        Some(Notice::Unavailable)
                    };
                }
            }
        }
        if let Some(pending) = &mut self.suggestion_pane.dismissing
            && let Some(result) = pending.poll_or(|| Err(MonitorError::WorkerStopped))
        {
            self.suggestion_pane.dismissing = None;
            self.suggestion_pane.notice = match result {
                Ok(DecisionOutcome::Dismissed { .. }) => None,
                Err(_) => Some(Notice::SaveFailed),
                _ => Some(Notice::Unavailable),
            };
        }
    }

    pub(crate) fn open_accepted_suggestion_ticket(
        &mut self,
        entry: &crate::model::trade_suggestion::Suggestion,
        paper: &PaperHost,
        now_ms: i64,
    ) -> Result<(), crate::trading::paper::suggestion::SuggestionTicketError> {
        use crate::trading::paper::suggestion::SuggestionTicketError;
        let chart = self
            .suggestion_runs
            .slots
            .iter()
            .find_map(|(&(chart, _), slot)| {
                (slot.confirmed
                    && slot.runner.as_ref().is_some_and(|runner| {
                        runner.run_key() == &entry.key.run && runner.acceptance_available(now_ms)
                    }))
                .then_some(chart)
            })
            .ok_or(SuggestionTicketError::ContextChanged)?;
        self.focus_chart(chart);
        self.stage_suggestion_ticket(entry, paper, now_ms)
    }
}
