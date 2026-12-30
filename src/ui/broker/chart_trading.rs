//! Live orders on a chart card: the SELL / BUY pills in the card header (with the broker's own best
//! bid and ask), and a line and pill on the plot for each working order.
//!
//! The lines sit on the chart's own price scale, like paper trading's, and look the same on
//! purpose where they can: but they are amber-tagged "LIVE" wherever they could be mistaken for
//! paper, and they behave more carefully:
//!
//! * A line is the order **as the broker has it**. Dragging one shows where it would land, and on
//!   release it proposes a change; the line stays at its price until the broker confirms the edit.
//!   Escape while dragging drops the proposal.
//! * − asks to cancel; the line stays, marked "cancel requested", until the broker confirms.
//! * Nothing here places or changes anything: the card returns actions and the workspace opens the
//!   ticket, the edit sheet or the cancel question, each of which shows what will be sent.
//! * Linked attached brackets show the fixed filled-entry price and the broker-managed TP/SL pair.
//!   A staged level's checkmark opens paired edit review; its minus cancels the full OCO group.
//! * An open bracket ticket may also project distinct `DRAFT` levels. Dragging edits only that
//!   ticket's field; it never submits the ticket.
//! * Live orders are never drawn into a shared snapshot of the chart.

use degenview_brokers::{Decimal, MarketRef, Side, validate};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Vec2};

use crate::i18n::tr;
use crate::model::broker::chart::Unavailable;
use crate::model::broker::ticket::{display, price_at};
use crate::model::broker::venue::TradingVenue;
use crate::trading::draft::DraftField;
use crate::trading::model::{
    Binding, BracketLeg, ChartBracket, ChartPosition, ChartTicketBracketDraft, StatTone,
};
use crate::ui::accessibility;
use crate::ui::broker::badge::LIVE;
use crate::ui::chart::card::PriceScale;
use crate::ui::kit;
use crate::ui::paper::chart_trading::{
    Drag, MarkerLevel, PILL_HEIGHT, Pill, marker_action, marker_level, paint_read_only_level,
    paint_resting_marker, paint_rule_at, paint_zone,
};
use crate::ui::theme;
use std::collections::BTreeSet;

/// One working order, as a line.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderLine {
    pub id: String,
    pub side: Side,
    /// `LMT`, `STP-LMT`...
    pub tag: String,
    /// Where the line sits (a pixel position; the figures shown come from `price_text`).
    pub price: f64,
    pub price_text: String,
    /// The size still to fill, with its unit.
    pub remaining_text: String,
    /// The line's tint: buy or sell.
    pub tint: Color32,
    /// "Cancel requested" and the like.
    pub note: Option<&'static str>,
    pub can_edit: bool,
    pub edit_hint: Option<String>,
    pub can_cancel: bool,
}

/// One line of an open position: its entry or its liquidation price. Nothing on it can be dragged
/// or closed.
#[derive(Clone, Debug, PartialEq)]
pub struct PositionLine {
    pub price: f64,
    pub tag: String,
    pub text: String,
    pub pnl: Option<(String, Color32)>,
    pub tint: Color32,
}

/// The lines of one open position: where it was entered, and where it would be liquidated when the
/// venue says. A price that is not a number is left out.
pub(crate) fn position_lines(position: ChartPosition) -> impl Iterator<Item = PositionLine> {
    let (tag, tint) = if position.long {
        (tr!("LIVE LONG"), theme::up())
    } else {
        (tr!("LIVE SHORT"), theme::down())
    };
    // An old position stays where it was, in gray and without a profit that no longer moves.
    let stale = position.stale;
    let tint = if stale { theme::text_secondary() } else { tint };
    let pnl = position.pnl.filter(|_| !stale).map(|(text, tone)| {
        let color = match tone {
            StatTone::Profit => theme::up(),
            StatTone::Loss => theme::down(),
            _ => theme::text_secondary(),
        };
        (text, color)
    });
    let entry = position
        .entry
        .to_string()
        .parse()
        .ok()
        .map(|price| PositionLine {
            price,
            tag: tag.to_owned(),
            text: if stale {
                tr!(
                    "{size} @ {price} · out of date",
                    size = position.size_text,
                    price = position.entry_text
                )
            } else {
                tr!(
                    "{size} @ {price}",
                    size = position.size_text,
                    price = position.entry_text
                )
            },
            pnl,
            tint,
        });
    let liquidation = position.liquidation.and_then(|(price, text)| {
        Some(PositionLine {
            price: price.to_string().parse().ok()?,
            tag: tr!("LIQUIDATION").to_owned(),
            text,
            pnl: None,
            tint: if stale { tint } else { kit::ORANGE },
        })
    });
    entry.into_iter().chain(liquidation)
}

/// What the user did to the lines this frame.
#[derive(Clone, Debug, PartialEq)]
pub enum BrokerOverlayAction {
    /// Ask to cancel the order.
    Cancel(String),
    /// Cancel the broker-managed TP/SL group.
    CancelBracket {
        id: String,
        venue: TradingVenue,
        binding: Binding,
    },
    /// A line was dropped on a new price: propose the change (nothing is sent yet).
    ProposeEdit { id: String, price: Decimal },
    /// A staged bracket level was confirmed; the normal edit review follows.
    ProposeBracketEdit {
        id: String,
        leg: BracketLeg,
        price: Decimal,
        venue: TradingVenue,
        binding: Binding,
    },
    /// A line was clicked: show the order.
    Open(String),
    /// A bracket level was clicked: show both attached prices in the edit sheet.
    OpenBracket {
        id: String,
        venue: TradingVenue,
        binding: Binding,
    },
    /// A ticket-draft level was dropped; this updates only that sheet field.
    UpdateDraftPrice {
        market: MarketRef,
        venue: TradingVenue,
        binding: Binding,
        draft_key: String,
        field: DraftField,
        price: Decimal,
    },
    RemoveDraft {
        market: MarketRef,
        venue: TradingVenue,
        binding: Binding,
        draft_key: String,
        field: Option<DraftField>,
    },
}

/// Everything a chart card needs for live trading, and what the user did to it. The workspace
/// fills the inputs each frame and drains the outputs; the default draws nothing.
#[derive(Default)]
pub struct BrokerCardState {
    /// In: a live venue is active and this chart's market resolves to the broker's: draw its lines.
    pub show_lines: bool,
    /// In: draw the SELL / BUY pills. `Err` says why not and is their tooltip.
    pub order_entry: Option<Result<(), Unavailable>>,
    pub broker_name: String,
    pub bid: Option<String>,
    pub ask: Option<String>,
    /// In: why position-bracket management is unavailable for this selected broker.
    pub bracket_notice: Option<String>,
    pub lines: Vec<OrderLine>,
    pub brackets: Vec<ChartBracket>,
    pub bracket_revision: u64,
    pub ticket_bracket_draft: Option<ChartTicketBracketDraft>,
    pub ticket_bracket_draft_revision: u64,
    /// In: the open positions' prices, drawn with the order lines.
    pub positions: Vec<PositionLine>,
    /// In: the market's price step, to put a dropped line on it.
    pub price_increment: Option<Decimal>,
    /// Out: what the user did to the lines.
    pub actions: Vec<BrokerOverlayAction>,
}

impl BrokerCardState {
    /// Rebuilds active bracket markers only when the authoritative group state changes.
    pub fn set_brackets(&mut self, brackets: Vec<ChartBracket>) {
        if self.brackets != brackets {
            self.bracket_revision = self.bracket_revision.wrapping_add(1);
            self.brackets = brackets;
        }
    }

    /// Rebuilds the draft projection when its identity or typed contents change.
    pub fn set_ticket_bracket_draft(&mut self, draft: Option<ChartTicketBracketDraft>) {
        if self.ticket_bracket_draft != draft {
            self.ticket_bracket_draft_revision = self.ticket_bracket_draft_revision.wrapping_add(1);
            self.ticket_bracket_draft = draft;
        }
    }

    pub(in crate::ui) fn paint_read_only_zones(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
    ) {
        if !self.show_lines {
            return;
        }
        for bracket in &self.brackets {
            let price = |value: Decimal| {
                value
                    .to_string()
                    .parse::<f64>()
                    .ok()
                    .filter(|price| price.is_finite())
            };
            let (Some(entry), Some(take_profit), Some(stop_loss)) = (
                price(bracket.entry_price),
                price(bracket.take_profit),
                price(bracket.stop_loss),
            ) else {
                continue;
            };
            paint_zone(painter, plot, scale, entry, take_profit, theme::up());
            paint_zone(painter, plot, scale, entry, stop_loss, theme::down());
        }
    }

    pub(in crate::ui) fn paint_read_only_markers(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        text_color: Color32,
    ) {
        if !self.show_lines {
            return;
        }
        let mut occupied = BTreeSet::new();
        for line in &self.lines {
            if !line.price.is_finite() {
                continue;
            }
            let label_y = separated_label_y(plot, scale.y(line.price), &mut occupied);
            let pill = line_pill(line, &line.price_text);
            paint_read_only_level(painter, plot, scale, line.price, label_y, &pill, text_color);
        }
        for bracket in &self.brackets {
            self.paint_read_only_bracket(painter, plot, scale, bracket, text_color, &mut occupied);
        }
    }

    fn paint_read_only_bracket(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        bracket: &ChartBracket,
        text_color: Color32,
        occupied: &mut BTreeSet<i32>,
    ) {
        let price = |value: Decimal| {
            value
                .to_string()
                .parse::<f64>()
                .ok()
                .filter(|price| price.is_finite())
        };
        let (Some(entry), Some(take_profit), Some(stop_loss)) = (
            price(bracket.entry_price),
            price(bracket.take_profit),
            price(bracket.stop_loss),
        ) else {
            return;
        };
        let quantity = display(bracket.protected_size);
        let entry_text = self.price_text(bracket.entry_price);
        let entry_pill = Pill {
            tag: tr!("LIVE ENTRY").to_owned(),
            tint: theme::text_secondary(),
            protection: false,
            text: tr!(
                "{side} {size} @ {price}",
                side = side_tag(bracket.entry_side),
                size = quantity,
                price = entry_text
            ),
            pnl: None,
            close_label: String::new(),
        };
        let entry_y = scale.y(entry);
        let entry_label = separated_label_y(plot, entry_y, occupied);
        paint_read_only_level(
            painter,
            plot,
            scale,
            entry,
            entry_label,
            &entry_pill,
            text_color,
        );

        for (leg, decimal_price, level, other, tint) in [
            (
                BracketLeg::TakeProfit,
                bracket.take_profit,
                take_profit,
                stop_loss,
                theme::up(),
            ),
            (
                BracketLeg::StopLoss,
                bracket.stop_loss,
                stop_loss,
                take_profit,
                theme::down(),
            ),
        ] {
            let level_y = scale.y(level);
            let other_y = scale.y(other);
            let desired_y =
                bracket_label_y(plot, level_y, entry_y, other_y, bracket.entry_side, leg);
            let label_y = separated_label_y(plot, desired_y, occupied);
            let shown = self.price_text(decimal_price);
            let pill = bracket_pill(
                bracket,
                leg,
                &shown,
                &quantity,
                tint,
                bracket_pnl(bracket, leg, decimal_price),
            );
            paint_read_only_level(painter, plot, scale, level, label_y, &pill, text_color);
        }
    }

    /// Whether the header has pills to show (a live venue with a market to trade).
    pub fn pills_visible(&self) -> bool {
        self.order_entry.is_some()
    }

    pub(in crate::ui) fn show_markers(
        &self,
        ui: &mut egui::Ui,
        plot: Rect,
        scale: &PriceScale,
    ) -> Vec<BrokerOverlayAction> {
        if !self.show_lines && self.ticket_bracket_draft.is_none() {
            return Vec::new();
        }
        if self.show_lines
            && self.lines.is_empty()
            && self.brackets.is_empty()
            && self.positions.is_empty()
            && self.ticket_bracket_draft.is_none()
        {
            return Vec::new();
        }
        // Positions lie under the order lines, so an order at the same price can still be reached.
        if self.show_lines {
            self.paint_positions(
                &ui.painter().with_clip_rect(plot),
                plot,
                scale,
                ui.visuals().text_color(),
            );
        }
        let mut actions = Vec::new();
        let mut occupied_labels = BTreeSet::new();
        let esc = ui.input(|input| input.key_pressed(egui::Key::Escape));
        if self.show_lines {
            for line in &self.lines {
                let id = egui::Id::unique(("broker-order", line.id.as_str()));
                let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
                let dropped_flag = id.with("dropped-by-escape");
                if dragging.is_some() && esc && crate::ui::kit::focus::take_escape(ui.ctx()) {
                    // Escape drops the proposal: the line goes back, nothing is asked.
                    ui.ctx().data_mut(|data| {
                        data.remove::<f32>(id.with("y"));
                        data.insert_temp(dropped_flag, true);
                    });
                }
                let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
                let landing = dragging.and_then(|y| self.landing_price(scale, y));
                let y = dragging.unwrap_or_else(|| scale.y(line.price));
                let label_y = separated_label_y(plot, y, &mut occupied_labels);
                let shown = landing.map_or_else(|| line.price_text.clone(), display);
                let pill = line_pill(line, &shown);
                let result = marker_level(
                    ui,
                    plot,
                    MarkerLevel {
                        level_y: y,
                        label_y,
                        pill: &pill,
                        id,
                        draw_rule: true,
                        draggable: line.can_edit,
                        closeable: line.can_cancel,
                        action_space: false,
                        accessible_label: tr!(
                            "Live {tag} order at {price}",
                            tag = line.tag,
                            price = shown
                        ),
                        unavailable_reason: (!line.can_edit)
                            .then(|| line.edit_hint.clone())
                            .flatten(),
                    },
                );
                if result.closed && line.can_cancel {
                    ui.ctx().data_mut(|data| data.remove::<f32>(id.with("y")));
                    actions.push(BrokerOverlayAction::Cancel(line.id.clone()));
                    continue;
                }
                match result.drag {
                    Drag::Moving(y) => {
                        let cancelled = ui
                            .ctx()
                            .data(|data| data.get_temp::<bool>(dropped_flag))
                            .unwrap_or(false);
                        if !cancelled {
                            ui.ctx().data_mut(|data| data.insert_temp(id.with("y"), y));
                        }
                    }
                    Drag::Dropped(y) => {
                        let cancelled = ui.ctx().data_mut(|data| {
                            data.remove::<f32>(id.with("y"));
                            let flag = data.get_temp::<bool>(dropped_flag).unwrap_or(false);
                            data.remove::<bool>(dropped_flag);
                            flag
                        });
                        if !cancelled
                            && let Some(price) = self.landing_price(scale, y)
                            && Some(price) != price_of(line)
                        {
                            actions.push(BrokerOverlayAction::ProposeEdit {
                                id: line.id.clone(),
                                price,
                            });
                        }
                    }
                    Drag::None => {}
                }
                if result.clicked && !result.closed && line.can_edit && dragging.is_none() {
                    actions.push(BrokerOverlayAction::Open(line.id.clone()));
                }
            }
            for bracket in &self.brackets {
                actions.extend(self.show_bracket(
                    ui,
                    plot,
                    scale,
                    bracket,
                    esc,
                    &mut occupied_labels,
                ));
            }
        }
        if let Some(draft) = &self.ticket_bracket_draft {
            actions.extend(self.show_ticket_bracket_draft(
                ui,
                plot,
                scale,
                draft,
                esc,
                &mut occupied_labels,
            ));
        }
        actions
    }

    fn show_bracket(
        &self,
        ui: &mut egui::Ui,
        plot: Rect,
        scale: &PriceScale,
        bracket: &ChartBracket,
        escape: bool,
        occupied_labels: &mut BTreeSet<i32>,
    ) -> Vec<BrokerOverlayAction> {
        let to_plot = |price: Decimal| price.to_string().parse::<f64>().ok();
        let (Some(entry), Some(take_profit), Some(stop_loss)) = (
            to_plot(bracket.entry_price),
            to_plot(bracket.take_profit),
            to_plot(bracket.stop_loss),
        ) else {
            return Vec::new();
        };
        let entry_y = scale.y(entry);
        let entry_text = self.price_text(bracket.entry_price);
        let quantity = display(bracket.protected_size);
        let entry_pill = Pill {
            tag: tr!("LIVE ENTRY").to_owned(),
            tint: theme::text_secondary(),
            protection: false,
            text: tr!(
                "{side} {size} @ {price}",
                side = side_tag(bracket.entry_side),
                size = quantity,
                price = entry_text
            ),
            pnl: None,
            close_label: String::new(),
        };
        let broker_id = bracket.venue.broker().map_or("", |id| id.as_str());
        let viewport = ui.ctx().viewport_id();
        let scope_id = ui.scope_id();
        let proposal_id = scope_id.with((
            "broker-bracket-proposal",
            viewport,
            broker_id,
            bracket.binding.account.as_str(),
            bracket.binding.generation,
            self.bracket_revision,
            bracket.order_id.as_str(),
        ));
        let leg_id = |leg| {
            scope_id.with((
                "broker-bracket",
                viewport,
                broker_id,
                bracket.binding.account.as_str(),
                bracket.binding.generation,
                self.bracket_revision,
                bracket.order_id.as_str(),
                leg,
            ))
        };
        let dragging_any = [BracketLeg::TakeProfit, BracketLeg::StopLoss]
            .into_iter()
            .any(|leg| {
                ui.ctx()
                    .data(|data| data.get_temp::<f32>(leg_id(leg).with("y")))
                    .is_some()
            });
        let mut proposal = ui
            .ctx()
            .data(|data| data.get_temp::<(BracketLeg, Decimal)>(proposal_id));
        if proposal.is_some()
            && !dragging_any
            && escape
            && crate::ui::kit::focus::take_escape(ui.ctx())
        {
            ui.ctx()
                .data_mut(|data| data.remove::<(BracketLeg, Decimal)>(proposal_id));
            ui.ctx().request_repaint();
            proposal = None;
        }
        let entry_label_y = separated_label_y(plot, entry_y, occupied_labels);
        let entry_action = marker_level(
            ui,
            plot,
            MarkerLevel {
                level_y: entry_y,
                label_y: entry_label_y,
                pill: &entry_pill,
                id: egui::Id::unique((
                    "broker-bracket-entry",
                    broker_id,
                    bracket.binding.account.as_str(),
                    bracket.binding.generation,
                    self.bracket_revision,
                    bracket.order_id.as_str(),
                )),
                draw_rule: true,
                draggable: false,
                closeable: false,
                action_space: false,
                accessible_label: tr!("Broker bracket entry price, fixed").to_owned(),
                unavailable_reason: None,
            },
        );

        let mut actions = Vec::new();
        if entry_action.double_clicked && bracket.can_edit {
            actions.push(BrokerOverlayAction::OpenBracket {
                id: bracket.order_id.clone(),
                venue: bracket.venue,
                binding: bracket.binding.clone(),
            });
        }
        let prices = [
            (
                BracketLeg::TakeProfit,
                bracket.take_profit,
                take_profit,
                theme::up(),
            ),
            (
                BracketLeg::StopLoss,
                bracket.stop_loss,
                stop_loss,
                theme::REPLAY,
            ),
        ];
        for (leg, decimal_price, price, tint) in prices {
            let id = leg_id(leg);
            let dropped_flag = id.with("dropped-by-escape");
            let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
            if dragging.is_some() && escape && crate::ui::kit::focus::take_escape(ui.ctx()) {
                // The press is spent on the drag: nothing else answers it.
                // Escape drops the proposal: the line goes back, nothing is asked.
                ui.ctx().data_mut(|data| {
                    data.remove::<f32>(id.with("y"));
                    data.insert_temp(dropped_flag, true);
                });
                ui.ctx().request_repaint();
            }
            let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
            let landing = dragging.and_then(|y| self.landing_price(scale, y));
            let proposed = proposal
                .filter(|(proposed_leg, _)| *proposed_leg == leg)
                .map(|(_, price)| price);
            let shown_price = landing.or(proposed).unwrap_or(decimal_price);
            let shown = self.price_text(shown_price);
            let actual_y = shown_price
                .to_string()
                .parse::<f64>()
                .ok()
                .map_or_else(|| scale.y(price), |price| scale.y(price));
            let other_y = match leg {
                BracketLeg::TakeProfit => scale.y(stop_loss),
                BracketLeg::StopLoss => scale.y(take_profit),
            };
            let desired_label_y = if dragging.is_some() {
                actual_y
            } else {
                bracket_label_y(plot, actual_y, entry_y, other_y, bracket.entry_side, leg)
            };
            let label_y = separated_label_y(plot, desired_label_y, occupied_labels);
            let pnl = bracket_pnl(bracket, leg, shown_price);
            let pill = bracket_pill(bracket, leg, &shown, &quantity, tint, pnl);
            if dragging.is_some() || proposed.is_some() {
                let mut confirmed = bracket_pill(
                    bracket,
                    leg,
                    &self.price_text(decimal_price),
                    &quantity,
                    tint,
                    bracket_pnl(bracket, leg, decimal_price),
                );
                confirmed.tint = confirmed.tint.gamma_multiply(0.35);
                paint_rule_at(
                    &ui.painter().with_clip_rect(plot),
                    plot,
                    scale.y(price),
                    plot.right(),
                    &confirmed,
                );
            }
            let blocked_by_other = proposal.is_some_and(|(other, _)| other != leg);
            let result = marker_level(
                ui,
                plot,
                MarkerLevel {
                    level_y: actual_y,
                    label_y,
                    pill: &pill,
                    id,
                    draw_rule: true,
                    draggable: bracket.can_edit && !blocked_by_other,
                    closeable: false,
                    action_space: proposed.is_some() || bracket.can_cancel,
                    accessible_label: match leg {
                        BracketLeg::TakeProfit => tr!(
                            "Live take-profit level at {price}, quantity {size}",
                            price = shown,
                            size = quantity
                        ),
                        BracketLeg::StopLoss => tr!(
                            "Live stop-loss level at {price}, quantity {size}",
                            price = shown,
                            size = quantity
                        ),
                    },
                    unavailable_reason: if blocked_by_other {
                        Some(tr!("Review or discard the other bracket change first.").to_owned())
                    } else {
                        (!bracket.can_edit)
                            .then(|| bracket.edit_hint.clone())
                            .flatten()
                    },
                },
            );
            let action_label = if proposed.is_some() {
                tr!("Review change")
            } else {
                &pill.close_label
            };
            if (proposed.is_some() || bracket.can_cancel)
                && marker_action(
                    ui,
                    plot,
                    label_y,
                    &pill,
                    id,
                    action_label,
                    proposed.is_some(),
                )
            {
                ui.ctx().data_mut(|data| {
                    data.remove::<f32>(id.with("y"));
                    data.remove::<bool>(dropped_flag);
                    data.remove::<(BracketLeg, Decimal)>(proposal_id);
                });
                if let Some(price) = proposed {
                    actions.push(BrokerOverlayAction::ProposeBracketEdit {
                        id: bracket.order_id.clone(),
                        leg,
                        price,
                        venue: bracket.venue,
                        binding: bracket.binding.clone(),
                    });
                } else {
                    actions.push(BrokerOverlayAction::CancelBracket {
                        id: bracket.order_id.clone(),
                        venue: bracket.venue,
                        binding: bracket.binding.clone(),
                    });
                }
                continue;
            }
            match result.drag {
                Drag::Moving(y) => {
                    let cancelled = ui
                        .ctx()
                        .data(|data| data.get_temp::<bool>(dropped_flag))
                        .unwrap_or(false);
                    if !cancelled {
                        ui.ctx().data_mut(|data| data.insert_temp(id.with("y"), y));
                    }
                }
                Drag::Dropped(y) => {
                    let cancelled = ui.ctx().data_mut(|data| {
                        data.remove::<f32>(id.with("y"));
                        let flag = data.get_temp::<bool>(dropped_flag).unwrap_or(false);
                        data.remove::<bool>(dropped_flag);
                        flag
                    });
                    if !cancelled && let Some(price) = self.landing_price(scale, y) {
                        proposal = (price != decimal_price).then_some((leg, price));
                        ui.ctx().data_mut(|data| {
                            if let Some(proposal) = proposal {
                                data.insert_temp(proposal_id, proposal);
                            } else {
                                data.remove::<(BracketLeg, Decimal)>(proposal_id);
                            }
                        });
                        ui.ctx().request_repaint();
                    }
                }
                Drag::None => {}
            }
            if result.clicked && bracket.can_edit && dragging.is_none() && proposal.is_none() {
                actions.push(BrokerOverlayAction::OpenBracket {
                    id: bracket.order_id.clone(),
                    venue: bracket.venue,
                    binding: bracket.binding.clone(),
                });
            }
        }
        actions
    }

    fn show_ticket_bracket_draft(
        &self,
        ui: &mut egui::Ui,
        plot: Rect,
        scale: &PriceScale,
        draft: &ChartTicketBracketDraft,
        escape: bool,
        occupied_labels: &mut BTreeSet<i32>,
    ) -> Vec<BrokerOverlayAction> {
        let to_plot = |price: Decimal| price.to_string().parse::<f64>().ok();
        let positive_price = |price: Option<Decimal>| price.filter(|price| *price > Decimal::ZERO);
        let target_reference =
            positive_price(draft.entry).or_else(|| positive_price(draft.reference_price));
        let entry = target_reference.and_then(to_plot);
        let take_profit = draft.take_profit.or(target_reference).and_then(to_plot);
        let stop_loss = draft.stop_loss.or(target_reference).and_then(to_plot);
        let levels = [
            (
                DraftField::Price,
                target_reference,
                entry,
                tr!("DRAFT ENTRY"),
                false,
            ),
            (
                DraftField::TakeProfit,
                draft.take_profit.or(target_reference),
                take_profit,
                tr!("DRAFT TP"),
                draft.take_profit.is_none(),
            ),
            (
                DraftField::StopLoss,
                draft.stop_loss.or(target_reference),
                stop_loss,
                tr!("DRAFT SL"),
                draft.stop_loss.is_none(),
            ),
        ];
        let broker_id = draft.venue.broker().map_or("", |id| id.as_str());
        let mut actions = Vec::new();
        for (field, decimal_price, price, tag, placeholder) in levels {
            let (Some(decimal_price), Some(price)) = (decimal_price, price) else {
                continue;
            };
            let id = egui::Id::unique((
                "broker-ticket-bracket",
                broker_id,
                draft.binding.account.as_str(),
                draft.binding.generation,
                draft.market.source.as_str(),
                draft.market.symbol.as_str(),
                &draft.draft_key,
                self.ticket_bracket_draft_revision,
                field,
            ));
            let dropped_flag = id.with("dropped-by-escape");
            let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
            if dragging.is_some() && escape && crate::ui::kit::focus::take_escape(ui.ctx()) {
                ui.ctx().data_mut(|data| {
                    data.remove::<f32>(id.with("y"));
                    data.insert_temp(dropped_flag, true);
                });
            }
            let dragging = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
            let shown_price = dragging
                .and_then(|y| self.landing_price(scale, y))
                .unwrap_or(decimal_price);
            let shown = self.price_text(shown_price);
            let actual_y = dragging.unwrap_or_else(|| scale.y(price));
            let desired_label_y = if field == DraftField::Price {
                actual_y
            } else if let Some(entry_y) = entry.map(|price| scale.y(price)) {
                let other_y = match field {
                    DraftField::TakeProfit => stop_loss.map(|price| scale.y(price)),
                    DraftField::StopLoss => take_profit.map(|price| scale.y(price)),
                    _ => None,
                }
                .unwrap_or(entry_y);
                if dragging.is_some() {
                    actual_y
                } else {
                    bracket_label_y(
                        plot,
                        actual_y,
                        entry_y,
                        other_y,
                        draft.side,
                        if field == DraftField::TakeProfit {
                            BracketLeg::TakeProfit
                        } else {
                            BracketLeg::StopLoss
                        },
                    )
                }
            } else {
                actual_y
            };
            let label_y = separated_label_y(plot, desired_label_y, occupied_labels);
            let pill = ticket_bracket_pill(
                draft,
                field,
                tag,
                &shown,
                shown_price,
                placeholder,
                dragging.is_some(),
            );
            let result = marker_level(
                ui,
                plot,
                MarkerLevel {
                    level_y: actual_y,
                    label_y,
                    pill: &pill,
                    id,
                    draw_rule: !placeholder,
                    draggable: field != DraftField::Price || draft.entry.is_some(),
                    closeable: false,
                    action_space: !placeholder,
                    accessible_label: tr!(
                        "{side} {tag}: {details}",
                        side = side_tag(draft.side),
                        tag = tag,
                        details = &pill.text
                    ),
                    unavailable_reason: None,
                },
            );
            if !placeholder {
                let (removed_field, label) = match field {
                    DraftField::Price => (None, tr!("Close the order sheet")),
                    DraftField::TakeProfit => (Some(field), tr!("Remove draft take profit")),
                    DraftField::StopLoss => (Some(field), tr!("Remove draft stop loss")),
                    _ => unreachable!(),
                };
                if marker_action(ui, plot, label_y, &pill, id, label, false) {
                    ui.ctx().data_mut(|data| {
                        data.remove::<f32>(id.with("y"));
                        data.remove::<bool>(dropped_flag);
                    });
                    actions.push(BrokerOverlayAction::RemoveDraft {
                        market: draft.market.clone(),
                        venue: draft.venue,
                        binding: draft.binding.clone(),
                        draft_key: draft.draft_key.clone(),
                        field: removed_field,
                    });
                    continue;
                }
            }
            match result.drag {
                Drag::Moving(y) => {
                    let cancelled = ui
                        .ctx()
                        .data(|data| data.get_temp::<bool>(dropped_flag))
                        .unwrap_or(false);
                    if !cancelled {
                        ui.ctx().data_mut(|data| data.insert_temp(id.with("y"), y));
                    }
                }
                Drag::Dropped(y) => {
                    let cancelled = ui.ctx().data_mut(|data| {
                        data.remove::<f32>(id.with("y"));
                        let flag = data.get_temp::<bool>(dropped_flag).unwrap_or(false);
                        data.remove::<bool>(dropped_flag);
                        flag
                    });
                    if !cancelled
                        && let Some(price) = self.landing_price(scale, y)
                        && price != decimal_price
                    {
                        actions.push(BrokerOverlayAction::UpdateDraftPrice {
                            market: draft.market.clone(),
                            venue: draft.venue,
                            binding: draft.binding.clone(),
                            draft_key: draft.draft_key.clone(),
                            field,
                            price,
                        });
                    }
                }
                Drag::None => {}
            }
        }
        actions
    }

    fn price_text(&self, price: Decimal) -> String {
        self.price_increment
            .map_or_else(|| display(price), |increment| price_at(price, increment))
    }

    /// The lines as they rest, with nothing to point at.
    pub(in crate::ui) fn paint_markers(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        text_color: Color32,
    ) {
        if !self.show_lines {
            return;
        }
        self.paint_positions(painter, plot, scale, text_color);
        for line in &self.lines {
            let pill = line_pill(line, &line.price_text);
            paint_resting_marker(painter, plot, scale.y(line.price), &pill, text_color);
        }
    }

    fn paint_positions(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        text_color: Color32,
    ) {
        for line in &self.positions {
            let pill = Pill {
                tag: line.tag.clone(),
                tint: line.tint,
                text: line.text.clone(),
                pnl: line.pnl.clone(),
                close_label: String::new(),
                protection: false,
            };
            paint_resting_marker(painter, plot, scale.y(line.price), &pill, text_color);
        }
    }

    /// Where a dragged line would land: the pointer's price on the chart's scale, on the market's
    /// increment. `None` without a price step (so nothing is proposed that could not be valid).
    fn landing_price(&self, scale: &PriceScale, y: f32) -> Option<Decimal> {
        validate::snap_to_increment(scale.price(y), self.price_increment?)
    }
}

fn price_of(line: &OrderLine) -> Option<Decimal> {
    validate::snap_to_increment(line.price, Decimal::new(1, 8))
}

fn clamped_label_y(plot: Rect, y: f32) -> f32 {
    let margin = PILL_HEIGHT / 2.0 + 1.0;
    let top = plot.top() + margin;
    let bottom = plot.bottom() - margin;
    if top <= bottom {
        y.clamp(top, bottom)
    } else {
        plot.center().y
    }
}

fn separated_label_y(plot: Rect, y: f32, occupied: &mut BTreeSet<i32>) -> f32 {
    let clearance = (PILL_HEIGHT + 2.0).ceil() as i32;
    let preferred = clamped_label_y(plot, y);
    let max_steps = (plot.height() / clearance as f32).ceil() as i32 + 1;
    for distance in 0..=max_steps {
        for (index, offset) in [-distance * clearance, distance * clearance]
            .into_iter()
            .enumerate()
        {
            if distance == 0 && index == 1 {
                continue;
            }
            let candidate = clamped_label_y(plot, preferred + offset as f32);
            let key = candidate.round() as i32;
            let lower = key - clearance + 1;
            let upper = key + clearance - 1;
            if occupied.range(lower..=upper).next().is_none() {
                occupied.insert(key);
                return candidate;
            }
        }
    }
    occupied.insert(preferred.round() as i32);
    preferred
}

fn bracket_label_y(
    plot: Rect,
    level_y: f32,
    entry_y: f32,
    other_y: f32,
    side: Side,
    leg: BracketLeg,
) -> f32 {
    let near_entry = (level_y - entry_y).abs() < PILL_HEIGHT + 2.0;
    let near_other = (level_y - other_y).abs() < PILL_HEIGHT + 2.0;
    if !near_entry && !near_other {
        return clamped_label_y(plot, level_y);
    }
    let direction = if near_entry {
        match (side, leg) {
            (Side::Buy, BracketLeg::TakeProfit) | (Side::Sell, BracketLeg::StopLoss) => -1.0,
            (Side::Buy, BracketLeg::StopLoss) | (Side::Sell, BracketLeg::TakeProfit) => 1.0,
        }
    } else if level_y < other_y {
        -1.0
    } else {
        1.0
    };
    clamped_label_y(plot, level_y + direction * (PILL_HEIGHT + 2.0))
}

fn bracket_pnl(bracket: &ChartBracket, _leg: BracketLeg, price: Decimal) -> Decimal {
    let per_unit = match bracket.entry_side {
        Side::Buy => price - bracket.entry_price,
        Side::Sell => bracket.entry_price - price,
    };
    per_unit * bracket.protected_size
}

fn bracket_pill(
    bracket: &ChartBracket,
    leg: BracketLeg,
    price: &str,
    quantity: &str,
    tint: Color32,
    gross_pnl: Decimal,
) -> Pill {
    let note = bracket.note.map_or_else(String::new, |note| {
        format!(" · {}", tr!("Status: {note}", note = note))
    });
    let (signed_pnl, pnl_tint) = if gross_pnl >= Decimal::ZERO {
        (format!("+{}", display(gross_pnl)), theme::up())
    } else {
        (display(gross_pnl), theme::down())
    };
    Pill {
        tag: match leg {
            BracketLeg::TakeProfit => tr!("LIVE TP").to_owned(),
            BracketLeg::StopLoss => tr!("LIVE SL").to_owned(),
        },
        tint,
        protection: true,
        text: tr!(
            "{size} @ {price}{note}",
            size = quantity,
            price = price,
            note = note
        ),
        pnl: Some((
            tr!(
                "Gross est. {value} {asset}",
                value = signed_pnl,
                asset = bracket.quote_asset
            ),
            pnl_tint,
        )),
        close_label: tr!("Cancel the full broker bracket (take profit and stop loss)").to_owned(),
    }
}

fn ticket_bracket_pill(
    draft: &ChartTicketBracketDraft,
    field: DraftField,
    tag: &str,
    price: &str,
    price_value: Decimal,
    placeholder: bool,
    dragging: bool,
) -> Pill {
    let size = if draft.size_text.trim().is_empty() {
        "—".to_owned()
    } else {
        draft.size_text.trim().to_owned()
    };
    let text = if placeholder && !dragging {
        tr!("Drag to set").to_owned()
    } else if field == DraftField::Price {
        tr!(
            "{side} {size} @ {price}",
            side = side_tag(draft.side),
            size = size,
            price = price
        )
    } else {
        tr!("{size} @ {price}", size = size, price = price)
    };
    let pnl = (!placeholder && field != DraftField::Price)
        .then(|| ticket_bracket_pnl(draft, field, price_value))
        .flatten();
    Pill {
        tag: tag.to_owned(),
        protection: matches!(field, DraftField::TakeProfit | DraftField::StopLoss),
        tint: if placeholder {
            match field {
                DraftField::TakeProfit => theme::up(),
                DraftField::StopLoss => theme::down(),
                _ => theme::text_secondary(),
            }
        } else {
            theme::text_secondary()
        },
        text,
        pnl,
        close_label: String::new(),
    }
}

fn ticket_bracket_pnl(
    draft: &ChartTicketBracketDraft,
    field: DraftField,
    price: Decimal,
) -> Option<(String, Color32)> {
    let entry = draft.entry?;
    let size = draft.size_base?;
    if !matches!(field, DraftField::TakeProfit | DraftField::StopLoss) {
        return None;
    }
    let pnl = match draft.side {
        Side::Buy => (price - entry) * size,
        Side::Sell => (entry - price) * size,
    };
    let (value, tint) = if pnl >= Decimal::ZERO {
        (format!("+{}", display(pnl)), theme::up())
    } else {
        (display(pnl), theme::down())
    };
    Some((
        tr!(
            "Gross est. {value} {asset}",
            value = value,
            asset = draft.quote_asset
        ),
        tint,
    ))
}

/// SELL or BUY, as a pill and a table tag say it.
pub fn side_tag(side: Side) -> &'static str {
    match side {
        Side::Buy => tr!("BUY"),
        Side::Sell => tr!("SELL"),
    }
}

/// What a line's pill says.
pub fn line_pill(line: &OrderLine, price_text: &str) -> Pill {
    let side = side_tag(line.side);
    let text = match line.note {
        Some(note) => tr!(
            "{side} {size} @ {price} · {note}",
            side = side,
            size = line.remaining_text,
            price = price_text,
            note = note
        ),
        None => tr!(
            "{side} {size} @ {price}",
            side = side,
            size = line.remaining_text,
            price = price_text
        ),
    };
    // No label is no ✕: an order that cannot be cancelled from here offers none.
    let close_label = match line.side {
        _ if !line.can_cancel => String::new(),
        Side::Buy => tr!("Cancel live buy order at {price}", price = price_text),
        Side::Sell => tr!("Cancel live sell order at {price}", price = price_text),
    };
    Pill {
        tag: tr!("LIVE {tag}", tag = line.tag),
        tint: line.tint,
        protection: false,
        text,
        pnl: None,
        close_label,
    }
}

/// Height of a header pill.
const QUICK_TRADE_HEIGHT: f32 = 24.0;
/// Gap between the two header pills.
const QUICK_TRADE_GAP: f32 = 4.0;

/// What a header pill says: the side and, when the broker quotes one, its price.
fn quick_trade_text(word: &str, price: Option<&str>) -> String {
    match price {
        Some(price) => tr!("{side}  {price}", side = word, price = price),
        None => word.to_owned(),
    }
}

/// The room SELL and BUY take in the header, from the prices they show. A long price (74,396.74
/// against 0.5412) is wider than any fixed guess, and a header that reserved too little pushed the
/// pills out past its own edge, where they could not be clicked.
pub fn quick_trade_width(ui: &egui::Ui, bid: Option<&str>, ask: Option<&str>) -> f32 {
    let pill = |word: &str, price: Option<&str>| {
        ui.painter()
            .layout_no_wrap(
                quick_trade_text(word, price),
                FontId::proportional(11.5),
                theme::down(),
            )
            .size()
            .x
            + 18.0
    };
    pill(side_tag(Side::Sell), bid) + pill(side_tag(Side::Buy), ask) + QUICK_TRADE_GAP
}

/// SELL and BUY in the card header with the broker's own best bid and ask (not the chart's last
/// price: they are not the same price and only the broker's can be traded). They open the ticket;
/// nothing is placed from here. Returns the side pressed.
///
/// The pills are laid out left to right in a block of their own, so SELL is always the left one,
/// even in the header's right-to-left end.
pub fn quick_trade_buttons(
    ui: &mut egui::Ui,
    broker: &str,
    bid: Option<&str>,
    ask: Option<&str>,
    entry: Result<(), Unavailable>,
) -> Option<Side> {
    let size = Vec2::new(quick_trade_width(ui, bid, ask), QUICK_TRADE_HEIGHT);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Min), |ui| {
        let mut pressed = None;
        ui.spacing_mut().item_spacing.x = QUICK_TRADE_GAP;
        for (side, price, tint) in [
            (Side::Sell, bid, theme::down()),
            (Side::Buy, ask, theme::up()),
        ] {
            let word = side_tag(side);
            let text = quick_trade_text(word, price);
            let galley = ui
                .painter()
                .layout_no_wrap(text, FontId::proportional(11.5), tint);
            let size = Vec2::new(galley.size().x + 18.0, QUICK_TRADE_HEIGHT);
            let (rect, response) = ui.allocate_exact_size(size, Sense::click());
            let enabled = entry.is_ok();
            let alpha = match (enabled, response.hovered()) {
                (false, _) => 0.06,
                (true, true) => 0.26,
                (true, false) => 0.14,
            };
            ui.painter()
                .rect_filled(rect, 6.0, tint.gamma_multiply(alpha));
            ui.painter().rect_stroke(
                rect,
                6.0,
                egui::Stroke::new(1.0, LIVE.gamma_multiply(if enabled { 0.55 } else { 0.2 })),
                egui::StrokeKind::Inside,
            );
            ui.painter().galley(
                Pos2::new(rect.left() + 9.0, rect.center().y - galley.size().y / 2.0),
                galley,
                if enabled {
                    tint
                } else {
                    tint.gamma_multiply(0.45)
                },
            );
            let help = match entry {
                Ok(()) => match side {
                    Side::Sell => tr!(
                        "Live: sell at {broker}. Opens the order ticket; nothing is sent from here.",
                        broker = broker
                    ),
                    Side::Buy => tr!(
                        "Live: buy at {broker}. Opens the order ticket; nothing is sent from here.",
                        broker = broker
                    ),
                },
                Err(reason) => reason.text().to_owned(),
            };
            // The header is drawn over the plot, whose crosshair cursor would show here.
            let cursor = if enabled {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::NotAllowed
            };
            let response = accessibility::label(
                response,
                tr!("Live {side} at {broker}", side = word, broker = broker),
            )
                .on_hover_text(help)
                .on_hover_cursor(cursor);
            if enabled && response.clicked() {
                pressed = Some(side);
            }
        }
        pressed
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(text: &str) -> Decimal {
        Decimal::from_str(text).unwrap()
    }

    fn line() -> OrderLine {
        OrderLine {
            id: "o1".to_owned(),
            side: Side::Buy,
            tag: "LMT".to_owned(),
            price: 100.0,
            price_text: "100.00".to_owned(),
            remaining_text: "0.5".to_owned(),
            tint: theme::up(),
            note: None,
            can_edit: true,
            edit_hint: None,
            can_cancel: true,
        }
    }

    #[test]
    fn an_old_position_says_so_and_shows_no_profit() {
        let position = ChartPosition {
            id: "BTC-USDT:Long".to_owned(),
            long: true,
            size_text: "0.01".to_owned(),
            entry: "90000".parse().unwrap(),
            entry_text: "90,000".to_owned(),
            liquidation: None,
            pnl: Some(("+5 USDT".to_owned(), StatTone::Profit)),
            stale: true,
        };
        let line = position_lines(position).next().unwrap();
        assert_eq!(line.text, "0.01 @ 90,000 · out of date");
        assert!(line.pnl.is_none());
    }

    #[test]
    fn a_pill_says_it_is_live_what_it_is_and_what_cancelling_it_does() {
        let pill = line_pill(&line(), "100.00");
        assert_eq!(pill.tag, "LIVE LMT");
        assert_eq!(pill.text, "BUY 0.5 @ 100.00");
        assert!(pill.close_label.contains("live buy order"));
        let fixed = OrderLine {
            can_cancel: false,
            ..line()
        };
        assert_eq!(line_pill(&fixed, "150.00").close_label, "");
        let mut asked = line();
        asked.note = Some(tr!("cancel requested"));
        assert!(
            line_pill(&asked, "100.00")
                .text
                .ends_with("cancel requested")
        );
    }

    #[test]
    fn marker_labels_are_separated_and_clamped_to_the_plot() {
        let plot = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(300.0, 120.0));
        let mut occupied = BTreeSet::new();
        let first = separated_label_y(plot, 60.0, &mut occupied);
        let second = separated_label_y(plot, 60.0, &mut occupied);
        assert!((first - second).abs() >= PILL_HEIGHT + 2.0);
        assert!(first >= plot.top() + PILL_HEIGHT / 2.0 + 1.0);
        assert!(second <= plot.bottom() - PILL_HEIGHT / 2.0 - 1.0);
    }

    #[test]
    fn a_dropped_line_lands_on_the_markets_price_step_and_never_without_one() {
        let mut state = BrokerCardState {
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        };
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 200.0);
        // y = 100 is price 100; y = 99.8 is 100.2, which rounds to the step 100.0.
        assert_eq!(state.landing_price(&scale, 99.8), Some(d("100")));
        assert_eq!(state.landing_price(&scale, 99.0), Some(d("101")));
        state.price_increment = None;
        assert_eq!(
            state.landing_price(&scale, 99.0),
            None,
            "no step, no proposal"
        );
    }

    #[test]
    fn nothing_is_drawn_or_offered_until_the_workspace_says_so() {
        let state = BrokerCardState::default();
        assert!(!state.pills_visible());
        assert!(!state.show_lines);
        let with_entry = BrokerCardState {
            order_entry: Some(Err(Unavailable::InReplay)),
            ..BrokerCardState::default()
        };
        assert!(
            with_entry.pills_visible(),
            "the pills show, greyed, with the reason"
        );
    }

    // ---- Drag, drop, Escape and cancel, through the real overlay ------------------------------

    use crate::ui::render_tests::Screen;

    fn button(at: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn escape() -> Vec<egui::Event> {
        [true, false]
            .into_iter()
            .map(|pressed| egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect()
    }

    /// Runs the overlay for a sequence of frames, each with its events; returns the actions asked.
    fn drive(state: &BrokerCardState, frames: Vec<Vec<egui::Event>>) -> Vec<BrokerOverlayAction> {
        let mut screen = Screen::new(Vec2::new(800.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        // Price 0..200 over 400 points: price 100 sits at y = 200, and a point is half a price.
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
        let mut asked = Vec::new();
        for events in frames {
            let _ = screen.run(events, |ui| {
                asked.extend(state.show_markers(ui, plot, &scale));
            });
        }
        asked
    }

    fn state() -> BrokerCardState {
        BrokerCardState {
            show_lines: true,
            lines: vec![line()],
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        }
    }

    fn bracket() -> ChartBracket {
        ChartBracket {
            order_id: "attached-1".to_owned(),
            parent_order_id: "entry-1".to_owned(),
            venue: TradingVenue::Broker(degenview_brokers::BrokerId::new("coinbase")),
            binding: Binding {
                account: "account".to_owned(),
                generation: 1,
            },
            entry_side: Side::Buy,
            entry_price: d("100"),
            protected_size: d("1"),
            take_profit: d("110"),
            stop_loss: d("90"),
            quote_asset: "USD".to_owned(),
            note: None,
            can_edit: true,
            edit_hint: None,
            can_cancel: true,
        }
    }

    fn ticket_bracket_draft() -> ChartTicketBracketDraft {
        ChartTicketBracketDraft {
            market: MarketRef {
                source: "coinbase".to_owned(),
                symbol: "BTC-USD".to_owned(),
            },
            venue: TradingVenue::Broker(degenview_brokers::BrokerId::new("coinbase")),
            binding: Binding {
                account: "account".to_owned(),
                generation: 1,
            },
            draft_key: "draft-1".to_owned(),
            side: Side::Buy,
            size_text: "1".to_owned(),
            size_base: Some(d("1")),
            reference_price: Some(d("100")),
            entry: Some(d("100")),
            take_profit: Some(d("110")),
            stop_loss: Some(d("90")),
            quote_asset: "USD".to_owned(),
        }
    }

    const BODY: Pos2 = Pos2::new(700.0, 200.0);

    #[test]
    fn dropping_a_line_proposes_its_landing_price_and_changes_nothing_by_itself() {
        let asked = drive(
            &state(),
            vec![
                vec![egui::Event::PointerMoved(BODY)],
                vec![button(BODY, true)],
                vec![egui::Event::PointerMoved(Pos2::new(700.0, 180.0))],
                vec![egui::Event::PointerMoved(Pos2::new(700.0, 150.0))],
                vec![button(Pos2::new(700.0, 150.0), false)],
                vec![],
            ],
        );
        // y = 150 is price 125.
        assert_eq!(
            asked,
            vec![BrokerOverlayAction::ProposeEdit {
                id: "o1".to_owned(),
                price: d("125")
            }]
        );
    }

    #[test]
    fn escape_while_dragging_drops_the_proposal() {
        let mut frames = vec![
            vec![egui::Event::PointerMoved(BODY)],
            vec![button(BODY, true)],
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 150.0))],
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 140.0))],
            escape(),
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 130.0))],
        ];
        frames.push(vec![button(Pos2::new(700.0, 130.0), false)]);
        frames.push(vec![]);
        assert_eq!(drive(&state(), frames), Vec::new(), "nothing is asked");
    }

    #[test]
    fn the_escape_that_drops_a_drag_is_spent() {
        let state = state();
        let mut screen = Screen::new(Vec2::new(800.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
        for events in [
            vec![egui::Event::PointerMoved(BODY)],
            vec![button(BODY, true)],
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 150.0))],
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 140.0))],
            escape(),
        ] {
            let _ = screen.run(events, |ui| {
                state.show_markers(ui, plot, &scale);
            });
        }
        assert!(
            !screen
                .ctx
                .input(|input| input.key_pressed(egui::Key::Escape))
        );
    }

    #[test]
    fn a_line_that_is_not_editable_does_not_move_and_one_that_is_clicked_opens() {
        let mut fixed = state();
        fixed.lines[0].can_edit = false;
        let drag = vec![
            vec![egui::Event::PointerMoved(BODY)],
            vec![button(BODY, true)],
            vec![egui::Event::PointerMoved(Pos2::new(700.0, 150.0))],
            vec![button(Pos2::new(700.0, 150.0), false)],
            vec![],
        ];
        assert_eq!(
            drive(&fixed, drag),
            Vec::new(),
            "a line that cannot be edited cannot be dragged"
        );

        let click = vec![
            vec![egui::Event::PointerMoved(BODY)],
            vec![button(BODY, true)],
            vec![button(BODY, false)],
            vec![],
        ];
        assert_eq!(
            drive(&state(), click),
            vec![BrokerOverlayAction::Open("o1".to_owned())]
        );
    }

    #[test]
    fn the_minus_asks_to_cancel_and_a_line_already_being_cancelled_cannot_be_asked_again() {
        let mut screen = Screen::new(Vec2::new(800.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
        let output = screen.run(vec![], |ui| {
            let _ = state().show_markers(ui, plot, &scale);
        });
        let x_at = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "−" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("working order minus");
        let click = vec![
            vec![egui::Event::PointerMoved(x_at)],
            vec![button(x_at, true)],
            vec![button(x_at, false)],
            vec![],
        ];
        assert_eq!(
            drive(&state(), click.clone()),
            vec![BrokerOverlayAction::Cancel("o1".to_owned())]
        );
        let mut cancelling = state();
        cancelling.lines[0].can_cancel = false;
        cancelling.lines[0].can_edit = false;
        assert_eq!(drive(&cancelling, click), Vec::new());
    }

    #[test]
    fn dragging_a_bracket_leg_requires_checkmark_before_the_broker_review() {
        let bracket_state = BrokerCardState {
            show_lines: true,
            brackets: vec![bracket()],
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        };
        let live_bracket = bracket_state.brackets[0].clone();
        // The take-profit level is close to entry, so its label is displaced above the entry.
        let at = Pos2::new(760.0, 158.0);
        let mut screen = Screen::new(Vec2::new(800.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
        let mut asked = Vec::new();
        let mut last = None;
        for events in [
            vec![egui::Event::PointerMoved(at)],
            vec![button(at, true)],
            vec![egui::Event::PointerMoved(Pos2::new(760.0, 140.0))],
            vec![egui::Event::PointerMoved(Pos2::new(760.0, 140.0))],
            vec![button(Pos2::new(760.0, 140.0), false)],
            vec![],
        ] {
            last = Some(screen.run(events, |ui| {
                asked.extend(bracket_state.show_markers(ui, plot, &scale));
            }));
        }
        assert!(asked.is_empty(), "dropping only stages the live change");
        let output = last.unwrap();
        let check = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "✓" => {
                    Some(text.pos + text.galley.size() / 2.0)
                }
                _ => None,
            })
            .expect("staged leg checkmark");
        for events in [
            vec![egui::Event::PointerMoved(check)],
            vec![button(check, true)],
            vec![button(check, false)],
        ] {
            screen.run(events, |ui| {
                asked.extend(bracket_state.show_markers(ui, plot, &scale));
            });
        }
        assert_eq!(
            asked,
            vec![BrokerOverlayAction::ProposeBracketEdit {
                id: "attached-1".to_owned(),
                leg: BracketLeg::TakeProfit,
                price: d("130"),
                venue: live_bracket.venue,
                binding: live_bracket.binding.clone(),
            }]
        );

        let mut fresh = Screen::new(Vec2::new(800.0, 400.0));
        let output = fresh.run(vec![], |ui| {
            let _ = bracket_state.show_markers(ui, plot, &scale);
        });
        let close = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "−" => {
                    let center = text.pos + text.galley.size() / 2.0;
                    ((center.y - 158.0).abs() < 3.0).then_some(center)
                }
                _ => None,
            })
            .expect("working take-profit minus");
        assert_eq!(
            drive(
                &bracket_state,
                vec![
                    vec![egui::Event::PointerMoved(close)],
                    vec![button(close, true)],
                    vec![button(close, false)],
                    vec![],
                ],
            ),
            vec![BrokerOverlayAction::CancelBracket {
                id: "attached-1".to_owned(),
                venue: live_bracket.venue,
                binding: live_bracket.binding,
            }],
            "either bracket level's close control cancels the full broker-managed OCO pair"
        );
        let mut read_only = bracket_state;
        read_only.brackets[0].can_edit = false;
        read_only.brackets[0].can_cancel = false;
        assert_eq!(
            bracket_pill(
                &read_only.brackets[0],
                BracketLeg::TakeProfit,
                "110.00",
                "1",
                theme::up(),
                d("10"),
            )
            .close_label,
            tr!("Cancel the full broker bracket (take profit and stop loss)").to_owned()
        );
    }

    #[test]
    fn a_staged_broker_bracket_change_is_discarded_on_escape_or_snapshot_change() {
        let mut state = BrokerCardState {
            show_lines: true,
            brackets: vec![bracket()],
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        };
        let mut screen = Screen::new(Vec2::new(800.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
        let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
        let mut frame = |state: &BrokerCardState, events| {
            let mut actions = Vec::new();
            let output = screen.run(events, |ui| {
                actions.extend(state.show_markers(ui, plot, &scale));
            });
            (output, actions)
        };
        let at = Pos2::new(760.0, 158.0);
        let destination = Pos2::new(760.0, 140.0);
        for reason in 0..2 {
            for events in [
                vec![egui::Event::PointerMoved(at)],
                vec![button(at, true)],
                vec![egui::Event::PointerMoved(destination)],
                vec![button(destination, false)],
            ] {
                assert!(frame(&state, events).1.is_empty());
            }
            let (staged, _) = frame(&state, vec![]);
            assert!(staged.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == "✓"
            )));
            if reason == 0 {
                let other = Pos2::new(760.0, 242.0);
                for events in [
                    vec![egui::Event::PointerMoved(other)],
                    vec![button(other, true)],
                    vec![egui::Event::PointerMoved(Pos2::new(760.0, 270.0))],
                    vec![button(Pos2::new(760.0, 270.0), false)],
                ] {
                    assert!(frame(&state, events).1.is_empty());
                }
                let key = egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: Some(egui::Key::Escape),
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                };
                assert!(frame(&state, vec![key]).1.is_empty());
            } else {
                let mut changed = bracket();
                changed.take_profit = d("115");
                state.set_brackets(vec![changed]);
            }
            let (after, actions) = frame(&state, vec![]);
            assert!(actions.is_empty());
            assert!(!after.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == "✓"
            )));
        }
    }

    #[test]
    fn dragging_a_ticket_bracket_level_updates_only_its_transient_draft_field() {
        let draft = ticket_bracket_draft();
        let draft_state = BrokerCardState {
            show_lines: false,
            ticket_bracket_draft: Some(draft.clone()),
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        };
        let at = Pos2::new(760.0, 158.0);
        assert_eq!(
            drive(
                &draft_state,
                vec![
                    vec![egui::Event::PointerMoved(at)],
                    vec![button(at, true)],
                    vec![egui::Event::PointerMoved(Pos2::new(760.0, 140.0))],
                    vec![egui::Event::PointerMoved(Pos2::new(760.0, 140.0))],
                    vec![button(Pos2::new(760.0, 140.0), false)],
                    vec![],
                ],
            ),
            vec![BrokerOverlayAction::UpdateDraftPrice {
                market: draft.market,
                venue: draft.venue,
                binding: draft.binding,
                draft_key: "draft-1".to_owned(),
                field: DraftField::TakeProfit,
                price: d("130"),
            }]
        );
    }

    #[test]
    fn draft_minus_requests_only_the_selected_ticket_change() {
        for field in [
            DraftField::Price,
            DraftField::TakeProfit,
            DraftField::StopLoss,
        ] {
            let mut draft = ticket_bracket_draft();
            if field == DraftField::Price {
                draft.entry = None;
            }
            let state = BrokerCardState {
                ticket_bracket_draft: Some(draft.clone()),
                price_increment: Some(d("0.5")),
                ..BrokerCardState::default()
            };
            let mut screen = Screen::new(Vec2::new(800.0, 400.0));
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 400.0));
            let scale = PriceScale::linear(0.0, 200.0, 0.0, 400.0);
            let output = screen.run(vec![], |ui| {
                let _ = state.show_markers(ui, plot, &scale);
            });
            let tag = match field {
                DraftField::Price => "DRAFT ENTRY",
                DraftField::TakeProfit => "DRAFT TP",
                DraftField::StopLoss => "DRAFT SL",
                _ => unreachable!(),
            };
            let tag_y = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == tag => {
                        Some(text.pos.y + text.galley.size().y / 2.0)
                    }
                    _ => None,
                })
                .expect("draft marker");
            let at = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == "−" => {
                        let center = text.pos + text.galley.size() / 2.0;
                        ((center.y - tag_y).abs() < 3.0).then_some(center)
                    }
                    _ => None,
                })
                .expect("draft minus");
            let mut actions = Vec::new();
            for events in [
                vec![egui::Event::PointerMoved(at)],
                vec![button(at, true)],
                vec![button(at, false)],
            ] {
                screen.run(events, |ui| {
                    actions.extend(state.show_markers(ui, plot, &scale));
                });
            }
            let expected = if field == DraftField::Price {
                None
            } else {
                Some(field)
            };
            assert_eq!(
                actions,
                vec![BrokerOverlayAction::RemoveDraft {
                    market: draft.market,
                    venue: draft.venue,
                    binding: draft.binding,
                    draft_key: draft.draft_key,
                    field: expected,
                }]
            );
        }
    }

    #[test]
    fn dragging_a_blank_ticket_exit_handle_adds_only_that_draft_level() {
        let mut draft = ticket_bracket_draft();
        draft.entry = None;
        draft.take_profit = None;
        draft.stop_loss = None;
        draft.reference_price = Some(d("100"));
        let draft_state = BrokerCardState {
            show_lines: false,
            ticket_bracket_draft: Some(draft.clone()),
            price_increment: Some(d("0.5")),
            ..BrokerCardState::default()
        };
        let origin = Pos2::new(760.0, 178.0);
        let destination = Pos2::new(760.0, 120.0);

        assert_eq!(
            drive(
                &draft_state,
                vec![
                    vec![egui::Event::PointerMoved(origin)],
                    vec![button(origin, true)],
                    vec![egui::Event::PointerMoved(destination)],
                    vec![egui::Event::PointerMoved(destination)],
                    vec![button(destination, false)],
                    vec![],
                ],
            ),
            vec![BrokerOverlayAction::UpdateDraftPrice {
                market: draft.market,
                venue: draft.venue,
                binding: draft.binding,
                draft_key: "draft-1".to_owned(),
                field: DraftField::TakeProfit,
                price: d("140"),
            }]
        );
    }

    #[test]
    #[ignore = "writes pictures"]
    fn gallery_of_chart_trading() {
        let _restore = theme::RestoreDefaultTheme;
        for light in [false, true] {
            let appearance = if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            };
            for draft_view in 0..3 {
                let mut screen = Screen::new(Vec2::new(760.0, 300.0));
                screen.ctx.set_theme(appearance);
                let mut state = state();
                if draft_view != 0 {
                    state.show_lines = false;
                    state.lines.clear();
                    state.ticket_bracket_draft = Some(ChartTicketBracketDraft {
                        market: MarketRef {
                            source: "coinbase".to_owned(),
                            symbol: "BTC-USD".to_owned(),
                        },
                        venue: TradingVenue::Broker(degenview_brokers::BrokerId::new("coinbase")),
                        binding: Binding {
                            account: "account".to_owned(),
                            generation: 1,
                        },
                        draft_key: "draft-1".to_owned(),
                        side: Side::Buy,
                        size_text: "1".to_owned(),
                        size_base: Some(d("1")),
                        reference_price: Some(d("100")),
                        entry: (draft_view == 1).then_some(d("100")),
                        take_profit: (draft_view == 1).then_some(d("120")),
                        stop_loss: (draft_view == 1).then_some(d("80")),
                        quote_asset: "USD".to_owned(),
                    });
                } else {
                    state.lines = vec![
                        OrderLine {
                            price: 150.0,
                            price_text: "150.00".into(),
                            ..line()
                        },
                        OrderLine {
                            id: "o2".to_owned(),
                            side: Side::Sell,
                            tint: theme::down(),
                            price: 60.0,
                            price_text: "60.00".into(),
                            note: Some("cancel requested"),
                            can_cancel: false,
                            can_edit: false,
                            ..line()
                        },
                    ];
                    state.brackets = vec![bracket()];
                }
                let plot = Rect::from_min_size(Pos2::new(0.0, 40.0), Vec2::new(760.0, 260.0));
                let scale = PriceScale::linear(0.0, 200.0, 40.0, 260.0);
                let mut output = None;
                for _ in 0..3 {
                    output = Some(screen.run(vec![], |ui| {
                        theme::sync(ui.ctx());
                        ui.painter().rect_filled(
                            Rect::from_min_size(Pos2::ZERO, Vec2::new(760.0, 300.0)),
                            0.0,
                            crate::ui::kit::window(),
                        );
                        let _ = state.show_markers(ui, plot, &scale);
                        let mut header = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(Rect::from_min_size(
                                    Pos2::new(12.0, 8.0),
                                    Vec2::new(740.0, 28.0),
                                ))
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        let _ = quick_trade_buttons(
                            &mut header,
                            "Acme",
                            Some("89,999.50"),
                            Some("90,000.50"),
                            Ok(()),
                        );
                    }));
                }
                screen.save(
                    &format!(
                        "live-chart-{}-{}",
                        match draft_view {
                            0 => "bracket",
                            1 => "ticket-draft",
                            _ => "ticket-draft-empty",
                        },
                        if light { "light" } else { "dark" }
                    ),
                    output.unwrap(),
                );
            }
        }
    }

    /// Draws the live pills at the right end of a right-to-left row, the way a card header does,
    /// and returns the pills' block, the side pressed and the cursor the frame asked for.
    fn header_row(
        screen: &mut Screen,
        entry: Result<(), Unavailable>,
        events: Vec<egui::Event>,
    ) -> (Rect, Option<Side>, egui::CursorIcon) {
        let mut block = Rect::NOTHING;
        let mut pressed = None;
        let output = screen.run(events, |ui| {
            theme::sync(ui.ctx());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let drawn = ui.scope(|ui| {
                    quick_trade_buttons(ui, "Coinbase", Some("64,348.10"), Some("64,348.20"), entry)
                });
                block = drawn.response.rect;
                pressed = drawn.inner;
            });
        });
        (block, pressed, output.platform_output.cursor_icon)
    }

    #[test]
    fn sell_is_the_left_pill_and_buy_the_right_even_in_a_right_to_left_row() {
        let mut screen = Screen::new(Vec2::new(600.0, 100.0));
        header_row(&mut screen, Ok(()), vec![]);
        let (block, _, _) = header_row(&mut screen, Ok(()), vec![]);
        for (x, side) in [
            (block.left() + 10.0, Side::Sell),
            (block.right() - 10.0, Side::Buy),
        ] {
            let at = Pos2::new(x, block.center().y);
            header_row(&mut screen, Ok(()), vec![egui::Event::PointerMoved(at)]);
            header_row(&mut screen, Ok(()), vec![button(at, true)]);
            let (_, pressed, _) = header_row(&mut screen, Ok(()), vec![button(at, false)]);
            assert_eq!(pressed, Some(side), "a click at x = {x}");
        }
    }

    #[test]
    fn the_pills_show_a_pointing_hand_and_a_blocked_one_a_not_allowed_cursor() {
        for (entry, cursor) in [
            (Ok(()), egui::CursorIcon::PointingHand),
            (Err(Unavailable::NotConnected), egui::CursorIcon::NotAllowed),
        ] {
            let mut screen = Screen::new(Vec2::new(600.0, 100.0));
            header_row(&mut screen, entry, vec![]);
            let (block, _, _) = header_row(&mut screen, entry, vec![]);
            let at = block.center();
            header_row(&mut screen, entry, vec![egui::Event::PointerMoved(at)]);
            let (_, _, shown) = header_row(&mut screen, entry, vec![]);
            assert_eq!(shown, cursor);
        }
    }
}
