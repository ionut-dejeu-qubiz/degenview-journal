//! Paper trading on charts: quotes handed to the paper host, portfolio cards and chart orders.

use crate::host::paper::PaperHost;
use crate::i18n::tr;
use crate::model::broker::venue::TradingVenue;
use crate::model::paper::{
    PaperAccountSettings, PaperBracketEdit, PaperCommissionConfiguration, PaperCurrency,
    PaperInstrument, PaperLeverageConfiguration, PaperOrderRole, PaperOrderSide,
    PaperPendingBracketEdit, PaperQuote,
};
use crate::model::watchlist::quote::{Freshness, WatchlistQuote, evaluate_freshness, is_shut};
use crate::trading::draft::{DraftField, TradeDraft};
use crate::trading::model::OrderClass;
use crate::ui::kit;
use crate::ui::paper::chart_trading::{
    PaperBracketDraft, PaperBracketDraftLevel, PaperOverlayAction,
};
use crate::workspace::ChartWorkspace;
use crate::workspace::chart::{Chart, REFRESH_INTERVAL};
use degenview_brokers::{Decimal, MarketRef, Side};
use degenview_market_core::{DataSource, InstrumentId};
use std::time::{Duration, Instant};

const PAPER_QUOTE_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

fn snapshot_quote(
    instrument_key: String,
    (symbol, source): (&str, DataSource),
    snapshot: Option<&WatchlistQuote>,
    now_ms: i64,
) -> Option<PaperQuote> {
    let snapshot = snapshot?;
    let last = snapshot
        .last
        .filter(|price| price.is_finite() && *price > 0.0)?;
    let is_market_open = match snapshot.freshness {
        Freshness::Live => !is_shut((symbol, source), now_ms),
        Freshness::MarketClosed => false,
        _ => return None,
    };
    let timestamp = snapshot
        .timestamp_ms
        .filter(|_| source.prices_age_from_their_tick())
        .map_or(now_ms, |tick_ms| tick_ms.min(now_ms));
    Some(PaperQuote {
        instrument_key,
        bid: None,
        ask: None,
        last: Some(last),
        timestamp,
        is_market_open,
    })
}

impl ChartWorkspace {
    pub(in crate::workspace) fn show_replay_paper_panel(
        &mut self,
        ui: &mut egui::Ui,
        host: &mut PaperHost,
        run_id: crate::model::paper::replay::ReplayPaperRunId,
        bar: &crate::ui::trade::panel_header::VenueBar,
    ) -> Vec<crate::ui::trade::panel_header::PanelEvent> {
        // The shared Paper tables reserve the remaining height for their footer.
        // Extra vertical item spacing would overflow that reservation on every frame.
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        let run = host.replay_paper().ok().and_then(|replay| {
            replay
                .state()
                .runs
                .iter()
                .find(|run| run.context.id == run_id)
                .cloned()
        });
        let Some(run) = run else {
            ui.label(tr!("The replay paper run was not found."));
            return Vec::new();
        };
        egui::CollapsingHeader::new(tr!("Replay run and profile settings"))
            .id_salt(("replay_run_profile_settings", self.id, run_id.0))
            .default_open(false)
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(140.0)
                    .show(ui, |ui| {
                ui.label(kit::text(
                    tr!("Historical candles only"),
                    kit::size::SUBHEADLINE,
                    kit::REGULAR,
                    crate::ui::theme::text_secondary(),
                ));
        ui.label(tr!(
            "{source} · {symbol} · {timeframe}",
            source = run.context.source.display_name(),
            symbol = run.context.symbol,
            timeframe = run.context.timeframe.label()
        ));
        ui.label(tr!(
            "Execution: market orders fill at the next candle open; when both bracket exits touch in one candle, the stop fills first."
        ));

        ui.add_space(6.0);
        ui.label(kit::text(
            tr!("Profiles in this run"),
            kit::size::SUBHEADLINE,
            kit::SEMIBOLD,
            crate::ui::theme::text_primary(),
        ));
        ui.horizontal_wrapped(|ui| {
            for profile in &run.context.profiles {
                let Some(ledger) = run
                    .ledgers
                    .iter()
                    .find(|ledger| ledger.profile_id == profile.id)
                else {
                    continue;
                };
                let account = ledger.snapshot.accounts.first();
                let balance = account.map_or(0.0, |account| account.cash_balance);
                let currency = account.map_or(PaperCurrency::Usd, |account| account.base_currency);
                egui::Frame::new()
                    .fill(crate::ui::theme::surface())
                    .stroke(egui::Stroke::new(1.0, crate::ui::theme::separator()))
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_min_width(170.0);
                        ui.label(kit::text(
                            profile.name.clone(),
                            kit::size::SUBHEADLINE,
                            kit::SEMIBOLD,
                            crate::ui::theme::text_primary(),
                        ));
                        ui.label(tr!(
                            "Balance: {balance} {currency}",
                            balance = format!("{balance:.2}"),
                            currency = currency.code()
                        ));
                        ui.label(tr!(
                            "{orders} orders · {trades} closed trades",
                            orders = ledger.snapshot.orders.len(),
                            trades = ledger.snapshot.closed_trades.len()
                        ));
                        for trade in ledger.snapshot.closed_trades.iter().rev().take(3) {
                            ui.label(tr!(
                                "{symbol}: {quantity} from {entry} to {exit}, net {pnl}.",
                                symbol = trade.instrument.symbol,
                                quantity = format!("{:.8}", trade.quantity),
                                entry = format!("{:.4}", trade.entry_price),
                                exit = format!("{:.4}", trade.exit_price),
                                pnl = format!("{:+.2} {}", trade.net_pnl(), currency.code())
                            ));
                        }
                    });
            }
        });

                        self.show_replay_profile_settings(ui, host);
                    });
            });
        let panel_events = match host.replay_paper_mut() {
            Ok(replay) => self.trade.paper_panel.replay_ui(
                ui,
                replay,
                run_id,
                self.replay.paper_run_id() == Some(run_id),
                bar,
            ),
            Err(error) => {
                ui.label(error.to_string());
                Vec::new()
            }
        };
        panel_events
    }

    pub(in crate::workspace) fn show_replay_profile_settings(
        &mut self,
        ui: &mut egui::Ui,
        host: &mut PaperHost,
    ) {
        use crate::model::paper::replay::ReplayStrategyIdentity;
        ui.add_space(8.0);
        ui.label(kit::text(
            tr!("Registered profiles for future runs"),
            kit::size::SUBHEADLINE,
            kit::SEMIBOLD,
            crate::ui::theme::text_primary(),
        ));
        let profiles = host
            .replay_paper()
            .map(|replay| replay.state().profiles.clone())
            .unwrap_or_default();
        for profile in profiles
            .iter()
            .filter(|profile| profile.strategy == ReplayStrategyIdentity::manual())
        {
            ui.horizontal(|ui| {
                ui.label(format!(
                    "{} · {} {}",
                    profile.name,
                    profile.starting_balance,
                    profile.base_currency.code()
                ));
                if ui.small_button(tr!("Edit")).clicked() {
                    self.trade.replay_profile_edit = Some(profile.id);
                    self.trade.replay_profile_name = profile.name.clone();
                    self.trade.replay_profile_balance = profile.starting_balance.to_string();
                    self.trade.replay_profile_currency = profile.base_currency;
                    self.trade.replay_profile_commission_kind = match profile.settings.commission {
                        PaperCommissionConfiguration::None => 0,
                        PaperCommissionConfiguration::FixedPerOrder { .. } => 1,
                        PaperCommissionConfiguration::Percentage { .. } => 2,
                        PaperCommissionConfiguration::PerContract { .. } => 3,
                    };
                    self.trade.replay_profile_commission_value = match profile.settings.commission {
                        PaperCommissionConfiguration::None => "0".to_owned(),
                        PaperCommissionConfiguration::FixedPerOrder { value }
                        | PaperCommissionConfiguration::Percentage { value }
                        | PaperCommissionConfiguration::PerContract { value } => value.to_string(),
                    };
                    self.trade.replay_profile_slippage_ticks =
                        profile.settings.slippage_ticks.to_string();
                    self.trade.replay_profile_leverage = [
                        profile.settings.leverage.stocks.to_string(),
                        profile.settings.leverage.crypto.to_string(),
                        profile.settings.leverage.forex.to_string(),
                        profile.settings.leverage.futures.to_string(),
                        profile.settings.leverage.prediction.to_string(),
                    ];
                }
                if self.trade.replay_profile_remove == Some(profile.id) {
                    ui.label(crate::ui::paper::header::delete_title(&profile.name));
                    if ui.small_button(tr!("Delete")).clicked() {
                        match host
                            .replay_paper_mut()
                            .and_then(|replay| replay.remove_profile(profile.id))
                        {
                            Ok(()) => {
                                if self.trade.replay_profile_edit == Some(profile.id) {
                                    self.trade.replay_profile_edit = None;
                                    self.trade.replay_profile_name.clear();
                                }
                                self.trade.replay_profile_remove = None;
                                self.trade.replay_profile_error = None;
                            }
                            Err(error) => self.trade.replay_profile_error = Some(error.to_string()),
                        }
                    }
                    if ui.small_button(tr!("Cancel")).clicked() {
                        self.trade.replay_profile_remove = None;
                    }
                } else if ui.small_button(tr!("Remove")).clicked() {
                    self.trade.replay_profile_remove = Some(profile.id);
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Name"));
            ui.add(
                crate::ui::kit::TextEdit::singleline(&mut self.trade.replay_profile_name)
                    .desired_width(140.0),
            );
            ui.label(tr!("Starting balance"));
            ui.add(
                crate::ui::kit::TextEdit::singleline(&mut self.trade.replay_profile_balance)
                    .desired_width(90.0),
            );
            egui::ComboBox::from_id_salt(("replay_paper_currency", self.id))
                .selected_text(self.trade.replay_profile_currency.code())
                .show_ui(ui, |ui| {
                    for currency in [
                        PaperCurrency::Usd,
                        PaperCurrency::Eur,
                        PaperCurrency::Gbp,
                        PaperCurrency::Jpy,
                        PaperCurrency::Vnd,
                        PaperCurrency::Usdt,
                        PaperCurrency::Usdc,
                    ] {
                        ui.selectable_value(
                            &mut self.trade.replay_profile_currency,
                            currency,
                            currency.code(),
                        );
                    }
                });
            ui.label(tr!("Commission"));
            egui::ComboBox::from_id_salt(("replay_paper_commission", self.id))
                .selected_text(match self.trade.replay_profile_commission_kind {
                    1 => tr!("Fixed"),
                    2 => tr!("Percent"),
                    3 => tr!("Per contract"),
                    _ => tr!("None"),
                })
                .show_ui(ui, |ui| {
                    for (kind, label) in [
                        (0, tr!("None")),
                        (1, tr!("Fixed")),
                        (2, tr!("Percent")),
                        (3, tr!("Per contract")),
                    ] {
                        ui.selectable_value(
                            &mut self.trade.replay_profile_commission_kind,
                            kind,
                            label,
                        );
                    }
                });
            if self.trade.replay_profile_commission_kind != 0 {
                ui.add(
                    crate::ui::kit::TextEdit::singleline(
                        &mut self.trade.replay_profile_commission_value,
                    )
                    .desired_width(70.0),
                );
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(tr!("Leverage"));
            for (index, label) in [
                tr!("Stocks"),
                tr!("Crypto"),
                tr!("Forex"),
                tr!("Futures"),
                tr!("Prediction"),
            ]
            .into_iter()
            .enumerate()
            {
                ui.vertical(|ui| {
                    ui.label(label);
                    ui.add(
                        crate::ui::kit::TextEdit::singleline(
                            &mut self.trade.replay_profile_leverage[index],
                        )
                        .desired_width(45.0),
                    );
                });
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr!("Slippage (ticks)"));
            ui.add(
                crate::ui::kit::TextEdit::singleline(&mut self.trade.replay_profile_slippage_ticks)
                    .desired_width(70.0),
            );
        });
        ui.horizontal(|ui| {
            let label = if self.trade.replay_profile_edit.is_some() {
                tr!("Save profile")
            } else {
                tr!("Add profile")
            };
            if ui.button(label).clicked() {
                let balance = self.trade.replay_profile_balance.parse::<f64>().ok();
                let commission_value = self
                    .trade
                    .replay_profile_commission_value
                    .parse::<f64>()
                    .ok();
                let slippage_ticks = self.trade.replay_profile_slippage_ticks.parse::<f64>().ok();
                let leverage: Option<Vec<f64>> = self
                    .trade
                    .replay_profile_leverage
                    .iter()
                    .map(|value| value.parse::<f64>().ok())
                    .collect();
                let valid_leverage = leverage.as_ref().is_some_and(|values| {
                    values
                        .iter()
                        .all(|value| value.is_finite() && *value >= 1.0 && *value <= 1000.0)
                });
                let commission = match self.trade.replay_profile_commission_kind {
                    1 => commission_value
                        .map(|value| PaperCommissionConfiguration::FixedPerOrder { value }),
                    2 => commission_value
                        .map(|value| PaperCommissionConfiguration::Percentage { value }),
                    3 => commission_value
                        .map(|value| PaperCommissionConfiguration::PerContract { value }),
                    _ => Some(PaperCommissionConfiguration::None),
                };
                if let (Some(balance), Some(commission), Some(leverage), Some(slippage_ticks)) = (
                    balance,
                    commission,
                    leverage.filter(|_| valid_leverage),
                    slippage_ticks,
                ) && balance.is_finite()
                    && balance > 0.0
                    && commission_value.is_none_or(|value| value.is_finite() && value >= 0.0)
                    && slippage_ticks.is_finite()
                    && (0.0..=1000.0).contains(&slippage_ticks)
                {
                    let mut settings = PaperAccountSettings::default();
                    settings.commission = commission;
                    settings.slippage_ticks = slippage_ticks;
                    settings.leverage = PaperLeverageConfiguration {
                        stocks: leverage[0],
                        crypto: leverage[1],
                        forex: leverage[2],
                        futures: leverage[3],
                        prediction: leverage[4],
                    };
                    if let Ok(replay) = host.replay_paper_mut() {
                        let result = if let Some(id) = self.trade.replay_profile_edit {
                            replay.update_profile(
                                id,
                                self.trade.replay_profile_name.clone(),
                                self.trade.replay_profile_currency,
                                balance,
                                settings.clone(),
                            )
                        } else {
                            replay
                                .register_profile(
                                    ReplayStrategyIdentity::manual(),
                                    self.trade.replay_profile_name.clone(),
                                    self.trade.replay_profile_currency,
                                    balance,
                                    settings,
                                )
                                .map(drop)
                        };
                        match result {
                            Ok(()) => {
                                self.trade.replay_profile_edit = None;
                                self.trade.replay_profile_name.clear();
                                self.trade.replay_profile_error = None;
                            }
                            Err(error) => self.trade.replay_profile_error = Some(error.to_string()),
                        }
                    }
                }
            }
            if self.trade.replay_profile_edit.is_some() && ui.button(tr!("Cancel")).clicked() {
                self.trade.replay_profile_edit = None;
                self.trade.replay_profile_name.clear();
                self.trade.replay_profile_error = None;
            }
        });
        if let Some(error) = &self.trade.replay_profile_error {
            ui.label(error);
        }
        ui.label(kit::text(
            tr!("Profile changes apply to future runs. Existing run history keeps its saved assumptions."),
            kit::size::CAPTION,
            kit::REGULAR,
            crate::ui::theme::text_secondary(),
        ));
    }

    /// Hands each market chart's latest price to the paper host. Runs whether or not the Paper
    /// Trading panel is open, so a working order keeps filling while any chart for its instrument
    /// is on screen. With the panel closed only instruments the host holds an order or a position
    /// on are sent. The background paper feed also follows open positions and working orders.
    pub(in crate::workspace) fn sync_paper_quotes(&mut self, host: &mut PaperHost) {
        self.sync_paper_quotes_for_chart(host, None);
    }

    /// Keeps the PiP source's Paper orders and bracket legs evaluated when its tab is hidden.
    pub fn sync_picture_in_picture_paper_quotes(
        &mut self,
        host: &mut PaperHost,
        chart_id: u64,
        chart_generation: u64,
    ) {
        if self
            .charts
            .iter()
            .any(|chart| chart.id == chart_id && chart.generation == chart_generation)
        {
            self.sync_paper_quotes_for_chart(host, Some(chart_id));
        }
    }

    fn sync_paper_quotes_for_chart(&mut self, host: &mut PaperHost, only: Option<u64>) {
        let now = Instant::now();
        let wall_clock = crate::clock::now_ms();
        let shared_timeframe = self.shared_timeframe;
        let replaying = self.replay.is_engaged();
        let mut snapshot_demand = Vec::new();
        for chart in &mut self.charts {
            if only.is_some_and(|chart_id| chart.id != chart_id)
                || !chart.is_market()
                || !chart.source.has_tradable_price_of(&chart.symbol)
                || replaying
            {
                continue;
            }
            let timeframe = chart.timeframe_in(shared_timeframe);
            let instrument = Self::paper_instrument(chart);
            // The order sheet sends a market by its id alone.
            host.name_instrument(&instrument);
            if !self.trade.panel_visible && !host.tracks(&instrument.key) {
                continue;
            }
            // Bars that may be minutes old cannot price an order, and nor can a price made outside
            // the regular session, which orders are not filled in: those charts are priced from
            // the market's real-time snapshot instead.
            let quote = if chart.shown_session.is_regular()
                && chart
                    .source
                    .bars_are_real_time(&chart.symbol, timeframe, chart.shown_session)
            {
                let close = chart
                    .market_close()
                    .filter(|_| !chart.candles_aged_out(wall_clock) && !chart.of_another_feed());
                close.and_then(|close| {
                    paper_quote(
                        instrument.key,
                        (&chart.symbol, chart.source),
                        close,
                        chart.last_data_ms,
                        wall_clock,
                    )
                })
            } else {
                let market = InstrumentId::new(chart.source, chart.symbol.as_str());
                let snapshot = self.quote_book.get(&market);
                snapshot_demand.push(market);
                snapshot_quote(
                    instrument.key,
                    (&chart.symbol, chart.source),
                    snapshot.as_ref(),
                    wall_clock,
                )
            };
            let Some(quote) = quote else {
                continue;
            };
            let Some(last) = quote.last else {
                continue;
            };
            let should_send = chart.last_paper_quote.is_none_or(|(price, sent_at)| {
                let elapsed = sent_at.elapsed();
                (price != last && elapsed >= PAPER_QUOTE_FLUSH_INTERVAL)
                    || elapsed >= REFRESH_INTERVAL
            });
            if !should_send {
                continue;
            }
            let _ = host.process_quote(quote);
            chart.last_paper_quote = Some((last, now));
        }
        // Renewed every frame, so it lapses with the workspace (a background tab stops asking).
        self.quote_coordinator.set_sidebar_demand(
            paper_quote_owner(self.id),
            snapshot_demand,
            true,
        );
    }

    pub(in crate::workspace) fn configure_paper_cards(&mut self, host: &PaperHost) {
        self.validate_paper_position_editor(host);
        let replay_snapshot = self.replay.paper_run_id().and_then(|run_id| {
            host.replay_paper()
                .ok()?
                .state()
                .runs
                .iter()
                .find(|run| run.context.id == run_id)?
                .ledgers
                .first()
                .map(|ledger| &ledger.snapshot)
        });
        let snapshot = replay_snapshot.unwrap_or_else(|| host.snapshot());
        let replay_engine = replay_snapshot
            .map(|snapshot| crate::model::paper::engine::PaperTradingEngine::new(snapshot.clone()));
        let account_id = snapshot.selected_account_id;
        let account =
            account_id.and_then(|id| snapshot.accounts.iter().find(|account| account.id == id));
        let controls_enabled = self.trade.panel_visible && !self.trade.venue.is_live();
        let focused_chart = self.focused_market_chart_id();
        let markers_enabled = controls_enabled
            && self.trade.paper_panel.show_trading_on_charts()
            && account.is_some();
        let ticket_draft =
            if controls_enabled && self.trade.sheet_visible && !self.replay.is_engaged() {
                self.trade
                    .sheet
                    .chart_draft_market(TradingVenue::Paper)
                    .map(|market| {
                        let draft = self.trade.sheet.draft.clone();
                        let draft_key = draft.key();
                        let editable = self.trade.sheet.can_edit_chart_draft(
                            &market,
                            TradingVenue::Paper,
                            &draft_key,
                        );
                        (market, draft, draft_key, editable)
                    })
            } else {
                None
            };
        let currency = account.map_or(PaperCurrency::Usd, |account| account.base_currency);
        let brackets = account
            .filter(|account| {
                account.settings.show_positions_on_chart && account.settings.show_orders_on_chart
            })
            .map(|account| {
                let mut brackets = snapshot.working_brackets(account.id);
                brackets.extend(snapshot.unprotected_brackets(account.id));
                brackets
            })
            .unwrap_or_default();
        for chart in &mut self.charts {
            let instrument = Self::paper_instrument(chart);
            let key = instrument.key.clone();
            let chart_enabled = controls_enabled
                && chart.is_market()
                && chart.source.has_tradable_price_of(&chart.symbol);
            let market = MarketRef {
                source: chart.source.watchlist_slug().to_lowercase(),
                symbol: chart.symbol.clone(),
            };
            let ticket_bracket_draft = ticket_draft
                .as_ref()
                .filter(|(ticket_market, _, _, _)| ticket_market == &market)
                .filter(|_| chart_enabled && focused_chart == Some(chart.id))
                .and_then(|(_, draft, draft_key, _)| {
                    let reference_price = snapshot
                        .quotes
                        .get(&key)
                        .and_then(|quote| match draft.side {
                            Side::Buy => quote
                                .ask
                                .filter(|price| price.is_finite() && *price > 0.0)
                                .or_else(|| {
                                    quote.last.filter(|price| price.is_finite() && *price > 0.0)
                                }),
                            Side::Sell => quote
                                .bid
                                .filter(|price| price.is_finite() && *price > 0.0)
                                .or_else(|| {
                                    quote.last.filter(|price| price.is_finite() && *price > 0.0)
                                }),
                        })
                        .or_else(|| {
                            chart
                                .candles
                                .last()
                                .map(|candle| candle.close)
                                .filter(|price| price.is_finite() && *price > 0.0)
                        });
                    Self::paper_bracket_draft(
                        chart.id,
                        account_id,
                        instrument,
                        draft_key,
                        draft,
                        reference_price,
                    )
                });
            let ticket_draft_edit_allowed = chart_enabled
                && account.is_some()
                && !host.load_failed()
                && ticket_bracket_draft.is_some()
                && ticket_draft
                    .as_ref()
                    .is_some_and(|(ticket_market, _, _, editable)| {
                        ticket_market == &market && *editable
                    });
            chart.chart.paper.trading_enabled = chart_enabled;
            chart.chart.paper.show_markers = chart_enabled && markers_enabled;
            let paper_edits_allowed = chart_enabled
                && account.is_some()
                && (!self.replay.is_engaged()
                    || self.replay.paper_run_id().is_some()
                    || self.replay.challenge_replay_active());
            chart.chart.paper.bracket_edit_allowed = paper_edits_allowed;
            chart.chart.paper.position_bracket_edit_allowed = paper_edits_allowed
                && !host.load_failed()
                && (self.replay.paper_run_id().is_some()
                    || self.replay.challenge_replay_active()
                    || self
                        .trade
                        .paper_position
                        .as_ref()
                        .is_some_and(|editor| editor.chart_id == chart.id));
            chart.chart.paper.order_edit_allowed = paper_edits_allowed;
            chart.chart.paper.ticket_draft_edit_allowed = ticket_draft_edit_allowed;
            chart
                .chart
                .paper
                .set_ticket_bracket_draft(ticket_bracket_draft);
            chart.chart.paper.currency = currency;
            chart.chart.paper.positions = snapshot
                .positions
                .iter()
                .filter(|position| {
                    account.is_some_and(|account| account.settings.show_positions_on_chart)
                        && Some(position.account_id) == account_id
                        && position.instrument.key == key
                })
                .map(|position| {
                    let pnl = replay_engine.as_ref().map_or_else(
                        || host.unrealized_pnl(position),
                        |engine| engine.unrealized_pnl(position),
                    );
                    (position.clone(), pnl)
                })
                .collect();
            let chart_brackets: Vec<crate::model::paper::PaperBracket> = brackets
                .iter()
                .filter(|bracket| bracket.instrument_key == key)
                .cloned()
                .collect();
            let pending_brackets: Vec<crate::model::paper::PaperPendingBracket> = account
                .filter(|account| account.settings.show_orders_on_chart)
                .map(|account| snapshot.pending_brackets(account.id))
                .unwrap_or_default()
                .into_iter()
                .filter(|bracket| bracket.parent.instrument.key == key)
                .collect();
            if !chart.chart.paper.position_bracket_edit_allowed {
                chart.chart.paper.bracket_proposal = None;
            }
            if !chart.chart.paper.bracket_edit_allowed
                || chart
                    .chart
                    .paper
                    .pending_bracket_proposal
                    .as_ref()
                    .is_some_and(|edit| {
                        !pending_brackets
                            .iter()
                            .any(|bracket| edit.expected.matches(bracket))
                    })
            {
                chart.chart.paper.pending_bracket_proposal = None;
            }
            chart.chart.paper.brackets = chart_brackets;
            chart.chart.paper.pending_brackets = pending_brackets;
            chart.chart.paper.orders = host
                .snapshot()
                .orders
                .iter()
                .filter(|order| {
                    account.is_some_and(|account| account.settings.show_orders_on_chart)
                        && Some(order.account_id) == account_id
                        && order.instrument.key == key
                        && (order.status.is_working()
                            || order.status
                                == crate::model::paper::PaperOrderStatus::AwaitingParent)
                })
                .cloned()
                .collect();
        }
    }

    pub(in crate::workspace) fn paper_instrument(chart: &Chart) -> PaperInstrument {
        PaperInstrument::chart(&chart.symbol, chart.market_name(), chart.source)
    }

    pub(in crate::workspace) fn supports_paper_trading(source: DataSource) -> bool {
        source.has_tradable_price()
    }

    fn paper_bracket_draft(
        chart_id: u64,
        account_id: Option<u64>,
        instrument: PaperInstrument,
        draft_key: &str,
        draft: &TradeDraft,
        reference_price: Option<f64>,
    ) -> Option<PaperBracketDraft> {
        let quantity = ticket_price(&draft.size_text)?;
        if quantity < instrument.minimum_quantity
            || !crate::model::paper::ticket::is_aligned(quantity, instrument.quantity_increment)
        {
            return None;
        }
        let mut levels = Vec::new();
        let mut add_level = |field: Option<DraftField>, label: &str, text: &str| {
            if let Some(price) = ticket_price(text) {
                levels.push(PaperBracketDraftLevel {
                    field,
                    label: label.to_owned(),
                    price,
                    placeholder: false,
                });
            }
        };
        match draft.class {
            OrderClass::Market => {}
            OrderClass::Limit => {
                add_level(
                    Some(DraftField::Price),
                    tr!("Limit price"),
                    &draft.price_text,
                );
            }
            OrderClass::Stop => {
                add_level(
                    Some(DraftField::StopPrice),
                    tr!("Stop price"),
                    &draft.stop_text,
                );
            }
            OrderClass::StopLimit => {
                add_level(
                    Some(DraftField::StopPrice),
                    tr!("Stop price"),
                    &draft.stop_text,
                );
                add_level(
                    Some(DraftField::Price),
                    tr!("Limit price"),
                    &draft.price_text,
                );
            }
        }
        let valid_price =
            |price: Option<f64>| price.filter(|price| price.is_finite() && *price > 0.0);
        let entry_reference = valid_price(match draft.class {
            OrderClass::Market => reference_price,
            OrderClass::Limit => ticket_price(&draft.price_text),
            OrderClass::StopLimit => {
                ticket_price(&draft.price_text).or_else(|| ticket_price(&draft.stop_text))
            }
            OrderClass::Stop => ticket_price(&draft.stop_text),
        });
        let anchor = entry_reference.or_else(|| valid_price(reference_price));
        if (draft.class == OrderClass::Market || levels.is_empty())
            && let Some(price) = anchor
        {
            levels.push(PaperBracketDraftLevel {
                field: None,
                label: draft.class.label().to_owned(),
                price,
                placeholder: false,
            });
        }
        for (field, label, text) in [
            (
                DraftField::TakeProfit,
                tr!("Take profit"),
                draft.take_profit_text.as_str(),
            ),
            (
                DraftField::StopLoss,
                tr!("Stop loss"),
                draft.stop_loss_text.as_str(),
            ),
        ] {
            if !draft.bracket {
                break;
            }
            if let Some(price) = ticket_price(text) {
                levels.push(PaperBracketDraftLevel {
                    field: Some(field),
                    label: label.to_owned(),
                    price,
                    placeholder: false,
                });
            } else if let Some(price) = anchor {
                levels.push(PaperBracketDraftLevel {
                    field: Some(field),
                    label: label.to_owned(),
                    price,
                    placeholder: true,
                });
            }
        }
        if levels.is_empty() {
            return None;
        }
        let quantity = (!draft.spend_in_quote).then_some(quantity);
        Some(PaperBracketDraft {
            chart_id,
            account_id,
            draft_key: draft_key.to_owned(),
            side: match draft.side {
                Side::Buy => PaperOrderSide::Buy,
                Side::Sell => PaperOrderSide::Sell,
            },
            instrument,
            quantity,
            entry_reference: anchor,
            levels,
        })
    }

    fn checked_paper_ticket_draft<'a>(
        &'a self,
        paper_host: &PaperHost,
        chart_id: u64,
        account_id: u64,
        draft_key: &str,
    ) -> Result<&'a Chart, String> {
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        if !self.trade.panel_visible
            || !self.trade.sheet_visible
            || self.trade.venue != TradingVenue::Paper
            || self.replay.is_engaged()
        {
            return Err(stale());
        }
        let chart = self
            .charts
            .iter()
            .find(|chart| chart.id == chart_id && chart.is_market())
            .ok_or_else(stale)?;
        if !Self::supports_paper_trading(chart.source) {
            return Err(tr!("Paper trading has no price for this chart.").to_owned());
        }
        let market = MarketRef {
            source: chart.source.watchlist_slug().to_lowercase(),
            symbol: chart.symbol.clone(),
        };
        if !self
            .trade
            .sheet
            .can_edit_chart_draft(&market, TradingVenue::Paper, draft_key)
        {
            return Err(stale());
        }
        if paper_host.load_failed() {
            return Err(
                tr!("The paper account could not be read from this computer's database.")
                    .to_owned(),
            );
        }
        if paper_host.snapshot().accounts.is_empty() {
            return Err(tr!("There is no paper account yet.").to_owned());
        }
        if paper_host.snapshot().selected_account_id != Some(account_id)
            || !paper_host
                .snapshot()
                .accounts
                .iter()
                .any(|account| account.id == account_id)
        {
            return Err(stale());
        }
        chart
            .chart
            .paper
            .ticket_bracket_draft
            .as_ref()
            .filter(|projection| {
                projection.account_id == Some(account_id) && projection.draft_key == draft_key
            })
            .ok_or_else(stale)?;
        Ok(chart)
    }

    /// `render_grid` already holds the PaperHost guard; do not re-enter the PaperBackend here.
    pub(in crate::workspace) fn update_paper_ticket_draft_price(
        &mut self,
        paper_host: &PaperHost,
        chart_id: u64,
        account_id: u64,
        draft_key: &str,
        field: DraftField,
        price: f64,
    ) -> Result<(), String> {
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        if !price.is_finite() || price <= 0.0 {
            return Err(stale());
        }
        let chart = self.checked_paper_ticket_draft(paper_host, chart_id, account_id, draft_key)?;
        let field_supported = match field {
            DraftField::Price => self.trade.sheet.draft.uses_limit_price(),
            DraftField::StopPrice => self.trade.sheet.draft.uses_stop_price(),
            DraftField::TakeProfit | DraftField::StopLoss => self.trade.sheet.draft.bracket,
            _ => false,
        };
        if !field_supported {
            return Err(stale());
        }
        let projection = chart
            .chart
            .paper
            .ticket_bracket_draft
            .as_ref()
            .filter(|projection| {
                projection.account_id == Some(account_id) && projection.draft_key == draft_key
            })
            .ok_or_else(stale)?;
        if let Some(issue) = projection.exit_issue(field, price) {
            return Err(issue);
        }
        let instrument = Self::paper_instrument(chart);
        let invalid_step = || tr!("The market's price step is unavailable.").to_owned();
        let price_increment = instrument
            .tick_size
            .to_string()
            .parse::<Decimal>()
            .map_err(|_| invalid_step())?;
        if price_increment <= Decimal::ZERO {
            return Err(invalid_step());
        }
        let price = price
            .to_string()
            .parse::<Decimal>()
            .map_err(|_| tr!("Enter a number.").to_owned())?;
        if crate::trading::draft::floor_to_increment(price, price_increment) != price {
            return Err(tr!(
                "Must be a multiple of {step}.",
                step = price_increment.normalize()
            )
            .to_owned());
        }
        if !self
            .trade
            .sheet
            .set_chart_bracket_price(field, price, draft_key)
        {
            return Err(stale());
        }
        Ok(())
    }

    pub(in crate::workspace) fn remove_paper_ticket_draft(
        &mut self,
        paper_host: &PaperHost,
        chart_id: u64,
        account_id: u64,
        draft_key: &str,
        field: Option<DraftField>,
    ) -> Result<(), String> {
        self.checked_paper_ticket_draft(paper_host, chart_id, account_id, draft_key)?;
        match field {
            None => {
                self.trade.sheet_visible = false;
                self.trade.invalidate_suggestion();
            }
            Some(field) => {
                if !self.trade.sheet.clear_chart_bracket_price(field, draft_key) {
                    return Err(tr!(
                        "The order changed while you were reviewing it. Nothing was sent. Review it again."
                    ).to_owned());
                }
            }
        }
        Ok(())
    }

    fn checked_paper_bracket_index(
        &self,
        host: &PaperHost,
        chart_id: u64,
        edit: &PaperBracketEdit,
    ) -> Result<usize, String> {
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        let index = self
            .charts
            .iter()
            .position(|chart| chart.id == chart_id)
            .ok_or_else(stale)?;
        let chart = &self.charts[index];
        let snapshot = host.snapshot();
        let bracket_matches = snapshot
            .working_brackets(edit.account_id)
            .into_iter()
            .chain(snapshot.unprotected_brackets(edit.account_id))
            .any(|bracket| edit.matches(&bracket));
        let can_edit_position = if self.replay.is_engaged() {
            // Challenge replay exposes bracket handles directly on the chart.
            self.replay.challenge_replay_active() && chart.chart.paper.position_bracket_edit_allowed
        } else {
            self.focused_market_chart_id() == Some(chart_id)
                && self.trade.paper_position.as_ref().is_some_and(|editor| {
                    editor.chart_id == chart.id
                        && editor.account_id == edit.account_id
                        && editor.instrument_key == edit.instrument_key
                        && snapshot
                            .positions
                            .iter()
                            .any(|position| editor.matches(position))
                })
        };
        if host.load_failed()
            || !self.trade.panel_visible
            || self.trade.venue != TradingVenue::Paper
            || !can_edit_position
            || snapshot.selected_account_id != Some(edit.account_id)
            || Self::paper_instrument(chart).key != edit.instrument_key
            || !bracket_matches
            || chart.chart.paper.bracket_proposal.as_ref() != Some(edit)
        {
            return Err(stale());
        }
        Ok(index)
    }

    pub(in crate::workspace) fn apply_paper_bracket_review(
        &mut self,
        host: &mut PaperHost,
        chart_id: u64,
        edit: PaperBracketEdit,
    ) -> Result<(), String> {
        let index = self.checked_paper_bracket_index(host, chart_id, &edit)?;
        if let Err(error) = host.modify_bracket(edit) {
            self.charts[index].chart.paper.bracket_proposal = None;
            return Err(error.to_string());
        }
        self.charts[index].chart.paper.bracket_proposal = None;
        Ok(())
    }

    fn checked_pending_paper_bracket_index(
        &self,
        host: &PaperHost,
        chart_id: u64,
        edit: &PaperPendingBracketEdit,
        applying: bool,
    ) -> Result<usize, String> {
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        let index = self
            .charts
            .iter()
            .position(|chart| chart.id == chart_id)
            .ok_or_else(stale)?;
        let chart = &self.charts[index];
        let proposal_matches = chart
            .chart
            .paper
            .pending_bracket_proposal
            .as_ref()
            .is_some_and(|proposal| proposal == edit);
        let proposal_absent = chart.chart.paper.pending_bracket_proposal.is_none();
        let chart_instrument = Self::paper_instrument(chart);
        let pending_matches = host
            .snapshot()
            .pending_brackets(edit.expected.parent.account_id)
            .into_iter()
            .any(|pending| edit.expected.matches(&pending));
        if host.load_failed()
            || !self.trade.panel_visible
            || self.trade.venue != TradingVenue::Paper
            || (self.replay.is_engaged() && !self.replay.challenge_replay_active())
            || host.snapshot().selected_account_id != Some(edit.expected.parent.account_id)
            || !chart.chart.paper.bracket_edit_allowed
            || chart_instrument.key != edit.expected.parent.instrument.key
            || !pending_matches
            || (applying && (!proposal_matches || edit.price.is_none()))
            || (!applying && (!proposal_absent || edit.price.is_some()))
        {
            return Err(stale());
        }
        Ok(index)
    }

    pub(in crate::workspace) fn apply_pending_paper_bracket_edit(
        &mut self,
        host: &mut PaperHost,
        chart_id: u64,
        edit: PaperPendingBracketEdit,
        applying: bool,
    ) -> Result<(), String> {
        let index = self.checked_pending_paper_bracket_index(host, chart_id, &edit, applying)?;
        if let Err(error) = host.modify_pending_bracket(edit) {
            self.charts[index].chart.paper.pending_bracket_proposal = None;
            return Err(error.to_string());
        }
        self.charts[index].chart.paper.pending_bracket_proposal = None;
        Ok(())
    }

    fn rebase_paper_bracket_proposal(
        &mut self,
        host: &PaperHost,
        index: usize,
        edit: &PaperBracketEdit,
        remaining: (Option<f64>, Option<f64>),
    ) -> Result<(), String> {
        self.charts[index].chart.paper.bracket_proposal = None;
        if remaining.0.is_some() || remaining.1.is_some() {
            let proposal = host
                .snapshot()
                .working_brackets(edit.account_id)
                .into_iter()
                .find(|bracket| edit.belongs_to(bracket))
                .and_then(|bracket| bracket.edit(remaining.0, remaining.1))
                .ok_or_else(|| {
                    tr!("The remaining bracket change could not be kept. Review it again.")
                        .to_owned()
                })?;
            self.charts[index].chart.paper.bracket_proposal = Some(proposal);
        }
        Ok(())
    }

    pub(in crate::workspace) fn apply_paper_bracket_leg(
        &mut self,
        host: &mut PaperHost,
        chart_id: u64,
        edit: PaperBracketEdit,
        role: PaperOrderRole,
    ) -> Result<(), String> {
        let index = self.checked_paper_bracket_index(host, chart_id, &edit)?;
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        let mut selected = edit.clone();
        let remaining = match role {
            PaperOrderRole::TakeProfit if edit.take_profit_price.is_some() => {
                selected.stop_loss_price = None;
                (None, edit.stop_loss_price)
            }
            PaperOrderRole::StopLoss if edit.stop_loss_price.is_some() => {
                selected.take_profit_price = None;
                (edit.take_profit_price, None)
            }
            _ => return Err(stale()),
        };
        if let Err(error) = host.modify_bracket(selected) {
            self.charts[index].chart.paper.bracket_proposal = None;
            return Err(error.to_string());
        }
        self.rebase_paper_bracket_proposal(host, index, &edit, remaining)
    }

    pub(in crate::workspace) fn cancel_paper_bracket_leg(
        &mut self,
        host: &mut PaperHost,
        chart_id: u64,
        edit: PaperBracketEdit,
        role: PaperOrderRole,
    ) -> Result<(), String> {
        let index = self.checked_paper_bracket_index(host, chart_id, &edit)?;
        let stale = || {
            tr!("The order changed while you were reviewing it. Nothing was sent. Review it again.")
                .to_owned()
        };
        let bracket = host
            .snapshot()
            .working_brackets(edit.account_id)
            .into_iter()
            .find(|bracket| edit.matches(bracket))
            .ok_or_else(stale)?;
        let (leg, remaining) = match role {
            PaperOrderRole::TakeProfit if edit.take_profit_price.is_none() => {
                (bracket.take_profit, (None, edit.stop_loss_price))
            }
            PaperOrderRole::StopLoss if edit.stop_loss_price.is_none() => {
                (bracket.stop_loss, (edit.take_profit_price, None))
            }
            _ => return Err(stale()),
        };
        let leg = leg.ok_or_else(stale)?;
        if let Err(error) = host.cancel(leg.order_id) {
            self.charts[index].chart.paper.bracket_proposal = None;
            return Err(error.to_string());
        }
        self.rebase_paper_bracket_proposal(host, index, &edit, remaining)
    }

    /// Runs what the chart overlay asked for and returns why any of it failed, for the panel to
    /// show: the host keeps only its last error, which a following success would clear.
    pub(in crate::workspace) fn apply_paper_overlay_actions(
        host: &mut PaperHost,
        actions: Vec<PaperOverlayAction>,
        replay_active: bool,
        replay_run_id: Option<crate::model::paper::replay::ReplayPaperRunId>,
        challenge_replay_active: bool,
    ) -> Vec<String> {
        let mut failures = Vec::new();
        for action in actions {
            if replay_active && replay_run_id.is_none() && !challenge_replay_active {
                failures.push(tr!("Paper orders are not available during replay.").to_owned());
                continue;
            }
            if let Some(run_id) = replay_run_id {
                let result = match action {
                    PaperOverlayAction::ClosePosition { instrument_key, .. } => {
                        replay_overlay(host, run_id, |replay, profile| {
                            replay.close_position(run_id, profile, &instrument_key)
                        })
                    }
                    PaperOverlayAction::CancelOrder(order_id) => {
                        replay_overlay_one(host, run_id, |replay, profile| {
                            replay.cancel(run_id, profile, order_id)
                        })
                    }
                    PaperOverlayAction::ModifyOrder { order_id, price } => {
                        replay_overlay_one(host, run_id, |replay, profile| {
                            replay.move_order(run_id, profile, order_id, price)
                        })
                    }
                    _ => Err(tr!("This replay paper action is unavailable.").to_owned()),
                };
                if let Err(error) = result {
                    failures.push(error);
                }
                continue;
            }
            let result = match action {
                PaperOverlayAction::ClosePosition {
                    account_id,
                    instrument_key,
                } => host.close_position(account_id, &instrument_key).map(drop),
                PaperOverlayAction::ModifyOrder { .. }
                    if replay_active && !challenge_replay_active =>
                {
                    Err(crate::host::paper::PaperHostError::Engine(
                        crate::model::paper::PaperTradingError::InvalidTransition,
                    ))
                }
                PaperOverlayAction::ModifyOrder { order_id, price } => {
                    host.move_order(order_id, price)
                }
                PaperOverlayAction::ModifyBracket { .. } => {
                    Err(crate::host::paper::PaperHostError::Engine(
                        crate::model::paper::PaperTradingError::InvalidTransition,
                    ))
                }
                PaperOverlayAction::EditPosition { .. }
                | PaperOverlayAction::UpdateBracketProposal(_)
                | PaperOverlayAction::UpdatePendingBracketProposal(_)
                | PaperOverlayAction::UpdateTicketDraftPrice { .. }
                | PaperOverlayAction::RemoveTicketDraft { .. }
                | PaperOverlayAction::ApplyBracketLeg { .. }
                | PaperOverlayAction::CancelBracketLeg { .. } => {
                    Err(crate::host::paper::PaperHostError::Engine(
                        crate::model::paper::PaperTradingError::InvalidTransition,
                    ))
                }
                PaperOverlayAction::ApplyPendingBracket { .. }
                | PaperOverlayAction::CancelPendingBracket { .. } => {
                    Err(crate::host::paper::PaperHostError::Engine(
                        crate::model::paper::PaperTradingError::InvalidTransition,
                    ))
                }
                PaperOverlayAction::CancelOrder(id) => host.cancel(id),
            };
            if let Err(error) = result {
                failures.push(error.to_string());
            }
        }
        if !failures.is_empty() {
            host.clear_error();
        }
        failures
    }
}

fn replay_overlay(
    host: &mut PaperHost,
    run_id: crate::model::paper::replay::ReplayPaperRunId,
    mut apply: impl FnMut(
        &mut crate::host::paper::replay::ReplayPaperHost,
        crate::model::paper::replay::ReplayPaperProfileId,
    ) -> Result<(), crate::host::paper::replay::ReplayPaperError>,
) -> Result<(), String> {
    let replay = host.replay_paper_mut().map_err(|error| error.to_string())?;
    let profiles: Vec<_> = replay
        .state()
        .runs
        .iter()
        .find(|run| run.context.id == run_id)
        .ok_or_else(|| tr!("The replay paper run was not found.").to_owned())?
        .ledgers
        .iter()
        .map(|ledger| ledger.profile_id)
        .collect();
    let mut first_error = None;
    for profile in profiles {
        if let Err(error) = apply(replay, profile) {
            first_error.get_or_insert_with(|| error.to_string());
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn replay_overlay_one(
    host: &mut PaperHost,
    run_id: crate::model::paper::replay::ReplayPaperRunId,
    apply: impl FnOnce(
        &mut crate::host::paper::replay::ReplayPaperHost,
        crate::model::paper::replay::ReplayPaperProfileId,
    ) -> Result<(), crate::host::paper::replay::ReplayPaperError>,
) -> Result<(), String> {
    let replay = host.replay_paper_mut().map_err(|error| error.to_string())?;
    let profile = replay
        .state()
        .runs
        .iter()
        .find(|run| run.context.id == run_id)
        .and_then(|run| run.ledgers.first())
        .map(|ledger| ledger.profile_id)
        .ok_or_else(|| tr!("The replay paper run was not found.").to_owned())?;
    apply(replay, profile).map_err(|error| error.to_string())
}

fn ticket_price(text: &str) -> Option<f64> {
    let decimal = degenview_brokers::model::ticket::parse_decimal(text)
        .ok()
        .flatten()?;
    let price = decimal.to_string().parse::<f64>().ok()?;
    (price.is_finite() && price > 0.0).then_some(price)
}

/// The quote a chart's last price is worth to the paper engine, or `None` when it must not be
/// traded on. The timestamp is when the price arrived, not when it is read; a price older than
/// its source's window is withheld, and a stock outside US hours is sent as closed so no order
/// fills at yesterday's close.
/// The quote-demand owner of workspace `workspace_id`'s paper pricing: clear of the sidebar's (the
/// tab id), the alert sheet's (`1 << 62`) and the symbol picker's (`1 << 61`).
pub(in crate::workspace) fn paper_quote_owner(workspace_id: u64) -> u64 {
    (1 << 60) + workspace_id
}

fn paper_quote(
    instrument_key: String,
    (symbol, source): (&str, DataSource),
    last: f64,
    data_ms: Option<i64>,
    now_ms: i64,
) -> Option<PaperQuote> {
    if !last.is_finite() || last <= 0.0 {
        return None;
    }
    let received_at = data_ms?;
    let is_market_open = match evaluate_freshness((symbol, source), received_at, now_ms) {
        Freshness::Live => true,
        Freshness::MarketClosed => false,
        _ => return None,
    };
    Some(PaperQuote {
        instrument_key,
        bid: None,
        ask: None,
        last: Some(last),
        timestamp: received_at,
        is_market_open,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::watchlist::quote::WatchlistQuote;
    use crate::workspace::chart::displayed_candles;
    use crate::workspace::test_support::{candle, empty_workspace};
    use degenview_market_core::Timeframe;
    use eframe::egui;
    use std::collections::HashMap;

    #[test]
    fn coinmarketcap_index_cards_and_crypto_market_caps_are_not_paper_markets() {
        assert!(!ChartWorkspace::supports_paper_trading(
            DataSource::CoinMarketCap
        ));
        assert!(!ChartWorkspace::supports_paper_trading(
            DataSource::CryptoCap
        ));
        assert!(!ChartWorkspace::supports_paper_trading(DataSource::Formula));
        assert!(ChartWorkspace::supports_paper_trading(DataSource::Binance));
        assert!(ChartWorkspace::supports_paper_trading(DataSource::Alpaca));
        assert!(ChartWorkspace::supports_paper_trading(
            DataSource::Polymarket
        ));
    }

    #[test]
    #[ignore = "writes pictures for visual review"]
    fn gallery_of_replay_paper_setup_and_review() {
        use crate::model::paper::replay::ReplayStrategyIdentity;
        use crate::ui::render_tests::Screen;

        let _restore = crate::ui::theme::RestoreDefaultTheme;
        let mut workspace = workspace_with_alpaca_chart(Timeframe::MINUTE_1, 200.0);
        let mut host = PaperHost::load(workspace.store.clone());
        let strategy = ReplayStrategyIdentity::manual();
        let first = host
            .replay_paper_mut()
            .unwrap()
            .register_profile(
                strategy.clone(),
                "Baseline".to_owned(),
                PaperCurrency::Usd,
                100_000.0,
                PaperAccountSettings::default(),
            )
            .unwrap();
        host.replay_paper_mut()
            .unwrap()
            .register_profile(
                strategy.clone(),
                "Higher fees".to_owned(),
                PaperCurrency::Usd,
                50_000.0,
                PaperAccountSettings {
                    commission: PaperCommissionConfiguration::FixedPerOrder { value: 2.0 },
                    ..PaperAccountSettings::default()
                },
            )
            .unwrap();
        let run = host
            .replay_paper_mut()
            .unwrap()
            .start_run(
                degenview_market_core::VenueSymbol::new(DataSource::Alpaca, "AAPL"),
                Timeframe::MINUTE_1,
                &candle(1_000, 200.0),
                strategy,
                &[first],
            )
            .unwrap();
        let shared = std::sync::Arc::new(std::sync::Mutex::new(host));

        workspace
            .replay
            .start(1_000, "AAPL", vec![1_000, 61_000], None);
        workspace.replay.paper_setup_open = true;
        workspace.replay.selected_paper_profiles = vec![first];
        let paper_info = crate::trading::model::VenueInfo {
            venue: TradingVenue::Paper,
            name: tr!("Paper Trading").to_owned(),
            kind: crate::trading::model::VenueKind::Simulated,
            summary: String::new(),
            needs_no_credentials: true,
        };
        let paper_bar = crate::ui::trade::panel_header::VenueBar {
            info: paper_info.clone(),
            state: crate::trading::model::BackendState::Ready,
            enabled: vec![paper_info],
        };
        for (name, size) in [
            ("narrow", egui::vec2(760.0, 540.0)),
            ("wide", egui::vec2(1280.0, 720.0)),
        ] {
            let mut setup_screen = Screen::new(size);
            let mut output = None;
            for _ in 0..3 {
                output = Some(setup_screen.run(vec![], |ui| {
                    crate::ui::theme::sync(ui.ctx());
                    workspace.show_replay_bar(ui, &shared);
                }));
            }
            let output = output.expect("one frame was drawn");
            assert!(
                crate::ui::render_tests::Screen::words(&output)
                    .iter()
                    .any(|word| word == tr!("Enable paper")),
                "the profile setup dialog is visible"
            );
            setup_screen.save(&format!("replay-paper-profile-selection-{name}"), output);

            let mut review_screen = Screen::new(size);
            let output = review_screen.run(vec![], |ui| {
                crate::ui::theme::sync(ui.ctx());
                workspace.show_replay_paper_panel(ui, &mut shared.lock().unwrap(), run, &paper_bar);
            });
            let words = Screen::words(&output);
            for tab in crate::ui::paper::tables::PaperTab::ALL {
                assert!(
                    words.iter().any(|word| word == tab.title()),
                    "replay Paper view shows the {} tab",
                    tab.title()
                );
            }
            assert!(
                words.iter().any(|word| word == tr!("Equity")),
                "replay Paper view shows account metrics"
            );
            review_screen.save(&format!("replay-paper-review-{name}"), output);
        }
    }

    #[test]
    fn paper_chart_entry_controls_are_visible_while_the_panel_is_open_without_an_account() {
        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::Store::open_in_memory().unwrap(),
        ));
        let host = PaperHost::load(store);
        let mut workspace = workspace_with_alpaca_chart(Timeframe::MINUTE_1, 200.0);
        workspace.trade.panel_visible = true;

        workspace.configure_paper_cards(&host);

        assert!(workspace.charts[0].chart.paper.trading_enabled);
        assert!(
            !workspace.charts[0].chart.paper.show_markers,
            "position/order overlays still need an account and their chart preference"
        );
        workspace.trade.panel_visible = false;
        workspace.configure_paper_cards(&host);
        assert!(!workspace.charts[0].chart.paper.trading_enabled);
    }

    #[test]
    fn replay_prices_never_enter_the_ordinary_paper_quote_book() {
        let mut workspace = workspace_with_alpaca_chart(Timeframe::MINUTE_1, 200.0);
        let chart = workspace.charts.last_mut().unwrap();
        chart.candles = vec![candle(1_000, 100.0), candle(2_000, 200.0)];
        chart.last_data_ms = Some(crate::clock::now_ms());
        workspace
            .replay
            .start(1_000, "AAPL", vec![1_000, 2_000], None);
        workspace.trade.panel_visible = true;
        let mut host = PaperHost::load(workspace.store.clone());

        assert_eq!(
            displayed_candles(&workspace.charts[0].candles, workspace.replay.cut_ms())[0].close,
            100.0,
            "the replay chart is showing historical prices"
        );
        workspace.sync_paper_quotes(&mut host);

        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[0]);
        assert!(
            !host.snapshot().quotes.contains_key(&instrument.key),
            "replay candles are owned by the separate replay paper host"
        );
    }

    #[test]
    fn pip_source_quotes_continue_evaluating_paper_stop_loss_legs() {
        use crate::model::paper::{PaperOrderRequest, PaperOrderType, PaperTimeInForce};

        let mut workspace = empty_workspace(7);
        workspace.shared_timeframe = Timeframe::MINUTE_1;
        let added = workspace.add_chart_for(
            &InstrumentId::new(DataSource::Binance, "BTCUSDT"),
            &egui::Context::default(),
        );
        let chart_id = added.chart_id;
        let now = crate::clock::now_ms().saturating_sub(5_000);
        let index = workspace.chart_index(chart_id).unwrap();
        {
            let chart = &mut workspace.charts[index];
            chart.candles = vec![candle(now - 60_000, 100.0)];
            chart.last_data_ms = Some(now);
        }

        let mut host = PaperHost::load(workspace.store.clone());
        let account_id = host.ensure_default_account().unwrap().unwrap();
        workspace.trade.panel_visible = true;
        workspace.sync_paper_quotes_for_chart(&mut host, Some(chart_id));
        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[index]);
        host.submit(PaperOrderRequest {
            account_id,
            instrument,
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Market,
            quantity: 1.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: Some(120.0),
            stop_loss: Some(90.0),
        })
        .unwrap();
        assert_eq!(host.snapshot().positions.len(), 1);
        assert_eq!(host.snapshot().working_brackets(account_id).len(), 1);

        let chart = &mut workspace.charts[index];
        chart.candles = vec![candle(now + 60_000, 80.0)];
        chart.last_data_ms = Some(now + 1_000);
        chart.last_paper_quote = None;
        workspace.sync_paper_quotes_for_chart(&mut host, Some(chart_id));

        assert!(host.snapshot().positions.is_empty());
        assert!(host.snapshot().working_brackets(account_id).is_empty());
        assert_eq!(host.snapshot().closed_trades.len(), 1);

        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[index]);
        host.submit(PaperOrderRequest {
            account_id,
            instrument,
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Market,
            quantity: 1.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: Some(100.0),
            stop_loss: Some(70.0),
        })
        .unwrap();
        assert_eq!(host.snapshot().positions.len(), 1);
        assert_eq!(host.snapshot().working_brackets(account_id).len(), 1);
        let chart = &mut workspace.charts[index];
        chart.candles = vec![candle(now + 120_000, 110.0)];
        chart.last_data_ms = Some(crate::clock::now_ms());
        chart.last_paper_quote = None;
        workspace.sync_paper_quotes_for_chart(&mut host, Some(chart_id));

        assert!(host.snapshot().positions.is_empty());
        assert!(host.snapshot().working_brackets(account_id).is_empty());
        assert_eq!(host.snapshot().closed_trades.len(), 2);
    }

    #[test]
    fn paper_ticket_bracket_draft_projects_stop_limit_and_protection_levels() {
        let mut draft = TradeDraft::new(Side::Buy);
        draft.class = OrderClass::StopLimit;
        draft.size_text = "2".to_owned();
        draft.price_text = "100.25".to_owned();
        draft.stop_text = "101".to_owned();
        draft.bracket = true;
        draft.take_profit_text = "120".to_owned();
        draft.stop_loss_text = "90".to_owned();
        let key = draft.key();

        let projection = ChartWorkspace::paper_bracket_draft(
            7,
            Some(1),
            PaperInstrument::chart("BTCUSDT", "BTC/USDT", DataSource::Binance),
            &key,
            &draft,
            None,
        )
        .unwrap();

        assert_eq!(projection.chart_id, 7);
        assert_eq!(projection.draft_key, key);
        assert_eq!(projection.quantity, Some(2.0));
        assert_eq!(
            projection
                .levels
                .iter()
                .map(|level| level.field)
                .collect::<Vec<_>>(),
            [
                Some(DraftField::StopPrice),
                Some(DraftField::Price),
                Some(DraftField::TakeProfit),
                Some(DraftField::StopLoss),
            ]
        );
        assert_eq!(
            projection
                .levels
                .iter()
                .map(|level| level.price)
                .collect::<Vec<_>>(),
            [101.0, 100.25, 120.0, 90.0]
        );
    }

    #[test]
    fn a_new_bracket_ticket_gets_drag_handles_at_the_current_reference_price() {
        let mut draft = TradeDraft::new(Side::Buy);
        draft.bracket = true;
        let instrument = PaperInstrument::chart("BTCUSDT", "BTC/USDT", DataSource::Binance);
        for invalid in ["", "0", "-1", "invalid", "0.00000000001"] {
            draft.size_text = invalid.to_owned();
            assert!(
                ChartWorkspace::paper_bracket_draft(
                    7,
                    Some(1),
                    instrument.clone(),
                    &draft.key(),
                    &draft,
                    Some(100.0)
                )
                .is_none(),
                "draft chart bracket was visible for {invalid:?}"
            );
        }
        draft.size_text = "2".to_owned();

        let projection = ChartWorkspace::paper_bracket_draft(
            7,
            Some(1),
            instrument,
            &draft.key(),
            &draft,
            Some(100.0),
        )
        .unwrap();

        assert_eq!(projection.quantity, Some(2.0));
        assert_eq!(
            projection
                .levels
                .iter()
                .map(|level| (level.field, level.price, level.placeholder))
                .collect::<Vec<_>>(),
            [
                (None, 100.0, false),
                (Some(DraftField::TakeProfit), 100.0, true),
                (Some(DraftField::StopLoss), 100.0, true),
            ]
        );
    }

    #[test]
    fn a_market_ticket_uses_its_current_quote_for_the_fixed_entry() {
        let mut draft = TradeDraft::new(Side::Buy);
        draft.size_text = "2".to_owned();
        draft.class = OrderClass::Market;
        draft.bracket = true;
        draft.price_text = "90".to_owned();
        let projection = ChartWorkspace::paper_bracket_draft(
            7,
            Some(1),
            PaperInstrument::chart("BTCUSDT", "BTC/USDT", DataSource::Binance),
            &draft.key(),
            &draft,
            Some(100.0),
        )
        .unwrap();
        assert_eq!(projection.entry_reference, Some(100.0));
        assert!(
            projection.levels.iter().any(|level| {
                level.field.is_none() && level.price == 100.0 && !level.placeholder
            })
        );
    }

    #[test]
    fn ticket_entry_remains_on_chart_when_brackets_are_disabled() {
        let mut draft = TradeDraft::new(Side::Buy);
        draft.size_text = "2".to_owned();
        draft.price_text = "100".to_owned();
        draft.bracket = false;
        draft.take_profit_text = "120".to_owned();
        let projection = ChartWorkspace::paper_bracket_draft(
            7,
            Some(1),
            PaperInstrument::chart("BTCUSDT", "BTC/USDT", DataSource::Binance),
            &draft.key(),
            &draft,
            None,
        )
        .unwrap();
        assert_eq!(projection.levels.len(), 1);
        assert_eq!(projection.levels[0].field, Some(DraftField::Price));
    }

    #[test]
    fn chart_bracket_changes_are_refused_during_replay() {
        let store = std::sync::Arc::new(std::sync::Mutex::new(
            crate::store::Store::open_in_memory().unwrap(),
        ));
        let mut host = PaperHost::load(store);
        let before = host.snapshot().clone();
        let failures = ChartWorkspace::apply_paper_overlay_actions(
            &mut host,
            vec![PaperOverlayAction::ModifyBracket {
                chart_id: 1,
                edit: crate::model::paper::PaperBracketEdit {
                    account_id: 1,
                    instrument_key: "Binance:BTCUSDT".to_owned(),
                    oco_group_id: 3,
                    parent_order_id: 2,
                    signed_position_quantity: 1.0,
                    position_updated_at: 4,
                    average_entry_price: 100.0,
                    take_profit: None,
                    stop_loss: None,
                    take_profit_price: Some(120.0),
                    stop_loss_price: None,
                },
            }],
            true,
            None,
            false,
        );

        assert_eq!(
            failures,
            vec![tr!("Paper orders are not available during replay.").to_owned()]
        );
        let order_failures = ChartWorkspace::apply_paper_overlay_actions(
            &mut host,
            vec![PaperOverlayAction::ModifyOrder {
                order_id: 1,
                price: 99.0,
            }],
            true,
            None,
            false,
        );
        assert_eq!(
            order_failures,
            vec![tr!("Paper orders are not available during replay.").to_owned()]
        );
        let challenge_order_failures = ChartWorkspace::apply_paper_overlay_actions(
            &mut host,
            vec![PaperOverlayAction::CancelOrder(1)],
            true,
            None,
            true,
        );
        assert_ne!(
            challenge_order_failures,
            vec![tr!("Paper orders are not available during replay.").to_owned()],
            "challenge replay routes chart order actions to the challenge Paper account"
        );
        assert_eq!(host.snapshot(), &before);
    }

    #[test]
    fn applying_one_proposed_leg_persists_it_and_rebases_the_other() {
        use crate::model::paper::{PaperOrderRequest, PaperOrderType, PaperTimeInForce};
        let mut workspace = empty_workspace(7);
        let store = workspace.store.clone();
        let mut host = PaperHost::load(store.clone());
        let account_id = host.ensure_default_account().unwrap().unwrap();
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
        workspace.trade.panel_visible = true;
        workspace.trade.venue = TradingVenue::Paper;
        let chart_id = workspace.charts[0].id;
        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[0]);
        host.process_quote(PaperQuote {
            instrument_key: instrument.key.clone(),
            bid: Some(99.5),
            ask: Some(100.5),
            last: Some(100.0),
            timestamp: crate::clock::now_ms(),
            is_market_open: true,
        })
        .unwrap();
        host.submit(PaperOrderRequest {
            account_id,
            instrument,
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Market,
            quantity: 1.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: Some(120.0),
            stop_loss: Some(50.0),
        })
        .unwrap();
        let bracket = host.snapshot().working_brackets(account_id).remove(0);
        let proposal = bracket.edit(Some(125.0), Some(45.0)).unwrap();
        workspace.open_paper_position(
            &host,
            Some(chart_id),
            account_id,
            &bracket.instrument_key,
            &ctx,
        );
        workspace.configure_paper_cards(&host);
        workspace.charts[0].chart.paper.bracket_proposal = Some(proposal.clone());
        workspace
            .apply_paper_bracket_leg(
                &mut host,
                chart_id,
                proposal.clone(),
                PaperOrderRole::TakeProfit,
            )
            .unwrap();
        let stored = store.lock().unwrap().paper_trading().unwrap();
        let bracket = stored.working_brackets(account_id).remove(0);
        assert_eq!(bracket.take_profit.as_ref().unwrap().price, 125.0);
        assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 50.0);
        let remaining = workspace.charts[0]
            .chart
            .paper
            .bracket_proposal
            .clone()
            .unwrap();
        assert!(remaining.matches(&bracket));
        assert_eq!(
            (remaining.take_profit_price, remaining.stop_loss_price),
            (None, Some(45.0))
        );
        assert!(
            workspace
                .apply_paper_bracket_leg(&mut host, chart_id, proposal, PaperOrderRole::StopLoss,)
                .is_err(),
            "a stale checkmark cannot apply an old fingerprint"
        );
        workspace
            .apply_paper_bracket_leg(&mut host, chart_id, remaining, PaperOrderRole::StopLoss)
            .unwrap();
        let stored = store.lock().unwrap().paper_trading().unwrap();
        let bracket = stored.working_brackets(account_id).remove(0);
        assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 45.0);
        assert!(workspace.charts[0].chart.paper.bracket_proposal.is_none());

        let pending = bracket.edit(Some(130.0), None).unwrap();
        workspace.charts[0].chart.paper.bracket_proposal = Some(pending.clone());
        workspace
            .cancel_paper_bracket_leg(&mut host, chart_id, pending, PaperOrderRole::StopLoss)
            .unwrap();
        let stored = store.lock().unwrap().paper_trading().unwrap();
        let bracket = stored.working_brackets(account_id).remove(0);
        assert!(bracket.stop_loss.is_none());
        assert_eq!(bracket.take_profit.as_ref().unwrap().price, 125.0);
        let pending = workspace.charts[0]
            .chart
            .paper
            .bracket_proposal
            .clone()
            .unwrap();
        assert!(pending.matches(&bracket));
        assert_eq!(pending.take_profit_price, Some(130.0));
        workspace
            .apply_paper_bracket_leg(&mut host, chart_id, pending, PaperOrderRole::TakeProfit)
            .unwrap();

        let bracket = host.snapshot().working_brackets(account_id).remove(0);
        let invalid = bracket.edit(Some(90.0), None).unwrap();
        workspace.charts[0].chart.paper.bracket_proposal = Some(invalid.clone());
        let before = host.snapshot().clone();
        assert!(
            workspace
                .apply_paper_bracket_leg(&mut host, chart_id, invalid, PaperOrderRole::TakeProfit,)
                .is_err()
        );
        assert_eq!(host.snapshot(), &before);
        assert!(workspace.charts[0].chart.paper.bracket_proposal.is_none());
    }

    #[test]
    fn first_position_bracket_protects_the_whole_remaining_quantity_and_rebases() {
        use crate::model::paper::{PaperOrderRequest, PaperOrderType, PaperTimeInForce};
        let mut workspace = empty_workspace(7);
        let store = workspace.store.clone();
        let mut host = PaperHost::load(store.clone());
        let account_id = host.ensure_default_account().unwrap().unwrap();
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
        workspace.trade.panel_visible = true;
        workspace.trade.venue = TradingVenue::Paper;
        let chart_id = workspace.charts[0].id;
        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[0]);
        host.process_quote(PaperQuote {
            instrument_key: instrument.key.clone(),
            bid: Some(99.5),
            ask: Some(100.5),
            last: Some(100.0),
            timestamp: crate::clock::now_ms(),
            is_market_open: true,
        })
        .unwrap();
        host.submit(PaperOrderRequest {
            account_id,
            instrument: instrument.clone(),
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Market,
            quantity: 2.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        })
        .unwrap();
        host.submit(PaperOrderRequest {
            account_id,
            instrument,
            side: PaperOrderSide::Sell,
            kind: PaperOrderType::Market,
            quantity: 0.75,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: None,
            stop_loss: None,
        })
        .unwrap();

        let instrument_key = ChartWorkspace::paper_instrument(&workspace.charts[0]).key;
        workspace.open_paper_position(&host, Some(chart_id), account_id, &instrument_key, &ctx);
        workspace.configure_paper_cards(&host);
        let unprotected = workspace.charts[0].chart.paper.brackets[0].clone();
        assert!(unprotected.is_unprotected_position());
        assert_eq!(unprotected.protected_quantity, 1.25);
        let proposal = unprotected.edit(Some(125.0), Some(80.0)).unwrap();
        workspace.charts[0].chart.paper.bracket_proposal = Some(proposal.clone());
        workspace
            .apply_paper_bracket_leg(&mut host, chart_id, proposal, PaperOrderRole::TakeProfit)
            .unwrap();

        let persisted = store.lock().unwrap().paper_trading().unwrap();
        let group = persisted.working_brackets(account_id).remove(0);
        assert_ne!(
            group.oco_group_id,
            crate::model::paper::UNPROTECTED_BRACKET_GROUP_ID
        );
        assert_eq!(group.take_profit.as_ref().unwrap().price, 125.0);
        assert_eq!(group.take_profit.as_ref().unwrap().remaining_quantity, 1.25);
        assert!(group.stop_loss.is_none());
        let remaining = workspace.charts[0]
            .chart
            .paper
            .bracket_proposal
            .clone()
            .unwrap();
        assert!(remaining.matches(&group));
        assert_eq!(
            (remaining.take_profit_price, remaining.stop_loss_price),
            (None, Some(80.0))
        );
        workspace
            .apply_paper_bracket_review(&mut host, chart_id, remaining)
            .unwrap();

        let persisted = store.lock().unwrap().paper_trading().unwrap();
        let group = persisted.working_brackets(account_id).remove(0);
        assert_eq!(group.protected_quantity, 1.25);
        assert_eq!(group.take_profit.as_ref().unwrap().price, 125.0);
        assert_eq!(group.stop_loss.as_ref().unwrap().price, 80.0);
        assert_eq!(group.stop_loss.as_ref().unwrap().remaining_quantity, 1.25);
        assert!(persisted.unprotected_brackets(account_id).is_empty());
        assert!(persisted.integrity_issues().is_empty());
        assert!(workspace.charts[0].chart.paper.bracket_proposal.is_none());
    }

    #[test]
    fn pending_chart_edits_persist_and_reject_stale_fingerprints() {
        use crate::model::paper::{
            PaperOrderRequest, PaperOrderType, PaperPendingBracketEdit, PaperTimeInForce,
        };
        let mut workspace = empty_workspace(7);
        let store = workspace.store.clone();
        let mut host = PaperHost::load(store.clone());
        let account_id = host.ensure_default_account().unwrap().unwrap();
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
        workspace.trade.panel_visible = true;
        workspace.trade.venue = TradingVenue::Paper;
        let chart_id = workspace.charts[0].id;
        let instrument = ChartWorkspace::paper_instrument(&workspace.charts[0]);
        host.submit(PaperOrderRequest {
            account_id,
            instrument,
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Limit,
            quantity: 1.0,
            limit_price: Some(100.0),
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: Some(120.0),
            stop_loss: Some(80.0),
        })
        .unwrap();
        workspace.configure_paper_cards(&host);
        let expected = workspace.charts[0].chart.paper.pending_brackets[0].clone();
        let edit = PaperPendingBracketEdit {
            expected,
            role: PaperOrderRole::TakeProfit,
            price: Some(125.0),
        };
        workspace.charts[0].chart.paper.pending_bracket_proposal = Some(edit.clone());
        workspace
            .apply_pending_paper_bracket_edit(&mut host, chart_id, edit, true)
            .unwrap();
        let stored = store.lock().unwrap().paper_trading().unwrap();
        let pending = stored.pending_brackets(account_id).remove(0);
        assert_eq!(
            pending
                .take_profit
                .as_ref()
                .and_then(|order| order.limit_price),
            Some(125.0)
        );
        assert_eq!(
            pending
                .stop_loss
                .as_ref()
                .and_then(|order| order.stop_price),
            Some(80.0)
        );
        assert!(
            workspace.charts[0]
                .chart
                .paper
                .pending_bracket_proposal
                .is_none()
        );

        workspace.configure_paper_cards(&host);
        let expected = workspace.charts[0].chart.paper.pending_brackets[0].clone();
        let remove = PaperPendingBracketEdit {
            expected: expected.clone(),
            role: PaperOrderRole::StopLoss,
            price: None,
        };
        workspace
            .apply_pending_paper_bracket_edit(&mut host, chart_id, remove, false)
            .unwrap();
        let after_remove = host.snapshot().pending_brackets(account_id).remove(0);
        assert!(after_remove.stop_loss.is_none());
        assert_eq!(
            after_remove
                .take_profit
                .as_ref()
                .and_then(|order| order.limit_price),
            Some(125.0)
        );

        workspace.configure_paper_cards(&host);
        let expected = workspace.charts[0].chart.paper.pending_brackets[0].clone();
        let stale_edit = PaperPendingBracketEdit {
            expected: expected.clone(),
            role: PaperOrderRole::TakeProfit,
            price: Some(130.0),
        };
        workspace.charts[0].chart.paper.pending_bracket_proposal = Some(stale_edit.clone());
        host.modify_pending_bracket(PaperPendingBracketEdit {
            expected,
            role: PaperOrderRole::TakeProfit,
            price: Some(126.0),
        })
        .unwrap();
        let before_stale_apply = host.snapshot().clone();
        assert!(
            workspace
                .apply_pending_paper_bracket_edit(&mut host, chart_id, stale_edit, true)
                .is_err()
        );
        assert_eq!(host.snapshot(), &before_stale_apply);
    }

    #[test]
    fn quote_carries_the_arrival_time_not_the_read_time() {
        let quote = paper_quote(
            "binance:BTCUSDT".into(),
            ("BTCUSDT", DataSource::Binance),
            10.0,
            Some(9_000),
            10_000,
        )
        .expect("fresh price");
        assert_eq!(quote.timestamp, 9_000);
        assert!(quote.is_market_open);
    }

    #[test]
    fn a_price_older_than_its_window_is_withheld() {
        // Binance allows 45 s.
        assert!(
            paper_quote(
                "binance:BTCUSDT".into(),
                ("BTCUSDT", DataSource::Binance),
                10.0,
                Some(0),
                46_000
            )
            .is_none()
        );
        assert!(
            paper_quote(
                "binance:BTCUSDT".into(),
                ("BTCUSDT", DataSource::Binance),
                10.0,
                None,
                1_000
            )
            .is_none()
        );
    }

    #[test]
    fn a_stock_outside_us_hours_is_sent_as_closed() {
        // 2026-11-01 is a Sunday.
        let sunday = 1_793_491_200_000_i64;
        let quote = paper_quote(
            "alpaca:AAPL".into(),
            ("AAPL", DataSource::Alpaca),
            200.0,
            Some(sunday),
            sunday + 1_000,
        )
        .expect("quote");
        assert!(!quote.is_market_open);
        // The same instant on a 24/7 venue is open.
        let crypto = paper_quote(
            "binance:BTCUSDT".into(),
            ("BTCUSDT", DataSource::Binance),
            1.0,
            Some(sunday),
            sunday + 1_000,
        )
        .expect("quote");
        assert!(crypto.is_market_open);
    }

    #[test]
    fn a_snapshot_of_an_old_tick_is_stamped_with_the_ticks_time() {
        let tick = WatchlistQuote {
            timestamp_ms: Some(1_000),
            ..snapshot(Some(50.95), Freshness::Live)
        };
        let stamp = |source| {
            snapshot_quote("x".into(), ("EURUSD", source), Some(&tick), 100_000)
                .expect("quote")
                .timestamp
        };
        assert_eq!(stamp(DataSource::Biquote), 1_000);
        assert_eq!(stamp(DataSource::Tiingo), 1_000);
        // Alpaca's time is its last trade's, which says nothing against the price still standing.
        assert_eq!(stamp(DataSource::Alpaca), 100_000);
    }

    fn snapshot(last: Option<f64>, freshness: Freshness) -> WatchlistQuote {
        WatchlistQuote {
            last,
            freshness,
            ..WatchlistQuote::default()
        }
    }

    // 2024-01-15 (Monday) 15:00 UTC = 10:00 in New York.
    const TRADING: i64 = 1_705_330_800_000;
    const AAPL: (&str, DataSource) = ("AAPL", DataSource::Alpaca);

    #[test]
    fn a_current_snapshot_prices_a_late_chart_stamped_with_the_read_time() {
        let live = snapshot(Some(200.0), Freshness::Live);
        let quote =
            snapshot_quote("alpaca:AAPL".into(), AAPL, Some(&live), TRADING).expect("quote");
        assert_eq!(quote.last, Some(200.0));
        assert_eq!(quote.timestamp, TRADING);
        assert!(quote.is_market_open);
        let closed = snapshot(Some(200.0), Freshness::MarketClosed);
        let quote =
            snapshot_quote("alpaca:AAPL".into(), AAPL, Some(&closed), TRADING).expect("quote");
        assert!(!quote.is_market_open);
    }

    #[test]
    fn a_snapshot_still_labelled_live_fills_nothing_once_the_market_stops() {
        let live = snapshot(Some(2_650.0), Freshness::Live);
        let gold = ("GC=F", DataSource::Yahoo);
        let open_at = |now| {
            snapshot_quote("yahoo:GC=F".into(), gold, Some(&live), now)
                .expect("quote")
                .is_market_open
        };
        // Gold rests 17:00 to 18:00 in New York, published 10 minutes late.
        let five_pm = TRADING + 7 * 3_600_000;
        assert!(open_at(five_pm + 9 * 60_000));
        assert!(!open_at(five_pm + 11 * 60_000));
    }

    #[test]
    fn a_snapshot_that_is_stale_missing_or_unpriced_is_withheld() {
        for quote in [
            Some(snapshot(Some(200.0), Freshness::Stale)),
            Some(snapshot(Some(200.0), Freshness::Unavailable)),
            Some(snapshot(None, Freshness::Live)),
            Some(snapshot(Some(0.0), Freshness::Live)),
            Some(snapshot(Some(f64::NAN), Freshness::Live)),
            None,
        ] {
            assert!(snapshot_quote("alpaca:AAPL".into(), AAPL, quote.as_ref(), TRADING).is_none());
        }
    }

    /// What the paper host holds for the instrument after the workspace synced its charts.
    fn synced_last(workspace: &mut ChartWorkspace, symbol: &str) -> Option<f64> {
        let mut host = PaperHost::load(workspace.store.clone());
        workspace.trade.panel_visible = true;
        workspace.sync_paper_quotes(&mut host);
        let key = PaperInstrument::chart(symbol, symbol, DataSource::Alpaca).key;
        host.snapshot()
            .quotes
            .get(&key)
            .and_then(|quote| quote.last)
    }

    #[test]
    fn a_prediction_market_ordered_from_the_sheet_goes_by_its_question() {
        use crate::trading::backend::TradingBackend;
        use crate::trading::draft::TradeDraft;
        use crate::trading::model::{MarketAccess, OrderClass};
        use crate::trading::paper::backend::{PaperBackend, order_row};
        use degenview_brokers::{MarketRef, Side};
        use std::sync::{Arc, Mutex};
        let token = "55115078421062885512";
        let mut workspace = empty_workspace(7);
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Polymarket, token), &ctx);
        let chart = workspace.charts.last_mut().expect("chart");
        chart.set_prediction("Will it rain?".to_owned(), Vec::new());

        let host = Arc::new(Mutex::new(PaperHost::load(workspace.store.clone())));
        {
            let mut host = host.lock().unwrap();
            host.ensure_default_account().expect("account");
            workspace.sync_paper_quotes(&mut host);
        }
        // The sheet names the market by source and id alone.
        let backend = PaperBackend::new(Arc::clone(&host));
        let market = MarketRef {
            source: "polymarket".to_owned(),
            symbol: token.to_owned(),
        };
        let mut draft = TradeDraft::new(Side::Buy);
        draft.class = OrderClass::Limit;
        draft.price_text = "0.4".to_owned();
        draft.size_text = "10".to_owned();
        let binding = backend.binding();
        let _ = backend.submit(&market, &draft, &binding);

        // The order sheet's words for the market: its question, and shares of it.
        let MarketAccess::Ready(rules) = backend.market(&market) else {
            panic!("a prediction market can be paper traded");
        };
        assert_eq!(rules.name, "Will it rain?");
        assert_eq!(rules.base_asset, "shares");

        let host = host.lock().unwrap();
        let order = &host.snapshot().orders[0];
        assert_eq!(order_row(order).name, "Will it rain?");
        assert_eq!(order_row(order).market, token);
        // And so is the chart in a question an MCP client's change asks.
        let chart = workspace.charts[0].id;
        let question = crate::host::mcp::confirmation::remove_chart(&workspace, chart)
            .expect("a chart to remove");
        assert!(
            question.target.starts_with("Will it rain?"),
            "{}",
            question.target
        );
    }

    fn workspace_with_alpaca_chart(timeframe: Timeframe, close: f64) -> ChartWorkspace {
        let mut workspace = empty_workspace(7);
        workspace.shared_timeframe = timeframe;
        let ctx = egui::Context::default();
        workspace.add_chart_for(&InstrumentId::new(DataSource::Alpaca, "AAPL"), &ctx);
        let chart = workspace.charts.last_mut().expect("chart");
        chart.candles = vec![candle(1_000, close)];
        chart.last_data_ms = Some(crate::clock::now_ms());
        workspace
    }

    fn book_quote(workspace: &ChartWorkspace, quote: WatchlistQuote) {
        let key = InstrumentId::new(DataSource::Alpaca, "AAPL").key();
        workspace.quote_book.apply(HashMap::from([(key, quote)]));
    }

    #[test]
    fn a_daily_alpaca_chart_never_prices_paper_with_its_late_close() {
        let mut workspace = workspace_with_alpaca_chart(Timeframe::DAY_1, 150.0);
        assert_eq!(synced_last(&mut workspace, "AAPL"), None);
    }

    #[test]
    fn a_daily_alpaca_chart_is_priced_from_the_real_time_snapshot() {
        let mut workspace = workspace_with_alpaca_chart(Timeframe::DAY_1, 150.0);
        book_quote(&workspace, snapshot(Some(151.5), Freshness::Live));
        assert_eq!(synced_last(&mut workspace, "AAPL"), Some(151.5));
    }

    #[test]
    fn a_stale_snapshot_does_not_price_a_daily_alpaca_chart() {
        let mut workspace = workspace_with_alpaca_chart(Timeframe::DAY_1, 150.0);
        book_quote(&workspace, snapshot(Some(151.5), Freshness::Stale));
        assert_eq!(synced_last(&mut workspace, "AAPL"), None);
    }

    #[test]
    fn an_intraday_alpaca_chart_still_prices_paper_with_its_own_close() {
        let mut workspace = workspace_with_alpaca_chart(Timeframe::HOUR_1, 150.0);
        book_quote(&workspace, snapshot(Some(151.5), Freshness::Live));
        // Weekends and nights read as closed but current: the close still prices the order.
        assert_eq!(synced_last(&mut workspace, "AAPL"), Some(150.0));
    }

    #[test]
    fn a_biquote_order_fills_from_the_quote_only_while_the_market_is_open() {
        use crate::model::paper::{
            PaperAccountSettings, PaperOrderRequest, PaperOrderSide, PaperOrderStatus,
            PaperOrderType, PaperTimeInForce,
        };

        for (freshness, filled) in [(Freshness::Live, true), (Freshness::MarketClosed, false)] {
            let mut workspace = empty_workspace(7);
            workspace.shared_timeframe = Timeframe::MINUTE_1;
            let market = InstrumentId::new(DataSource::Biquote, "BTCUSD");
            workspace.add_chart_for(&market, &egui::Context::default());
            let chart = workspace.charts.last_mut().expect("chart");
            // The chart's own close is not the price an order takes.
            chart.candles = vec![candle(1_000, 100.0)];
            chart.last_data_ms = Some(crate::clock::now_ms());
            let instrument = ChartWorkspace::paper_instrument(chart);

            let mut host = PaperHost::load(workspace.store.clone());
            workspace.trade.panel_visible = true;
            let account_id = host
                .create_account(
                    "Main",
                    PaperCurrency::Usd,
                    100_000.0,
                    PaperAccountSettings::default(),
                )
                .expect("account");
            let quote = WatchlistQuote {
                timestamp_ms: Some(crate::clock::now_ms()),
                ..snapshot(Some(120.0), freshness)
            };
            workspace
                .quote_book
                .apply(HashMap::from([(market.key(), quote)]));
            workspace.sync_paper_quotes(&mut host);
            host.submit(PaperOrderRequest {
                account_id,
                instrument,
                side: PaperOrderSide::Buy,
                kind: PaperOrderType::Market,
                quantity: 0.5,
                limit_price: None,
                stop_price: None,
                time_in_force: PaperTimeInForce::GoodTilCanceled,
                take_profit: None,
                stop_loss: None,
            })
            .expect("order taken");

            let book = host.snapshot();
            assert_eq!(book.positions.len(), usize::from(filled), "{freshness:?}");
            assert_eq!(
                book.fills.first().map(|fill| fill.price.round()),
                filled.then_some(120.0),
                "{freshness:?}"
            );
            assert_eq!(
                book.orders[0].status == PaperOrderStatus::Filled,
                filled,
                "{freshness:?}"
            );
        }
    }

    #[test]
    fn paper_ticket_reference_follows_the_replay_slice() {
        let candles = vec![
            candle(1_000, 10.0),
            candle(2_000, 20.0),
            candle(3_000, 30.0),
        ];
        assert_eq!(
            displayed_candles(&candles, None).last().unwrap().close,
            30.0
        );
        assert_eq!(
            displayed_candles(&candles, Some(2_500))
                .last()
                .unwrap()
                .close,
            20.0
        );
        assert!(displayed_candles(&candles, Some(500)).is_empty());
    }
}
