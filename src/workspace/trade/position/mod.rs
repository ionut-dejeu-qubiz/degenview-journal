//! Transient selection of a position, including the handoff from an accepted order to its fill.

use degenview_brokers::MarketRef;

use crate::host::paper::PaperHost;
use crate::model::broker::venue::TradingVenue;
use crate::model::paper::{
    PaperOrder, PaperOrderSide, PaperOrderStatus, PaperPosition, PaperTradingSnapshot,
};
use crate::trading::model::Binding;
use crate::workspace::ChartWorkspace;

#[derive(PartialEq, Eq)]
pub(super) struct TradeContext {
    chart_id: u64,
    market: MarketRef,
    venue: TradingVenue,
    binding: Binding,
}

#[cfg(test)]
mod tests;

pub(super) struct Submission {
    context: TradeContext,
    order_id: Option<String>,
    expects_attached_bracket: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PaperPositionEditor {
    pub chart_id: u64,
    pub account_id: u64,
    pub instrument_key: String,
    pub opened_at: i64,
}

impl PaperPositionEditor {
    pub fn matches(&self, position: &PaperPosition) -> bool {
        self.account_id == position.account_id
            && self.instrument_key == position.instrument.key
            && self.opened_at == position.opened_at
    }
}

/// Follow fills within the current position's lifetime. Reductions and fills from an
/// earlier position on the same market cannot open this editor.
fn position_opened_by<'a>(
    snapshot: &'a PaperTradingSnapshot,
    order: &PaperOrder,
) -> Option<&'a PaperPosition> {
    let buy = order.side == PaperOrderSide::Buy;
    let position = snapshot.positions.iter().find(|position| {
        position.account_id == order.account_id
            && position.instrument.key == order.instrument.key
            && position.quantity() > 0.0
            && (position.signed_quantity > 0.0) == buy
    })?;
    let mut remaining = position.quantity();
    for fill in snapshot.fills.iter().rev().filter(|fill| {
        fill.account_id == order.account_id && fill.instrument.key == order.instrument.key
    }) {
        if fill.timestamp < position.opened_at {
            break;
        }
        if fill.order_id == order.id {
            return Some(position);
        }
        // Fill order disambiguates a close and reopen even if timestamps share a millisecond.
        if (fill.side == PaperOrderSide::Buy) == buy {
            remaining -= fill.quantity;
            if remaining <= position.instrument.quantity_increment * 1e-8 {
                break;
            }
        } else {
            remaining += fill.quantity;
        }
    }
    None
}

impl ChartWorkspace {
    pub(super) fn trade_context(&self, binding: Binding) -> Option<TradeContext> {
        if !self.trade.panel_visible || self.replay.is_engaged() {
            return None;
        }
        let chart = self.focused_market_chart()?;
        Some(TradeContext {
            chart_id: chart.id,
            market: MarketRef {
                source: chart.source.watchlist_slug().to_lowercase(),
                symbol: chart.symbol.clone(),
            },
            venue: self.trade.venue,
            binding,
        })
    }

    fn current_trade_context(&self) -> Option<TradeContext> {
        let backend = self.trade.hub.as_ref()?.backend(self.trade.venue)?;
        self.trade_context(backend.binding())
    }

    pub(super) fn validate_broker_position_editor(&mut self) {
        if let Some(editor) = &self.trade.broker_position_context
            && (self.current_trade_context().as_ref() != Some(editor)
                || !self.trade.broker_panel.has_dialog())
        {
            self.trade.broker_position_context = None;
            self.trade.broker_panel.close_order_entry();
            self.trade.broker_panel.focus_position(None);
        }
    }

    pub(super) fn track_trade_submission(&mut self, binding: Binding) {
        let draft = &self.trade.sheet.draft;
        self.trade.submission = self.trade_context(binding).map(|context| Submission {
            context,
            order_id: None,
            expects_attached_bracket: draft.bracket
                && !draft.take_profit_text.trim().is_empty()
                && !draft.stop_loss_text.trim().is_empty(),
        });
    }

    pub(super) fn finish_trade_submission(&mut self, order_id: Option<String>) {
        let Some(order_id) = order_id else {
            self.trade.submission = None;
            return;
        };
        let current = self.current_trade_context();
        if let Some(submission) = &mut self.trade.submission
            && current.as_ref() == Some(&submission.context)
        {
            submission.order_id = Some(order_id);
            self.trade.sheet_visible = false;
            if self.trade.venue.is_live() && !submission.expects_attached_bracket {
                self.trade.submission = None;
            }
        } else {
            self.trade.submission = None;
        }
    }

    pub(super) fn poll_trade_position(&mut self, paper: &std::sync::Mutex<PaperHost>) {
        if self.trade.paper_position.is_some() {
            let paper = degenview_market_core::lock::lock(paper);
            self.validate_paper_position_editor(&paper);
        }
        let Some(submission) = &self.trade.submission else {
            return;
        };
        let current = self.current_trade_context();
        if current.as_ref() != Some(&submission.context) {
            self.trade.submission = None;
            return;
        }
        let Some(order_id) = submission.order_id.as_deref() else {
            return;
        };
        let chart_id = submission.context.chart_id;
        if submission.context.venue.is_live() {
            self.poll_broker_trade_position(chart_id);
            return;
        }
        let (position, done) = {
            let paper = degenview_market_core::lock::lock(paper);
            let snapshot = paper.snapshot();
            let Ok(id) = order_id.parse::<u64>() else {
                self.trade.submission = None;
                return;
            };
            let Some(order) = snapshot.orders.iter().find(|order| order.id == id) else {
                self.trade.submission = None;
                return;
            };
            let position = (order.filled_quantity > 0.0)
                .then(|| position_opened_by(snapshot, order))
                .flatten();
            let done = matches!(
                order.status,
                PaperOrderStatus::Filled
                    | PaperOrderStatus::Canceled
                    | PaperOrderStatus::Rejected
                    | PaperOrderStatus::Expired
            );
            (position.cloned(), done)
        };
        if let Some(position) = position {
            self.select_paper_position(chart_id, &position);
        } else if done {
            self.trade.submission = None;
        }
    }

    pub(super) fn broker_submission(&self) -> Option<(&MarketRef, &str)> {
        let submission = self.trade.submission.as_ref()?;
        Some((&submission.context.market, submission.order_id.as_deref()?))
    }

    pub(super) fn complete_broker_position_handoff(&mut self) {
        self.trade.submission = None;
    }

    pub(in crate::workspace) fn open_paper_position(
        &mut self,
        host: &PaperHost,
        chart_id: Option<u64>,
        account_id: u64,
        instrument_key: &str,
        ctx: &eframe::egui::Context,
    ) {
        if !self.trade.panel_visible
            || self.trade.venue.is_live()
            || (self.replay.is_engaged() && !self.replay.challenge_replay_active())
            || host.snapshot().selected_account_id != Some(account_id)
        {
            return;
        }
        let Some(position) = host.snapshot().positions.iter().find(|position| {
            position.account_id == account_id
                && position.instrument.key == instrument_key
                && position.quantity() > 0.0
        }) else {
            return;
        };
        let matching = |chart: &&crate::workspace::chart::Chart| {
            chart.is_market() && Self::paper_instrument(chart).key == instrument_key
        };
        if let Some(chart_id) = chart_id {
            if self
                .charts
                .iter()
                .any(|chart| chart.id == chart_id && matching(&chart))
            {
                self.select_paper_position(chart_id, position);
            }
            return;
        }
        let existing = self
            .focused_market_chart()
            .filter(matching)
            .or_else(|| self.charts.iter().find(matching))
            .map(|chart| chart.id);
        let chart_id = existing.unwrap_or_else(|| {
            let instrument = degenview_market_core::InstrumentId::new(
                position.instrument.source,
                &position.instrument.symbol,
            );
            self.add_chart_for(&instrument, ctx).chart_id
        });
        self.select_paper_position(chart_id, position);
    }

    pub(super) fn show_paper_position_editor(
        &mut self,
        ui: &mut eframe::egui::Ui,
        host: &mut PaperHost,
    ) {
        self.validate_paper_position_editor(host);
        let Some(editor) = self.trade.paper_position.clone() else {
            return;
        };
        let Some(chart) = self
            .charts
            .iter_mut()
            .find(|chart| chart.id == editor.chart_id)
        else {
            return;
        };
        let snapshot = host.snapshot();
        let mut brackets = snapshot.working_brackets(editor.account_id);
        brackets.extend(snapshot.unprotected_brackets(editor.account_id));
        brackets.retain(|bracket| bracket.instrument_key == editor.instrument_key);
        if brackets.is_empty() || host.load_failed() {
            return;
        }
        let proposal = &mut chart.chart.paper.bracket_proposal;
        if proposal
            .as_ref()
            .is_some_and(|edit| !brackets.iter().any(|bracket| edit.matches(bracket)))
        {
            *proposal = None;
        }
        let mut apply = None;
        let mut close = false;
        eframe::egui::Frame::new()
            .inner_margin(eframe::egui::Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(&brackets[0].instrument.display_name);
                    ui.with_layout(
                        eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                        |ui| {
                            close = crate::ui::paper::tables::small_button(
                                ui,
                                crate::i18n::tr!("Done"),
                                true,
                            )
                            .clicked();
                        },
                    );
                });
                eframe::egui::ScrollArea::vertical()
                    .id_salt(("position-protection", self.id))
                    .show(ui, |ui| {
                        for bracket in &brackets {
                            if crate::ui::paper::chart_trading::position_bracket_fields(
                                ui,
                                bracket,
                                proposal,
                                self.trade.position_editor_revision,
                            ) {
                                apply = proposal.clone();
                            }
                        }
                    });
            });
        if close {
            *proposal = None;
            self.trade.clear_position_editor();
            return;
        }
        if let Some(edit) = apply
            && let Err(message) = self.apply_paper_bracket_review(host, editor.chart_id, edit)
        {
            self.say(message, true);
        }
    }

    fn select_paper_position(&mut self, chart_id: u64, position: &PaperPosition) {
        self.focus_chart(chart_id);
        self.trade.clear_position_editor();
        self.trade.position_editor_revision = self.trade.position_editor_revision.wrapping_add(1);
        self.trade.sheet_visible = false;
        self.trade.paper_position = Some(PaperPositionEditor {
            chart_id,
            account_id: position.account_id,
            instrument_key: position.instrument.key.clone(),
            opened_at: position.opened_at,
        });
        self.trade
            .paper_panel
            .focus_position(Some((position.account_id, position.instrument.key.clone())));
        for chart in &mut self.charts {
            chart.chart.paper.bracket_proposal = None;
        }
    }

    pub(super) fn validate_paper_position_editor(&mut self, host: &PaperHost) {
        let valid = self.trade.paper_position.as_ref().is_some_and(|editor| {
            self.trade.panel_visible
                && !self.trade.venue.is_live()
                && (!self.replay.is_engaged() || self.replay.challenge_replay_active())
                && host.snapshot().selected_account_id == Some(editor.account_id)
                && self.focused_market_chart().is_some_and(|chart| {
                    editor.chart_id == chart.id
                        && editor.instrument_key == Self::paper_instrument(chart).key
                })
                && host
                    .snapshot()
                    .positions
                    .iter()
                    .any(|position| editor.matches(position))
        });
        if !valid {
            if let Some(editor) = self.trade.paper_position.take()
                && let Some(chart) = self
                    .charts
                    .iter_mut()
                    .find(|chart| chart.id == editor.chart_id)
            {
                chart.chart.paper.bracket_proposal = None;
            }
            self.trade.paper_panel.focus_position(None);
        }
    }
}
