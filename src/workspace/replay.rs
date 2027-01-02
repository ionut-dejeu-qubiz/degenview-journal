//! Replay: the bar, its timeline, and starting, stepping and stopping it.

mod scenarios;

use super::ChartWorkspace;
use super::chart::Chart;
use crate::host::paper::PaperHost;
use crate::i18n::tr;
use crate::model::paper::PaperAccountSettings;
use crate::model::paper::replay::{ReplayPaperProfileId, ReplayPaperRunId, ReplayStrategyIdentity};
use crate::model::{
    ClockCommand, ReplayCommand, ReplayEngine, ReplayError, ReplayInterval, ReplayStart,
    ReplayStatus, ReplayView,
};
use crate::ui::ReplayGap;
use crate::ui::replay::bar::{self, ReplayBarAction, ReplayBarInput};
use crate::ui::replay::date_sheet::{self, ReplayDateSheetState};
use degenview_market_core::Timeframe;
use degenview_market_core::lock::lock;
use degenview_market_core::market::bucket::Grid;
use eframe::egui;
use std::time::{Duration, Instant};

/// The bars a replay steps through: whose they are and how they are cut.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReplaySource {
    /// `None` once the chart ids no longer mean what they did (another layout was opened).
    chart_id: Option<u64>,
    timeframe: Timeframe,
    grid: Grid,
}

/// The newest open time a bar of `timeframe` can have and be over by `end_ms`.
fn newest_over_by(end_ms: i64, timeframe: Timeframe, grid: Grid) -> i64 {
    let start = grid.bucket_start_ms(timeframe, end_ms);
    if grid.session_end_ms(timeframe, start) <= end_ms {
        grid.next_bucket_start_ms(timeframe, start) - 1
    } else {
        start - 1
    }
}

/// The tab's replay: one clock for every chart, when it last stepped, whether it waits for bars
/// reloaded at a new timeframe, and the date sheet that picks its start.
pub(super) struct ReplayState {
    engine: ReplayEngine,
    last_step: Instant,
    /// The timeframe changed under a replay: its bars are being reloaded, and the replay moves
    /// onto them once they are in.
    rebase: bool,
    /// The chart whose bars the replay steps through.
    source: Option<ReplaySource>,
    date_sheet: ReplayDateSheetState,
    paper_run_id: Option<ReplayPaperRunId>,
    paper_run_owner: Option<std::sync::Arc<()>>,
    scenarios: scenarios::ScenarioPanel,
    pub(super) paper_setup_open: bool,
    pub(super) selected_paper_profiles: Vec<ReplayPaperProfileId>,
    /// An active challenge whose Paper account receives replay trades and bar fills.
    pub(super) challenge_attempt_id: Option<u64>,
    /// Selection alone does not start processing. Set only after the user enables challenge replay.
    challenge_replay_started: bool,
    /// Persistent history row for a challenge-linked replay session.
    challenge_replay_run_id: Option<ReplayPaperRunId>,
    pub(super) challenge_processed_through_ms: Option<i64>,
}

impl Default for ReplayState {
    fn default() -> Self {
        Self {
            engine: ReplayEngine::default(),
            last_step: Instant::now(),
            rebase: false,
            source: None,
            date_sheet: ReplayDateSheetState::default(),
            paper_run_id: None,
            paper_run_owner: None,
            scenarios: Default::default(),
            paper_setup_open: false,
            selected_paper_profiles: Vec::new(),
            challenge_attempt_id: None,
            challenge_replay_started: false,
            challenge_replay_run_id: None,
            challenge_processed_through_ms: None,
        }
    }
}

impl ReplayState {
    pub(super) fn paper_run_id(&self) -> Option<ReplayPaperRunId> {
        self.paper_run_id
    }

    pub(super) fn challenge_replay_active(&self) -> bool {
        self.challenge_replay_started && self.challenge_attempt_id.is_some()
    }

    pub(super) fn pending_candle(&self, chart_id: u64) -> Option<i64> {
        self.scenarios
            .pending
            .as_ref()
            .filter(|pending| pending.chart_id == chart_id)
            .map(|pending| pending.candle)
    }

    pub(super) fn end_paper_run(&mut self) {
        self.scenarios.pending = None;
        self.paper_run_id = None;
        self.paper_run_owner = None;
        self.challenge_attempt_id = None;
        self.challenge_replay_started = false;
        self.challenge_replay_run_id = None;
        self.challenge_processed_through_ms = None;
    }

    pub(super) fn status(&self) -> ReplayStatus {
        self.engine.status
    }

    /// A replay is running (playing, paused or finished): the charts show history up to its
    /// position.
    pub(super) fn is_active(&self) -> bool {
        self.engine.is_active()
    }

    /// The replay bar is up, running or not.
    pub(super) fn is_bar_visible(&self) -> bool {
        self.engine.is_bar_visible()
    }

    /// The user is picking the replay's start on a chart.
    pub(super) fn is_selecting_start(&self) -> bool {
        self.engine.status == ReplayStatus::SelectingStart
    }

    /// A replay runs or its start is being picked: what the charts show is history, so nothing
    /// may act on the live market from them.
    pub(super) fn is_engaged(&self) -> bool {
        self.is_active() || self.is_selecting_start()
    }

    /// The time the charts are cut at: the replay's position while it runs, else none.
    pub(super) fn cut_ms(&self) -> Option<i64> {
        if self.engine.is_active() {
            self.engine.current_ms()
        } else {
            None
        }
    }

    /// Starts the replay at the bar at or before `ms` of `timeline`.
    pub(super) fn start(
        &mut self,
        ms: i64,
        symbol: &str,
        timeline: Vec<i64>,
        source: Option<ReplaySource>,
    ) {
        self.source = source;
        self.end_paper_run();
        self.paper_setup_open = false;
        self.selected_paper_profiles.clear();
        self.engine.start(ms, symbol, timeline);
    }

    /// The moment the replay has reached: when the bar it is on is over, on the market whose
    /// bars it steps through.
    pub(super) fn end_ms(&self) -> Option<i64> {
        let ms = self.cut_ms()?;
        self.source
            .map(|source| source.grid.session_end_ms(source.timeframe, ms))
    }

    /// The newest open time `chart` may show. On the chart the replay steps through that is
    /// [`Self::cut_ms`]; on every other, the bars that are over by [`Self::end_ms`], by the
    /// boundaries the chart's market cuts them on: providers stamp the same day differently, so
    /// even a chart on the same timeframe is not cut by open time.
    pub(super) fn cut_for(&self, chart: &Chart, shared: Timeframe) -> Option<i64> {
        let ms = self.cut_ms()?;
        let grid = chart.grid();
        let cut_as = (chart.timeframe_in(shared), grid);
        match (self.source, self.end_ms()) {
            // The chart stepped through, on the bars it is stepped by.
            (Some(source), _)
                if source.chart_id == Some(chart.id)
                    && (source.timeframe, source.grid) == cut_as =>
            {
                Some(ms)
            }
            (Some(_), Some(end)) => Some(newest_over_by(end, cut_as.0, cut_as.1)),
            _ => Some(ms),
        }
    }

    /// Whether `chart_id` is the chart the replay steps through.
    pub(super) fn steps_through(&self, chart_id: u64) -> bool {
        self.source.and_then(|source| source.chart_id) == Some(chart_id)
    }

    /// Forgets which chart the replay came from: it is gone, or the tab's chart ids were given
    /// out afresh.
    pub(super) fn forget_source_chart(&mut self) {
        if let Some(source) = &mut self.source {
            source.chart_id = None;
        }
    }

    /// Ends picking a start on a chart: back to the replay that was paused, or to the bar.
    pub(super) fn cancel_selection(&mut self) {
        self.engine.cancel_selection();
    }

    /// The date sheet that picks the start is up.
    pub(super) fn is_choosing_date(&self) -> bool {
        self.date_sheet.is_open()
    }

    /// Whether the replay waits for the bars of another market or timeframe.
    pub(super) fn is_rebasing(&self) -> bool {
        self.rebase
    }

    /// A timeframe changed, on `reloaded` alone or (`None`) on every chart. A replay that has a
    /// session and steps through one of them waits for the new bars and then moves onto them
    /// (`tick_replay`); another chart's change leaves it alone.
    pub(super) fn rebase_on_new_bars(&mut self, reloaded: Option<u64>) {
        let steps_through = match (reloaded, self.source.and_then(|source| source.chart_id)) {
            (Some(reloaded), Some(source)) => reloaded == source,
            _ => true,
        };
        self.rebase |= steps_through && self.engine.session.is_some();
    }

    #[cfg(test)]
    pub(super) fn engine_mut(&mut self) -> &mut ReplayEngine {
        &mut self.engine
    }
}

impl ChartWorkspace {
    /// The timeframe of the bars the replay steps through; the tab's while none runs.
    pub fn replay_timeframe(&self) -> Timeframe {
        match self.replay.source {
            Some(source) if self.replay.engine.session.is_some() => source.timeframe,
            _ => self.timeframe(),
        }
    }

    fn replay_source(&self, chart_id: Option<u64>) -> Option<ReplaySource> {
        let chart = self
            .charts
            .iter()
            .find(|chart| Some(chart.id) == chart_id)?;
        Some(ReplaySource {
            chart_id: Some(chart.id),
            timeframe: chart.timeframe_in(self.shared_timeframe),
            grid: chart.grid(),
        })
    }

    /// Tells a chart's card where the replay stands: the newest bar it may show, and the moment
    /// compared markets are cut at.
    pub(super) fn apply_replay_cut(&mut self, index: usize) {
        let chart = &mut self.charts[index];
        let cut = self.replay.cut_for(chart, self.shared_timeframe);
        chart.chart.set_series_cutoff(cut);
        chart.chart.set_replay_end(self.replay.end_ms());
        let gap = chart.replay_gap(chart.timeframe_in(self.shared_timeframe), cut);
        chart.chart.set_replay_gap(gap);
    }

    pub(super) fn start_replay_on(
        &mut self,
        chart_id: Option<u64>,
        ms: i64,
        symbol: &str,
        timeline: Vec<i64>,
    ) {
        let source = self.replay_source(chart_id);
        self.replay.start(ms, symbol, timeline, source);
    }

    pub fn replay_view(&self) -> ReplayView {
        self.replay.engine.view(self.replay.rebase)
    }

    /// Runs a command of the replay clock for an agent, through the engine the replay bar drives.
    pub fn replay_command(&mut self, command: ReplayCommand) -> Result<ReplayView, ReplayError> {
        let view = self.run_replay_command(command);
        // The tab may not be on screen, and a snapshot of it reads what its cards were told.
        for index in 0..self.charts.len() {
            self.apply_replay_cut(index);
        }
        view
    }

    fn run_replay_command(&mut self, command: ReplayCommand) -> Result<ReplayView, ReplayError> {
        if let ReplayCommand::Start { chart_id, at } = command {
            let mut previous_focus = None;
            if let Some(chart_id) = chart_id {
                if !self
                    .charts
                    .iter()
                    .any(|chart| chart.id == chart_id && chart.is_market())
                {
                    return Err(ReplayError::NoSuchChart);
                }
                previous_focus = Some(self.focused);
                self.focus_chart(chart_id);
            }
            let (symbol, timeline) = self.focused_chart_data();
            let Some(first) = timeline.first().copied() else {
                // A refused start leaves the user's chart where it was.
                if let Some(previous) = previous_focus {
                    self.focused = previous;
                }
                return Err(ReplayError::NoCandles);
            };
            let requested = match at {
                ReplayStart::First => first,
                ReplayStart::At(time) => time,
            };
            self.start_replay_on(self.resolved_focused_id(), requested, &symbol, timeline);
            self.replay.rebase = false;
            self.replay.last_step = Instant::now();
            return Ok(self.replay_view());
        }
        let clock = match command {
            ReplayCommand::Start { .. } => unreachable!("handled above"),
            ReplayCommand::Play => ClockCommand::Play,
            ReplayCommand::Pause => ClockCommand::Pause,
            ReplayCommand::StepForward(steps) => ClockCommand::StepForward(steps),
            ReplayCommand::StepBack(steps) => ClockCommand::StepBack(steps),
            ReplayCommand::Restart => ClockCommand::Restart,
            ReplayCommand::Seek(time) => ClockCommand::Seek(time),
            ReplayCommand::SetSpeed(speed) => ClockCommand::SetSpeed(speed),
            ReplayCommand::Stop => ClockCommand::Stop,
        };
        if matches!(
            clock,
            ClockCommand::StepBack(_)
                | ClockCommand::Restart
                | ClockCommand::Seek(_)
                | ClockCommand::Stop
        ) {
            self.replay.end_paper_run();
        }
        if !self.replay.engine.apply(clock) {
            return Err(ReplayError::NotRunning);
        }
        if clock == ClockCommand::Play {
            self.replay.last_step = Instant::now();
        }
        Ok(self.replay_view())
    }

    /// Timeline the replay bar builds from the focused chart's candle opens.
    pub(super) fn replay_timeline(&self) -> Vec<i64> {
        self.resolved_focused_id()
            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
            .map(|chart| chart.candles.iter().map(|kline| kline.open_time).collect())
            .unwrap_or_default()
    }

    pub(super) fn toggle_replay(&mut self) {
        if self.replay.engine.is_bar_visible() {
            self.replay.end_paper_run();
            self.replay.engine.stop();
        } else {
            self.replay.engine.open();
        }
    }

    pub(super) fn replay_bar_visible(&self) -> bool {
        self.replay.engine.is_bar_visible()
    }

    pub(super) fn toggle_replay_playback_from_keyboard(&mut self) {
        match self.replay.engine.status {
            ReplayStatus::Playing => self.replay.engine.pause(),
            ReplayStatus::Completed => {
                self.replay.engine.restart();
                self.replay.engine.play();
            }
            ReplayStatus::Paused => self.replay.engine.play(),
            ReplayStatus::Inactive | ReplayStatus::Ready | ReplayStatus::SelectingStart => {}
        }
        self.replay.last_step = Instant::now();
    }

    /// After a timeframe change: once the chart the replay steps through has its new bars, back
    /// to the moment the replay had reached, the replay moves onto them: to the last that was
    /// over by then (candles cut at the old timeframe's cursor would otherwise hide a chart
    /// whose bars begin later, and the old open time can be a moment already past or still to
    /// come on bars of another length). A source chart that is gone is replaced by the focused
    /// one.
    fn finish_replay_rebase(&mut self) {
        let source = self.replay.source;
        let chart = source
            .and_then(|source| source.chart_id)
            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
            .or_else(|| self.focused_market_chart())
            .or_else(|| self.charts.iter().find(|chart| chart.is_market()));
        let Some(chart) = chart else {
            self.replay.rebase = false;
            return;
        };
        if chart.loading {
            return;
        }
        let chart_id = chart.id;
        let timeframe = chart.timeframe_in(self.shared_timeframe);
        // When the bar the replay is on is over, as it was cut.
        let over = self
            .replay
            .engine
            .session
            .as_ref()
            .map(|session| session.current_ms)
            .zip(source)
            .map(|(ms, source)| source.grid.session_end_ms(source.timeframe, ms));
        let target = over.map(|over| newest_over_by(over, timeframe, chart.grid()));
        // A reload brings the newest candles only: wait for the older ones to reach the moment,
        // or the replay would be carried forward to where they begin.
        if chart.replay_gap(timeframe, target) == Some(ReplayGap::Loading) {
            return;
        }
        let symbol = chart.symbol.clone();
        let timeline: Vec<i64> = chart.candles.iter().map(|kline| kline.open_time).collect();
        self.replay.rebase = false;
        self.replay.source = self.replay_source(Some(chart_id));
        if timeline.is_empty() {
            self.replay.engine.stop();
            self.say(
                tr!(
                    "Replay stopped: no {timeframe} history to replay.",
                    timeframe = timeframe.label()
                ),
                true,
            );
            return;
        }
        let covered = match target {
            Some(target) => self.replay.engine.rebase_at(timeline, target),
            None => self.replay.engine.rebase(timeline),
        };
        if let Some(session) = &mut self.replay.engine.session {
            session.symbol = symbol;
        }
        if !covered {
            self.say(
                tr!(
                    "{timeframe} history starts after the replay position, so the replay moved to its first bar.",
                    timeframe = timeframe.label()
                ),
                false,
            );
        }
        self.replay.last_step = Instant::now();
    }

    /// Moves a replay that waits for new bars onto them, once they are here.
    pub(super) fn settle_replay(&mut self) {
        if self.replay.rebase {
            if self.replay.engine.session.is_none() {
                self.replay.rebase = false;
            } else {
                self.finish_replay_rebase();
            }
        }
    }

    pub(super) fn tick_replay(&mut self) {
        self.settle_replay();
        if self.replay.rebase || self.replay.engine.status != ReplayStatus::Playing {
            return;
        }
        let delay = self
            .replay
            .engine
            .session
            .as_ref()
            .map_or(1_000, |session| session.speed.delay_ms());
        if self.replay.last_step.elapsed() >= Duration::from_millis(delay) {
            self.replay.last_step = Instant::now();
            self.replay.engine.step_forward();
        }
    }

    /// The grid of the bars the replay bar names, when they are days or longer: those the replay
    /// steps through, whichever chart has the focus.
    fn replay_daily(&self) -> Option<Grid> {
        match self.replay.source {
            Some(source) if self.replay.engine.session.is_some() => {
                (!source.timeframe.is_intraday()).then_some(source.grid)
            }
            _ => self.focused_daily(),
        }
    }

    /// The focused chart's grid when its bars are days or longer, for a replay started on it.
    fn focused_daily(&self) -> Option<Grid> {
        let id = self.resolved_focused_id()?;
        let chart = self.charts.iter().find(|chart| chart.id == id)?;
        (!chart.timeframe_in(self.shared_timeframe).is_intraday()).then(|| chart.grid())
    }

    pub(super) fn focused_chart_data(&self) -> (String, Vec<i64>) {
        self.resolved_focused_id()
            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
            .map(|chart| {
                (
                    chart.symbol.clone(),
                    chart.candles.iter().map(|kline| kline.open_time).collect(),
                )
            })
            .unwrap_or_default()
    }

    fn start_replay_first(&mut self) {
        let (symbol, timeline) = self.focused_chart_data();
        if let Some(first) = timeline.first().copied() {
            self.start_replay_on(self.resolved_focused_id(), first, &symbol, timeline);
        }
    }

    fn start_replay_random(&mut self) {
        let (symbol, timeline) = self.focused_chart_data();
        if timeline.is_empty() {
            return;
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as usize)
            .unwrap_or(0);
        // Leave the final fifth available to play through, as the Swift replay picker does.
        let eligible = ((timeline.len() as f64) * 0.8).ceil().max(1.0) as usize;
        let index = nanos % eligible;
        let picked = timeline[index];
        self.start_replay_on(self.resolved_focused_id(), picked, &symbol, timeline);
    }

    /// The date sheet over the window, while it is open; a chosen date starts the replay there.
    pub(super) fn show_replay_date_sheet(&mut self, ctx: &egui::Context) {
        if !self.replay.date_sheet.is_open() {
            return;
        }
        let timeline = self.replay_timeline();
        if let Some(date_sheet::ReplayDateSheetResult::Start(ms)) =
            date_sheet::show(ctx, &mut self.replay.date_sheet, &timeline)
        {
            let (symbol, timeline) = self.focused_chart_data();
            self.start_replay_on(self.resolved_focused_id(), ms, &symbol, timeline);
        }
    }

    pub(super) fn show_replay_bar(
        &mut self,
        ui: &mut egui::Ui,
        paper: &std::sync::Arc<std::sync::Mutex<PaperHost>>,
    ) {
        let available = [ReplayInterval::Automatic, ReplayInterval::ChartBar];
        let input = ReplayBarInput {
            daily: self.replay_daily(),
            engine: &self.replay.engine,
            is_preparing: self.replay.rebase,
            notice: None,
            resolved_interval: None,
            available_intervals: &available,
            paper_enabled: self.replay.paper_run_id.is_some()
                || self.replay.challenge_replay_active(),
        };
        let actions = bar::show(ui, &input);
        self.apply_replay_actions(actions, paper);
        self.process_replay_paper(paper);
        self.show_replay_paper_setup(ui.ctx(), paper);
    }

    fn show_replay_paper_setup(
        &mut self,
        ctx: &egui::Context,
        paper: &std::sync::Arc<std::sync::Mutex<PaperHost>>,
    ) {
        if !self.replay.paper_setup_open {
            return;
        }
        let active_challenges = self
            .challenge_host
            .as_ref()
            .map(|challenges| {
                lock(challenges)
                    .attempts()
                    .iter()
                    .filter(|attempt| {
                        attempt.status == crate::model::challenge::ChallengeStatus::Active
                    })
                    .map(|attempt| (attempt.id, attempt.name.clone(), attempt.paper_account_id))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut host = lock(paper);
        let active_challenges: Vec<_> = active_challenges
            .into_iter()
            .filter(|(_, _, account)| {
                host.snapshot()
                    .accounts
                    .iter()
                    .any(|row| row.id == *account)
            })
            .collect();
        if self.replay.challenge_attempt_id.is_some_and(|id| {
            !active_challenges
                .iter()
                .any(|(attempt, _, _)| *attempt == id)
        }) {
            self.replay.challenge_attempt_id = None;
        }
        let profiles = host
            .replay_paper()
            .map(|replay| replay.state().profiles.clone())
            .unwrap_or_default();
        let profiles: Vec<_> = profiles
            .into_iter()
            .filter(|profile| profile.strategy == ReplayStrategyIdentity::manual())
            .collect();
        let mut start = false;
        let mut close = false;
        egui::Area::new(egui::Id::unique(("replay_paper_setup", self.id)))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(40.0, 70.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(crate::ui::theme::chrome())
                    .stroke(egui::Stroke::new(1.0, crate::ui::theme::separator()))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.heading(tr!("Enable paper"));
                        ui.label(tr!("Trade on a challenge account"));
                        let mut challenge_labels =
                            vec![tr!("Replay-only paper account").to_owned()];
                        challenge_labels
                            .extend(active_challenges.iter().map(|(_, name, _)| name.clone()));
                        let selected_challenge = self
                            .replay
                            .challenge_attempt_id
                            .and_then(|id| {
                                active_challenges
                                    .iter()
                                    .position(|(attempt, _, _)| *attempt == id)
                            })
                            .map_or(0, |index| index + 1);
                        if let Some(selected) = crate::ui::kit::menu_picker(
                            ui,
                            280.0,
                            &challenge_labels,
                            selected_challenge,
                            true,
                        ) {
                            self.replay.challenge_attempt_id =
                                (selected > 0).then(|| active_challenges[selected - 1].0);
                        }
                        if self.replay.challenge_attempt_id.is_some() {
                            ui.label(tr!(
                                "Replay trades will be recorded in this challenge's Paper account."
                            ));
                        } else {
                            ui.label(tr!("Registered profiles for future runs"));
                            for profile in &profiles {
                                let mut selected =
                                    self.replay.selected_paper_profiles.contains(&profile.id);
                                if ui
                                    .checkbox(
                                        &mut selected,
                                        format!(
                                            "{} · {:.2} {}",
                                            profile.name,
                                            profile.starting_balance,
                                            profile.base_currency.code()
                                        ),
                                    )
                                    .changed()
                                {
                                    if selected {
                                        self.replay.selected_paper_profiles.push(profile.id);
                                    } else {
                                        self.replay
                                            .selected_paper_profiles
                                            .retain(|id| *id != profile.id);
                                    }
                                }
                            }
                            egui::CollapsingHeader::new(tr!("Replay run and profile settings"))
                                .id_salt(("replay_setup_profile_settings", self.id))
                                .show(ui, |ui| {
                                    egui::ScrollArea::vertical()
                                        .max_height(240.0)
                                        .show(ui, |ui| {
                                            self.show_replay_profile_settings(ui, &mut host)
                                        });
                                });
                        }
                        ui.horizontal(|ui| {
                            start = ui.button(tr!("Enable paper")).clicked();
                            close = ui.button(tr!("Cancel")).clicked();
                        });
                    });
            });
        if let Ok(replay) = host.replay_paper() {
            self.replay.selected_paper_profiles.retain(|id| {
                replay
                    .state()
                    .profiles
                    .iter()
                    .any(|profile| profile.id == *id)
            });
        }
        drop(host);
        if close {
            self.replay.paper_setup_open = false;
        }
        if start {
            let challenge_account = self.replay.challenge_attempt_id.and_then(|attempt_id| {
                self.challenge_host.as_ref().and_then(|challenges| {
                    lock(challenges)
                        .attempts()
                        .iter()
                        .find(|attempt| {
                            attempt.id == attempt_id
                                && attempt.status
                                    == crate::model::challenge::ChallengeStatus::Active
                        })
                        .map(|attempt| attempt.paper_account_id)
                })
            });
            let challenge_mark = self.replay.engine.current_ms().and_then(|current_ms| {
                let chart = self
                    .replay
                    .source
                    .and_then(|source| source.chart_id)
                    .and_then(|id| self.charts.iter().find(|chart| chart.id == id))?;
                let candle = chart
                    .candles
                    .iter()
                    .find(|candle| candle.open_time == current_ms)?;
                Some((chart.venue_symbol(), candle.clone()))
            });
            let mut host = lock(paper);
            let enabled = if self.replay.challenge_attempt_id.is_some() {
                let account_id = challenge_account;
                account_id
                    .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)
                    .and_then(|account_id| {
                        if host.has_challenge_replay() {
                            return Err(crate::host::paper::replay::ReplayPaperError::RunNotFound);
                        }
                        host.select_account(account_id).map_err(|_| {
                            crate::host::paper::replay::ReplayPaperError::RunNotFound
                        })?;
                        let (symbol, candle) = challenge_mark
                            .as_ref()
                            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
                        let chart = self
                            .replay
                            .source
                            .and_then(|source| source.chart_id)
                            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
                            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
                        let attempt_id = self
                            .replay
                            .challenge_attempt_id
                            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
                        let run_id = host.replay_paper_mut()?.start_challenge_run(
                            chart.venue_symbol(),
                            chart.timeframe_in(self.shared_timeframe),
                            candle,
                            attempt_id,
                        )?;
                        let owner = host
                            .replay_paper_mut()?
                            .attach(run_id)
                            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
                        if host
                            .claim_challenge_replay(&owner, account_id, symbol, Some(candle.close))
                            .is_err()
                        {
                            let _ = host.replay_paper_mut()?.delete_run(run_id);
                            return Err(crate::host::paper::replay::ReplayPaperError::RunNotFound);
                        }
                        self.replay.challenge_replay_run_id = Some(run_id);
                        self.replay.paper_run_owner = Some(owner);
                        Ok(())
                    })
            } else {
                self.enable_replay_paper(&mut host, &self.replay.selected_paper_profiles.clone())
                    .map(|_| ())
            };
            if enabled.is_ok() {
                if self.replay.challenge_attempt_id.is_some() {
                    self.replay.challenge_replay_started = true;
                    self.replay.challenge_processed_through_ms =
                        self.replay.challenge_replay_run_id.and_then(|run_id| {
                            host.replay_paper()
                                .ok()?
                                .state()
                                .runs
                                .iter()
                                .find(|run| run.context.id == run_id)?
                                .checkpoint
                                .processed_through_ms
                        });
                }
                self.replay.paper_setup_open = false;
            } else {
                self.say(
                    tr!("Could not enable replay paper trading.").to_owned(),
                    true,
                );
            }
        }
    }

    pub(super) fn process_replay_paper(
        &mut self,
        paper: &std::sync::Arc<std::sync::Mutex<PaperHost>>,
    ) {
        let Some(run_id) = self.replay.paper_run_id else {
            if !self.replay.challenge_replay_active() {
                return;
            }
            // Challenge-linked replay uses the ordinary Paper account and is processed below.
            let Some(session) = self.replay.engine.session.as_ref() else {
                return;
            };
            let Some(chart) = self
                .replay
                .source
                .and_then(|source| source.chart_id)
                .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
            else {
                return;
            };
            let through = session.current_ms;
            let attempt_id = self.replay.challenge_attempt_id.unwrap();
            let Some(challenges) = self.challenge_host.clone() else {
                self.replay.end_paper_run();
                return;
            };
            // Keep the shared lock order (challenge host, then Paper host) while the Paper host
            // reports each OHLC observation back to the challenge evaluator.
            let mut challenge_host = lock(&challenges);
            let Some(attempt) = challenge_host
                .attempts()
                .iter()
                .find(|attempt| attempt.id == attempt_id)
                .cloned()
            else {
                self.replay.end_paper_run();
                self.say(
                    tr!("The selected challenge is no longer active.").to_owned(),
                    true,
                );
                return;
            };
            let mut host = lock(paper);
            let challenge_run_id = self.replay.challenge_replay_run_id;
            let checkpoint = challenge_run_id
                .and_then(|run_id| {
                    host.replay_paper()
                        .ok()?
                        .state()
                        .runs
                        .iter()
                        .find(|run| {
                            run.context.id == run_id
                                && run.context.challenge_attempt_id == Some(attempt_id)
                        })?
                        .checkpoint
                        .processed_through_ms
                })
                .or(self.replay.challenge_processed_through_ms);
            let Some(owner) = self.replay.paper_run_owner.as_ref() else {
                return;
            };
            let mark = chart
                .candles
                .iter()
                .find(|candle| candle.open_time == checkpoint.unwrap_or(through))
                .map(|bar| bar.close);
            if mark.is_none() && !host.has_challenge_replay() {
                return;
            }
            if host
                .claim_challenge_replay(
                    owner,
                    attempt.paper_account_id,
                    &chart.venue_symbol(),
                    mark,
                )
                .is_err()
                || (host.snapshot().selected_account_id != Some(attempt.paper_account_id)
                    && host.select_account(attempt.paper_account_id).is_err())
            {
                self.replay.end_paper_run();
                self.say(tr!("Challenge replay processing stopped.").to_owned(), true);
                return;
            }
            for candle in chart.candles.iter().filter(|candle| {
                candle.open_time <= through
                    && checkpoint.is_none_or(|value| candle.open_time > value)
            }) {
                if host
                    .process_replay_bar(
                        attempt.paper_account_id,
                        &chart.venue_symbol(),
                        candle,
                        |paper, timestamp| {
                            challenge_host
                                .observe_paper(paper, timestamp)
                                .map_err(|error| {
                                    crate::host::paper::PaperHostError::Load(error.to_string())
                                })
                        },
                    )
                    .is_err()
                {
                    self.replay.end_paper_run();
                    self.say(tr!("Challenge replay processing stopped.").to_owned(), true);
                    return;
                }
                if let Some(run_id) = challenge_run_id
                    && host
                        .replay_paper_mut()
                        .and_then(|replay| {
                            replay.checkpoint_challenge_run(run_id, attempt_id, candle.open_time)
                        })
                        .is_err()
                {
                    self.replay.end_paper_run();
                    self.say(tr!("Challenge replay processing stopped.").to_owned(), true);
                    return;
                }
                self.replay.challenge_processed_through_ms = Some(candle.open_time);
            }
            return;
        };
        let Some(session) = self.replay.engine.session.as_ref() else {
            self.replay.end_paper_run();
            return;
        };
        let Some(chart) = self
            .replay
            .source
            .and_then(|source| source.chart_id)
            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
        else {
            self.replay.end_paper_run();
            return;
        };
        let through = session.current_ms;
        let mut host = lock(paper);
        let Ok(replay) = host.replay_paper_mut() else {
            self.replay.end_paper_run();
            return;
        };
        let Some(run) = replay
            .state()
            .runs
            .iter()
            .find(|run| run.context.id == run_id)
        else {
            self.replay.end_paper_run();
            return;
        };
        if chart.source != run.context.source
            || chart.venue_symbol().as_str() != run.context.symbol
            || chart.shown_session != run.context.session
            || chart.timeframe_in(self.shared_timeframe) != run.context.timeframe
        {
            self.replay.end_paper_run();
            return;
        }
        let checkpoint = run.checkpoint.processed_through_ms;
        if checkpoint.is_some_and(|processed| through < processed) {
            // Seeking behind the durable execution cursor ends this run. Its ledger stays
            // available for review; executing again requires an explicit new run.
            self.replay.end_paper_run();
            return;
        }
        // Match the replay timeline: only candles present in the chart can drive execution.
        for candle in chart.candles.iter().filter(|candle| {
            candle.open_time <= through
                && checkpoint.is_none_or(|processed| candle.open_time > processed)
        }) {
            if replay.process_bar(run_id, candle).is_err() {
                self.replay.end_paper_run();
                self.say(tr!("Replay paper processing stopped.").to_owned(), true);
                return;
            }
        }
    }

    fn apply_replay_actions(
        &mut self,
        actions: Vec<ReplayBarAction>,
        paper: &std::sync::Arc<std::sync::Mutex<PaperHost>>,
    ) {
        for action in actions {
            match action {
                ReplayBarAction::SelectOnChart => {
                    self.replay.end_paper_run();
                    self.replay.engine.begin_selecting();
                }
                ReplayBarAction::CancelSelection => self.replay.engine.cancel_selection(),
                ReplayBarAction::ReturnToLive => {
                    self.replay.engine.stop();
                    self.replay.end_paper_run();
                }
                ReplayBarAction::ChangeStart => {
                    self.replay.end_paper_run();
                    self.replay.engine.begin_selecting();
                }
                ReplayBarAction::Restart => {
                    self.replay.end_paper_run();
                    self.replay.engine.restart();
                }
                ReplayBarAction::StepBack => {
                    self.replay.end_paper_run();
                    self.replay.engine.step_backward();
                }
                ReplayBarAction::StepForward => {
                    self.replay.engine.step_forward();
                }
                ReplayBarAction::TogglePlayback => {
                    if self.replay.engine.status == ReplayStatus::Playing {
                        self.replay.engine.pause();
                    } else {
                        self.replay.engine.play();
                    }
                }
                ReplayBarAction::Seek(fraction) => {
                    self.replay.end_paper_run();
                    self.replay.engine.seek(fraction);
                }
                ReplayBarAction::SetSpeed(speed) => self.replay.engine.set_speed(speed),
                ReplayBarAction::SetInterval(interval) => self.replay.engine.set_interval(interval),
                ReplayBarAction::FirstBar => {
                    self.replay.end_paper_run();
                    self.start_replay_first();
                }
                ReplayBarAction::RandomBar => {
                    self.replay.end_paper_run();
                    self.start_replay_random();
                }
                ReplayBarAction::ChooseDate => {
                    self.replay.end_paper_run();
                    let timeline = self.replay_timeline();
                    let daily = self.focused_daily();
                    self.replay.date_sheet.open(&timeline, daily);
                }
                ReplayBarAction::DismissNotice => {}
                ReplayBarAction::ToggleScenarios => {
                    self.replay.scenarios.visible = !self.replay.scenarios.visible;
                }
                ReplayBarAction::TogglePaperTrading => {
                    if self.replay.paper_run_id.is_some()
                        || self.replay.challenge_attempt_id.is_some()
                    {
                        self.replay.end_paper_run();
                    } else {
                        let mut host = lock(paper);
                        if let Ok(replay) = host.replay_paper_mut() {
                            if replay.state().profiles.is_empty() {
                                if let Err(error) = replay.register_profile(
                                    ReplayStrategyIdentity::manual(),
                                    tr!("Replay-only paper account").to_owned(),
                                    crate::model::paper::PaperCurrency::Usd,
                                    100_000.0,
                                    PaperAccountSettings::default(),
                                ) {
                                    self.say(
                                        tr!("Could not enable replay paper trading.").to_owned(),
                                        true,
                                    );
                                    let _ = error;
                                    continue;
                                }
                            }
                            self.replay.selected_paper_profiles.clear();
                            self.replay.paper_setup_open = true;
                        } else {
                            self.say(
                                tr!("Could not enable replay paper trading.").to_owned(),
                                true,
                            );
                        }
                    }
                }
            }
        }
    }

    fn enable_replay_paper(
        &mut self,
        host: &mut PaperHost,
        selected: &[ReplayPaperProfileId],
    ) -> Result<(), crate::host::paper::replay::ReplayPaperError> {
        let session = self
            .replay
            .engine
            .session
            .as_ref()
            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
        let source = self
            .replay
            .source
            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
        let chart = source
            .chart_id
            .and_then(|id| self.charts.iter().find(|chart| chart.id == id))
            .ok_or(crate::host::paper::replay::ReplayPaperError::RunNotFound)?;
        if !Self::supports_paper_trading(chart.source) {
            return Err(crate::host::paper::replay::ReplayPaperError::WrongInstrument);
        }
        let candle = chart
            .candles
            .iter()
            .find(|candle| candle.open_time == session.current_ms)
            .ok_or(crate::host::paper::replay::ReplayPaperError::InvalidCandle)?;
        let strategy = ReplayStrategyIdentity::manual();
        let replay = host.replay_paper_mut()?;
        let id = replay.start_run(
            chart.venue_symbol(),
            source.timeframe,
            candle,
            strategy,
            selected,
        )?;
        self.replay.paper_run_owner = replay.attach(id);
        self.replay.paper_run_id = Some(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReplaySpeed;
    use crate::workspace::test_support::{candle, empty_workspace};
    use degenview_market_core::{DataSource, InstrumentId};

    fn rig() -> (ChartWorkspace, u64) {
        let ctx = egui::Context::default();
        let mut workspace = empty_workspace(9);
        let chart_id = workspace
            .add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx)
            .chart_id;
        workspace
            .charts
            .iter_mut()
            .find(|chart| chart.id == chart_id)
            .unwrap()
            .candles = (0..10)
            .map(|n| candle(1_000 + n * 100, 100.0 + n as f64))
            .collect();
        (workspace, chart_id)
    }

    #[test]
    fn reopening_a_saved_scenario_resumes_its_existing_ledger_at_the_checkpoint() {
        use crate::model::paper::{
            PaperInstrument, PaperOrderRequest, PaperOrderSide, PaperOrderType, PaperTimeInForce,
        };

        let (mut workspace, chart_id) = rig();
        let ctx = egui::Context::default();
        let timeframe = Timeframe::MINUTE_1;
        workspace.apply_timeframe(timeframe, &ctx);
        let candles = vec![
            candle(60_000, 100.0),
            candle(120_000, 101.0),
            candle(300_000, 110.0),
        ];
        workspace
            .charts
            .iter_mut()
            .find(|chart| chart.id == chart_id)
            .unwrap()
            .candles = candles.clone();

        let mut host = PaperHost::load(workspace.store.clone());
        let replay = host.replay_paper_mut().unwrap();
        let strategy = ReplayStrategyIdentity::manual();
        let profile = replay
            .register_profile(
                strategy.clone(),
                "Scenario".to_owned(),
                crate::model::paper::PaperCurrency::Usd,
                1_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        let id = replay
            .start_run(
                degenview_market_core::VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
                timeframe,
                &candles[0],
                strategy,
                &[profile],
            )
            .unwrap();
        replay.process_bar(id, &candles[1]).unwrap();
        drop(host);

        let paper = std::sync::Arc::new(std::sync::Mutex::new(PaperHost::load(
            workspace.store.clone(),
        )));
        workspace.queue_replay_resume(id, &lock(&paper), &ctx);
        workspace.poll_replay_resume(&paper);
        assert_eq!(workspace.replay.engine.current_ms(), Some(120_000));
        assert_eq!(workspace.replay.status(), ReplayStatus::Paused);
        assert_eq!(workspace.replay.paper_run_id(), Some(id));
        {
            let mut host = lock(&paper);
            let replay = host.replay_paper_mut().unwrap();
            assert!(replay.attach(id).is_none());
            replay
                .submit(
                    id,
                    profile,
                    PaperOrderRequest {
                        account_id: 0,
                        instrument: PaperInstrument::chart(
                            "BTCUSDT",
                            "BTCUSDT",
                            DataSource::Binance,
                        ),
                        side: PaperOrderSide::Buy,
                        kind: PaperOrderType::Market,
                        quantity: 1.0,
                        limit_price: None,
                        stop_price: None,
                        time_in_force: PaperTimeInForce::GoodTilCanceled,
                        take_profit: None,
                        stop_loss: None,
                    },
                )
                .unwrap();
            assert!(replay.state().runs[0].ledgers[0].snapshot.fills.is_empty());
        }
        workspace.replay.engine.play();
        workspace.replay.last_step = Instant::now() - Duration::from_secs(2);
        workspace.tick_replay();
        workspace.process_replay_paper(&paper);
        assert_eq!(workspace.replay.engine.current_ms(), Some(300_000));
        assert_eq!(workspace.replay.status(), ReplayStatus::Playing);
        assert_eq!(workspace.replay.paper_run_id(), Some(id));
        let host = lock(&paper);
        let runs = &host.replay_paper().unwrap().state().runs;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].context.id, id);
        assert_eq!(runs[0].checkpoint.processed_through_ms, Some(300_000));
        let fills = &runs[0].ledgers[0].snapshot.fills;
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].price, candles[2].open);
        assert_eq!(fills[0].timestamp, candles[2].open_time);
    }

    #[test]
    fn replay_setup_clears_a_challenge_choice_whose_account_is_gone() {
        let (mut workspace, _) = rig();
        let mut paper = PaperHost::load(workspace.store.clone());
        let mut challenges = crate::host::challenge::ChallengeHost::load(workspace.store.clone());
        let id = challenges
            .start(
                &mut paper,
                crate::model::challenge::verified_presets().remove(0),
                "Unavailable account".to_owned(),
                crate::clock::now_ms(),
            )
            .unwrap();
        let account = challenges.attempts()[0].paper_account_id;
        // A record from an older build or another writer can still refer to a missing account.
        let mut engine =
            crate::model::paper::engine::PaperTradingEngine::new(paper.snapshot().clone());
        engine.delete_account(account).unwrap();
        lock(&workspace.store)
            .save_paper_trading(engine.snapshot())
            .unwrap();
        paper.reload();

        workspace.challenge_host = Some(std::sync::Arc::new(std::sync::Mutex::new(challenges)));
        workspace.replay.challenge_attempt_id = Some(id);
        workspace.replay.paper_setup_open = true;
        let paper = std::sync::Arc::new(std::sync::Mutex::new(paper));
        let mut screen = crate::ui::render_tests::Screen::new(egui::vec2(800.0, 600.0));
        screen.run(Vec::new(), |ui| {
            workspace.show_replay_paper_setup(ui.ctx(), &paper)
        });
        assert_eq!(workspace.replay.challenge_attempt_id, None);
        assert!(workspace.replay.paper_setup_open);
    }

    #[test]
    fn reopening_a_saved_challenge_replay_restores_its_challenge_account_and_checkpoint() {
        let (mut workspace, _chart_id) = rig();
        let ctx = egui::Context::default();
        workspace.apply_timeframe(Timeframe::MINUTE_1, &ctx);
        workspace
            .charts
            .iter_mut()
            .find(|chart| chart.is_market())
            .unwrap()
            .candles = (0..10)
            .map(|n| candle(1_000 + n * 100, 100.0 + n as f64))
            .collect();
        let store = workspace.store.clone();
        let mut paper = PaperHost::load(store.clone());
        let mut challenges = crate::host::challenge::ChallengeHost::load(store.clone());
        let attempt_id = challenges
            .start(
                &mut paper,
                crate::model::challenge::verified_presets().remove(0),
                "Resume challenge".to_owned(),
                1_000,
            )
            .unwrap();
        workspace.challenge_host = Some(std::sync::Arc::new(std::sync::Mutex::new(challenges)));
        let run_id = paper
            .replay_paper_mut()
            .unwrap()
            .start_challenge_run(
                degenview_market_core::VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
                Timeframe::MINUTE_1,
                &candle(1_000, 100.0),
                attempt_id,
            )
            .unwrap();
        paper
            .replay_paper_mut()
            .unwrap()
            .checkpoint_challenge_run(run_id, attempt_id, 1_200)
            .unwrap();
        drop(paper);

        let paper = std::sync::Arc::new(std::sync::Mutex::new(PaperHost::load(store)));
        workspace.queue_replay_resume(run_id, &lock(&paper), &ctx);
        workspace.poll_replay_resume(&paper);

        assert_eq!(workspace.replay.challenge_attempt_id, Some(attempt_id));
        assert_eq!(workspace.replay.challenge_replay_run_id, Some(run_id));
        assert!(workspace.replay.challenge_replay_active());
        assert_eq!(workspace.replay.engine.current_ms(), Some(1_200));
        assert!(workspace.replay.engine.step_forward());
        workspace.process_replay_paper(&paper);
        assert_eq!(
            lock(&paper).replay_paper().unwrap().state().runs[0]
                .checkpoint
                .processed_through_ms,
            Some(1_300)
        );
    }

    #[test]
    fn challenge_replay_saves_bracket_changes_from_the_chart_without_opening_the_editor() {
        use crate::model::paper::{
            PaperOrderRequest, PaperOrderRole, PaperOrderSide, PaperOrderType, PaperTimeInForce,
        };

        let (mut workspace, chart_id) = rig();
        let store = workspace.store.clone();
        let mut paper = PaperHost::load(store.clone());
        let mut challenges = crate::host::challenge::ChallengeHost::load(store);
        let attempt_id = challenges
            .start(
                &mut paper,
                crate::model::challenge::verified_presets().remove(0),
                "Bracket challenge".to_owned(),
                1_000,
            )
            .unwrap();
        let account_id = challenges.attempts()[0].paper_account_id;
        workspace.challenge_host = Some(std::sync::Arc::new(std::sync::Mutex::new(challenges)));
        workspace
            .replay
            .start(1_000, "BTCUSDT", vec![1_000, 1_100], None);
        workspace.replay.challenge_attempt_id = Some(attempt_id);
        workspace.replay.challenge_replay_started = true;
        workspace.trade.open_panel();

        let instrument =
            crate::model::paper::PaperInstrument::chart("BTCUSDT", "BTCUSDT", DataSource::Binance);
        paper.select_account(account_id).unwrap();
        paper
            .process_quote(crate::model::paper::PaperQuote {
                instrument_key: instrument.key.clone(),
                bid: Some(99.5),
                ask: Some(100.5),
                last: Some(100.0),
                timestamp: crate::clock::now_ms(),
                is_market_open: true,
            })
            .unwrap();
        paper
            .submit(PaperOrderRequest {
                account_id,
                instrument: instrument.clone(),
                side: PaperOrderSide::Buy,
                kind: PaperOrderType::Market,
                quantity: 1.0,
                limit_price: None,
                stop_price: None,
                time_in_force: PaperTimeInForce::GoodTilCanceled,
                take_profit: Some(120.0),
                stop_loss: Some(80.0),
            })
            .unwrap();

        workspace.configure_paper_cards(&paper);
        let bracket = paper.snapshot().working_brackets(account_id).remove(0);
        let edit = bracket.edit(Some(121.0), Some(79.0)).unwrap();
        workspace.charts[0].chart.paper.bracket_proposal = Some(edit.clone());
        workspace
            .apply_paper_bracket_leg(
                &mut paper,
                chart_id,
                edit.clone(),
                PaperOrderRole::TakeProfit,
            )
            .unwrap();

        assert!(
            workspace
                .apply_paper_bracket_leg(&mut paper, chart_id, edit, PaperOrderRole::StopLoss)
                .is_err(),
            "the old proposal must still be rejected after the take profit changes"
        );
        workspace.configure_paper_cards(&paper);
        let remaining = workspace.charts[0]
            .chart
            .paper
            .bracket_proposal
            .clone()
            .unwrap();
        workspace
            .apply_paper_bracket_leg(&mut paper, chart_id, remaining, PaperOrderRole::StopLoss)
            .unwrap();

        let saved = workspace
            .store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .working_brackets(account_id)
            .remove(0);
        assert_eq!(saved.take_profit.as_ref().unwrap().price, 121.0);
        assert_eq!(saved.stop_loss.as_ref().unwrap().price, 79.0);
    }

    #[test]
    fn the_replay_bar_names_the_bars_replayed_whichever_chart_has_the_focus() {
        let (mut workspace, source) = rig();
        let ctx = egui::Context::default();
        let other = workspace
            .add_chart_for(&InstrumentId::new(DataSource::Binance, "ETHUSDT"), &ctx)
            .chart_id;
        for chart in &mut workspace.charts {
            chart.own_timeframe = Some(if chart.id == source {
                Timeframe::DAY_1
            } else {
                Timeframe::HOUR_1
            });
        }
        workspace
            .replay_command(ReplayCommand::Start {
                chart_id: Some(source),
                at: ReplayStart::First,
            })
            .unwrap();
        workspace.focus_chart(other);
        assert!(workspace.replay_daily().is_some());
    }

    #[test]
    fn an_agent_starts_steps_seeks_and_stops_the_replay() {
        let (mut workspace, chart_id) = rig();
        assert_eq!(workspace.replay_view().status, ReplayStatus::Inactive);
        assert_eq!(
            workspace.replay_command(ReplayCommand::Play),
            Err(ReplayError::NotRunning)
        );

        let view = workspace
            .replay_command(ReplayCommand::Start {
                chart_id: Some(chart_id),
                at: ReplayStart::At(1_250),
            })
            .unwrap();
        assert_eq!(view.status, ReplayStatus::Paused);
        assert_eq!(view.bar_index, Some(2), "the bar at or before the time");
        assert_eq!(view.current_ms, Some(1_200));
        assert_eq!(view.bars_total, 10);
        assert_eq!(view.symbol.as_deref(), Some("BTCUSDT"));
        workspace.replay.paper_run_id = Some(ReplayPaperRunId(1));

        let view = workspace
            .replay_command(ReplayCommand::StepForward(3))
            .unwrap();
        assert_eq!(view.bar_index, Some(5));
        let view = workspace
            .replay_command(ReplayCommand::StepBack(2))
            .unwrap();
        assert_eq!(view.bar_index, Some(3));
        assert_eq!(workspace.replay.paper_run_id, None);
        // Stepping stops at the end rather than running past it.
        let view = workspace
            .replay_command(ReplayCommand::StepForward(500))
            .unwrap();
        assert_eq!(view.bar_index, Some(9));
        assert_eq!(view.status, ReplayStatus::Completed);

        workspace.replay.paper_run_id = Some(ReplayPaperRunId(3));
        let view = workspace
            .replay_command(ReplayCommand::Seek(1_410))
            .unwrap();
        assert_eq!(view.bar_index, Some(4));
        assert_eq!(view.status, ReplayStatus::Paused);
        assert_eq!(workspace.replay.paper_run_id, None);
        workspace.replay.paper_run_id = Some(ReplayPaperRunId(2));
        let view = workspace.replay_command(ReplayCommand::Restart).unwrap();
        assert_eq!(
            view.bar_index,
            Some(2),
            "back to the chosen start, not the first bar"
        );
        assert_eq!(workspace.replay.paper_run_id, None);

        let view = workspace
            .replay_command(ReplayCommand::SetSpeed(ReplaySpeed::Ten))
            .unwrap();
        assert_eq!(view.speed, Some(ReplaySpeed::Ten));
        let view = workspace.replay_command(ReplayCommand::Play).unwrap();
        assert_eq!(view.status, ReplayStatus::Playing);
        let view = workspace.replay_command(ReplayCommand::Pause).unwrap();
        assert_eq!(view.status, ReplayStatus::Paused);

        let view = workspace.replay_command(ReplayCommand::Stop).unwrap();
        assert_eq!(view.status, ReplayStatus::Inactive);
        assert_eq!(view.current_ms, None);
    }

    #[test]
    fn a_replay_needs_a_real_chart_with_candles_and_cuts_what_the_tools_read() {
        let (mut workspace, chart_id) = rig();
        assert_eq!(
            workspace.replay_command(ReplayCommand::Start {
                chart_id: Some(999),
                at: ReplayStart::First
            }),
            Err(ReplayError::NoSuchChart)
        );
        workspace
            .charts
            .iter_mut()
            .find(|chart| chart.id == chart_id)
            .unwrap()
            .candles
            .clear();
        assert_eq!(
            workspace.replay_command(ReplayCommand::Start {
                chart_id: None,
                at: ReplayStart::First
            }),
            Err(ReplayError::NoCandles)
        );
        assert_eq!(workspace.replay_view().status, ReplayStatus::Inactive);

        let (mut workspace, chart_id) = rig();
        workspace
            .replay_command(ReplayCommand::Start {
                chart_id: None,
                at: ReplayStart::At(1_300),
            })
            .unwrap();
        // The candle tools read what the replay shows: nothing after its position.
        let data = workspace.chart_data(chart_id).unwrap();
        assert_eq!(data.replay_ms, Some(1_300));
        assert_eq!(data.candles.last().map(|bar| bar.open_time), Some(1_300));
    }

    #[test]
    fn a_refused_start_leaves_the_focused_chart_alone() {
        let ctx = egui::Context::default();
        let (mut workspace, first) = rig();
        let second = workspace
            .add_chart_for(&InstrumentId::new(DataSource::Binance, "ETHUSDT"), &ctx)
            .chart_id;
        workspace.focus_chart(first);
        assert_eq!(workspace.focused, Some(first));
        // The second chart has no candles yet (it is still loading).
        assert_eq!(
            workspace.replay_command(ReplayCommand::Start {
                chart_id: Some(second),
                at: ReplayStart::First
            }),
            Err(ReplayError::NoCandles)
        );
        assert_eq!(workspace.focused, Some(first), "focus is not moved");
        assert_eq!(workspace.replay_view().status, ReplayStatus::Inactive);
        // A start that works does move it.
        workspace
            .charts
            .iter_mut()
            .find(|chart| chart.id == second)
            .unwrap()
            .candles = (0..5).map(|n| candle(1_000 + n * 100, 10.0)).collect();
        workspace
            .replay_command(ReplayCommand::Start {
                chart_id: Some(second),
                at: ReplayStart::First,
            })
            .unwrap();
        assert_eq!(workspace.focused, Some(second));
    }
}
