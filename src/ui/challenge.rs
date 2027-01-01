//! The Challenge Hub window: a compact attempt sidebar and a Paper-backed tracker.

use crate::host::challenge::ChallengeHost;
use crate::host::paper::{PaperHost, PaperHostError};
use crate::i18n::tr;
use crate::model::challenge::{ChallengePreset, ChallengeStatus, evaluate, verified_presets};
use crate::service::work_queue::Pending;
use crate::ui::{kit, theme};
use eframe::egui;

pub struct ChallengeScreenState {
    selected_attempt: Option<u64>,
    show_all_attempts: bool,
    show_setup: bool,
    preset_id: String,
    attempt_name: String,
    custom_initial_balance: f64,
    custom_target_pct: f64,
    custom_daily_pct: f64,
    custom_overall_pct: f64,
    custom_days: u16,
    custom_verification: bool,
    custom_verification_target_pct: f64,
    custom_reset_minute: u16,
    custom_timezone: String,
    custom_consistency_pct: f64,
    custom_consistency_basis: crate::model::challenge::ConsistencyBasis,
    custom_drawdown: crate::model::challenge::DrawdownReference,
    selected_trade: Option<(u64, u64)>,
    selected_position: Option<(u64, String)>,
    journal_job: Option<
        Pending<Result<Vec<crate::host::paper::trade_journal::LoadedReflection>, PaperHostError>>,
    >,
    journal_rows: Vec<crate::host::paper::trade_journal::LoadedReflection>,
    journal_error: Option<String>,
    action_error: Option<String>,
    pending_delete: Option<u64>,
    images: std::collections::HashMap<
        crate::model::paper::trade_journal::TradeJournalAnchor,
        egui::TextureHandle,
    >,
}

impl Default for ChallengeScreenState {
    fn default() -> Self {
        Self {
            selected_attempt: None,
            show_all_attempts: false,
            show_setup: false,
            preset_id: "ftmo-2-step-standard".into(),
            attempt_name: String::new(),
            custom_initial_balance: 100_000.0,
            custom_target_pct: 10.0,
            custom_daily_pct: 5.0,
            custom_overall_pct: 10.0,
            custom_days: 0,
            custom_verification: false,
            custom_verification_target_pct: 5.0,
            custom_reset_minute: 0,
            custom_timezone: "UTC".into(),
            custom_consistency_pct: 0.0,
            custom_consistency_basis: crate::model::challenge::ConsistencyBasis::TotalProfit,
            custom_drawdown: crate::model::challenge::DrawdownReference::Static,
            selected_trade: None,
            selected_position: None,
            journal_job: None,
            journal_rows: Vec::new(),
            journal_error: None,
            action_error: None,
            pending_delete: None,
            images: std::collections::HashMap::new(),
        }
    }
}

pub fn show(
    ui: &mut egui::Ui,
    state: &mut ChallengeScreenState,
    challenge: &mut ChallengeHost,
    paper: &mut PaperHost,
) {
    if state.selected_attempt.is_none()
        && !state.show_all_attempts
        && !state.show_setup
        && let Some(attempt) = challenge
            .attempts()
            .iter()
            .find(|attempt| attempt.status == ChallengeStatus::Active)
    {
        state.selected_attempt = Some(attempt.id);
    }
    egui::Panel::left("challenge-summary")
        .resizable(false)
        .default_size(238.0)
        .min_size(210.0)
        .show(ui, |ui| {
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.heading(tr!("Challenges"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(12.0);
                    ui.label(challenge.counts().started.to_string());
                });
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                if kit::push_button(ui, None, tr!("Start"), true).clicked() {
                    state.selected_attempt = None;
                    state.show_all_attempts = false;
                    state.show_setup = true;
                }
            });
            ui.add_space(8.0);
            ui.separator();
            let counts = challenge.counts();
            egui::ScrollArea::vertical()
                .id_salt("challenge-attempt-navigation")
                .max_height((ui.available_height() - 210.0).max(100.0))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(kit::text(
                            tr!("Active"),
                            kit::size::CAPTION,
                            kit::MEDIUM,
                            theme::text_secondary(),
                        ));
                    });
                    let active: Vec<_> = challenge
                        .attempts()
                        .iter()
                        .filter(|attempt| attempt.status == ChallengeStatus::Active)
                        .collect();
                    for attempt in active {
                        attempt_sidebar_row(ui, state, attempt);
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(kit::text(
                            tr!("History"),
                            kit::size::CAPTION,
                            kit::MEDIUM,
                            theme::text_secondary(),
                        ));
                    });
                    let mut history: Vec<_> = challenge
                        .attempts()
                        .iter()
                        .filter(|attempt| attempt.status != ChallengeStatus::Active)
                        .collect();
                    history.sort_by_key(|attempt| std::cmp::Reverse(attempt.created_at));
                    for attempt in history {
                        attempt_sidebar_row(ui, state, attempt);
                    }
                    ui.add_space(8.0);
                    if kit::push_button(ui, None, tr!("History"), true).clicked() {
                        state.show_all_attempts = true;
                        state.selected_attempt = None;
                    }
                });
            ui.separator();
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                ui.label(kit::text(
                    tr!("Challenges"),
                    kit::size::CAPTION,
                    kit::MEDIUM,
                    theme::text_secondary(),
                ));
            });
            for (label, count) in [
                (tr!("Passed"), counts.passed),
                (tr!("Failed"), counts.failed),
                (tr!("Active"), counts.active),
            ] {
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(12.0);
                        ui.label(count.to_string());
                    });
                });
            }
            ui.add_space(10.0);
            if let Some(error) = challenge.error() {
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(12.0);
                    ui.colored_label(theme::down(), error.to_string());
                });
            }
        });

    egui::CentralPanel::default().show(ui, |ui| {
        ui.add_space(14.0);
        if let Some(error) = &state.action_error {
            ui.colored_label(theme::down(), error);
            ui.add_space(6.0);
        }
        if state.show_all_attempts {
            show_all_attempts(ui, state, challenge);
        } else if let Some(attempt) = state
            .selected_attempt
            .and_then(|id| challenge.attempts().iter().find(|attempt| attempt.id == id))
            .cloned()
        {
            let ctx = ui.ctx().clone();
            show_attempt(ui, &ctx, state, challenge, paper, attempt);
        } else if state.show_setup || challenge.attempts().is_empty() {
            egui::ScrollArea::vertical().show(ui, |ui| {
                show_start(ui, state, challenge, paper);
            });
        } else {
            // A selected attempt may have been removed from persistence between frames.
            state.selected_attempt = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                show_start(ui, state, challenge, paper);
            });
        }
    });
    confirm_delete_attempt(ui.ctx(), state, challenge, paper);
}

fn confirm_delete_attempt(
    ctx: &egui::Context,
    state: &mut ChallengeScreenState,
    challenge: &mut ChallengeHost,
    paper: &mut PaperHost,
) {
    let Some(id) = state.pending_delete else {
        return;
    };
    let Some(attempt) = challenge
        .attempts()
        .iter()
        .find(|attempt| attempt.id == id && attempt.status != ChallengeStatus::Active)
    else {
        state.pending_delete = None;
        return;
    };
    let title = crate::ui::paper::header::delete_title(&attempt.name);
    let Some(outcome) = kit::confirm(
        ctx,
        egui::Id::unique(("delete-challenge-attempt", id)),
        &kit::Confirm {
            icon: crate::ui::icons::Icon::Trash,
            title: &title,
            message: tr!(
                "This permanently deletes the challenge attempt, all its Paper accounts and trading history, including journal notes and images, and its saved replay sessions. This can't be undone."
            ),
            destructive: tr!("Delete"),
        },
    ) else {
        return;
    };
    state.pending_delete = None;
    if outcome == kit::ConfirmOutcome::Confirmed {
        match challenge.delete_confirmed_history(paper, id) {
            Ok(()) => {
                state.action_error = None;
                if state.selected_attempt == Some(id) {
                    state.selected_attempt = None;
                    state.show_all_attempts = true;
                    state.selected_trade = None;
                    state.selected_position = None;
                    state.journal_job = None;
                    state.journal_rows.clear();
                    state.journal_error = None;
                    state.images.clear();
                }
            }
            Err(error) => state.action_error = Some(error.to_string()),
        }
    }
}

/// A compact live summary for the chart's docked trading sidebar. Returns true when the user
/// asks to open the full Challenges view.
pub fn summary_sidebar(ui: &mut egui::Ui, challenge: &ChallengeHost, paper: &PaperHost) -> bool {
    let mut open_hub = false;
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        ui.heading(tr!("Challenge summary"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::push_button(ui, None, tr!("Open"), true).clicked() {
                open_hub = true;
            }
        });
    });
    ui.add_space(8.0);
    let counts = challenge.counts();
    ui.horizontal_wrapped(|ui| {
        ui.add_space(12.0);
        ui.label(tr!("Active"));
        ui.label(counts.active.to_string());
        ui.label(tr!("Passed"));
        ui.label(counts.passed.to_string());
        ui.label(tr!("Failed"));
        ui.label(counts.failed.to_string());
    });
    ui.separator();

    if let Some(error) = challenge.error() {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(12.0);
            ui.colored_label(theme::down(), error.to_string());
        });
        return open_hub;
    }

    egui::ScrollArea::vertical()
        .id_salt("challenge-trading-summary")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let mut active: Vec<_> = challenge
                .attempts()
                .iter()
                .filter(|attempt| attempt.status == ChallengeStatus::Active)
                .collect();
            active.sort_by_key(|attempt| std::cmp::Reverse(attempt.created_at));
            if active.is_empty() {
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(12.0);
                    ui.label(tr!("No active challenges"));
                });
            }
            for attempt in active {
                let phase = attempt.rules.phases.get(attempt.phase_index);
                kit::card_frame(false).show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&attempt.name);
                        status_badge(ui, attempt.status);
                    });
                    if let Some(phase) = phase {
                        ui.label(kit::text(
                            phase.name.clone(),
                            kit::size::CAPTION,
                            kit::REGULAR,
                            theme::text_secondary(),
                        ));
                        let observation = attempt.last_observation;
                        let valid_account = paper
                            .snapshot()
                            .accounts
                            .iter()
                            .any(|account| account.id == attempt.paper_account_id);
                        if let Some(observation) = observation.filter(|_| valid_account) {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(format!("{} ${:.2}", tr!("Balance"), observation.balance));
                                ui.label(format!("{} ${:.2}", tr!("Equity"), observation.equity));
                            });
                            if let Some(target) = phase.profit_target_pct {
                                let goal = phase.initial_balance * target / 100.0;
                                let progress = if goal > 0.0 {
                                    (observation.closed_profit / goal).clamp(0.0, 1.0) as f32
                                } else {
                                    0.0
                                };
                                ui.label(format!(
                                    "{}: ${:+.2} / ${:.2}",
                                    tr!("Profit target"),
                                    observation.closed_profit,
                                    goal
                                ));
                                thin_progress(ui, progress);
                            }
                            let progress = evaluate(phase, observation);
                            if phase.max_daily_loss_pct.is_some() {
                                ui.label(format!(
                                    "{}: {}",
                                    tr!("Daily loss limit"),
                                    progress.daily_buffer.map_or_else(
                                        || tr!("Monitoring unavailable").to_owned(),
                                        |buffer| format!("${buffer:+.2}"),
                                    )
                                ));
                            }
                            if phase.max_overall_loss_pct.is_some() {
                                ui.label(format!(
                                    "{}: {}",
                                    tr!("Overall loss limit"),
                                    progress.overall_buffer.map_or_else(
                                        || tr!("Monitoring unavailable").to_owned(),
                                        |buffer| format!("${buffer:+.2}"),
                                    )
                                ));
                            }
                        } else {
                            ui.colored_label(
                                theme::text_secondary(),
                                tr!("Monitoring unavailable"),
                            );
                        }
                        if attempt.monitoring_gap {
                            ui.colored_label(
                                theme::text_secondary(),
                                tr!("Monitoring unavailable"),
                            );
                        }
                    }
                });
            }

            let mut failed: Vec<_> = challenge
                .attempts()
                .iter()
                .filter(|attempt| attempt.status == ChallengeStatus::Failed)
                .collect();
            failed
                .sort_by_key(|attempt| std::cmp::Reverse(attempt.completed_at.unwrap_or_default()));
            if !failed.is_empty() {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(kit::text(
                        tr!("Failed"),
                        kit::size::CAPTION,
                        kit::MEDIUM,
                        theme::text_secondary(),
                    ));
                });
                for attempt in failed.into_iter().take(3) {
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(12.0);
                        ui.colored_label(theme::down(), &attempt.name);
                        if let Some(breach) = &attempt.first_breach {
                            ui.label(format!("{} ${:.2}", breach.rule, breach.equity));
                        }
                    });
                }
            }
        });
    open_hub
}

fn attempt_sidebar_row(
    ui: &mut egui::Ui,
    state: &mut ChallengeScreenState,
    attempt: &crate::model::challenge::ChallengeAttempt,
) {
    let status = challenge_status_text(attempt.status);
    let phase_name = attempt
        .rules
        .phases
        .get(attempt.phase_index)
        .map_or_else(|| tr!("Active").to_owned(), |phase| phase.name.clone());
    let target_progress = attempt
        .rules
        .phases
        .get(attempt.phase_index)
        .and_then(|phase| {
            let target = phase.profit_target_pct?;
            let target_value = phase.initial_balance * target / 100.0;
            (target_value > 0.0).then(|| {
                attempt.last_observation.map_or(0.0, |observation| {
                    (observation.closed_profit / target_value).clamp(0.0, 1.0) as f32
                })
            })
        });
    let selected = state.selected_attempt == Some(attempt.id) && !state.show_all_attempts;
    let frame = if selected {
        kit::card_frame(true)
    } else {
        kit::card_frame(false)
    };
    frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let row = ui.allocate_ui(egui::vec2(ui.available_width(), 70.0), |ui| {
            ui.strong(&attempt.name);
            ui.label(kit::text(
                format!("{} · {}", phase_name, status),
                kit::size::CAPTION,
                kit::REGULAR,
                theme::text_secondary(),
            ));
            if let Some(progress) = target_progress {
                thin_progress(ui, progress);
            }
        });
        let response = row.response.interact(egui::Sense::click());
        if response.clicked() {
            state.selected_attempt = Some(attempt.id);
            state.show_all_attempts = false;
            state.show_setup = false;
            state.selected_trade = None;
            state.selected_position = None;
            state.journal_job = None;
            state.journal_rows.clear();
            state.journal_error = None;
            state.images.clear();
        }
    });
}

fn challenge_status_text(status: ChallengeStatus) -> String {
    match status {
        ChallengeStatus::Passed => tr!("Passed").to_owned(),
        ChallengeStatus::Failed => tr!("Failed").to_owned(),
        ChallengeStatus::Abandoned => tr!("Abandoned").to_owned(),
        ChallengeStatus::Archived => tr!("Archived").to_owned(),
        ChallengeStatus::Active => tr!("Active").to_owned(),
    }
}

fn show_all_attempts(
    ui: &mut egui::Ui,
    state: &mut ChallengeScreenState,
    challenge: &ChallengeHost,
) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.heading(tr!("Challenges"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if kit::push_button(ui, None, tr!("Start"), true).clicked() {
                state.selected_attempt = None;
                state.show_all_attempts = false;
                state.show_setup = true;
            }
        });
    });
    ui.add_space(10.0);
    if challenge.attempts().is_empty() {
        ui.label(tr!("Challenges"));
        return;
    }
    egui::ScrollArea::vertical().show(ui, |ui| {
        let mut attempts: Vec<_> = challenge.attempts().iter().collect();
        attempts.sort_by_key(|attempt| std::cmp::Reverse(attempt.created_at));
        for attempt in attempts {
            let phase_name = attempt
                .rules
                .phases
                .get(attempt.phase_index)
                .map_or_else(|| tr!("Active").to_owned(), |phase| phase.name.clone());
            let selected = state.selected_attempt == Some(attempt.id);
            kit::card_frame(selected).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.strong(&attempt.name);
                        ui.label(format!(
                            "{} · {}",
                            phase_name,
                            challenge_status_text(attempt.status)
                        ));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::push_button(ui, None, tr!("Open"), true).clicked() {
                            state.selected_attempt = Some(attempt.id);
                            state.show_all_attempts = false;
                            state.show_setup = false;
                            state.selected_trade = None;
                            state.selected_position = None;
                            state.journal_rows.clear();
                            state.journal_error = None;
                            state.journal_job = None;
                            state.images.clear();
                        }
                        if attempt.status != ChallengeStatus::Active
                            && kit::destructive_button(ui, tr!("Delete")).clicked()
                        {
                            state.pending_delete = Some(attempt.id);
                        }
                    });
                });
            });
        }
    });
}

fn show_start(
    ui: &mut egui::Ui,
    state: &mut ChallengeScreenState,
    challenge: &mut ChallengeHost,
    paper: &mut PaperHost,
) {
    ui.heading(tr!("Challenges"));
    ui.add_space(8.0);
    ui.label(tr!("Account"));
    let presets = verified_presets();
    let selected = presets
        .iter()
        .find(|preset| preset.id == state.preset_id)
        .unwrap_or(&presets[0]);
    let selected_name = if state.preset_id == "custom" {
        tr!("Custom")
    } else {
        &selected.name
    };
    egui::ComboBox::from_id_salt("challenge-preset")
        .selected_text(selected_name)
        .show_ui(ui, |ui| {
            for preset in &presets {
                ui.selectable_value(&mut state.preset_id, preset.id.clone(), &preset.name);
            }
            ui.selectable_value(&mut state.preset_id, "custom".into(), tr!("Custom"));
        });
    ui.add_space(8.0);
    ui.add(kit::TextEdit::singleline(&mut state.attempt_name).hint_text(tr!("Account")));
    if state.preset_id == "custom" {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(tr!("Initial balance"));
            ui.add(
                egui::DragValue::new(&mut state.custom_initial_balance)
                    .range(5_000.0..=10_000_000.0)
                    .speed(1_000.0),
            );
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Profit target"));
            ui.add(
                egui::DragValue::new(&mut state.custom_target_pct)
                    .range(1.0..=100.0)
                    .suffix("%"),
            );
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Daily loss limit"));
            ui.add(
                egui::DragValue::new(&mut state.custom_daily_pct)
                    .range(0.0..=50.0)
                    .suffix("%"),
            );
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Overall loss limit"));
            ui.add(
                egui::DragValue::new(&mut state.custom_overall_pct)
                    .range(1.0..=50.0)
                    .suffix("%"),
            );
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Minimum trading days"));
            ui.add(egui::DragValue::new(&mut state.custom_days).range(0..=30));
        });
        ui.checkbox(&mut state.custom_verification, tr!("Verification"));
        if state.custom_verification {
            ui.horizontal(|ui| {
                ui.label(tr!("Profit target"));
                ui.add(
                    egui::DragValue::new(&mut state.custom_verification_target_pct)
                        .range(0.0..=100.0)
                        .suffix("%"),
                );
            });
        }
        ui.horizontal(|ui| {
            ui.label(tr!("Daily reset"));
            ui.add(
                egui::DragValue::new(&mut state.custom_reset_minute)
                    .range(0..=1439)
                    .suffix(" min"),
            );
            egui::ComboBox::from_id_salt("challenge-custom-timezone")
                .selected_text(&state.custom_timezone)
                .show_ui(ui, |ui| {
                    for timezone in ["UTC", "Europe/Prague", "America/Chicago"] {
                        ui.selectable_value(
                            &mut state.custom_timezone,
                            timezone.to_owned(),
                            timezone,
                        );
                    }
                });
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Consistency"));
            ui.add(
                egui::DragValue::new(&mut state.custom_consistency_pct)
                    .range(0.0..=100.0)
                    .suffix("%"),
            );
            egui::ComboBox::from_id_salt("challenge-custom-consistency-basis")
                .selected_text(match state.custom_consistency_basis {
                    crate::model::challenge::ConsistencyBasis::TotalProfit => tr!("Total profit"),
                    crate::model::challenge::ConsistencyBasis::PositiveDaysProfit => {
                        tr!("Positive days profit")
                    }
                    crate::model::challenge::ConsistencyBasis::ProfitTarget => {
                        tr!("Profit target")
                    }
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(
                        &mut state.custom_consistency_basis,
                        crate::model::challenge::ConsistencyBasis::TotalProfit,
                        tr!("Total profit"),
                    );
                    ui.selectable_value(
                        &mut state.custom_consistency_basis,
                        crate::model::challenge::ConsistencyBasis::PositiveDaysProfit,
                        tr!("Positive days profit"),
                    );
                    ui.selectable_value(
                        &mut state.custom_consistency_basis,
                        crate::model::challenge::ConsistencyBasis::ProfitTarget,
                        tr!("Profit target"),
                    );
                });
        });
        egui::ComboBox::from_id_salt("challenge-custom-drawdown")
            .selected_text(match state.custom_drawdown {
                crate::model::challenge::DrawdownReference::Static => tr!("Static"),
                crate::model::challenge::DrawdownReference::EndOfDayBalance => tr!("End of day"),
                crate::model::challenge::DrawdownReference::IntradayEquity => tr!("Intraday"),
            })
            .show_ui(ui, |ui| {
                ui.selectable_value(
                    &mut state.custom_drawdown,
                    crate::model::challenge::DrawdownReference::Static,
                    tr!("Static"),
                );
                ui.selectable_value(
                    &mut state.custom_drawdown,
                    crate::model::challenge::DrawdownReference::EndOfDayBalance,
                    tr!("End of day"),
                );
                ui.selectable_value(
                    &mut state.custom_drawdown,
                    crate::model::challenge::DrawdownReference::IntradayEquity,
                    tr!("Intraday"),
                );
            });
    }
    ui.add_space(8.0);
    ui.label(tr!("Details"));
    if state.preset_id == "custom" {
        ui.label(tr!("Custom"));
    } else if let Some(source) = selected.source_url.as_deref() {
        let response = ui.add(
            egui::Label::new(
                egui::RichText::new(source)
                    .color(theme::text_secondary())
                    .underline(),
            )
            .sense(egui::Sense::click()),
        );
        if response.clicked() {
            ui.ctx().open_url(egui::OpenUrl {
                url: source.to_owned(),
                new_tab: true,
            });
        }
        if let Some(verified_at) = selected.verified_at
            && let Ok(timestamp) = jiff::Timestamp::from_millisecond(verified_at)
        {
            ui.horizontal(|ui| {
                ui.label(tr!("Verified"));
                ui.label(timestamp.to_string());
            });
        }
    } else {
        ui.label(tr!("Custom"));
    }
    ui.add_space(12.0);
    if kit::push_button(ui, None, tr!("Start"), true).clicked() {
        let preset = if state.preset_id == "custom" {
            custom_preset(state)
        } else {
            selected.clone()
        };
        let name = if state.attempt_name.trim().is_empty() {
            preset.name.clone()
        } else {
            state.attempt_name.trim().to_owned()
        };
        match challenge.start(paper, preset, name, crate::clock::now_ms()) {
            Ok(id) => {
                state.selected_attempt = Some(id);
                state.show_setup = false;
                state.action_error = None;
            }
            Err(error) => state.action_error = Some(error.to_string()),
        }
    }
}

fn custom_preset(state: &ChallengeScreenState) -> ChallengePreset {
    use crate::model::challenge::{ChallengePhaseRules, DailyLossEffect};
    ChallengePreset {
        id: "custom".into(),
        name: tr!("Custom").into(),
        source_url: None,
        verified_at: None,
        phases: {
            let phase = |name: String, target: Option<f64>| ChallengePhaseRules {
                name,
                initial_balance: state.custom_initial_balance,
                profit_target_pct: target,
                max_daily_loss_pct: Some(state.custom_daily_pct),
                max_overall_loss_pct: Some(state.custom_overall_pct),
                overall_floor_cap_pct: None,
                breach_on_touch: false,
                daily_loss_effect: DailyLossEffect::HardBreach,
                drawdown: state.custom_drawdown,
                consistency_cap_pct: (state.custom_consistency_pct > 0.0)
                    .then_some(state.custom_consistency_pct),
                consistency_basis: state.custom_consistency_basis,
                minimum_trading_days: state.custom_days,
                timezone: state.custom_timezone.clone(),
                daily_reset_minute: state.custom_reset_minute,
            };
            let mut phases = vec![phase(tr!("Custom").into(), Some(state.custom_target_pct))];
            if state.custom_verification {
                phases.push(phase(
                    tr!("Verification").into(),
                    Some(state.custom_verification_target_pct),
                ));
            }
            phases
        },
    }
}

fn show_attempt(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut ChallengeScreenState,
    challenge: &mut ChallengeHost,
    paper: &mut PaperHost,
    attempt: crate::model::challenge::ChallengeAttempt,
) {
    egui::ScrollArea::vertical().show(ui, |ui| {
        show_attempt_body(ui, ctx, state, challenge, paper, attempt);
    });
}

fn show_attempt_body(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    state: &mut ChallengeScreenState,
    challenge: &mut ChallengeHost,
    paper: &mut PaperHost,
    attempt: crate::model::challenge::ChallengeAttempt,
) {
    let Some(phase) = attempt.rules.phases.get(attempt.phase_index) else {
        return;
    };
    let metrics = paper.metrics(attempt.paper_account_id);
    let progress = attempt
        .last_observation
        .map(|observation| crate::model::challenge::evaluate(phase, observation));
    let account_ids = if attempt.paper_account_ids.is_empty() {
        vec![attempt.paper_account_id]
    } else {
        attempt.paper_account_ids.clone()
    };
    let snapshot = paper.snapshot();
    let mut trades: Vec<_> = snapshot
        .closed_trades
        .iter()
        .filter(|trade| account_ids.contains(&trade.account_id))
        .cloned()
        .collect();
    trades.sort_by_key(|trade| trade.exit_timestamp);
    let positions: Vec<_> = snapshot
        .positions
        .iter()
        .filter(|position| account_ids.contains(&position.account_id))
        .cloned()
        .collect();

    ui.horizontal_wrapped(|ui| {
        ui.heading(&attempt.name);
        status_badge(ui, attempt.status);
        ui.label(kit::text(
            &phase.name,
            kit::size::BODY,
            kit::MEDIUM,
            theme::text_secondary(),
        ));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if attempt.status == ChallengeStatus::Active {
                if kit::push_button(ui, None, tr!("Archive"), true).clicked() {
                    match challenge.archive(attempt.id, crate::clock::now_ms()) {
                        Ok(()) => state.action_error = None,
                        Err(error) => state.action_error = Some(error.to_string()),
                    }
                }
                if kit::push_button(ui, None, tr!("Cancel"), true).clicked() {
                    match challenge.abandon(attempt.id, crate::clock::now_ms()) {
                        Ok(()) => state.action_error = None,
                        Err(error) => state.action_error = Some(error.to_string()),
                    }
                }
            } else if kit::destructive_button(ui, tr!("Delete")).clicked() {
                state.pending_delete = Some(attempt.id);
            }
        });
    });
    ui.label(format!(
        "{} · {} · {} {}",
        attempt.rules.name,
        tr!("Simulated"),
        tr!("Starting balance"),
        format!("${:.2}", phase.initial_balance)
    ));
    if attempt.phase_passed && attempt.phase_index + 1 < attempt.rules.phases.len() {
        ui.horizontal(|ui| {
            ui.label(tr!("Passed"));
            if kit::push_button(ui, None, tr!("Start"), true).clicked() {
                match challenge.advance_phase(paper, attempt.id, crate::clock::now_ms()) {
                    Ok(()) => state.action_error = None,
                    Err(error) => state.action_error = Some(error.to_string()),
                }
            }
        });
    }
    ui.add_space(10.0);
    let days = attempt
        .last_observation
        .map_or(0, |observation| observation.trading_days);
    let net_profit = metrics.balance - phase.initial_balance;
    dashboard_metric_row(
        ui,
        [
            (
                tr!("Balance").to_owned(),
                format!("${:.2}", metrics.balance),
            ),
            (tr!("Equity").to_owned(), format!("${:.2}", metrics.equity)),
            (tr!("Net profit").to_owned(), format!("{net_profit:+.2}")),
            (tr!("Trading days").to_owned(), days.to_string()),
        ],
    );
    ui.add_space(8.0);
    let target_value = phase
        .profit_target_pct
        .map(|target| phase.initial_balance * target / 100.0);
    let target_progress = target_value.map(|target| {
        if target > 0.0 {
            (net_profit / target).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    });
    let mut objective_cards = vec![
        (
            tr!("Profit target"),
            target_value.map_or_else(|| tr!("Active").to_owned(), |value| format!("${value:.2}")),
            format!("${net_profit:+.2}"),
            target_progress,
        ),
        (
            tr!("Daily loss limit"),
            progress
                .as_ref()
                .and_then(|value| value.daily_buffer)
                .map_or_else(
                    || tr!("Monitoring unavailable").to_owned(),
                    |value| format!("${value:+.2}"),
                ),
            tr!("Unrealized P&L").to_owned(),
            None,
        ),
        (
            tr!("Overall loss limit"),
            progress
                .as_ref()
                .and_then(|value| value.overall_buffer)
                .map_or_else(
                    || tr!("Monitoring unavailable").to_owned(),
                    |value| format!("${value:+.2}"),
                ),
            tr!("Equity").to_owned(),
            None,
        ),
        (
            tr!("Minimum trading days"),
            format!("{} / {}", days, phase.minimum_trading_days),
            tr!("Trading days").to_owned(),
            Some(if phase.minimum_trading_days == 0 {
                1.0
            } else {
                (f32::from(days) / f32::from(phase.minimum_trading_days)).clamp(0.0, 1.0)
            }),
        ),
    ];
    if phase.consistency_cap_pct.is_some() {
        objective_cards.push((
            tr!("Consistency"),
            progress
                .as_ref()
                .map(|value| match value.consistency {
                    crate::model::challenge::ObjectiveState::Met => tr!("Passed").to_owned(),
                    crate::model::challenge::ObjectiveState::Breached => tr!("Failed").to_owned(),
                    crate::model::challenge::ObjectiveState::Unavailable => {
                        tr!("Monitoring unavailable").to_owned()
                    }
                    crate::model::challenge::ObjectiveState::InProgress => tr!("Active").to_owned(),
                    crate::model::challenge::ObjectiveState::Warning => tr!("Warning").to_owned(),
                    crate::model::challenge::ObjectiveState::TemporaryLock => {
                        tr!("Warning").to_owned()
                    }
                })
                .unwrap_or_else(|| tr!("Monitoring unavailable").to_owned()),
            phase
                .consistency_cap_pct
                .map_or_else(String::new, |cap| format!("{} {cap}%", tr!("Limit"))),
            None,
        ));
    }
    objective_dashboard(ui, &objective_cards);
    if attempt.monitoring_gap {
        ui.colored_label(theme::text_secondary(), tr!("Monitoring unavailable"));
    }
    if let Some(breach) = &attempt.first_breach {
        ui.colored_label(
            theme::down(),
            format!(
                "{} · {:.2} / {:.2}",
                breach.rule, breach.equity, breach.floor
            ),
        );
    }
    let balance_history: Vec<_> = trades
        .iter()
        .filter(|trade| trade.account_id == attempt.paper_account_id)
        .cloned()
        .collect();
    balance_plot(
        ui,
        phase.initial_balance,
        &balance_history,
        target_value,
        progress.as_ref().and_then(|value| value.overall_floor),
    );
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.heading(tr!("Trades"));
    });
    ui.add_space(4.0);
    ui.separator();
    ui.heading(tr!("Positions"));
    for position in positions {
        let selected = state
            .selected_position
            .as_ref()
            .is_some_and(|(account, key)| {
                *account == position.account_id && key == &position.instrument.key
            });
        if ui
            .selectable_label(
                selected,
                format!("{} · {}", position.instrument.symbol, position.quantity()),
            )
            .clicked()
        {
            state.selected_position = Some((position.account_id, position.instrument.key.clone()));
            state.selected_trade = None;
            state.journal_rows.clear();
            state.journal_error = None;
            state.images.clear();
            state.journal_job = paper
                .load_position_reflections(
                    position.account_id,
                    &position.instrument.key,
                    Some(ctx.into()),
                )
                .ok();
        }
    }
    ui.separator();
    for trade in trades.into_iter().rev().take(30) {
        let selected = state.selected_trade == Some((trade.account_id, trade.id));
        if ui
            .selectable_label(
                selected,
                format!(
                    "{} · {} · {} · {:+.2}",
                    trade.instrument.symbol,
                    trade.exit_timestamp,
                    tr!("Closed"),
                    trade.net_pnl()
                ),
            )
            .clicked()
        {
            state.selected_trade = Some((trade.account_id, trade.id));
            state.selected_position = None;
            state.journal_rows.clear();
            state.journal_error = None;
            state.images.clear();
            state.journal_job = paper
                .load_trade_reflections(trade.account_id, trade.id, Some(ctx.into()))
                .ok();
        }
    }
    if state.selected_trade.is_some() || state.selected_position.is_some() {
        ui.separator();
        ui.heading(tr!("Journal"));
        if let Some(job) = &mut state.journal_job
            && let Some(result) = job.poll_or(|| Err(PaperHostError::StoreUnavailable))
        {
            state.journal_job = None;
            match result {
                Ok(rows) => {
                    state.journal_rows = rows;
                    state.journal_error = None;
                }
                Err(error) => {
                    state.journal_rows.clear();
                    state.journal_error = Some(error.to_string());
                }
            }
        }
        if state.journal_job.is_some() {
            ui.add(kit::loading::LoadingIndicator::new().size(14.0));
        } else if let Some(error) = &state.journal_error {
            ui.colored_label(theme::down(), error);
        } else if state.journal_rows.is_empty() {
            ui.label(tr!("Journal"));
        } else {
            for row in &state.journal_rows {
                match row.entry.anchor {
                    crate::model::paper::trade_journal::TradeJournalAnchor::Order(id) => {
                        ui.label(format!("{} {id}", tr!("Order")));
                    }
                    crate::model::paper::trade_journal::TradeJournalAnchor::ClosedTrade(_) => {
                        ui.label(tr!("Trade"));
                    }
                }
                if let Some(description) = row.entry.description.as_deref() {
                    ui.label(description);
                }
                match &row.image {
                    crate::host::paper::trade_journal::JournalImage::Ready(image) => {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [image.width() as usize, image.height() as usize],
                            image.as_raw(),
                        );
                        let texture = state.images.entry(row.entry.anchor).or_insert_with(|| {
                            ctx.load_texture(
                                "challenge-trade-journal",
                                color,
                                egui::TextureOptions::LINEAR,
                            )
                        });
                        ui.image((
                            texture.id(),
                            texture.size_vec2().min(egui::vec2(480.0, 360.0)),
                        ));
                    }
                    crate::host::paper::trade_journal::JournalImage::Missing
                    | crate::host::paper::trade_journal::JournalImage::Corrupt => {
                        ui.colored_label(theme::text_secondary(), tr!("Screenshot unavailable"));
                    }
                    crate::host::paper::trade_journal::JournalImage::None => {}
                }
            }
        }
    }
}

fn status_badge(ui: &mut egui::Ui, status: ChallengeStatus) {
    let color = match status {
        ChallengeStatus::Passed => theme::up(),
        ChallengeStatus::Failed => theme::down(),
        _ => theme::text_secondary(),
    };
    let label = challenge_status_text(status);
    ui.label(kit::text(&label, kit::size::CAPTION, kit::MEDIUM, color));
}

fn dashboard_metric_row(ui: &mut egui::Ui, values: [(String, String); 4]) {
    let width = ui.available_width();
    let columns = if width >= 700.0 {
        4
    } else if width >= 350.0 {
        2
    } else {
        1
    };
    for row in values.chunks(columns) {
        ui.columns(columns, |columns| {
            for (column, (label, value)) in columns.iter_mut().zip(row) {
                kit::card_frame(false).show(column, |ui| {
                    ui.set_width((ui.available_width() - 28.0).max(125.0));
                    ui.label(kit::text(
                        label.to_string(),
                        kit::size::CAPTION,
                        kit::MEDIUM,
                        theme::text_secondary(),
                    ));
                    ui.add_space(4.0);
                    ui.label(kit::text(
                        value,
                        kit::size::TITLE2,
                        kit::MEDIUM,
                        theme::text_primary(),
                    ));
                });
            }
        });
        ui.add_space(8.0);
    }
}

fn objective_dashboard(ui: &mut egui::Ui, cards: &[(&str, String, String, Option<f32>)]) {
    let width = ui.available_width();
    let columns = if width >= 1_000.0 {
        3
    } else if width >= 500.0 {
        2
    } else {
        1
    };
    for row in cards.chunks(columns) {
        ui.columns(columns, |columns| {
            for (column, (title, value, detail, fraction)) in columns.iter_mut().zip(row) {
                kit::card_frame(false).show(column, |ui| {
                    ui.set_width((ui.available_width() - 28.0).max(140.0));
                    ui.label(kit::text(
                        *title,
                        kit::size::CAPTION,
                        kit::MEDIUM,
                        theme::text_secondary(),
                    ));
                    ui.add_space(4.0);
                    ui.label(kit::text(
                        value,
                        kit::size::HEADLINE,
                        kit::MEDIUM,
                        theme::text_primary(),
                    ));
                    if let Some(fraction) = fraction {
                        ui.add_space(4.0);
                        thin_progress(ui, *fraction);
                    }
                    ui.add_space(3.0);
                    ui.label(kit::text(
                        detail,
                        kit::size::CAPTION,
                        kit::REGULAR,
                        theme::text_secondary(),
                    ));
                });
            }
        });
        ui.add_space(8.0);
    }
}

fn thin_progress(ui: &mut egui::Ui, fraction: f32) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.0), egui::Sense::hover());
    let radius = egui::CornerRadius::same(2);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, theme::separator());
    let filled = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(
            rect.left() + rect.width() * fraction.clamp(0.0, 1.0),
            rect.bottom(),
        ),
    );
    painter.rect_filled(filled, radius, theme::text_secondary());
}

fn balance_plot(
    ui: &mut egui::Ui,
    starting_balance: f64,
    trades: &[crate::model::paper::PaperClosedTrade],
    target: Option<f64>,
    overall_floor: Option<f64>,
) {
    kit::card_frame(false).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(kit::text(
                tr!("Balance"),
                kit::size::HEADLINE,
                kit::MEDIUM,
                theme::text_primary(),
            ));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(kit::text(
                    tr!("Closed trades"),
                    kit::size::CAPTION,
                    kit::REGULAR,
                    theme::text_secondary(),
                ));
            });
        });
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), 170.0),
            egui::Sense::hover(),
        );
        let painter = ui.painter_at(rect);
        let plot = rect.shrink2(egui::vec2(8.0, 10.0));
        for step in 0..4 {
            let y = plot.top() + plot.height() * step as f32 / 3.0;
            painter.hline(
                plot.x_range(),
                y,
                egui::Stroke::new(1.0, theme::separator()),
            );
        }
        let mut values = Vec::with_capacity(trades.len() + 1);
        let mut balance = starting_balance;
        values.push(balance);
        for trade in trades {
            balance += trade.net_pnl();
            values.push(balance);
        }
        let target_balance = target.map(|amount| starting_balance + amount);
        let min_value = values
            .iter()
            .copied()
            .chain(target_balance)
            .chain(overall_floor)
            .fold(starting_balance, f64::min);
        let max_value = values
            .iter()
            .copied()
            .chain(target_balance)
            .chain(overall_floor)
            .fold(starting_balance, f64::max);
        let span = (max_value - min_value)
            .max(starting_balance.abs() * 0.001)
            .max(1.0);
        let point = |index: usize, value: f64| {
            egui::pos2(
                plot.left()
                    + plot.width() * index as f32 / values.len().saturating_sub(1).max(1) as f32,
                plot.bottom() - ((value - min_value) / span) as f32 * plot.height(),
            )
        };
        let points: Vec<_> = values
            .iter()
            .enumerate()
            .map(|(index, value)| point(index, *value))
            .collect();
        if points.len() > 1 {
            painter.add(egui::Shape::line(
                points,
                egui::Stroke::new(2.0, theme::text_primary()),
            ));
        } else if let Some(point) = points.first() {
            painter.circle_filled(*point, 3.0, theme::text_primary());
        }
        if let Some(target_balance) = target_balance {
            let y = plot.bottom() - ((target_balance - min_value) / span) as f32 * plot.height();
            painter.hline(plot.x_range(), y, egui::Stroke::new(1.0, theme::up()));
        }
        if let Some(overall_floor) = overall_floor {
            let y = plot.bottom() - ((overall_floor - min_value) / span) as f32 * plot.height();
            painter.hline(plot.x_range(), y, egui::Stroke::new(1.0, theme::down()));
        }
    });
}

#[cfg(test)]
mod gallery {
    use super::*;

    #[test]
    #[ignore = "writes images for a person to look at"]
    fn challenge_hub_gallery() {
        use crate::store::{SharedStore, Store};
        use crate::ui::render_tests::{Screen, gallery_dir};
        use std::sync::{Arc, Mutex};

        if gallery_dir().is_none() {
            return;
        }
        for (theme_name, preference) in [
            ("dark", egui::ThemePreference::Dark),
            ("light", egui::ThemePreference::Light),
        ] {
            for (layout, size) in [
                ("wide", egui::vec2(1_100.0, 760.0)),
                ("narrow", egui::vec2(720.0, 900.0)),
            ] {
                let store: SharedStore =
                    Arc::new(Mutex::new(Store::open_in_memory().expect("open store")));
                let mut paper = PaperHost::load(store.clone());
                let mut challenge = ChallengeHost::load(store);
                let mut state = ChallengeScreenState::default();
                let mut screen = Screen::new(size);
                screen.ctx.set_theme(preference);

                let output = screen.run(Vec::new(), |ui| {
                    show(ui, &mut state, &mut challenge, &mut paper)
                });
                screen.save(&format!("challenge-{theme_name}-{layout}-start"), output);

                state.preset_id = "custom".into();
                let output = screen.run(Vec::new(), |ui| {
                    show(ui, &mut state, &mut challenge, &mut paper)
                });
                screen.save(&format!("challenge-{theme_name}-{layout}-custom"), output);

                let attempt_id = challenge
                    .start(
                        &mut paper,
                        verified_presets().remove(0),
                        "FTMO practice".into(),
                        crate::clock::now_ms(),
                    )
                    .expect("start challenge");
                challenge
                    .observe_paper(&paper, crate::clock::now_ms())
                    .expect("observe sample account");
                challenge
                    .start(
                        &mut paper,
                        verified_presets().get(1).cloned().expect("second preset"),
                        "FTMO one step".into(),
                        crate::clock::now_ms(),
                    )
                    .expect("start second challenge");
                let abandoned = challenge
                    .start(
                        &mut paper,
                        verified_presets().get(2).cloned().expect("third preset"),
                        "Previous attempt".into(),
                        crate::clock::now_ms(),
                    )
                    .expect("start another challenge");
                challenge
                    .abandon(abandoned, crate::clock::now_ms())
                    .expect("abandon previous challenge");
                state.selected_attempt = Some(attempt_id);
                let output = screen.run(Vec::new(), |ui| {
                    show(ui, &mut state, &mut challenge, &mut paper)
                });
                screen.save(&format!("challenge-{theme_name}-{layout}-attempt"), output);

                state.show_all_attempts = true;
                let output = screen.run(Vec::new(), |ui| {
                    show(ui, &mut state, &mut challenge, &mut paper)
                });
                screen.save(
                    &format!("challenge-{theme_name}-{layout}-all-attempts"),
                    output,
                );
            }
        }
    }
}
