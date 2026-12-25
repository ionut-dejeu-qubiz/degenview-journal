//! Presentation of Pine suggestion monitoring and the local decision ledger.

use crate::i18n::tr;
use crate::model::trade_suggestion::{
    Decision, EntryType, ExpiryReason, Side, SignalKey, Suggestion,
};
use crate::ui::{kit, theme};
use eframe::egui::{self, Ui};

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum View {
    #[default]
    Active,
    History,
}

#[derive(Default)]
pub(crate) struct State {
    pub view: View,
    pub all_charts: bool,
    pub scan_bars: usize,
}

#[derive(Clone, Copy, Default)]
pub(crate) enum ScanStatus {
    #[default]
    Idle,
    Running,
    Complete {
        requested: usize,
        available: usize,
        rejected: usize,
    },
    Failed,
}

pub(crate) struct Script {
    pub chart: u64,
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    pub alerts_enabled: bool,
    pub status: ScriptStatus,
}

#[derive(Clone, Copy)]
pub(crate) enum ScriptStatus {
    Disabled,
    Loading,
    Monitoring,
    Paused,
    Error,
    Unsupported,
}

pub(crate) struct Row<'a> {
    pub suggestion: &'a Suggestion,
    pub can_accept: bool,
    pub can_paper: bool,
}

pub(crate) struct Input<'a> {
    pub scripts: &'a [Script],
    pub rows: &'a [Row<'a>],
    pub loading: bool,
    pub error: bool,
    pub notice: Option<&'static str>,
    pub busy: bool,
    pub has_next: bool,
    pub has_previous: bool,
    pub scan_status: ScanStatus,
    pub screenshot_key: Option<&'a SignalKey>,
    pub screenshot_status: Option<crate::store::trade_suggestion::ScreenshotStatus>,
    pub screenshot_notification_status: Option<&'a str>,
    pub screenshot_loading: bool,
    pub screenshot_texture: Option<&'a egui::TextureHandle>,
}

pub(crate) enum Action {
    Close,
    Enable {
        chart: u64,
        script: u64,
        enabled: bool,
    },
    Alerts {
        chart: u64,
        script: u64,
        enabled: bool,
    },
    Accept(SignalKey),
    Dismiss(SignalKey),
    Paper(SignalKey),
    Next,
    First,
    Scan,
    CancelScan,
    Preview(SignalKey),
    AcceptScanned(SignalKey),
}

pub(crate) fn show(ui: &mut Ui, state: &mut State, input: Input<'_>) -> Vec<Action> {
    let mut actions = Vec::new();
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.label(kit::text(
            tr!("Trade Suggestions"),
            kit::size::HEADLINE,
            kit::SEMIBOLD,
            theme::text_primary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::ui::icons::button(
                ui,
                crate::ui::icons::Icon::Xmark,
                22.0,
                theme::text_secondary(),
                tr!("Close"),
            )
            .clicked()
            {
                actions.push(Action::Close);
            }
        });
    });
    ui.add_space(8.0);
    let previous_range = state.scan_bars;
    kit::segmented(
        ui,
        ui.scope_id().with("scan-range"),
        &[(0, tr!("Current")), (100, "100"), (1000, "1,000")],
        &mut state.scan_bars,
    );
    kit::segmented(
        ui,
        ui.scope_id().with("scan-range-long"),
        &[(5000, "5,000"), (10000, "10,000")],
        &mut state.scan_bars,
    );
    if previous_range != state.scan_bars {
        return actions;
    }
    let historical = state.scan_bars != 0;
    if historical {
        ui.horizontal_wrapped(|ui| {
            if matches!(input.scan_status, ScanStatus::Running) {
                ui.add(crate::ui::kit::loading::LoadingIndicator::new().size(16.0));
                if kit::sheet_button(ui, tr!("Cancel"), false, true).clicked() {
                    actions.push(Action::CancelScan);
                }
            } else if kit::sheet_button(ui, tr!("Scan"), true, true).clicked() {
                actions.push(Action::Scan);
            }
        });
        match input.scan_status {
            ScanStatus::Idle => {
                ui.label(tr!("Choose Scan to find historical suggestions."));
            }
            ScanStatus::Running => {
                ui.label(tr!("Scanning historical suggestions…"));
            }
            ScanStatus::Complete {
                requested,
                available,
                rejected,
            } => {
                ui.label(tr!(
                    "Requested {requested} bars · {available} available",
                    requested = requested,
                    available = available
                ));
                if rejected > 0 {
                    ui.label(tr!("Rejected signals: {count}", count = rejected));
                }
            }
            ScanStatus::Failed => {
                ui.label(tr!("Could not scan this chart and its enabled scripts."));
            }
        }
        ui.add_space(8.0);
    }
    let previous_view = state.view;
    if !historical {
        kit::segmented(
            ui,
            ui.scope_id().with("view"),
            &[
                (View::Active, tr!("Active")),
                (View::History, tr!("History")),
            ],
            &mut state.view,
        );
    }
    if previous_view != state.view {
        return actions;
    }
    ui.add_space(8.0);
    if let Some(notice) = input.notice {
        ui.label(notice);
    }
    if input.error {
        ui.label(tr!("Could not load suggestions. Trying again."));
    }
    if input.loading {
        ui.add(crate::ui::kit::loading::LoadingIndicator::new().size(16.0));
    }
    kit::scroll::keep_bars_visible(ui);
    let output = egui::ScrollArea::vertical()
        .id_salt("suggestion-list")
        .show(ui, |ui| {
            {
                let mut all = state.all_charts && !historical;
                let response = ui
                    .add_enabled_ui(!historical, |ui| {
                        kit::switch_row(ui, tr!("All charts in this workspace"), &mut all)
                    })
                    .inner;
                if response.clicked() {
                    state.all_charts = all;
                }
                if historical {
                    ui.label(tr!("Scans use the selected chart."));
                }
                ui.label(kit::text(
                    tr!("Scripts on this chart"),
                    kit::size::BODY,
                    kit::SEMIBOLD,
                    theme::text_primary(),
                ));
                if input.scripts.is_empty() {
                    ui.label(tr!("Add a Pine script to this chart."));
                }
                for script in input.scripts {
                    ui.push_id((script.chart, script.id), |ui| {
                        let mut enabled = script.enabled;
                        if kit::switch_row(ui, &script.name, &mut enabled).clicked() {
                            actions.push(Action::Enable {
                                chart: script.chart,
                                script: script.id,
                                enabled,
                            });
                        }
                        if script.enabled || script.alerts_enabled {
                            let mut alerts_enabled = script.alerts_enabled;
                            if kit::switch_row(ui, tr!("Send alerts"), &mut alerts_enabled)
                                .clicked()
                            {
                                actions.push(Action::Alerts {
                                    chart: script.chart,
                                    script: script.id,
                                    enabled: alerts_enabled,
                                });
                            }
                        }
                        if script.enabled {
                            ui.label(match script.status {
                                ScriptStatus::Disabled => tr!("Disabled"),
                                ScriptStatus::Loading => tr!("Preparing suggestions…"),
                                ScriptStatus::Monitoring => tr!("Monitoring"),
                                ScriptStatus::Paused => tr!("Monitoring paused"),
                                ScriptStatus::Error => tr!("Script or storage error"),
                                ScriptStatus::Unsupported => tr!("Chart is not supported"),
                            });
                        }
                    });
                }
                ui.add_space(8.0);
            }
            if input.rows.is_empty()
                && !input.loading
                && !input.error
                && (!historical || matches!(input.scan_status, ScanStatus::Complete { .. }))
            {
                ui.label(if historical {
                    tr!("No historical suggestions found.")
                } else if state.view == View::Active {
                    tr!("No active suggestions.")
                } else {
                    tr!("No suggestion history.")
                });
            }
            for row in input.rows {
                let entry = row.suggestion;
                ui.push_id(
                    (
                        &entry.key.run.instance_id,
                        &entry.key.run.revision,
                        &entry.key.rule_id,
                        entry.key.close_ms,
                    ),
                    |ui| {
                        kit::card_frame(false).show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.add(
                                egui::Label::new(kit::text(
                                    &entry.terms.script_name,
                                    kit::size::BODY,
                                    kit::SEMIBOLD,
                                    theme::text_primary(),
                                ))
                                .wrap(),
                            );
                            ui.add(egui::Label::new(&entry.key.rule_id).wrap());
                            ui.add(
                                egui::Label::new(tr!(
                                    "{market} · {timeframe}",
                                    market = entry.key.run.listing,
                                    timeframe = entry.key.run.timeframe
                                ))
                                .wrap(),
                            );
                            ui.label(match entry.terms.side {
                                Side::Long => tr!("Long"),
                                Side::Short => tr!("Short"),
                            });
                            ui.label(match entry.terms.entry_type {
                                EntryType::Limit => tr!("Limit"),
                                EntryType::Market => tr!("Market"),
                            });
                            let price = |value| format!("{value} {}", entry.terms.quote_currency);
                            ui.label(tr!(
                                "Entry: {price}",
                                price = price(entry.terms.prices.entry)
                            ));
                            ui.label(tr!(
                                "Stop loss: {price}",
                                price = price(entry.terms.prices.stop_loss)
                            ));
                            ui.label(tr!(
                                "Take profit: {price}",
                                price = price(entry.terms.prices.take_profit)
                            ));
                            ui.label(tr!(
                                "Signal: {time}",
                                time = kit::time_text::compact_text(entry.key.close_ms)
                            ));
                            if let Some(deadline) = entry.window.deadline_ms {
                                ui.label(tr!(
                                    "Deadline: {time}",
                                    time = kit::time_text::compact_text(deadline)
                                ));
                            }
                            if !historical && let Some(bars) = entry.window.bars_remaining {
                                ui.label(tr!("Bars remaining: {bars}", bars = bars));
                            }
                            if !entry.terms.reason.is_empty() {
                                ui.add(egui::Label::new(&entry.terms.reason).wrap());
                            }
                            if state.view == View::History || historical {
                                ui.label(match entry.window.decision {
                                    Decision::Accepted { .. } => tr!("Accepted"),
                                    Decision::Dismissed { .. } => tr!("Dismissed"),
                                    Decision::Pending => match entry
                                        .window
                                        .expiry
                                        .map(|expiry| expiry.reason)
                                    {
                                        Some(ExpiryReason::TimeLimit) => tr!("Expired: time limit"),
                                        Some(ExpiryReason::BarLimit) => tr!("Expired: bar limit"),
                                        Some(ExpiryReason::ConditionFailed) => {
                                            tr!("Expired: condition failed")
                                        }
                                        Some(ExpiryReason::MonitoringInterrupted) => {
                                            tr!("Expired: monitoring interrupted")
                                        }
                                        Some(ExpiryReason::Dismissed) => tr!("Dismissed"),
                                        None if historical => tr!("Expiry not established"),
                                        None => tr!("Active"),
                                    },
                                });
                                if matches!(entry.window.decision, Decision::Accepted { .. })
                                    && let Some(expiry) = entry.window.expiry
                                {
                                    ui.label(expiry_text(expiry.reason));
                                }
                                if entry.paper_link.is_some() {
                                    ui.label(tr!("Order placed."));
                                }
                                if state.view == View::History && !historical {
                                    if kit::sheet_button(ui, tr!("Preview"), false, true).clicked()
                                    {
                                        actions.push(Action::Preview(entry.key.clone()));
                                    }
                                    if input.screenshot_key == Some(&entry.key) {
                                        match input.screenshot_notification_status {
                                            Some("delivered") => {
                                                ui.label(tr!("Notification sent"));
                                            }
                                            Some("failed") => {
                                                ui.label(tr!("Notification delivery failed"));
                                            }
                                            Some("unavailable") => {
                                                ui.label(tr!("Notification unavailable"));
                                            }
                                            _ => {}
                                        };
                                        if let Some(texture) = input.screenshot_texture {
                                            ui.add(
                                                egui::Image::new(texture)
                                                    .max_width(ui.available_width())
                                                    .max_height(240.0),
                                            );
                                        } else if input.screenshot_loading {
                                            ui.add(
                                                crate::ui::kit::loading::LoadingIndicator::new()
                                                    .size(16.0),
                                            );
                                        } else {
                                            ui.label(match input.screenshot_status {
                                                Some(crate::store::trade_suggestion::ScreenshotStatus::Pending) => tr!("Screenshot pending"),
                                                Some(crate::store::trade_suggestion::ScreenshotStatus::TooLarge) => tr!("Screenshot exceeds size limits"),
                                                Some(crate::store::trade_suggestion::ScreenshotStatus::Failed) => tr!("Screenshot capture failed"),
                                                Some(crate::store::trade_suggestion::ScreenshotStatus::Pruned) => tr!("Screenshot was removed to save space"),
                                                Some(crate::store::trade_suggestion::ScreenshotStatus::Captured | crate::store::trade_suggestion::ScreenshotStatus::Unavailable) | None => tr!("Screenshot unavailable"),
                                            });
                                        }
                                    }
                                }
                                if !historical
                                    && matches!(entry.window.decision, Decision::Accepted { .. })
                                    && entry.paper_link.is_none()
                                {
                                    let full_label = tr!("Place a paper order");
                                    let label = if kit::sheet_button_width(ui, full_label, false)
                                        > ui.available_width()
                                    {
                                        tr!("Paper trading")
                                    } else {
                                        full_label
                                    };
                                    if kit::sheet_button(
                                        ui,
                                        label,
                                        false,
                                        row.can_paper && !input.busy,
                                    )
                                    .clicked()
                                    {
                                        actions.push(Action::Paper(entry.key.clone()));
                                    }
                                }
                                if historical
                                    && kit::sheet_button(ui, tr!("Accept"), true, !input.busy)
                                        .clicked()
                                {
                                    actions.push(Action::AcceptScanned(entry.key.clone()));
                                }
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    if kit::sheet_button(
                                        ui,
                                        tr!("Accept"),
                                        true,
                                        row.can_accept && !input.busy,
                                    )
                                    .clicked()
                                    {
                                        actions.push(Action::Accept(entry.key.clone()));
                                    }
                                    if kit::sheet_button(ui, tr!("Dismiss"), false, !input.busy)
                                        .clicked()
                                    {
                                        actions.push(Action::Dismiss(entry.key.clone()));
                                    }
                                });
                            }
                        });
                        ui.add_space(8.0);
                    },
                );
            }
            ui.horizontal_wrapped(|ui| {
                if input.has_previous
                    && kit::sheet_button(ui, tr!("Back to latest"), false, true).clicked()
                {
                    actions.push(Action::First);
                }
                if input.has_next && kit::sheet_button(ui, tr!("Older"), false, true).clicked() {
                    actions.push(Action::Next);
                }
            });
        });
    let beyond = kit::scroll::Beyond::of(
        output.state.clamped_offset().y,
        output.content_size.y,
        output.inner_rect.height(),
    );
    kit::scroll::fade_edges(ui.painter(), output.inner_rect, theme::chrome(), beyond);
    actions
}

fn expiry_text(reason: ExpiryReason) -> &'static str {
    match reason {
        ExpiryReason::TimeLimit => tr!("Expired: time limit"),
        ExpiryReason::BarLimit => tr!("Expired: bar limit"),
        ExpiryReason::ConditionFailed => tr!("Expired: condition failed"),
        ExpiryReason::MonitoringInterrupted => tr!("Expired: monitoring interrupted"),
        ExpiryReason::Dismissed => tr!("Dismissed"),
    }
}

#[cfg(test)]
mod tests;
