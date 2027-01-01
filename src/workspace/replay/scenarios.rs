use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use degenview_market_core::{InstrumentId, lock::lock};
use eframe::egui;

use crate::host::paper::PaperHost;
use crate::i18n::tr;
use crate::model::paper::replay::{ReplayPaperRunContext, ReplayPaperRunId};
use crate::ui::kit;
use crate::workspace::ChartWorkspace;

#[derive(Default)]
pub(super) struct ScenarioPanel {
    pub(super) visible: bool,
    pub(super) pending: Option<PendingResume>,
    delete: Option<ReplayPaperRunId>,
}

pub(super) struct PendingResume {
    id: ReplayPaperRunId,
    pub(super) chart_id: u64,
    pub(super) candle: i64,
    requested: Instant,
}

enum Action {
    Resume(ReplayPaperRunId),
    Review(ReplayPaperRunId),
    Delete(ReplayPaperRunId),
    Paper,
}

impl ChartWorkspace {
    pub(in crate::workspace) fn show_replay_scenarios(
        &mut self,
        ui: &mut egui::Ui,
        paper: &Arc<Mutex<PaperHost>>,
    ) {
        if !self.replay.scenarios.visible {
            return;
        }
        let mut action = None;
        let mut host = lock(paper);
        let active = self
            .replay
            .paper_run_id()
            .or(self.replay.challenge_replay_run_id);
        let state = &mut self.replay.scenarios;
        egui::Panel::right(egui::Id::unique(("replay_scenarios", self.id)))
            .resizable(true)
            .default_size(320.0)
            .min_size(250.0)
            .max_size(440.0)
            .frame(
                egui::Frame::new()
                    .fill(kit::window())
                    .inner_margin(egui::Margin::same(10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(tr!("Replay scenarios"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if kit::push_button(ui, None, tr!("Close"), true)
                            .on_hover_text(tr!("Close"))
                            .clicked()
                        {
                            state.visible = false;
                        }
                    });
                });
                kit::panel_divider(ui);
                if self.trade.replay_history_is_open() && ui.button(tr!("Paper trading")).clicked()
                {
                    action = Some(Action::Paper);
                }
                let Ok(replay) = host.replay_paper() else {
                    ui.label(tr!("Could not enable replay paper trading."));
                    return;
                };
                if replay.state().runs.is_empty() {
                    ui.label(tr!("Enable paper in Bar Replay to save a scenario."));
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for run in replay.state().runs.iter().rev() {
                            let context = &run.context;
                            let id = context.id;
                            let attached = replay.is_attached(id);
                            let loading = state
                                .pending
                                .as_ref()
                                .is_some_and(|pending| pending.id == id);
                            ui.push_id(id.0, |ui| {
                                ui.label(kit::text(
                                    format!("#{} · {}", id.0, context.symbol),
                                    kit::size::SUBHEADLINE,
                                    kit::SEMIBOLD,
                                    crate::ui::theme::text_primary(),
                                ));
                                ui.label(format!(
                                    "{} · {}",
                                    context.source.display_name(),
                                    context.timeframe.label()
                                ));
                                let candle = run
                                    .checkpoint
                                    .processed_through_ms
                                    .unwrap_or(context.start_ms);
                                ui.label(kit::time_text::date_time_text(
                                    candle,
                                    crate::service::system::timezone::local_utc_offset_secs(candle),
                                ));
                                if context.challenge_attempt_id.is_some() {
                                    let name = self
                                        .challenge_host
                                        .as_ref()
                                        .and_then(|host| {
                                            lock(host)
                                                .attempts()
                                                .iter()
                                                .find(|attempt| {
                                                    Some(attempt.id) == context.challenge_attempt_id
                                                })
                                                .map(|attempt| attempt.name.clone())
                                        })
                                        .unwrap_or_default();
                                    ui.label(name);
                                } else {
                                    ui.label(
                                        context
                                            .profiles
                                            .iter()
                                            .map(|profile| profile.name.as_str())
                                            .collect::<Vec<_>>()
                                            .join(", "),
                                    );
                                }
                                if attached {
                                    ui.label(tr!("Active"));
                                }
                                if loading {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spinner();
                                        ui.label(tr!("Loading…"));
                                        if ui.button(tr!("Cancel")).clicked() {
                                            state.pending = None;
                                        }
                                    });
                                } else if state.delete == Some(id) && !attached {
                                    ui.label(tr!("Delete this run and its replay paper history?"));
                                    ui.horizontal_wrapped(|ui| {
                                        if kit::destructive_button(ui, tr!("Delete run")).clicked()
                                        {
                                            action = Some(Action::Delete(id));
                                        }
                                        if ui.button(tr!("Cancel")).clicked() {
                                            state.delete = None;
                                        }
                                    });
                                } else {
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .add_enabled(
                                                !attached,
                                                egui::Button::new(tr!("Resume")),
                                            )
                                            .clicked()
                                        {
                                            action = Some(Action::Resume(id));
                                        }
                                        if context.challenge_attempt_id.is_none() {
                                            if ui
                                                .add_enabled(
                                                    !attached || active == Some(id),
                                                    egui::Button::new(tr!("History")),
                                                )
                                                .clicked()
                                            {
                                                action = Some(Action::Review(id));
                                            }
                                            if ui
                                                .add_enabled(
                                                    !attached,
                                                    egui::Button::new(tr!("Delete")),
                                                )
                                                .clicked()
                                            {
                                                state.delete = Some(id);
                                            }
                                        }
                                    });
                                }
                                kit::panel_divider(ui);
                            });
                        }
                    });
            });
        match action {
            Some(Action::Resume(id)) => self.queue_replay_resume(id, &host, ui.ctx()),
            Some(Action::Review(id)) => {
                if active != Some(id) {
                    self.replay.end_paper_run();
                    self.replay.engine.pause();
                }
                self.trade.show_replay_history(Some(id));
            }
            Some(Action::Delete(id)) => {
                self.replay.scenarios.delete = None;
                if host
                    .replay_paper_mut()
                    .and_then(|replay| replay.delete_run(id))
                    .is_ok()
                {
                    self.trade.clear_replay_history(id);
                } else {
                    self.say(
                        tr!("Could not delete the replay scenario.").to_owned(),
                        true,
                    );
                }
            }
            Some(Action::Paper) => self.trade.show_replay_history(None),
            None => {}
        }
    }

    pub(super) fn queue_replay_resume(
        &mut self,
        id: ReplayPaperRunId,
        host: &PaperHost,
        ctx: &egui::Context,
    ) {
        let Some((context, candle)) = host.replay_paper().ok().and_then(|replay| {
            (!replay.is_attached(id)).then_some(())?;
            let run = replay
                .state()
                .runs
                .iter()
                .find(|run| run.context.id == id)?;
            Some((
                run.context.clone(),
                run.checkpoint
                    .processed_through_ms
                    .unwrap_or(run.context.start_ms),
            ))
        }) else {
            return;
        };

        self.replay.end_paper_run();
        self.replay.engine.stop();
        self.replay.engine.open();
        let instrument = InstrumentId::new(context.source, &context.symbol);
        let chart_id = self
            .charts
            .iter()
            .find(|chart| {
                chart.is_market()
                    && chart.source == context.source
                    && chart.venue_symbol().as_str() == context.symbol
            })
            .map(|chart| chart.id)
            .unwrap_or_else(|| self.add_chart_for(&instrument, ctx).chart_id);
        self.focus_chart(chart_id);
        if self.timeframe() != context.timeframe {
            self.apply_timeframe(context.timeframe, ctx);
        }
        if self
            .charts
            .iter()
            .any(|chart| chart.id == chart_id && chart.shown_session != context.session)
        {
            self.set_session(chart_id, context.session, ctx);
        }
        self.replay.scenarios.pending = Some(PendingResume {
            id,
            chart_id,
            candle,
            requested: Instant::now(),
        });
        ctx.request_repaint();
    }

    pub(in crate::workspace) fn poll_replay_resume(&mut self, paper: &Arc<Mutex<PaperHost>>) {
        let Some(pending) = self.replay.scenarios.pending.take() else {
            return;
        };
        let challenge_host = self.challenge_host.clone();
        let challenges = challenge_host.as_ref().map(|host| lock(host));
        let mut host = lock(paper);
        if let Ok(replay) = host.replay_paper_mut()
            && !replay.is_attached(pending.id)
            && let Some(run) = replay
                .state()
                .runs
                .iter()
                .find(|run| run.context.id == pending.id)
            && run
                .checkpoint
                .processed_through_ms
                .unwrap_or(run.context.start_ms)
                == pending.candle
            && let Some(chart) = self
                .charts
                .iter()
                .find(|chart| chart.id == pending.chart_id)
            && chart.source == run.context.source
            && chart.venue_symbol().as_str() == run.context.symbol
            && chart.shown_session == run.context.session
            && chart.timeframe_in(self.shared_timeframe) == run.context.timeframe
        {
            if chart
                .candles
                .iter()
                .any(|bar| bar.open_time == pending.candle)
            {
                let context = run.context.clone();
                let challenge_is_active = context.challenge_attempt_id.is_none_or(|attempt_id| {
                    challenges.as_ref().is_some_and(|host| {
                        host.attempts().iter().any(|attempt| {
                            attempt.id == attempt_id
                                && attempt.status
                                    == crate::model::challenge::ChallengeStatus::Active
                        })
                    })
                });
                if challenge_is_active && let Some(owner) = replay.attach(pending.id) {
                    drop(challenges);
                    self.restore_scenario(&context, pending, owner);
                    return;
                }
            } else if pending.requested.elapsed() < Duration::from_secs(90)
                && !chart.older.is_exhausted()
            {
                self.replay.scenarios.pending = Some(pending);
                return;
            }
        }
        self.say(
            tr!("Could not resume the replay scenario at its saved candle.").to_owned(),
            true,
        );
    }

    fn restore_scenario(
        &mut self,
        context: &ReplayPaperRunContext,
        pending: PendingResume,
        owner: Arc<()>,
    ) {
        let timeline = self
            .charts
            .iter()
            .find(|chart| chart.id == pending.chart_id)
            .into_iter()
            .flat_map(|chart| &chart.candles)
            .map(|bar| bar.open_time)
            .collect();
        self.start_replay_on(
            Some(pending.chart_id),
            pending.candle,
            &context.symbol,
            timeline,
        );
        if let Some(session) = self.replay.engine.session.as_mut() {
            session.start_ms = context.start_ms;
        }
        self.replay.rebase = false;
        self.replay.last_step = Instant::now();
        self.replay.paper_run_owner = Some(owner);
        if let Some(attempt_id) = context.challenge_attempt_id {
            self.replay.challenge_attempt_id = Some(attempt_id);
            self.replay.challenge_replay_started = true;
            self.replay.challenge_replay_run_id = Some(pending.id);
            self.replay.challenge_processed_through_ms = Some(pending.candle);
        } else {
            self.replay.paper_run_id = Some(pending.id);
            self.trade.show_replay_history(Some(pending.id));
        }
        for index in 0..self.charts.len() {
            self.apply_replay_cut(index);
        }
    }
}
