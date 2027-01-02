//! Paper trading on a chart card: the SELL / BUY pills in the card header, and the markers drawn
//! over the plot — one dashed rule and tag pill per open position and per working order, with a
//! close / cancel button, and the order pills draggable to a new price.
//!
//! Markers sit on the chart's own price scale (the one candles and drawings use), so a rule lies
//! exactly at its price when the chart zooms or the axis is dragged. Pure views returning actions;
//! the host applies them to the store.

use crate::i18n::{tr, tr_c};
use crate::model::chart::context::Target;
use crate::model::paper::format::{self as fmt, pnl_tone};
use crate::model::paper::ticket::rounded_to_tick;
use crate::model::paper::{
    PaperBracket, PaperBracketEdit, PaperCurrency, PaperOrder, PaperOrderRole, PaperOrderSide,
    PaperOrderStatus, PaperOrderType, PaperPendingBracket, PaperPendingBracketEdit, PaperPosition,
};
use crate::trading::draft::DraftField;
use crate::ui::accessibility;
use crate::ui::chart::card::PriceScale;
use crate::ui::paper::tables::{pnl_color, position_tint, side_tint};
use crate::ui::theme;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use std::collections::HashSet;
use std::sync::Arc;

pub const PILL_HEIGHT: f32 = 20.0;
const PILL_MARGIN: f32 = 8.0;

// MARK: Quick trade

/// "Sell $67,432.19" tooltips and accessibility text for the header pills.
pub fn quick_trade_help(side: PaperOrderSide, price_text: &str) -> String {
    tr!(
        "{side} {price} — opens a paper order ticket",
        side = side.label(),
        price = price_text
    )
}

/// Height of a header pill.
pub(in crate::ui) const QUICK_TRADE_HEIGHT: f32 = 24.0;
/// Gap between the two header pills.
const QUICK_TRADE_GAP: f32 = 4.0;

/// What a header pill says: the side and the price an order would open at.
fn quick_trade_text(side: PaperOrderSide, price_text: &str) -> String {
    format!("{}  {price_text}", side.badge_text())
}

/// The room SELL and BUY take in a card header for `price_text`, so the header can reserve exactly
/// that much instead of a guess a long price would overflow.
pub fn quick_trade_width(ui: &egui::Ui, price_text: &str) -> f32 {
    let pill = |side| {
        ui.painter()
            .layout_no_wrap(
                quick_trade_text(side, price_text),
                FontId::proportional(11.5),
                side_tint(side),
            )
            .size()
            .x
            + 18.0
    };
    pill(PaperOrderSide::Sell) + pill(PaperOrderSide::Buy) + QUICK_TRADE_GAP
}

/// SELL and BUY in a chart card's header: two tinted pills, each with the price an order would
/// open at. They open the order ticket; nothing is placed from here. Returns the side clicked.
///
/// The pills are laid out left to right in a block of their own, so SELL is always the left one,
/// even in the header's right-to-left end.
pub fn quick_trade_buttons_with_state(
    ui: &mut egui::Ui,
    price_text: &str,
    enabled: bool,
    unavailable_reason: Option<&str>,
) -> Option<PaperOrderSide> {
    let size = Vec2::new(quick_trade_width(ui, price_text), QUICK_TRADE_HEIGHT);
    ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Min), |ui| {
        let mut clicked = None;
        ui.spacing_mut().item_spacing.x = QUICK_TRADE_GAP;
        for side in [PaperOrderSide::Sell, PaperOrderSide::Buy] {
            let tint = side_tint(side);
            let galley = ui.painter().layout_no_wrap(
                quick_trade_text(side, price_text),
                FontId::proportional(11.5),
                if enabled {
                    tint
                } else {
                    theme::text_tertiary()
                },
            );
            let size = Vec2::new(galley.size().x + 18.0, QUICK_TRADE_HEIGHT);
            let (rect, response) = ui.allocate_exact_size(
                size,
                if enabled {
                    Sense::click()
                } else {
                    Sense::hover()
                },
            );
            let alpha = if !enabled {
                0.06
            } else if response.hovered() {
                0.24
            } else {
                0.14
            };
            ui.painter()
                .rect_filled(rect, 6.0, tint.gamma_multiply(alpha));
            ui.painter().galley(
                Pos2::new(rect.left() + 9.0, rect.center().y - galley.size().y / 2.0),
                galley,
                if enabled {
                    tint
                } else {
                    theme::text_tertiary()
                },
            );
            // The header is drawn over the plot, whose crosshair cursor would show here.
            let mut response = accessibility::label(
                response,
                tr!(
                    "{side} at {price}",
                    side = side.badge_text(),
                    price = price_text
                ),
            );
            if let Some(reason) = unavailable_reason {
                response = response.on_hover_text(reason);
            } else {
                response = response.on_hover_text(quick_trade_help(side, price_text));
            }
            response = response.on_hover_cursor(if enabled {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Default
            });
            if enabled && response.clicked() {
                clicked = Some(side);
            }
        }
        clicked
    })
    .inner
}

// MARK: Pills

/// What one marker's tag pill says.
#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub tag: String,
    pub tint: Color32,
    pub protection: bool,
    pub text: String,
    pub pnl: Option<(String, Color32)>,
    /// What the close mark does; empty for a marker that has none.
    pub close_label: String,
}

pub fn position_pill(position: &PaperPosition, pnl: f64, currency: PaperCurrency) -> Pill {
    let side = position.side();
    let size = fmt::quantity(position.quantity(), &position.instrument);
    let entry = fmt::price(position.average_entry_price, &position.instrument);
    Pill {
        tag: side.badge_text().to_owned(),
        tint: position_tint(side),
        protection: false,
        text: format!("{size} @ {entry}"),
        pnl: Some((
            fmt::signed_money(pnl, currency),
            pnl_color(pnl_tone(pnl), theme::text_secondary()),
        )),
        close_label: if side.is_long() {
            tr!("Close paper long position, {size}", size = size)
        } else {
            tr!("Close paper short position, {size}", size = size)
        },
    }
}

/// Take profit green, stop loss and plain stops orange-red, resting limits in the accent colour.
pub fn order_tint(order: &PaperOrder) -> Color32 {
    match order.role {
        PaperOrderRole::TakeProfit => theme::up(),
        PaperOrderRole::StopLoss => theme::down(),
        PaperOrderRole::Entry => match order.kind {
            PaperOrderType::Stop | PaperOrderType::StopLimit => theme::REPLAY,
            _ => theme::accent(),
        },
    }
}

pub fn order_pill(order: &PaperOrder, displayed_price: f64) -> Pill {
    let instrument = &order.instrument;
    let price = fmt::price(displayed_price, instrument);
    let quantity = fmt::quantity(order.remaining_quantity(), instrument);
    Pill {
        tag: if order.role == PaperOrderRole::Entry {
            order.kind.badge_text().to_owned()
        } else {
            order.role.badge_text().to_owned()
        },
        tint: order_tint(order),
        protection: order.role != PaperOrderRole::Entry,
        text: format!("{} {quantity} @ {price}", order.side.badge_text()),
        pnl: (order.status == PaperOrderStatus::AwaitingParent).then(|| {
            (
                tr_c!("order status", "Pending").to_owned(),
                theme::text_secondary(),
            )
        }),
        close_label: cancel_label(order.side, order.kind, &price),
    }
}

/// "Cancel paper buy limit order at 67,432": the pill's tooltip and spoken name. One whole message
/// for each side and type, because a language that changes a word with the ones beside it cannot
/// do that from two translated labels, and lowercasing a label is not how every language writes
/// one inside a sentence.
fn cancel_label(side: PaperOrderSide, kind: PaperOrderType, price: &str) -> String {
    use PaperOrderSide::{Buy, Sell};
    use PaperOrderType::{Limit, Market, Stop, StopLimit};
    match (side, kind) {
        (Buy, Market) => tr!("Cancel paper buy market order at {price}", price = price),
        (Buy, Limit) => tr!("Cancel paper buy limit order at {price}", price = price),
        (Buy, Stop) => tr!("Cancel paper buy stop order at {price}", price = price),
        (Buy, StopLimit) => tr!(
            "Cancel paper buy stop limit order at {price}",
            price = price
        ),
        (Sell, Market) => tr!("Cancel paper sell market order at {price}", price = price),
        (Sell, Limit) => tr!("Cancel paper sell limit order at {price}", price = price),
        (Sell, Stop) => tr!("Cancel paper sell stop order at {price}", price = price),
        (Sell, StopLimit) => tr!(
            "Cancel paper sell stop limit order at {price}",
            price = price
        ),
    }
}

/// The price an order's marker sits at; a market order has none. A stop-limit rests at its stop
/// until it triggers, then at its limit.
pub fn marker_price(order: &PaperOrder) -> Option<f64> {
    match order.kind {
        PaperOrderType::Limit => order.limit_price,
        PaperOrderType::Stop => order.stop_price,
        PaperOrderType::StopLimit if order.stop_triggered => order.limit_price,
        PaperOrderType::StopLimit => order.stop_price,
        PaperOrderType::Market => None,
    }
}

/// Where a dragged order lands: the pointer's price on the chart scale, on the instrument's tick.
/// None for a price that would not be positive.
pub(in crate::ui) fn dropped_price(scale: &PriceScale, y: f32, order: &PaperOrder) -> Option<f64> {
    let price = rounded_to_tick(scale.price(y), &order.instrument);
    (price > 0.0 && price.is_finite()).then_some(price)
}

// MARK: Overlay

/// One position and its open P&L, as the host supplies them.
pub struct OverlayPosition<'a> {
    pub position: &'a PaperPosition,
    pub unrealized_pnl: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PaperOverlayAction {
    EditPosition {
        chart_id: u64,
        account_id: u64,
        instrument_key: String,
    },
    ClosePosition {
        account_id: u64,
        instrument_key: String,
    },
    /// An order marker was dropped on a new price.
    ModifyOrder {
        order_id: u64,
        price: f64,
    },
    ModifyBracket {
        chart_id: u64,
        edit: PaperBracketEdit,
    },
    ApplyPendingBracket {
        chart_id: u64,
        edit: PaperPendingBracketEdit,
    },
    CancelPendingBracket {
        chart_id: u64,
        edit: PaperPendingBracketEdit,
    },
    ApplyBracketLeg {
        chart_id: u64,
        edit: PaperBracketEdit,
        role: PaperOrderRole,
    },
    CancelBracketLeg {
        chart_id: u64,
        edit: PaperBracketEdit,
        role: PaperOrderRole,
    },
    UpdateBracketProposal(Option<PaperBracketEdit>),
    UpdatePendingBracketProposal(Option<PaperPendingBracketEdit>),
    UpdateTicketDraftPrice {
        chart_id: u64,
        account_id: u64,
        draft_key: String,
        field: DraftField,
        price: f64,
    },
    RemoveTicketDraft {
        chart_id: u64,
        account_id: u64,
        draft_key: String,
        field: Option<DraftField>,
    },
    CancelOrder(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaperBracketDraftLevel {
    /// `None` marks a market-price reference, which is informative but not editable.
    pub field: Option<DraftField>,
    pub label: String,
    pub price: f64,
    pub placeholder: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaperBracketDraft {
    pub chart_id: u64,
    pub account_id: Option<u64>,
    pub draft_key: String,
    pub side: PaperOrderSide,
    pub instrument: crate::model::paper::PaperInstrument,
    pub quantity: Option<f64>,
    pub entry_reference: Option<f64>,
    pub levels: Vec<PaperBracketDraftLevel>,
}

impl PaperBracketDraft {
    pub fn exit_issue(&self, field: DraftField, price: f64) -> Option<String> {
        let above = exit_above(self.side, field)?;
        let entry = self.entry_reference?;
        if above && price <= entry {
            let shown = fmt::price(entry, &self.instrument);
            Some(tr!("Must be above {price}.", price = shown))
        } else if !above && price >= entry {
            let shown = fmt::price(entry, &self.instrument);
            Some(tr!("Must be below {price}.", price = shown))
        } else {
            None
        }
    }
}

fn exit_above(side: PaperOrderSide, field: DraftField) -> Option<bool> {
    match (side, field) {
        (PaperOrderSide::Buy, DraftField::TakeProfit)
        | (PaperOrderSide::Sell, DraftField::StopLoss) => Some(true),
        (PaperOrderSide::Buy, DraftField::StopLoss)
        | (PaperOrderSide::Sell, DraftField::TakeProfit) => Some(false),
        _ => None,
    }
}

fn valid_exit(side: PaperOrderSide, field: DraftField, entry: f64, price: f64) -> bool {
    entry.is_finite()
        && entry > 0.0
        && price.is_finite()
        && price > 0.0
        && exit_above(side, field).is_some_and(
            |above| {
                if above { price > entry } else { price < entry }
            },
        )
}

#[derive(Clone)]
struct TicketDraftDrag {
    revision: u64,
    field: DraftField,
    y: f32,
    cancelled: bool,
}

#[derive(Clone)]
struct TicketDraftWarning {
    revision: u64,
    field: DraftField,
    message: String,
}

fn ticket_draft_drag_id(ui: &egui::Ui, chart_id: u64) -> egui::Id {
    ui.scope_id()
        .with(("paper-ticket-draft-drag", ui.ctx().viewport_id(), chart_id))
}

pub struct PaperOverlayInput<'a> {
    pub chart_id: u64,
    pub positions: &'a [OverlayPosition<'a>],
    pub brackets: &'a [PaperBracket],
    pub proposal: Option<&'a PaperBracketEdit>,
    pub pending_brackets: &'a [PaperPendingBracket],
    pub pending_proposal: Option<&'a PaperPendingBracketEdit>,
    pub bracket_edit_allowed: bool,
    pub position_bracket_edit_allowed: bool,
    pub order_edit_allowed: bool,
    pub orders: &'a [PaperOrder],
    pub currency: PaperCurrency,
}

/// A marker that was right-clicked, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct MarkerMenu {
    pub target: Target,
    pub at: Pos2,
}

/// Draws the markers over `plot` and returns what the user did to them, and the marker they
/// right-clicked, if any.
pub(in crate::ui) fn show(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    input: &PaperOverlayInput,
) -> (Vec<PaperOverlayAction>, Option<MarkerMenu>) {
    let mut actions = Vec::new();
    let mut menu = None;
    for entry in input.positions {
        let pill = position_pill(entry.position, entry.unrealized_pnl, input.currency);
        let y = scale.y(entry.position.average_entry_price);
        let id = egui::Id::unique((
            "paper-position",
            entry.position.account_id,
            &entry.position.instrument.key,
        ));
        let result = marker(ui, plot, y, &pill, id, false);
        if result.double_clicked {
            actions.push(PaperOverlayAction::EditPosition {
                chart_id: input.chart_id,
                account_id: entry.position.account_id,
                instrument_key: entry.position.instrument.key.clone(),
            });
        }
        if let Some(at) = result.secondary {
            menu = Some(MarkerMenu {
                target: Target::Position {
                    key: entry.position.instrument.key.clone(),
                },
                at,
            });
        }
        if result.closed {
            actions.push(PaperOverlayAction::ClosePosition {
                account_id: entry.position.account_id,
                instrument_key: entry.position.instrument.key.clone(),
            });
        }
    }
    let mut bracket_order_ids = HashSet::new();
    for bracket in input.brackets {
        if let Some(leg) = &bracket.take_profit {
            bracket_order_ids.insert(leg.order_id);
        }
        if let Some(leg) = &bracket.stop_loss {
            bracket_order_ids.insert(leg.order_id);
        }
        let (bracket_actions, bracket_menu) = show_bracket(
            ui,
            plot,
            scale,
            bracket,
            input.chart_id,
            input.proposal,
            input.position_bracket_edit_allowed,
        );
        actions.extend(bracket_actions);
        if bracket_menu.is_some() {
            menu = bracket_menu;
        }
    }
    let mut pending_order_ids = HashSet::new();
    for bracket in input.pending_brackets {
        for role in [PaperOrderRole::TakeProfit, PaperOrderRole::StopLoss] {
            if let Some(leg) = bracket.leg(role) {
                pending_order_ids.insert(leg.id);
            }
        }
        actions.extend(show_pending_bracket(
            ui,
            plot,
            scale,
            bracket,
            input.chart_id,
            input.pending_proposal,
            input.bracket_edit_allowed,
        ));
    }
    for order in input.orders {
        if bracket_order_ids.contains(&order.id) || pending_order_ids.contains(&order.id) {
            continue;
        }
        let Some(price) = marker_price(order) else {
            continue;
        };
        let id = egui::Id::unique(("paper-order", order.id));
        let base_y = scale.y(price);
        if order.status == PaperOrderStatus::AwaitingParent {
            let pill = order_pill(order, price);
            let _ = marker_with_close(
                ui,
                plot,
                base_y,
                &pill,
                id,
                false,
                false,
                true,
                None,
                Some(tr_c!("order status", "Pending").to_owned()),
            );
            continue;
        }
        // While dragging, the pill follows the pointer and shows the price it would land on.
        let dragging_y = ui.ctx().data(|data| data.get_temp::<f32>(id.with("y")));
        let shown_price = dragging_y
            .and_then(|y| dropped_price(scale, y, order))
            .unwrap_or(price);
        let y = dragging_y.unwrap_or(base_y);
        let pill = order_pill(order, shown_price);
        let result = marker_with_reason(
            ui,
            plot,
            y,
            &pill,
            id,
            input.order_edit_allowed,
            (!input.order_edit_allowed)
                .then(|| tr!("Paper orders are not available during replay.").to_owned()),
        );
        if let Some(at) = result.secondary {
            menu = Some(MarkerMenu {
                target: Target::Order { id: order.id },
                at,
            });
        }
        if result.closed {
            ui.ctx().data_mut(|data| data.remove::<f32>(id.with("y")));
            actions.push(PaperOverlayAction::CancelOrder(order.id));
            continue;
        }
        match result.drag {
            Drag::Moving(y) => ui.ctx().data_mut(|data| {
                data.insert_temp(id.with("y"), y);
            }),
            Drag::Dropped(y) => {
                ui.ctx().data_mut(|data| data.remove::<f32>(id.with("y")));
                if let Some(price) = dropped_price(scale, y, order) {
                    actions.push(PaperOverlayAction::ModifyOrder {
                        order_id: order.id,
                        price,
                    });
                }
            }
            Drag::None => {}
        }
    }
    (actions, menu)
}

pub(in crate::ui) enum Drag {
    None,
    Moving(f32),
    Dropped(f32),
}

pub(in crate::ui) struct MarkerResult {
    pub(in crate::ui) closed: bool,
    pub(in crate::ui) drag: Drag,
    /// Where the pill was right-clicked.
    pub(in crate::ui) secondary: Option<Pos2>,
    /// The pill's body was clicked (not dragged, not its close mark).
    pub(in crate::ui) clicked: bool,
    pub(in crate::ui) double_clicked: bool,
    pub(in crate::ui) focused: bool,
}

/// A marker's pill, measured and placed.
struct PillLayout {
    y: f32,
    rect: Rect,
    close_rect: Option<Rect>,
    tag_width: f32,
    tag: Arc<egui::Galley>,
    text: Arc<egui::Galley>,
    pnl: Option<Arc<egui::Galley>>,
}

fn layout_pill(
    painter: &egui::Painter,
    plot: Rect,
    y: f32,
    pill: &Pill,
    text_color: Color32,
    closeable: bool,
) -> PillLayout {
    let y = clamped_marker_y(plot, y);
    let tag = painter.layout_no_wrap(pill.tag.clone(), FontId::proportional(10.0), pill.tint);
    let text = painter.layout_no_wrap(pill.text.clone(), FontId::monospace(10.5), text_color);
    let pnl = pill
        .pnl
        .as_ref()
        .map(|(text, color)| painter.layout_no_wrap(text.clone(), FontId::monospace(10.5), *color));
    let tag_width = tag.size().x + 12.0;
    let body_width =
        text.size().x + pnl.as_ref().map_or(0.0, |pnl| pnl.size().x + 6.0) + 6.0 + 10.0;
    let width = tag_width + body_width;
    let rect = Rect::from_min_size(
        Pos2::new(plot.right() - PILL_MARGIN - width, y - PILL_HEIGHT / 2.0),
        Vec2::new(width, PILL_HEIGHT),
    );
    let close_rect = closeable.then(|| external_action_rect(plot, rect));
    PillLayout {
        y,
        rect,
        close_rect,
        tag_width,
        tag,
        text,
        pnl,
    }
}

/// The dashed rule, left edge of the plot to the pill.
fn paint_rule(painter: &egui::Painter, plot: Rect, layout: &PillLayout, pill: &Pill) {
    paint_rule_at(
        painter,
        plot,
        layout.y,
        layout
            .close_rect
            .map_or(layout.rect.left(), |rect| rect.left() - 3.0),
        pill,
    );
}

pub(in crate::ui) fn paint_rule_at(
    painter: &egui::Painter,
    plot: Rect,
    y: f32,
    right: f32,
    pill: &Pill,
) {
    let rule = Stroke::new(1.0, pill.tint.gamma_multiply(0.7));
    let right = right.clamp(plot.left(), plot.right());
    for dash in egui::Shape::dashed_line(
        &[Pos2::new(plot.left(), y), Pos2::new(right, y)],
        rule,
        4.0,
        3.0,
    ) {
        painter.add(dash);
    }
}

fn bracket_label_y(
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    role: PaperOrderRole,
    price: f64,
    other_price: Option<f64>,
) -> f32 {
    let y = scale.y(price);
    let entry_y = scale.y(bracket.average_entry_price);
    let other_y = other_price.map(|other| scale.y(other));
    let near_entry = (y - entry_y).abs() < PILL_HEIGHT + 2.0;
    let near_other = other_y.is_some_and(|other| (y - other).abs() < PILL_HEIGHT + 2.0);
    if !near_entry && !near_other {
        return clamped_marker_y(plot, y);
    }
    let direction = if near_entry {
        (match (bracket.side, role) {
            (crate::model::paper::PaperPositionSide::Long, PaperOrderRole::TakeProfit)
            | (crate::model::paper::PaperPositionSide::Short, PaperOrderRole::StopLoss) => -1.0,
            (crate::model::paper::PaperPositionSide::Long, PaperOrderRole::StopLoss)
            | (crate::model::paper::PaperPositionSide::Short, PaperOrderRole::TakeProfit) => 1.0,
            (_, PaperOrderRole::Entry) => 0.0,
        }) * if scale.inverted { -1.0 } else { 1.0 }
    } else if other_y.is_some_and(|other| y < other) {
        -1.0
    } else {
        1.0
    };
    clamped_marker_y(plot, y + direction * (PILL_HEIGHT + 2.0))
}

fn paint_bracket_rule(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    price: f64,
    label_y: f32,
    pill: &Pill,
    text_color: Color32,
    action_space: bool,
) -> PillLayout {
    let layout = layout_pill(painter, plot, label_y, pill, text_color, false);
    let level_y = scale.y(price);
    paint_rule_at(
        painter,
        plot,
        level_y,
        layout.rect.left() - if action_space { 28.0 } else { 0.0 },
        pill,
    );
    if (layout.y - level_y).abs() > 1.0 {
        painter.line_segment(
            [
                Pos2::new(layout.rect.left(), level_y),
                Pos2::new(layout.rect.left(), layout.y),
            ],
            Stroke::new(1.0, pill.tint.gamma_multiply(0.7)),
        );
    }
    layout
}

fn paint_bracket_level(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    price: f64,
    label_y: f32,
    pill: &Pill,
    text_color: Color32,
) {
    let layout = paint_bracket_rule(
        painter, plot, scale, price, label_y, pill, text_color, false,
    );
    paint_pill(painter, layout, pill, false);
}

pub(in crate::ui) fn paint_read_only_level(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    price: f64,
    label_y: f32,
    pill: &Pill,
    text_color: Color32,
) {
    let level_y = scale.y(price);
    let layout = layout_pill(painter, plot, label_y, pill, text_color, false);
    paint_rule_at(painter, plot, level_y, layout.rect.left(), pill);
    if (layout.y - level_y).abs() > 1.0 {
        painter.line_segment(
            [
                Pos2::new(layout.rect.left(), level_y),
                Pos2::new(layout.rect.left(), layout.y),
            ],
            Stroke::new(1.0, pill.tint.gamma_multiply(0.7)),
        );
    }
    paint_pill(painter, layout, pill, false);
}

/// The pill itself; `hot` highlights its close control.
fn paint_pill(painter: &egui::Painter, layout: PillLayout, pill: &Pill, hot: bool) {
    let PillLayout {
        rect,
        close_rect,
        tag_width,
        tag,
        text,
        pnl,
        ..
    } = layout;
    painter.rect_filled(rect, 6.0, theme::chrome().gamma_multiply(0.94));
    let tag_rect = Rect::from_min_size(rect.min, Vec2::new(tag_width, PILL_HEIGHT));
    painter.rect_filled(tag_rect, 6.0, pill.tint.gamma_multiply(0.18));
    painter.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, pill.tint.gamma_multiply(0.8)),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        Pos2::new(tag_rect.left() + 6.0, rect.center().y - tag.size().y / 2.0),
        tag,
        pill.tint,
    );
    let mut x = tag_rect.right() + 7.0;
    let text_width = text.size().x;
    painter.galley(
        Pos2::new(x, rect.center().y - text.size().y / 2.0),
        text,
        Color32::WHITE,
    );
    x += text_width + 6.0;
    if let Some(pnl) = pnl {
        painter.galley(
            Pos2::new(x, rect.center().y - pnl.size().y / 2.0),
            pnl,
            Color32::WHITE,
        );
    }
    if let Some(close_rect) = close_rect {
        paint_marker_action(painter, close_rect, pill, false, hot);
    }
}

fn paint_marker_action(painter: &egui::Painter, rect: Rect, pill: &Pill, apply: bool, hot: bool) {
    let center = rect.center();
    let radius = 8.5;
    let fill = if pill.protection && !apply {
        pill.tint.gamma_multiply(0.18)
    } else if hot {
        theme::card_fill(true)
    } else {
        Color32::TRANSPARENT
    };
    let color = pill.tint.gamma_multiply(0.8);
    painter.circle(center, radius, fill, Stroke::new(1.0, color));
    painter.text(
        center,
        Align2::CENTER_CENTER,
        if apply { "✓" } else { "−" },
        FontId::proportional(16.0),
        color,
    );
}

fn external_action_rect(plot: Rect, pill: Rect) -> Rect {
    let center_x = crate::ui::kit::fit::keep_within(
        pill.left() - 15.0,
        plot.left() + 10.0,
        plot.right() - 10.0,
    );
    Rect::from_center_size(Pos2::new(center_x, pill.center().y), Vec2::splat(20.0))
}

fn marker_action_rect(ui: &egui::Ui, plot: Rect, y: f32, pill: &Pill) -> Rect {
    let layout = layout_pill(
        ui.painter(),
        plot,
        y,
        pill,
        ui.visuals().text_color(),
        false,
    );
    external_action_rect(plot, layout.rect)
}

pub(in crate::ui) fn marker_action(
    ui: &mut egui::Ui,
    plot: Rect,
    y: f32,
    pill: &Pill,
    id: egui::Id,
    label: &str,
    apply: bool,
) -> bool {
    if plot.width() < 20.0 {
        return false;
    }
    let rect = marker_action_rect(ui, plot, y, pill);
    let response =
        accessibility::label(ui.interact(rect, id.with("action"), Sense::click()), label)
            .on_hover_text(label)
            .on_hover_cursor(egui::CursorIcon::PointingHand);
    let painter = ui.painter().with_clip_rect(plot);
    paint_marker_action(&painter, rect, pill, apply, response.hovered());
    if response.has_focus() {
        crate::ui::kit::focus::paint_ring(&painter, rect.shrink(2.0), 8.0);
    }
    response.clicked()
}

/// A dashed rule across the plot at `y`, ending in the pill against the right edge.
pub(in crate::ui) fn marker(
    ui: &mut egui::Ui,
    plot: Rect,
    y: f32,
    pill: &Pill,
    id: egui::Id,
    draggable: bool,
) -> MarkerResult {
    marker_with_reason(ui, plot, y, pill, id, draggable, None)
}

/// A price-level handle whose pill may move to avoid collisions. Unset ticket levels can omit the
/// horizontal rule while retaining a connector to their reference price.
pub(in crate::ui) struct MarkerLevel<'a> {
    pub level_y: f32,
    pub label_y: f32,
    pub pill: &'a Pill,
    pub id: egui::Id,
    pub draw_rule: bool,
    pub draggable: bool,
    pub closeable: bool,
    pub action_space: bool,
    pub accessible_label: String,
    pub unavailable_reason: Option<String>,
}

pub(in crate::ui) fn marker_level(
    ui: &mut egui::Ui,
    plot: Rect,
    marker: MarkerLevel<'_>,
) -> MarkerResult {
    let painter = ui.painter().with_clip_rect(plot);
    let layout = layout_pill(
        &painter,
        plot,
        marker.label_y,
        marker.pill,
        ui.visuals().text_color(),
        marker.closeable,
    );
    let level_y = clamped_marker_y(plot, marker.level_y);
    if marker.draw_rule {
        paint_rule_at(
            &painter,
            plot,
            level_y,
            layout.rect.left()
                - if marker.action_space || marker.closeable {
                    28.0
                } else {
                    0.0
                },
            marker.pill,
        );
    }
    if (layout.y - level_y).abs() > 1.0 {
        painter.line_segment(
            [
                Pos2::new(layout.rect.left(), level_y),
                Pos2::new(layout.rect.left(), layout.y),
            ],
            Stroke::new(1.0, marker.pill.tint.gamma_multiply(0.7)),
        );
    }
    marker_with_close(
        ui,
        plot,
        marker.label_y,
        marker.pill,
        marker.id,
        marker.draggable,
        marker.closeable,
        false,
        Some(marker.accessible_label),
        marker.unavailable_reason,
    )
}

fn marker_with_reason(
    ui: &mut egui::Ui,
    plot: Rect,
    y: f32,
    pill: &Pill,
    id: egui::Id,
    draggable: bool,
    unavailable_reason: Option<String>,
) -> MarkerResult {
    marker_with_close(
        ui,
        plot,
        y,
        pill,
        id,
        draggable,
        true,
        true,
        None,
        unavailable_reason,
    )
}

fn marker_with_close(
    ui: &mut egui::Ui,
    plot: Rect,
    y: f32,
    pill: &Pill,
    id: egui::Id,
    draggable: bool,
    closeable: bool,
    draw_rule: bool,
    accessible_label: Option<String>,
    unavailable_reason: Option<String>,
) -> MarkerResult {
    let painter = ui.painter().with_clip_rect(plot);
    let layout = layout_pill(
        &painter,
        plot,
        y,
        pill,
        ui.visuals().text_color(),
        closeable,
    );
    let (y, rect, close_rect) = (layout.y, layout.rect, layout.close_rect);
    if draw_rule {
        paint_rule(&painter, plot, &layout, pill);
    }

    // At narrow widths the external action can overlap the body.
    let close_response = close_rect.map(|close_rect| {
        accessibility::label(
            ui.interact(close_rect, id.with("close"), Sense::click()),
            &pill.close_label,
        )
        .on_hover_text(&pill.close_label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
    });
    let close_clicked = close_response.as_ref().is_some_and(egui::Response::clicked);
    let mut body = ui.interact(
        rect,
        id.with("body"),
        if draggable {
            Sense::click_and_drag()
        } else {
            Sense::click()
        },
    );
    if !closeable && body.clicked() {
        body.request_focus();
    }
    if let Some(accessible_label) = accessible_label {
        body = accessibility::label(body, accessible_label);
    }
    if let Some(unavailable_reason) = unavailable_reason {
        body = body.on_hover_text(unavailable_reason);
    }
    let hot_close = close_response.as_ref().is_some_and(egui::Response::hovered);
    paint_pill(&painter, layout, pill, hot_close);
    if close_response
        .as_ref()
        .is_some_and(egui::Response::has_focus)
        && let Some(rect) = close_rect
    {
        crate::ui::kit::focus::paint_ring(&painter, rect.shrink(2.0), 8.0);
    }

    // The body is registered after the action, so read both if their hit targets overlap.
    let on_mark = close_rect.is_some_and(|close_rect| {
        body.interact_pointer_pos()
            .is_some_and(|at| close_rect.contains(at))
    });
    let closed = close_clicked || (body.clicked() && on_mark);
    let clicked = body.clicked() && !closed;
    let drag = if !draggable {
        Drag::None
    } else if body.dragged() {
        body.interact_pointer_pos().map_or(Drag::None, |pos| {
            Drag::Moving(clamped_marker_y(plot, pos.y))
        })
    } else if body.drag_stopped() {
        body.interact_pointer_pos().map_or(Drag::Dropped(y), |pos| {
            Drag::Dropped(clamped_marker_y(plot, pos.y))
        })
    } else {
        Drag::None
    };
    let secondary = body
        .secondary_clicked()
        .then(|| body.interact_pointer_pos())
        .flatten();
    if secondary.is_some() {
        // The card reads it next frame.
        ui.ctx().request_repaint();
    }
    if draggable && body.hovered() && !hot_close {
        body.clone().on_hover_text(if closeable {
            tr!("Drag to modify; release to commit")
        } else {
            tr!("Drag or use arrow keys to propose a bracket edit")
        });
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }
    MarkerResult {
        closed,
        drag,
        secondary,
        clicked,
        double_clicked: body.double_clicked() && !closed,
        focused: body.has_focus(),
    }
}

fn paint_bracket_zones(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    proposal: Option<&PaperBracketEdit>,
    drag_prices: [Option<f64>; 2],
) {
    let side = if bracket.side.is_long() {
        PaperOrderSide::Buy
    } else {
        PaperOrderSide::Sell
    };
    for (index, (role, field, leg, color)) in [
        (
            PaperOrderRole::TakeProfit,
            DraftField::TakeProfit,
            bracket.take_profit.as_ref(),
            theme::up(),
        ),
        (
            PaperOrderRole::StopLoss,
            DraftField::StopLoss,
            bracket.stop_loss.as_ref(),
            theme::down(),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(price) = drag_prices[index]
            .or_else(|| proposal.and_then(|edit| proposed_price(edit, role)))
            .or_else(|| leg.map(|leg| leg.price))
        else {
            continue;
        };
        if valid_exit(side, field, bracket.average_entry_price, price) {
            paint_zone(
                painter,
                plot,
                scale,
                bracket.average_entry_price,
                price,
                color,
            );
        }
    }
}

pub(in crate::ui) fn paint_zone(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    entry: f64,
    price: f64,
    color: Color32,
) {
    let (entry_y, level_y) = (scale.y(entry), scale.y(price));
    if !entry_y.is_finite() || !level_y.is_finite() {
        return;
    }
    let zone = Rect::from_min_max(
        Pos2::new(plot.left(), entry_y.min(level_y)),
        Pos2::new(plot.right(), entry_y.max(level_y)),
    )
    .intersect(plot);
    if zone.is_positive() {
        painter.rect_filled(zone, 0.0, theme::with_alpha(color, 0.08));
    }
}

fn bracket_leg_id(proposal_id: egui::Id, bracket: &PaperBracket, role: PaperOrderRole) -> egui::Id {
    proposal_id.with((
        "leg",
        bracket.account_id,
        bracket.instrument_key.as_str(),
        bracket.parent_order_id,
        bracket.oco_group_id,
        role as u8,
    ))
}

fn bracket_pill(bracket: &PaperBracket, role: PaperOrderRole, price: f64) -> Pill {
    let tint = match role {
        PaperOrderRole::TakeProfit => theme::up(),
        PaperOrderRole::StopLoss => theme::down(),
        PaperOrderRole::Entry => theme::text_secondary(),
    };
    let pnl = bracket.estimated_pnl(price).map(|amount| {
        (
            tr!(
                "Est. {amount}",
                amount = fmt::signed_money(amount, bracket.currency)
            ),
            pnl_color(pnl_tone(amount), theme::text_secondary()),
        )
    });
    Pill {
        tag: role.badge_text().to_owned(),
        tint,
        protection: true,
        text: format!(
            "{} @ {}",
            fmt::quantity(bracket.protected_quantity, &bracket.instrument),
            fmt::price(price, &bracket.instrument)
        ),
        pnl,
        close_label: if match role {
            PaperOrderRole::TakeProfit => bracket.stop_loss.is_some(),
            PaperOrderRole::StopLoss => bracket.take_profit.is_some(),
            PaperOrderRole::Entry => false,
        } {
            tr!("Cancel this protection leg; the other remains active.").to_owned()
        } else {
            tr!("Cancel this protection leg; no other protection remains.").to_owned()
        },
    }
}

fn bracket_proposal_id(ui: &egui::Ui) -> egui::Id {
    ui.scope_id().with("paper-bracket-proposal")
}

fn bracket_proposal_belongs(edit: &PaperBracketEdit, bracket: &PaperBracket) -> bool {
    edit.belongs_to(bracket)
}

fn bracket_proposal_matches(edit: &PaperBracketEdit, bracket: &PaperBracket) -> bool {
    edit.matches(bracket)
}

fn bracket_price_at(scale: &PriceScale, y: f32, bracket: &PaperBracket) -> Option<f64> {
    let price = rounded_to_tick(scale.price(y), &bracket.instrument);
    (price.is_finite() && price > 0.0).then_some(price)
}

fn bracket_price_issue(bracket: &PaperBracket, role: PaperOrderRole, price: f64) -> Option<String> {
    if !price.is_finite() || price <= 0.0 {
        return Some(tr!("Must be greater than zero.").to_owned());
    }
    let side = if bracket.side.is_long() {
        PaperOrderSide::Buy
    } else {
        PaperOrderSide::Sell
    };
    let field = match role {
        PaperOrderRole::TakeProfit => DraftField::TakeProfit,
        PaperOrderRole::StopLoss => DraftField::StopLoss,
        PaperOrderRole::Entry => return None,
    };
    if valid_exit(side, field, bracket.average_entry_price, price) {
        return None;
    }
    let entry = fmt::price(bracket.average_entry_price, &bracket.instrument);
    if exit_above(side, field) == Some(true) {
        Some(tr!("Must be above {price}.", price = entry))
    } else {
        Some(tr!("Must be below {price}.", price = entry))
    }
}

fn proposed_price(edit: &PaperBracketEdit, role: PaperOrderRole) -> Option<f64> {
    match role {
        PaperOrderRole::TakeProfit => edit.take_profit_price,
        PaperOrderRole::StopLoss => edit.stop_loss_price,
        PaperOrderRole::Entry => None,
    }
}

fn propose_bracket_price(
    bracket: &PaperBracket,
    previous: Option<&PaperBracketEdit>,
    role: PaperOrderRole,
    price: f64,
) -> Option<PaperBracketEdit> {
    let take_profit = if role == PaperOrderRole::TakeProfit {
        Some(price)
    } else {
        previous.and_then(|edit| edit.take_profit_price)
    }
    .filter(|price| {
        bracket
            .take_profit
            .as_ref()
            .is_none_or(|leg| leg.price != *price)
    });
    let stop_loss = if role == PaperOrderRole::StopLoss {
        Some(price)
    } else {
        previous.and_then(|edit| edit.stop_loss_price)
    }
    .filter(|price| {
        bracket
            .stop_loss
            .as_ref()
            .is_none_or(|leg| leg.price != *price)
    });
    bracket.edit(take_profit, stop_loss)
}

/// Draw the focused position's protection fields using the same proposal as the chart.
pub(crate) fn position_bracket_fields(
    ui: &mut egui::Ui,
    bracket: &PaperBracket,
    proposal: &mut Option<PaperBracketEdit>,
    editor_revision: u64,
) -> bool {
    use crate::ui::trade::fields::{self, Edit, NumberInput};
    let active = proposal.as_ref().is_none_or(|edit| edit.matches(bracket));
    ui.add_enabled_ui(active, |ui| {
        let mut valid = true;
        ui.vertical(|ui| {
            for (role, confirmed, label, scope) in [
                (
                    PaperOrderRole::TakeProfit,
                    &bracket.take_profit,
                    tr!("Take profit"),
                    "position-tp",
                ),
                (
                    PaperOrderRole::StopLoss,
                    &bracket.stop_loss,
                    tr!("Stop loss"),
                    "position-sl",
                ),
            ] {
                fields::label_row(ui, label, None);
                let shown = proposal
                    .as_ref()
                    .filter(|edit| edit.matches(bracket))
                    .and_then(|edit| proposed_price(edit, role))
                    .or_else(|| confirmed.as_ref().map(|leg| leg.price));
                let scope = format!(
                    "{scope}-{editor_revision}-{}-{}-{}",
                    bracket.account_id, bracket.instrument_key, bracket.oco_group_id
                );
                let id = ui.scope_id().with(&scope);
                let last = ui
                    .ctx()
                    .data(|data| data.get_temp::<(Option<f64>, String)>(id));
                let mut value = last.filter(|(price, _)| *price == shown).map_or_else(
                    || shown.map(|price| price.to_string()).unwrap_or_default(),
                    |(_, text)| text,
                );
                let parse = |value: &str| {
                    degenview_brokers::model::ticket::parse_decimal(value)
                        .ok()
                        .flatten()
                        .and_then(|value| value.to_string().parse::<f64>().ok())
                };
                let mut issue =
                    parse(&value).and_then(|price| bracket_price_issue(bracket, role, price));
                let edit = fields::number_field(
                    ui,
                    &mut value,
                    &NumberInput {
                        scope: &scope,
                        placeholder: label,
                        unit: "",
                        step: bracket.instrument.tick_size.to_string().parse().ok(),
                        start: bracket.average_entry_price.to_string().parse().ok(),
                    },
                    issue.is_some(),
                );
                let mut displayed = shown;
                if edit != Edit::None && active {
                    if let Some(price) = parse(&value) {
                        let price = rounded_to_tick(price, &bracket.instrument);
                        issue = bracket_price_issue(bracket, role, price);
                        if issue.is_none() {
                            *proposal =
                                propose_bracket_price(bracket, proposal.as_ref(), role, price);
                            displayed = Some(price);
                        }
                    }
                }
                valid &= issue.is_none()
                    && (value.is_empty() && shown.is_none() || parse(&value).is_some());
                if let Some(issue) = issue {
                    ui.label(issue);
                }
                ui.ctx()
                    .data_mut(|data| data.insert_temp(id, (displayed, value)));
                ui.add_space(8.0);
            }
        });
        crate::ui::paper::tables::small_button(
            ui,
            tr!("Apply"),
            valid && proposal.as_ref().is_some_and(|edit| edit.matches(bracket)),
        )
        .clicked()
    })
    .inner
}

enum BracketLegAction {
    Cancel,
    Apply,
}

fn show_bracket_leg(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    role: PaperOrderRole,
    leg: Option<&crate::model::paper::PaperBracketLeg>,
    proposal_id: egui::Id,
    proposal: Option<&PaperBracketEdit>,
    editable: bool,
    unavailable_reason: Option<String>,
) -> (
    Option<MarkerMenu>,
    Option<Option<PaperBracketEdit>>,
    Option<BracketLegAction>,
) {
    let id = bracket_leg_id(proposal_id, bracket, role);
    let drag_id = id.with("y");
    let warning_id = id.with((
        "warning",
        bracket.position_updated_at,
        bracket.average_entry_price.to_bits(),
        leg.map(|leg| (leg.order_id, leg.updated_at, leg.price.to_bits())),
    ));
    let proposed = proposal.and_then(|edit| proposed_price(edit, role));
    if !editable {
        ui.ctx().data_mut(|data| {
            data.remove::<f32>(drag_id);
            data.remove::<String>(warning_id);
        });
    }
    let dragging_y = ui.ctx().data(|data| data.get_temp::<f32>(drag_id));
    let base_price = proposed
        .or_else(|| leg.map(|leg| leg.price))
        .unwrap_or(bracket.average_entry_price);
    let shown_price = dragging_y
        .and_then(|y| bracket_price_at(scale, y, bracket))
        .unwrap_or(base_price);
    let other_price = match role {
        PaperOrderRole::TakeProfit => proposal
            .and_then(|edit| edit.stop_loss_price)
            .or_else(|| bracket.stop_loss.as_ref().map(|other| other.price)),
        PaperOrderRole::StopLoss => proposal
            .and_then(|edit| edit.take_profit_price)
            .or_else(|| bracket.take_profit.as_ref().map(|other| other.price)),
        PaperOrderRole::Entry => None,
    };
    let label_y = bracket_label_y(plot, scale, bracket, role, shown_price, other_price);
    let painter = ui.painter().with_clip_rect(plot);
    if let Some(leg) = leg
        && (dragging_y.is_some() || proposed.is_some())
    {
        let mut confirmed = bracket_pill(bracket, role, leg.price);
        confirmed.tint = confirmed.tint.gamma_multiply(0.35);
        paint_rule_at(
            &painter,
            plot,
            scale.y(leg.price),
            plot.right() - PILL_MARGIN,
            &confirmed,
        );
    }
    let placeholder = leg.is_none() && proposed.is_none() && dragging_y.is_none();
    let mut pill = bracket_pill(bracket, role, shown_price);
    if placeholder {
        pill.text = tr!("Drag to set").to_owned();
        pill.pnl = None;
    } else {
        paint_bracket_rule(
            &painter,
            plot,
            scale,
            shown_price,
            label_y,
            &pill,
            ui.visuals().text_color(),
            true,
        );
    }
    let warning = if dragging_y.is_some() {
        bracket_price_issue(bracket, role, shown_price)
    } else {
        ui.ctx().data(|data| data.get_temp::<String>(warning_id))
    };
    if let Some(warning) = warning {
        pill.text = warning;
        pill.pnl = None;
        pill.tint = theme::down();
    }
    let accessible_label = tr!(
        "{side} {tag}: {details}",
        side = bracket.side.badge_text(),
        tag = &pill.tag,
        details = &pill.text
    );
    let result = marker_with_close(
        ui,
        plot,
        label_y,
        &pill,
        id,
        editable,
        false,
        false,
        Some(accessible_label),
        unavailable_reason,
    );
    let action_label = if proposed.is_some() {
        match role {
            PaperOrderRole::TakeProfit => tr!("Apply take-profit change"),
            PaperOrderRole::StopLoss => tr!("Apply stop-loss change"),
            PaperOrderRole::Entry => unreachable!(),
        }
    } else {
        &pill.close_label
    };
    if editable
        && (leg.is_some() || proposed.is_some())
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
        ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
        return (
            None,
            None,
            Some(if proposed.is_some() {
                BracketLegAction::Apply
            } else {
                BracketLegAction::Cancel
            }),
        );
    }
    let menu = if editable {
        result.secondary.zip(leg).map(|(at, leg)| MarkerMenu {
            target: Target::Order { id: leg.order_id },
            at,
        })
    } else {
        None
    };
    let mut proposal_update = None;
    let mut next_proposal = proposal.cloned();
    match result.drag {
        Drag::Moving(y) => {
            ui.ctx().data_mut(|data| {
                data.remove::<String>(warning_id);
                data.insert_temp(drag_id, y);
            });
        }
        Drag::Dropped(y) => {
            ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
            if let Some(price) = bracket_price_at(scale, y, bracket) {
                if let Some(warning) = bracket_price_issue(bracket, role, price) {
                    ui.ctx()
                        .data_mut(|data| data.insert_temp(warning_id, warning));
                    ui.ctx().request_repaint();
                } else {
                    ui.ctx().data_mut(|data| data.remove::<String>(warning_id));
                    next_proposal = propose_bracket_price(bracket, proposal, role, price);
                    proposal_update = Some(next_proposal.clone());
                }
            } else {
                ui.ctx().data_mut(|data| {
                    data.insert_temp(warning_id, tr!("Must be greater than zero.").to_owned());
                });
                ui.ctx().request_repaint();
            }
        }
        Drag::None => {}
    }
    if editable && result.focused {
        let tick_delta = ui.input_mut(|input| {
            if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                Some(1.0)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                Some(-1.0)
            } else {
                None
            }
        });
        if let Some(delta) = tick_delta {
            let current = next_proposal
                .as_ref()
                .and_then(|edit| proposed_price(edit, role))
                .or(proposed)
                .unwrap_or(base_price);
            let direction = if scale.inverted { -1.0 } else { 1.0 };
            let price = rounded_to_tick(
                current + delta * direction * bracket.instrument.tick_size,
                &bracket.instrument,
            );
            if let Some(warning) = bracket_price_issue(bracket, role, price) {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(warning_id, warning));
                ui.ctx().request_repaint();
            } else {
                ui.ctx().data_mut(|data| data.remove::<String>(warning_id));
                next_proposal = propose_bracket_price(bracket, next_proposal.as_ref(), role, price);
                proposal_update = Some(next_proposal.clone());
            }
        }
    }
    (menu, proposal_update, None)
}

fn bracket_review(
    ui: &mut egui::Ui,
    plot: Rect,
    bracket: &PaperBracket,
    proposal_id: egui::Id,
    edit: &PaperBracketEdit,
) -> Option<bool> {
    let width = plot.width().min(250.0).max(0.0);
    if width < 60.0 {
        return None;
    }
    let rect = Rect::from_min_size(
        Pos2::new(plot.left(), plot.top() + 8.0),
        Vec2::new(width, 36.0),
    );
    let painter = ui.painter().with_clip_rect(plot);
    painter.rect_filled(rect, 5.0, theme::chrome().gamma_multiply(0.96));
    painter.rect_stroke(
        rect,
        5.0,
        Stroke::new(1.0, theme::card_border(false)),
        egui::StrokeKind::Inside,
    );

    let compact = width < 190.0;
    let button_width = if width < 120.0 {
        22.0
    } else if compact {
        36.0
    } else {
        52.0
    };
    let cancel_rect = Rect::from_min_size(
        Pos2::new(rect.right() - button_width - 5.0, rect.top() + 5.0),
        Vec2::new(button_width, rect.height() - 10.0),
    );
    let apply_rect = Rect::from_min_size(
        Pos2::new(cancel_rect.left() - button_width - 4.0, cancel_rect.top()),
        Vec2::new(button_width, cancel_rect.height()),
    );

    let price_for = |role| {
        proposed_price(edit, role).or_else(|| match role {
            PaperOrderRole::TakeProfit => bracket.take_profit.as_ref().map(|leg| leg.price),
            PaperOrderRole::StopLoss => bracket.stop_loss.as_ref().map(|leg| leg.price),
            PaperOrderRole::Entry => None,
        })
    };
    let detail = match (
        price_for(PaperOrderRole::TakeProfit),
        price_for(PaperOrderRole::StopLoss),
    ) {
        (Some(take_profit), Some(stop_loss)) if !compact => format!(
            "{} {}  {} {}",
            PaperOrderRole::TakeProfit.badge_text(),
            fmt::price(take_profit, &bracket.instrument),
            PaperOrderRole::StopLoss.badge_text(),
            fmt::price(stop_loss, &bracket.instrument)
        ),
        (Some(take_profit), _) if !compact => format!(
            "{} {}",
            PaperOrderRole::TakeProfit.badge_text(),
            fmt::price(take_profit, &bracket.instrument)
        ),
        (_, Some(stop_loss)) if !compact => format!(
            "{} {}",
            PaperOrderRole::StopLoss.badge_text(),
            fmt::price(stop_loss, &bracket.instrument)
        ),
        _ => String::new(),
    };
    if !detail.is_empty() {
        let text_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 8.0, rect.top() + 3.0),
            Pos2::new(apply_rect.left() - 4.0, rect.bottom() - 3.0),
        );
        let galley = painter.layout_no_wrap(detail, FontId::monospace(10.0), theme::text_primary());
        if galley.size().x <= text_rect.width() {
            painter.galley(
                Pos2::new(
                    text_rect.left(),
                    text_rect.center().y - galley.size().y / 2.0,
                ),
                galley,
                theme::text_primary(),
            );
        }
    }

    let apply_response = accessibility::label(
        ui.interact(apply_rect, proposal_id.with("apply"), Sense::click()),
        tr!("Apply"),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand);
    let cancel_response = accessibility::label(
        ui.interact(cancel_rect, proposal_id.with("cancel"), Sense::click()),
        tr!("Cancel"),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand);
    for (button_rect, response, label) in [
        (
            apply_rect,
            &apply_response,
            if compact { "✓" } else { tr!("Apply") },
        ),
        (
            cancel_rect,
            &cancel_response,
            if compact { "×" } else { tr!("Cancel") },
        ),
    ] {
        let highlighted = response.hovered() || response.has_focus();
        let fill = theme::card_fill(highlighted);
        painter.rect_filled(button_rect, 4.0, fill);
        painter.rect_stroke(
            button_rect,
            4.0,
            Stroke::new(1.0, theme::card_border(highlighted)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            button_rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.0),
            theme::text_primary(),
        );
    }
    let apply_enter = apply_response.has_focus()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    let cancel_enter = cancel_response.has_focus()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
    if apply_response.clicked() || apply_enter {
        Some(true)
    } else if cancel_response.clicked() || cancel_enter {
        Some(false)
    } else {
        None
    }
}

fn show_bracket(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    chart_id: u64,
    current_proposal: Option<&PaperBracketEdit>,
    editing_allowed: bool,
) -> (Vec<PaperOverlayAction>, Option<MarkerMenu>) {
    let narrow_plot = plot.width() < 60.0;
    let editing_allowed = editing_allowed && plot.width() >= 60.0;
    let unavailable_reason = if narrow_plot {
        Some(tr!("Widen the chart to edit bracket levels.").to_owned())
    } else {
        None
    };
    let proposal_id = bracket_proposal_id(ui).with(chart_id);
    let other_proposal_open = editing_allowed
        && current_proposal.is_some_and(|edit| !bracket_proposal_belongs(edit, bracket));
    let mut proposal = if editing_allowed {
        current_proposal
            .filter(|edit| bracket_proposal_belongs(edit, bracket))
            .cloned()
    } else {
        None
    };
    let mut proposal_updates = Vec::new();
    let mut canceled_legs = Vec::new();
    let mut actions_for_leg = Vec::new();
    if !editing_allowed && current_proposal.is_some() {
        proposal_updates.push(None);
    }
    if proposal
        .as_ref()
        .is_some_and(|edit| !bracket_proposal_matches(edit, bracket))
    {
        proposal = None;
        proposal_updates.push(None);
    }
    let mut menu = None;
    if bracket.take_profit.is_some() || editing_allowed {
        let (leg_menu, update, action) = show_bracket_leg(
            ui,
            plot,
            scale,
            bracket,
            PaperOrderRole::TakeProfit,
            bracket.take_profit.as_ref(),
            proposal_id,
            proposal.as_ref(),
            editing_allowed && !other_proposal_open,
            unavailable_reason.clone(),
        );
        menu = leg_menu.or(menu);
        match action {
            Some(BracketLegAction::Cancel) => {
                if let Some(edit) = proposal.clone() {
                    actions_for_leg.push(PaperOverlayAction::CancelBracketLeg {
                        chart_id,
                        edit,
                        role: PaperOrderRole::TakeProfit,
                    });
                } else {
                    if let Some(leg) = &bracket.take_profit {
                        canceled_legs.push(leg.order_id);
                    }
                }
            }
            Some(BracketLegAction::Apply) => {
                if let Some(edit) = proposal.clone() {
                    actions_for_leg.push(PaperOverlayAction::ApplyBracketLeg {
                        chart_id,
                        edit,
                        role: PaperOrderRole::TakeProfit,
                    });
                }
            }
            None => {}
        }
        if let Some(update) = update {
            proposal = update.clone();
            proposal_updates.push(update);
        }
    }
    if bracket.stop_loss.is_some() || editing_allowed {
        let (leg_menu, update, action) = show_bracket_leg(
            ui,
            plot,
            scale,
            bracket,
            PaperOrderRole::StopLoss,
            bracket.stop_loss.as_ref(),
            proposal_id,
            proposal.as_ref(),
            editing_allowed && !other_proposal_open,
            unavailable_reason,
        );
        menu = leg_menu.or(menu);
        match action {
            Some(BracketLegAction::Cancel) => {
                if let Some(edit) = proposal.clone() {
                    actions_for_leg.push(PaperOverlayAction::CancelBracketLeg {
                        chart_id,
                        edit,
                        role: PaperOrderRole::StopLoss,
                    });
                } else {
                    if let Some(leg) = &bracket.stop_loss {
                        canceled_legs.push(leg.order_id);
                    }
                }
            }
            Some(BracketLegAction::Apply) => {
                if let Some(edit) = proposal.clone() {
                    actions_for_leg.push(PaperOverlayAction::ApplyBracketLeg {
                        chart_id,
                        edit,
                        role: PaperOrderRole::StopLoss,
                    });
                }
            }
            None => {}
        }
        if let Some(update) = update {
            proposal = update.clone();
            proposal_updates.push(update);
        }
    }
    let mut actions: Vec<PaperOverlayAction> = proposal_updates
        .into_iter()
        .map(PaperOverlayAction::UpdateBracketProposal)
        .collect();
    actions.extend(
        canceled_legs
            .into_iter()
            .map(PaperOverlayAction::CancelOrder),
    );
    actions.extend(actions_for_leg);
    if editing_allowed
        && let Some(edit) = proposal.as_ref()
        && let Some(apply) = bracket_review(ui, plot, bracket, proposal_id, edit)
    {
        if apply {
            actions.push(PaperOverlayAction::ModifyBracket {
                chart_id,
                edit: edit.clone(),
            });
        } else {
            actions.push(PaperOverlayAction::UpdateBracketProposal(None));
        }
    }
    (actions, menu)
}

fn pending_bracket_id(ui: &egui::Ui, bracket: &PaperPendingBracket, chart_id: u64) -> egui::Id {
    ui.scope_id().with((
        "paper-pending-bracket",
        chart_id,
        bracket.parent.account_id,
        bracket.parent.id,
    ))
}

fn pending_bracket_price_issue(
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
    price: f64,
) -> Option<String> {
    if !price.is_finite() || price <= 0.0 {
        return Some(tr!("Must be greater than zero.").to_owned());
    }
    let field = match role {
        PaperOrderRole::TakeProfit => DraftField::TakeProfit,
        PaperOrderRole::StopLoss => DraftField::StopLoss,
        PaperOrderRole::Entry => return None,
    };
    let Some(reference) = bracket.reference_price else {
        return None;
    };
    if valid_exit(bracket.parent.side, field, reference, price) {
        return None;
    }
    let reference = fmt::price(reference, &bracket.parent.instrument);
    if exit_above(bracket.parent.side, field) == Some(true) {
        Some(tr!("Must be above {price}.", price = reference))
    } else {
        Some(tr!("Must be below {price}.", price = reference))
    }
}

fn pending_bracket_label_y(
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
    price: f64,
    other_price: Option<f64>,
) -> f32 {
    let y = scale.y(price);
    let Some(reference) = bracket.reference_price else {
        return clamped_marker_y(plot, y);
    };
    let reference_y = scale.y(reference);
    let other_y = other_price.map(|other| scale.y(other));
    let near_reference = (y - reference_y).abs() < PILL_HEIGHT + 2.0;
    let near_other = other_y.is_some_and(|other| (y - other).abs() < PILL_HEIGHT + 2.0);
    if !near_reference && !near_other {
        return clamped_marker_y(plot, y);
    }
    let direction = if near_reference {
        let field = match role {
            PaperOrderRole::TakeProfit => DraftField::TakeProfit,
            PaperOrderRole::StopLoss => DraftField::StopLoss,
            PaperOrderRole::Entry => return clamped_marker_y(plot, y),
        };
        let above = exit_above(bracket.parent.side, field).unwrap_or(false);
        if above != scale.inverted { -1.0 } else { 1.0 }
    } else if other_y.is_some_and(|other| y < other) {
        -1.0
    } else {
        1.0
    };
    clamped_marker_y(plot, y + direction * (PILL_HEIGHT + 2.0))
}

fn pending_bracket_pill(
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
    price: f64,
    placeholder: bool,
) -> Pill {
    let leg = bracket.leg(role);
    let tint = match role {
        PaperOrderRole::TakeProfit => theme::up(),
        PaperOrderRole::StopLoss => theme::down(),
        PaperOrderRole::Entry => theme::text_secondary(),
    };
    let side = leg.map_or(
        match bracket.parent.side {
            PaperOrderSide::Buy => PaperOrderSide::Sell,
            PaperOrderSide::Sell => PaperOrderSide::Buy,
        },
        |order| order.side,
    );
    let quantity = leg.map_or(bracket.parent.original_quantity, |order| {
        order.remaining_quantity()
    });
    let price_text = fmt::price(price, &bracket.parent.instrument);
    Pill {
        tag: role.badge_text().to_owned(),
        tint,
        protection: true,
        text: if placeholder {
            tr!("Drag to set").to_owned()
        } else {
            format!(
                "{} {} @ {}",
                side.badge_text(),
                fmt::quantity(quantity, &bracket.parent.instrument),
                price_text
            )
        },
        pnl: (!placeholder).then(|| {
            (
                tr_c!("order status", "Pending").to_owned(),
                theme::text_secondary(),
            )
        }),
        close_label: if match role {
            PaperOrderRole::TakeProfit => bracket.stop_loss.is_some(),
            PaperOrderRole::StopLoss => bracket.take_profit.is_some(),
            PaperOrderRole::Entry => false,
        } {
            tr!("Cancel this pending protection leg; the other remains attached to the entry.")
                .to_owned()
        } else {
            tr!("Cancel this pending protection leg; the entry will have no attached protection.")
                .to_owned()
        },
    }
}

fn pending_leg_price(bracket: &PaperPendingBracket, role: PaperOrderRole) -> Option<f64> {
    bracket.leg(role).and_then(marker_price)
}

fn pending_proposal_matches(edit: &PaperPendingBracketEdit, bracket: &PaperPendingBracket) -> bool {
    edit.expected.matches(bracket)
}

fn pending_proposed_price(
    edit: &PaperPendingBracketEdit,
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
) -> Option<f64> {
    (edit.role == role && pending_proposal_matches(edit, bracket))
        .then_some(edit.price)
        .flatten()
}

fn propose_pending_price(
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
    price: f64,
) -> Option<PaperPendingBracketEdit> {
    (pending_leg_price(bracket, role) != Some(price)).then(|| PaperPendingBracketEdit {
        expected: bracket.clone(),
        role,
        price: Some(price),
    })
}

enum PendingBracketAction {
    Cancel(PaperPendingBracketEdit),
    Apply(PaperPendingBracketEdit),
}

fn show_pending_bracket_leg(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperPendingBracket,
    role: PaperOrderRole,
    proposal_id: egui::Id,
    proposal: Option<&PaperPendingBracketEdit>,
    editable: bool,
    cancel_allowed: bool,
    unavailable_reason: Option<String>,
) -> (
    Option<Option<PaperPendingBracketEdit>>,
    Option<PendingBracketAction>,
) {
    let id = proposal_id.with(("leg", role as u8));
    let drag_id = id.with("y");
    let warning_id = id.with((
        "warning",
        bracket.parent.updated_at,
        bracket.parent.filled_quantity.to_bits(),
        bracket.leg(role).map(|leg| (leg.id, leg.updated_at)),
    ));
    let proposed = proposal.and_then(|edit| pending_proposed_price(edit, bracket, role));
    let dragging_y = ui.ctx().data(|data| data.get_temp::<f32>(drag_id));
    let base_price = proposed
        .or_else(|| pending_leg_price(bracket, role))
        .or(bracket.reference_price)
        .unwrap_or_else(|| scale.price(plot.center().y));
    let shown_price = dragging_y
        .and_then(|y| {
            rounded_to_tick(scale.price(y), &bracket.parent.instrument)
                .is_finite()
                .then_some(rounded_to_tick(scale.price(y), &bracket.parent.instrument))
        })
        .filter(|price| *price > 0.0)
        .unwrap_or(base_price);
    let other_role = match role {
        PaperOrderRole::TakeProfit => PaperOrderRole::StopLoss,
        PaperOrderRole::StopLoss => PaperOrderRole::TakeProfit,
        PaperOrderRole::Entry => unreachable!(),
    };
    let other_price = proposal
        .filter(|edit| edit.role == other_role)
        .and_then(|edit| edit.price)
        .or_else(|| pending_leg_price(bracket, other_role));
    let label_y = pending_bracket_label_y(plot, scale, bracket, role, shown_price, other_price);
    let placeholder = bracket.leg(role).is_none() && proposed.is_none() && dragging_y.is_none();
    let mut pill = pending_bracket_pill(bracket, role, shown_price, placeholder);
    if !placeholder {
        paint_bracket_rule(
            &ui.painter().with_clip_rect(plot),
            plot,
            scale,
            shown_price,
            label_y,
            &pill,
            ui.visuals().text_color(),
            true,
        );
    }
    let warning = if dragging_y.is_some() {
        pending_bracket_price_issue(bracket, role, shown_price)
    } else {
        ui.ctx().data(|data| data.get_temp::<String>(warning_id))
    };
    if let Some(warning) = warning {
        pill.text = warning;
        pill.pnl = None;
        pill.tint = theme::down();
    }
    let accessible_label = tr!(
        "{side} {tag}: {details}",
        side = bracket.parent.side.badge_text(),
        tag = &pill.tag,
        details = &pill.text
    );
    let result = marker_with_close(
        ui,
        plot,
        label_y,
        &pill,
        id,
        editable,
        false,
        false,
        Some(accessible_label),
        unavailable_reason,
    );
    if ((bracket.leg(role).is_some() && proposed.is_none() && cancel_allowed)
        || (proposed.is_some() && editable))
        && marker_action(
            ui,
            plot,
            label_y,
            &pill,
            id,
            if proposed.is_some() {
                match role {
                    PaperOrderRole::TakeProfit => tr!("Apply take-profit change"),
                    PaperOrderRole::StopLoss => tr!("Apply stop-loss change"),
                    PaperOrderRole::Entry => unreachable!(),
                }
            } else {
                &pill.close_label
            },
            proposed.is_some(),
        )
    {
        ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
        if let Some(edit) = proposal.cloned() {
            if proposed.is_some() {
                return (None, Some(PendingBracketAction::Apply(edit)));
            }
        }
        return (
            None,
            Some(PendingBracketAction::Cancel(PaperPendingBracketEdit {
                expected: bracket.clone(),
                role,
                price: None,
            })),
        );
    }
    let mut proposal_update = None;
    match result.drag {
        Drag::Moving(y) => {
            ui.ctx().data_mut(|data| {
                data.remove::<String>(warning_id);
                data.insert_temp(drag_id, y);
            });
        }
        Drag::Dropped(y) => {
            ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
            let price = rounded_to_tick(scale.price(y), &bracket.parent.instrument);
            if let Some(warning) = pending_bracket_price_issue(bracket, role, price) {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(warning_id, warning));
                ui.ctx().request_repaint();
            } else if bracket.reference_price.is_none() {
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        warning_id,
                        tr!("A fresh executable quote is required to edit protection for a market entry.")
                            .to_owned(),
                    );
                });
                ui.ctx().request_repaint();
            } else {
                ui.ctx().data_mut(|data| data.remove::<String>(warning_id));
                proposal_update = Some(propose_pending_price(bracket, role, price));
            }
        }
        Drag::None => {}
    }
    if editable && result.focused {
        let tick_delta = ui.input_mut(|input| {
            if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                Some(1.0)
            } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                Some(-1.0)
            } else {
                None
            }
        });
        if let Some(delta) = tick_delta {
            let current = proposed.unwrap_or(base_price);
            let direction = if scale.inverted { -1.0 } else { 1.0 };
            let price = rounded_to_tick(
                current + delta * direction * bracket.parent.instrument.tick_size,
                &bracket.parent.instrument,
            );
            if let Some(warning) = pending_bracket_price_issue(bracket, role, price) {
                ui.ctx()
                    .data_mut(|data| data.insert_temp(warning_id, warning));
                ui.ctx().request_repaint();
            } else {
                ui.ctx().data_mut(|data| data.remove::<String>(warning_id));
                proposal_update = Some(propose_pending_price(bracket, role, price));
            }
        }
    }
    (proposal_update, None)
}

fn show_pending_bracket(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperPendingBracket,
    chart_id: u64,
    current_proposal: Option<&PaperPendingBracketEdit>,
    editing_allowed: bool,
) -> Vec<PaperOverlayAction> {
    let proposal_id = pending_bracket_id(ui, bracket, chart_id);
    let proposal_matches =
        current_proposal.is_some_and(|edit| pending_proposal_matches(edit, bracket));
    let other_proposal_open = current_proposal.is_some() && !proposal_matches;
    let mut proposal = current_proposal.filter(|_| proposal_matches).cloned();
    let mut actions = Vec::new();
    if current_proposal.is_some() && !proposal_matches {
        actions.push(PaperOverlayAction::UpdatePendingBracketProposal(None));
    }
    let reference_unavailable = bracket.reference_price.is_none();
    if proposal.is_some()
        && (!editing_allowed || bracket.parent.filled_quantity > 0.0 || reference_unavailable)
    {
        proposal = None;
        actions.push(PaperOverlayAction::UpdatePendingBracketProposal(None));
    }
    let reason = if bracket.parent.filled_quantity > 0.0 {
        Some(tr!("Pending protection cannot be edited after a partial fill.").to_owned())
    } else if bracket.reference_price.is_none() && bracket.parent.kind == PaperOrderType::Market {
        Some(
            tr!("A fresh executable quote is required to edit protection for a market entry.")
                .to_owned(),
        )
    } else if !editing_allowed {
        Some(tr!("Paper orders are not available during replay.").to_owned())
    } else {
        None
    };
    let can_edit = editing_allowed
        && bracket.parent.filled_quantity == 0.0
        && bracket.reference_price.is_some()
        && !other_proposal_open;
    for role in [PaperOrderRole::TakeProfit, PaperOrderRole::StopLoss] {
        let role_editable = can_edit && proposal.as_ref().is_none_or(|edit| edit.role == role);
        let (update, action) = show_pending_bracket_leg(
            ui,
            plot,
            scale,
            bracket,
            role,
            proposal_id,
            proposal.as_ref(),
            role_editable,
            editing_allowed
                && bracket.parent.filled_quantity == 0.0
                && proposal.is_none()
                && !other_proposal_open,
            reason.clone(),
        );
        if let Some(update) = update {
            proposal = update.clone();
            actions.push(PaperOverlayAction::UpdatePendingBracketProposal(update));
        }
        match action {
            Some(PendingBracketAction::Cancel(edit)) => {
                actions.push(PaperOverlayAction::CancelPendingBracket { chart_id, edit })
            }
            Some(PendingBracketAction::Apply(edit)) => {
                actions.push(PaperOverlayAction::ApplyPendingBracket { chart_id, edit })
            }
            None => {}
        }
    }
    actions
}

fn ticket_draft_price_at(
    scale: &PriceScale,
    y: f32,
    instrument: &crate::model::paper::PaperInstrument,
) -> Option<f64> {
    let price = rounded_to_tick(scale.price(y), instrument);
    (price.is_finite() && price > 0.0).then_some(price)
}

fn ticket_draft_tint(field: Option<DraftField>) -> Color32 {
    match field {
        Some(DraftField::TakeProfit) => theme::up(),
        Some(DraftField::StopLoss) => theme::down(),
        _ => theme::text_secondary(),
    }
}

fn ticket_draft_pill(
    draft: &PaperBracketDraft,
    level: &PaperBracketDraftLevel,
    price: f64,
    dragging: bool,
) -> Pill {
    let quantity = draft
        .quantity
        .filter(|quantity| quantity.is_finite() && *quantity > 0.0)
        .map(|quantity| fmt::quantity(quantity, &draft.instrument));
    let details = format!(
        "{}{} @ {}",
        quantity.map_or_else(String::new, |quantity| format!("{quantity} · ")),
        level.label,
        fmt::price(price, &draft.instrument)
    );
    if level.placeholder {
        return Pill {
            tag: match level.field {
                Some(DraftField::TakeProfit) => tr!("DRAFT TP").to_owned(),
                Some(DraftField::StopLoss) => tr!("DRAFT SL").to_owned(),
                _ => tr!("Preview").to_owned(),
            },
            tint: ticket_draft_tint(level.field),
            protection: matches!(
                level.field,
                Some(DraftField::TakeProfit | DraftField::StopLoss)
            ),
            text: if dragging {
                details
            } else {
                tr!("Drag to set").to_owned()
            },
            pnl: None,
            close_label: String::new(),
        };
    }
    Pill {
        tag: tr!("Preview").to_owned(),
        tint: ticket_draft_tint(level.field),
        protection: matches!(
            level.field,
            Some(DraftField::TakeProfit | DraftField::StopLoss)
        ),
        text: details,
        pnl: None,
        close_label: String::new(),
    }
}

fn ticket_draft_label_y(
    plot: Rect,
    scale: &PriceScale,
    draft: &PaperBracketDraft,
    index: usize,
    price: f64,
) -> f32 {
    let y = scale.y(price);
    let crowded = draft.levels.iter().enumerate().any(|(other_index, other)| {
        other_index != index
            && other.price.is_finite()
            && other.price > 0.0
            && (scale.y(other.price) - y).abs() < PILL_HEIGHT + 2.0
    });
    if !crowded {
        return clamped_marker_y(plot, y);
    }
    let direction = match (draft.side, draft.levels[index].field) {
        (PaperOrderSide::Buy, Some(DraftField::TakeProfit))
        | (PaperOrderSide::Sell, Some(DraftField::StopLoss)) => -1.0,
        (PaperOrderSide::Buy, Some(DraftField::StopLoss))
        | (PaperOrderSide::Sell, Some(DraftField::TakeProfit)) => 1.0,
        _ => 0.0,
    };
    let direction = if scale.inverted {
        -direction
    } else {
        direction
    };
    clamped_marker_y(plot, y + direction * (PILL_HEIGHT + 2.0))
}

fn show_ticket_bracket_draft(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    draft: &PaperBracketDraft,
    editing_allowed: bool,
    revision: u64,
) -> Vec<PaperOverlayAction> {
    let painter = ui.painter().with_clip_rect(plot);
    let mut actions = Vec::new();
    let drag_id = ticket_draft_drag_id(ui, draft.chart_id);
    let warning_id = drag_id.with("warning");
    let pointer_down = ui.input(|input| input.pointer.primary_down());
    let pointer_released = ui.input(|input| input.pointer.primary_released());
    let entry_field = if draft
        .levels
        .iter()
        .any(|level| level.field == Some(DraftField::Price))
    {
        Some(DraftField::Price)
    } else if draft
        .levels
        .iter()
        .any(|level| level.field == Some(DraftField::StopPrice))
    {
        Some(DraftField::StopPrice)
    } else {
        None
    };
    if ui.input(|input| {
        input
            .events
            .iter()
            .any(|event| matches!(event, egui::Event::PointerGone))
    }) {
        ui.ctx().data_mut(|data| {
            if let Some(mut drag) = data.get_temp::<TicketDraftDrag>(drag_id) {
                drag.cancelled = true;
                data.insert_temp(drag_id, drag);
            }
        });
    }
    if !pointer_down && !pointer_released {
        ui.ctx()
            .data_mut(|data| data.remove::<TicketDraftDrag>(drag_id));
    }
    for (index, level) in draft.levels.iter().enumerate() {
        if !level.price.is_finite() || level.price <= 0.0 {
            continue;
        }
        let id = ui.scope_id().with((
            "paper-ticket-bracket-draft",
            draft.chart_id,
            revision,
            index,
            level.field,
        ));
        let drag = ui
            .ctx()
            .data(|data| data.get_temp::<TicketDraftDrag>(drag_id))
            .filter(|drag| drag.revision == revision && Some(drag.field) == level.field);
        let dragging_y = drag
            .as_ref()
            .filter(|drag| !drag.cancelled)
            .map(|drag| drag.y);
        let shown_price = dragging_y
            .and_then(|y| ticket_draft_price_at(scale, y, &draft.instrument))
            .unwrap_or(level.price);
        let label_y = ticket_draft_label_y(plot, scale, draft, index, shown_price);
        if dragging_y.is_some() && !level.placeholder {
            let mut confirmed = ticket_draft_pill(draft, level, level.price, false);
            confirmed.tint = confirmed.tint.gamma_multiply(0.35);
            paint_rule_at(
                &painter,
                plot,
                scale.y(level.price),
                plot.right() - PILL_MARGIN,
                &confirmed,
            );
        }
        let dragging = dragging_y.is_some();
        let is_entry = level.field == entry_field;
        let has_action = editing_allowed
            && draft.account_id.is_some()
            && !level.placeholder
            && (is_entry
                || matches!(
                    level.field,
                    Some(DraftField::TakeProfit | DraftField::StopLoss)
                ));
        let mut pill = ticket_draft_pill(draft, level, shown_price, dragging);
        let warning = ui
            .ctx()
            .data(|data| data.get_temp::<TicketDraftWarning>(warning_id))
            .filter(|warning| warning.revision == revision && Some(warning.field) == level.field);
        let issue = if dragging {
            level
                .field
                .and_then(|field| draft.exit_issue(field, shown_price))
        } else {
            warning.map(|warning| warning.message)
        };
        if let Some(issue) = issue {
            pill.text = issue;
            pill.tint = theme::down();
        }
        if level.placeholder && !dragging {
            let layout = layout_pill(
                &painter,
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                false,
            );
            let level_y = scale.y(level.price);
            if (layout.y - level_y).abs() > 1.0 {
                painter.line_segment(
                    [
                        Pos2::new(layout.rect.left(), level_y),
                        Pos2::new(layout.rect.left(), layout.y),
                    ],
                    Stroke::new(1.0, pill.tint.gamma_multiply(0.7)),
                );
            }
        } else {
            paint_bracket_rule(
                &painter,
                plot,
                scale,
                shown_price,
                label_y,
                &pill,
                ui.visuals().text_color(),
                has_action,
            );
        }
        let accessible_label = tr!(
            "{side} {tag}: {details}",
            side = draft.side.badge_text(),
            tag = &pill.tag,
            details = &pill.text
        );
        let result = marker_with_close(
            ui,
            plot,
            label_y,
            &pill,
            id,
            editing_allowed && level.field.is_some(),
            false,
            false,
            Some(accessible_label),
            None,
        );
        if editing_allowed
            && !level.placeholder
            && let Some(account_id) = draft.account_id
        {
            let action = if is_entry {
                Some((None, tr!("Close the order sheet")))
            } else {
                match level.field {
                    Some(DraftField::TakeProfit) => {
                        Some((level.field, tr!("Remove draft take profit")))
                    }
                    Some(DraftField::StopLoss) => {
                        Some((level.field, tr!("Remove draft stop loss")))
                    }
                    _ => None,
                }
            };
            if let Some((field, label)) = action
                && marker_action(ui, plot, label_y, &pill, id, label, false)
            {
                ui.ctx()
                    .data_mut(|data| data.remove::<TicketDraftDrag>(drag_id));
                actions.push(PaperOverlayAction::RemoveTicketDraft {
                    chart_id: draft.chart_id,
                    account_id,
                    draft_key: draft.draft_key.clone(),
                    field,
                });
                continue;
            }
        }
        let Some(field) = level.field else {
            continue;
        };
        match result.drag {
            Drag::Moving(y) => {
                if editing_allowed && !drag.as_ref().is_some_and(|drag| drag.cancelled) {
                    ui.ctx().data_mut(|data| {
                        data.remove::<TicketDraftWarning>(warning_id);
                        data.insert_temp(
                            drag_id,
                            TicketDraftDrag {
                                revision,
                                field,
                                y,
                                cancelled: false,
                            },
                        );
                    });
                }
            }
            Drag::Dropped(y) => {
                ui.ctx()
                    .data_mut(|data| data.remove::<TicketDraftDrag>(drag_id));
                if editing_allowed
                    && pointer_released
                    && drag.as_ref().is_some_and(|drag| !drag.cancelled)
                    && let Some(account_id) = draft.account_id
                    && let Some(price) = ticket_draft_price_at(scale, y, &draft.instrument)
                    && draft.exit_issue(field, price).is_none()
                    && (price - level.price).abs() > f64::EPSILON
                {
                    actions.push(PaperOverlayAction::UpdateTicketDraftPrice {
                        chart_id: draft.chart_id,
                        account_id,
                        draft_key: draft.draft_key.clone(),
                        field,
                        price,
                    });
                }
            }
            Drag::None => {}
        }
        if editing_allowed && result.focused {
            let tick_delta = ui.input_mut(|input| {
                if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    Some(1.0)
                } else if input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    Some(-1.0)
                } else {
                    None
                }
            });
            if let Some(delta) = tick_delta {
                let direction = if scale.inverted { -1.0 } else { 1.0 };
                let price = rounded_to_tick(
                    shown_price + delta * direction * draft.instrument.tick_size,
                    &draft.instrument,
                );
                let issue = draft.exit_issue(field, price);
                if let Some(message) = issue {
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            warning_id,
                            TicketDraftWarning {
                                revision,
                                field,
                                message,
                            },
                        );
                    });
                    ui.ctx().request_repaint();
                } else if price.is_finite()
                    && price > 0.0
                    && let Some(account_id) = draft.account_id
                    && (price - level.price).abs() > f64::EPSILON
                {
                    ui.ctx()
                        .data_mut(|data| data.remove::<TicketDraftWarning>(warning_id));
                    actions.push(PaperOverlayAction::UpdateTicketDraftPrice {
                        chart_id: draft.chart_id,
                        account_id,
                        draft_key: draft.draft_key.clone(),
                        field,
                        price,
                    });
                }
            }
        }
    }
    actions
}

fn paint_bracket(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    text_color: Color32,
) {
    for (role, leg) in [
        (PaperOrderRole::TakeProfit, bracket.take_profit.as_ref()),
        (PaperOrderRole::StopLoss, bracket.stop_loss.as_ref()),
    ] {
        let Some(leg) = leg else {
            continue;
        };
        let pill = bracket_pill(bracket, role, leg.price);
        let other_price = match role {
            PaperOrderRole::TakeProfit => bracket.stop_loss.as_ref().map(|other| other.price),
            PaperOrderRole::StopLoss => bracket.take_profit.as_ref().map(|other| other.price),
            PaperOrderRole::Entry => None,
        };
        let label_y = bracket_label_y(plot, scale, bracket, role, leg.price, other_price);
        paint_bracket_level(painter, plot, scale, leg.price, label_y, &pill, text_color);
    }
}

fn paint_pending_bracket(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperPendingBracket,
    text_color: Color32,
) {
    for role in [PaperOrderRole::TakeProfit, PaperOrderRole::StopLoss] {
        let Some(price) = pending_leg_price(bracket, role) else {
            continue;
        };
        let other_price = pending_leg_price(
            bracket,
            match role {
                PaperOrderRole::TakeProfit => PaperOrderRole::StopLoss,
                PaperOrderRole::StopLoss => PaperOrderRole::TakeProfit,
                PaperOrderRole::Entry => unreachable!(),
            },
        );
        let label_y = pending_bracket_label_y(plot, scale, bracket, role, price, other_price);
        let pill = pending_bracket_pill(bracket, role, price, false);
        paint_bracket_level(painter, plot, scale, price, label_y, &pill, text_color);
    }
}

/// One marker as it rests, with nothing to point at.
pub(in crate::ui) fn paint_resting_marker(
    painter: &egui::Painter,
    plot: Rect,
    y: f32,
    pill: &Pill,
    text_color: Color32,
) {
    let layout = layout_pill(painter, plot, y, pill, text_color, true);
    paint_rule(painter, plot, &layout, pill);
    paint_pill(painter, layout, pill, false);
}

/// Draws the markers as they rest, with nothing to point at: what a snapshot shows, and the
/// chart while a drawing is being placed.
pub(in crate::ui) fn paint_markers(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    input: &PaperOverlayInput,
    text_color: Color32,
) {
    for entry in input.positions {
        let pill = position_pill(entry.position, entry.unrealized_pnl, input.currency);
        let y = scale.y(entry.position.average_entry_price);
        let layout = layout_pill(painter, plot, y, &pill, text_color, true);
        paint_rule(painter, plot, &layout, &pill);
        paint_pill(painter, layout, &pill, false);
    }
    let mut bracket_order_ids = HashSet::new();
    for bracket in input.brackets {
        if let Some(leg) = &bracket.take_profit {
            bracket_order_ids.insert(leg.order_id);
        }
        if let Some(leg) = &bracket.stop_loss {
            bracket_order_ids.insert(leg.order_id);
        }
        paint_bracket(painter, plot, scale, bracket, text_color);
    }
    let mut pending_order_ids = HashSet::new();
    for bracket in input.pending_brackets {
        for role in [PaperOrderRole::TakeProfit, PaperOrderRole::StopLoss] {
            if let Some(leg) = bracket.leg(role) {
                pending_order_ids.insert(leg.id);
            }
        }
        paint_pending_bracket(painter, plot, scale, bracket, text_color);
    }
    for order in input.orders {
        if bracket_order_ids.contains(&order.id) || pending_order_ids.contains(&order.id) {
            continue;
        }
        let Some(price) = marker_price(order) else {
            continue;
        };
        let pill = order_pill(order, price);
        let layout = layout_pill(
            painter,
            plot,
            scale.y(price),
            &pill,
            text_color,
            order.status != PaperOrderStatus::AwaitingParent,
        );
        paint_rule(painter, plot, &layout, &pill);
        paint_pill(painter, layout, &pill, false);
    }
}

fn clamped_marker_y(plot: Rect, y: f32) -> f32 {
    crate::ui::kit::fit::keep_within(
        y,
        plot.top() + PILL_HEIGHT / 2.0,
        plot.bottom() - PILL_HEIGHT / 2.0,
    )
}

// MARK: Card state

/// What a chart card needs to draw its paper-trading controls, and what the user did to them.
/// The workspace fills the inputs each frame and drains `actions` and `quick_trade` afterwards;
/// the default (nothing enabled) draws nothing.
#[derive(Default)]
pub struct PaperCardState {
    /// In: show the SELL / BUY pills in the card header while Paper is selected and the Trading
    /// panel is open. The ticket explains when no account or quote is available.
    pub trading_enabled: bool,
    /// In: draw the position and order markers ("show trading on charts").
    pub show_markers: bool,
    /// In: this card's open positions with their unrealized P&L.
    pub positions: Vec<(PaperPosition, f64)>,
    /// In: this card's active, unambiguous protective OCO groups.
    pub brackets: Vec<PaperBracket>,
    /// In: pending entries with their unarmed protective children.
    pub pending_brackets: Vec<PaperPendingBracket>,
    /// Transient proposal for one bracket edit on this chart; never persisted.
    pub bracket_proposal: Option<PaperBracketEdit>,
    /// Transient proposal for one pending-entry level edit; never persisted.
    pub pending_bracket_proposal: Option<PaperPendingBracketEdit>,
    /// In: bracket editing is disabled during replay.
    pub bracket_edit_allowed: bool,
    pub position_bracket_edit_allowed: bool,
    /// In: working paper orders cannot be edited from replay prices.
    pub order_edit_allowed: bool,
    /// In: the open paper ticket's transient bracket preview for this chart.
    pub ticket_bracket_draft: Option<PaperBracketDraft>,
    ticket_draft_revision: u64,
    /// In: chart edits are forwarded to the ticket only while it is still editable.
    pub ticket_draft_edit_allowed: bool,
    /// In: this card's working orders.
    pub orders: Vec<PaperOrder>,
    pub currency: PaperCurrency,
    /// Out: marker actions from the last frame.
    pub actions: Vec<PaperOverlayAction>,
    /// Out: the marker right-clicked in the last frame.
    pub menu: Option<MarkerMenu>,
}

impl PaperCardState {
    pub(in crate::ui) fn paint_live_zones(
        &self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        chart_id: u64,
    ) {
        if self.show_markers {
            let proposal_id = bracket_proposal_id(ui).with(chart_id);
            for bracket in &self.brackets {
                let proposal = self
                    .bracket_proposal
                    .as_ref()
                    .filter(|edit| bracket_proposal_matches(edit, bracket));
                let can_drag = self.position_bracket_edit_allowed
                    && self
                        .bracket_proposal
                        .as_ref()
                        .is_none_or(|edit| bracket_proposal_belongs(edit, bracket));
                let drag_prices =
                    [PaperOrderRole::TakeProfit, PaperOrderRole::StopLoss].map(|role| {
                        if !can_drag {
                            return None;
                        }
                        let id = bracket_leg_id(proposal_id, bracket, role).with("y");
                        ui.ctx()
                            .data(|data| data.get_temp::<f32>(id))
                            .and_then(|y| bracket_price_at(scale, y, bracket))
                    });
                paint_bracket_zones(painter, plot, scale, bracket, proposal, drag_prices);
            }
        }
        let Some(draft) = &self.ticket_bracket_draft else {
            return;
        };
        let drag = self
            .ticket_draft_edit_allowed
            .then(|| {
                let id = ticket_draft_drag_id(ui, chart_id);
                ui.ctx().data(|data| data.get_temp::<TicketDraftDrag>(id))
            })
            .flatten()
            .filter(|drag| drag.revision == self.ticket_draft_revision && !drag.cancelled);
        let moving = drag.and_then(|drag| {
            ticket_draft_price_at(scale, drag.y, &draft.instrument).map(|price| (drag.field, price))
        });
        let moving_entry = moving.filter(|(field, _)| {
            *field == DraftField::Price
                || (*field == DraftField::StopPrice
                    && !draft
                        .levels
                        .iter()
                        .any(|level| level.field == Some(DraftField::Price)))
        });
        let Some(entry) = moving_entry
            .map(|(_, price)| price)
            .or(draft.entry_reference)
        else {
            return;
        };
        for level in &draft.levels {
            let Some(field @ (DraftField::TakeProfit | DraftField::StopLoss)) = level.field else {
                continue;
            };
            let dragged = moving.filter(|(moving_field, _)| *moving_field == field);
            if level.placeholder && dragged.is_none() {
                continue;
            }
            let price = dragged.map_or(level.price, |(_, price)| price);
            if valid_exit(draft.side, field, entry, price) {
                let color = if field == DraftField::TakeProfit {
                    theme::up()
                } else {
                    theme::down()
                };
                paint_zone(painter, plot, scale, entry, price, color);
            }
        }
    }

    pub(in crate::ui) fn paint_confirmed_zones(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
    ) {
        if self.show_markers {
            for bracket in &self.brackets {
                paint_bracket_zones(painter, plot, scale, bracket, None, [None; 2]);
            }
        }
    }

    pub fn set_ticket_bracket_draft(&mut self, draft: Option<PaperBracketDraft>) {
        fn identity(draft: &PaperBracketDraft) -> (Option<u64>, &str, &str) {
            (
                draft.account_id,
                draft.draft_key.as_str(),
                draft.instrument.key.as_str(),
            )
        }
        if self.ticket_bracket_draft.as_ref().map(identity) != draft.as_ref().map(identity) {
            self.ticket_draft_revision = self.ticket_draft_revision.wrapping_add(1);
        }
        self.ticket_bracket_draft = draft;
    }

    pub(in crate::ui) fn cancel_ticket_draft_drag(&self, ui: &egui::Ui, chart_id: u64) -> bool {
        let ctx = ui.ctx();
        let id = ticket_draft_drag_id(ui, chart_id);
        let drag = ctx.data(|data| data.get_temp::<TicketDraftDrag>(id));
        if !self.ticket_draft_edit_allowed
            || !drag
                .as_ref()
                .is_some_and(|drag| drag.revision == self.ticket_draft_revision && !drag.cancelled)
            || !ctx.input(|input| input.key_pressed(egui::Key::Escape))
        {
            return false;
        }
        let escape_uncovered = crate::ui::kit::focus::escape_uncovered(ctx);
        ctx.data_mut(|data| {
            if let Some(mut drag) = data.get_temp::<TicketDraftDrag>(id) {
                drag.cancelled = true;
                data.insert_temp(id, drag);
            }
        });
        if escape_uncovered {
            crate::ui::kit::focus::take_escape(ctx)
        } else {
            false
        }
    }

    /// Draws the markers when they are on and there is something to mark, and returns what the
    /// user did to them and the marker they right-clicked, if any.
    pub(in crate::ui) fn show_markers(
        &self,
        ui: &mut egui::Ui,
        plot: Rect,
        scale: &PriceScale,
        chart_id: u64,
    ) -> (Vec<PaperOverlayAction>, Option<MarkerMenu>) {
        let show_existing = self.show_markers
            && (!self.positions.is_empty()
                || !self.orders.is_empty()
                || !self.brackets.is_empty()
                || !self.pending_brackets.is_empty());
        if !show_existing && self.ticket_bracket_draft.is_none() {
            return (Vec::new(), None);
        }
        let mut actions = Vec::new();
        let mut menu = None;
        if show_existing {
            let positions: Vec<OverlayPosition> = self
                .positions
                .iter()
                .map(|(position, unrealized_pnl)| OverlayPosition {
                    position,
                    unrealized_pnl: *unrealized_pnl,
                })
                .collect();
            let input = PaperOverlayInput {
                chart_id,
                positions: &positions,
                brackets: &self.brackets,
                proposal: self.bracket_proposal.as_ref(),
                pending_brackets: &self.pending_brackets,
                pending_proposal: self.pending_bracket_proposal.as_ref(),
                bracket_edit_allowed: self.bracket_edit_allowed,
                position_bracket_edit_allowed: self.position_bracket_edit_allowed,
                order_edit_allowed: self.order_edit_allowed,
                orders: &self.orders,
                currency: self.currency,
            };
            let (mut existing_actions, existing_menu) = show(ui, plot, scale, &input);
            actions.append(&mut existing_actions);
            menu = existing_menu;
        }
        if let Some(draft) = &self.ticket_bracket_draft {
            actions.extend(show_ticket_bracket_draft(
                ui,
                plot,
                scale,
                draft,
                self.ticket_draft_edit_allowed,
                self.ticket_draft_revision,
            ));
        }
        (actions, menu)
    }

    /// What a snapshot of the chart shows of the account: the markers, when the chart shows them.
    pub(in crate::ui) fn paint_markers(
        &self,
        painter: &egui::Painter,
        plot: Rect,
        scale: &PriceScale,
        text_color: Color32,
    ) {
        if !self.show_markers
            || (self.positions.is_empty()
                && self.orders.is_empty()
                && self.brackets.is_empty()
                && self.pending_brackets.is_empty())
        {
            return;
        }
        let positions: Vec<OverlayPosition> = self
            .positions
            .iter()
            .map(|(position, unrealized_pnl)| OverlayPosition {
                position,
                unrealized_pnl: *unrealized_pnl,
            })
            .collect();
        let input = PaperOverlayInput {
            chart_id: 0,
            positions: &positions,
            brackets: &self.brackets,
            proposal: None,
            pending_brackets: &self.pending_brackets,
            pending_proposal: None,
            bracket_edit_allowed: false,
            position_bracket_edit_allowed: false,
            order_edit_allowed: false,
            orders: &self.orders,
            currency: self.currency,
        };
        paint_markers(painter, plot, scale, &input, text_color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::paper::PaperInstrument;
    use degenview_market_core::DataSource;

    fn instrument() -> PaperInstrument {
        let mut instrument = PaperInstrument::chart("BTCUSDT", "BTC/USDT", DataSource::Binance);
        instrument.tick_size = 0.01;
        instrument.quantity_increment = 0.001;
        instrument
    }

    fn order(kind: PaperOrderType, role: PaperOrderRole) -> PaperOrder {
        PaperOrder {
            id: 9,
            account_id: 1,
            instrument: instrument(),
            side: PaperOrderSide::Buy,
            kind,
            original_quantity: 1.5,
            filled_quantity: 0.5,
            average_fill_price: None,
            limit_price: Some(95.0),
            stop_price: Some(110.0),
            time_in_force: Default::default(),
            status: Default::default(),
            role,
            parent_order_id: None,
            oco_group_id: None,
            stop_triggered: false,
            reserved_margin: 0.0,
            rejection_reason: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn pending_bracket() -> PaperPendingBracket {
        let mut parent = order(PaperOrderType::Limit, PaperOrderRole::Entry);
        parent.id = 10;
        parent.side = PaperOrderSide::Buy;
        parent.original_quantity = 1.0;
        parent.filled_quantity = 0.0;
        parent.limit_price = Some(100.0);
        parent.stop_price = None;
        parent.status = PaperOrderStatus::Working;
        parent.updated_at = 2;

        let mut take_profit = order(PaperOrderType::Limit, PaperOrderRole::TakeProfit);
        take_profit.id = 11;
        take_profit.side = PaperOrderSide::Sell;
        take_profit.original_quantity = 1.0;
        take_profit.filled_quantity = 0.0;
        take_profit.limit_price = Some(120.0);
        take_profit.stop_price = None;
        take_profit.status = PaperOrderStatus::AwaitingParent;
        take_profit.parent_order_id = Some(parent.id);
        take_profit.oco_group_id = Some(20);

        let mut stop_loss = order(PaperOrderType::Stop, PaperOrderRole::StopLoss);
        stop_loss.id = 12;
        stop_loss.side = PaperOrderSide::Sell;
        stop_loss.original_quantity = 1.0;
        stop_loss.filled_quantity = 0.0;
        stop_loss.limit_price = None;
        stop_loss.stop_price = Some(80.0);
        stop_loss.status = PaperOrderStatus::AwaitingParent;
        stop_loss.parent_order_id = Some(parent.id);
        stop_loss.oco_group_id = Some(20);

        PaperPendingBracket {
            parent,
            take_profit: Some(take_profit),
            stop_loss: Some(stop_loss),
            reference_price: Some(100.0),
        }
    }

    fn scale() -> PriceScale {
        PriceScale::linear(0.0, 200.0, 0.0, 200.0)
    }

    #[test]
    fn chart_actions_use_the_pill_border_color_for_the_circle_and_glyph() {
        for tint in [theme::up(), theme::down(), theme::REPLAY] {
            for apply in [false, true] {
                let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(300.0, 100.0));
                let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 100.0));
                let pill = Pill {
                    tag: "TP".to_owned(),
                    tint,
                    protection: true,
                    text: "1 @ 100".to_owned(),
                    pnl: None,
                    close_label: "Remove".to_owned(),
                };
                let output = screen.run(vec![], |ui| {
                    let _ = marker_action(
                        ui,
                        plot,
                        50.0,
                        &pill,
                        egui::Id::unique("action-test"),
                        "Action",
                        apply,
                    );
                });
                let color = tint.gamma_multiply(0.8);
                assert!(output.shapes.iter().any(|clipped| matches!(
                    &clipped.shape, egui::Shape::Circle(circle)
                        if circle.stroke.color == color
                            && circle.radius == 8.5
                            && circle.fill == if apply {
                                Color32::TRANSPARENT
                            } else {
                                tint.gamma_multiply(0.18)
                            }
                )));
                assert!(output.shapes.iter().any(|clipped| matches!(
                    &clipped.shape, egui::Shape::Text(text)
                        if text.galley.text() == if apply { "✓" } else { "−" }
                            && text.galley.job.sections[0].format.color == color
                )));
            }
        }
    }

    #[test]
    fn working_order_remove_action_has_a_matching_circular_border() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(300.0, 100.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(300.0, 100.0));
        let pill = order_pill(&order(PaperOrderType::Stop, PaperOrderRole::StopLoss), 90.0);
        let output = screen.run(vec![], |ui| {
            let _ = marker(ui, plot, 50.0, &pill, egui::Id::unique("order-test"), true);
        });
        assert!(output.shapes.iter().any(|clipped| matches!(
            &clipped.shape, egui::Shape::Circle(circle)
                if circle.stroke.color == pill.tint.gamma_multiply(0.8)
                    && circle.radius == 8.5
                    && circle.fill == pill.tint.gamma_multiply(0.18)
        )));
    }

    #[test]
    fn markers_sit_at_the_price_the_order_rests_at() {
        let mut stop_limit = order(PaperOrderType::StopLimit, PaperOrderRole::Entry);
        assert_eq!(
            marker_price(&order(PaperOrderType::Limit, PaperOrderRole::Entry)),
            Some(95.0)
        );
        assert_eq!(
            marker_price(&order(PaperOrderType::Stop, PaperOrderRole::Entry)),
            Some(110.0)
        );
        assert_eq!(
            marker_price(&stop_limit),
            Some(110.0),
            "waiting on its trigger"
        );
        stop_limit.stop_triggered = true;
        assert_eq!(
            marker_price(&stop_limit),
            Some(95.0),
            "triggered: now a limit"
        );
        assert_eq!(
            marker_price(&order(PaperOrderType::Market, PaperOrderRole::Entry)),
            None
        );
    }

    #[test]
    fn order_pills_name_the_role_and_remaining_size() {
        let limit = order_pill(&order(PaperOrderType::Limit, PaperOrderRole::Entry), 95.0);
        assert_eq!(limit.tag, "LMT");
        assert_eq!(limit.text, "BUY 1 @ 95");
        assert_eq!(limit.close_label, "Cancel paper buy limit order at 95");
        assert_eq!(limit.pnl, None);
        let take_profit = order_pill(
            &order(PaperOrderType::Limit, PaperOrderRole::TakeProfit),
            120.0,
        );
        assert_eq!(take_profit.tag, "TP");
        assert_eq!(take_profit.tint, theme::up());
        let stop_loss = order_pill(&order(PaperOrderType::Stop, PaperOrderRole::StopLoss), 90.0);
        assert_eq!(
            (stop_loss.tag.as_str(), stop_loss.tint),
            ("SL", theme::down())
        );
    }

    #[test]
    fn position_pills_show_size_entry_and_pnl() {
        let position = PaperPosition {
            account_id: 1,
            entry_order_ids: None,
            instrument: instrument(),
            signed_quantity: -2.0,
            average_entry_price: 100.0,
            realized_gross_pnl: 0.0,
            commissions: 0.0,
            opened_at: 0,
            updated_at: 0,
        };
        let pill = position_pill(&position, 12.5, PaperCurrency::Usd);
        assert_eq!(pill.tag, "SHORT");
        assert_eq!(pill.tint, theme::down());
        assert_eq!(pill.text, "2 @ 100");
        assert_eq!(pill.pnl, Some(("+$12.50".to_owned(), theme::up())));
        assert_eq!(pill.close_label, "Close paper short position, 2");
        let loss = position_pill(&position, -3.0, PaperCurrency::Usd);
        assert_eq!(loss.pnl, Some(("-$3.00".to_owned(), theme::down())));
    }

    #[test]
    fn double_clicking_a_position_pill_requests_only_its_editor() {
        use crate::ui::render_tests::Screen;
        let position = PaperPosition {
            account_id: 1,
            entry_order_ids: None,
            instrument: instrument(),
            signed_quantity: 2.0,
            average_entry_price: 100.0,
            realized_gross_pnl: 0.0,
            commissions: 0.0,
            opened_at: 0,
            updated_at: 0,
        };
        let mut screen = Screen::new(Vec2::new(700.0, 400.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
        let scale = scale();
        let mut actions = Vec::new();
        let target = std::cell::Cell::new(Rect::NOTHING);
        let mut draw = |ui: &mut egui::Ui| {
            target.set(
                layout_pill(
                    ui.painter(),
                    plot,
                    scale.y(position.average_entry_price),
                    &position_pill(&position, 0.0, PaperCurrency::Usd),
                    ui.visuals().text_color(),
                    true,
                )
                .rect,
            );
            let positions = [OverlayPosition {
                position: &position,
                unrealized_pnl: 0.0,
            }];
            let input = PaperOverlayInput {
                chart_id: 7,
                positions: &positions,
                orders: &[],
                brackets: &[],
                pending_brackets: &[],
                proposal: None,
                pending_proposal: None,
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: false,
                order_edit_allowed: true,
                currency: PaperCurrency::Usd,
            };
            actions.extend(show(ui, plot, &scale, &input).0);
        };
        screen.run(Vec::new(), &mut draw);
        let at = target.get().center();
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        screen.run(vec![egui::Event::PointerMoved(at)], &mut draw);
        screen.run(vec![button(true)], &mut draw);
        screen.run(vec![button(false)], &mut draw);
        screen.run(vec![button(true)], &mut draw);
        screen.run(vec![button(false)], &mut draw);
        assert_eq!(
            actions,
            [PaperOverlayAction::EditPosition {
                chart_id: 7,
                account_id: 1,
                instrument_key: position.instrument.key,
            }]
        );
    }

    #[test]
    fn a_dropped_order_lands_on_the_tick_under_the_pointer() {
        let order = order(PaperOrderType::Limit, PaperOrderRole::Entry);
        let scale = scale();
        assert_eq!(dropped_price(&scale, 100.0, &order), Some(100.0));
        assert_eq!(
            dropped_price(&scale, 99.996, &order),
            Some(100.0),
            "snapped to a tick"
        );
        assert_eq!(
            dropped_price(&scale, 200.0, &order),
            None,
            "the bottom edge is price zero"
        );
    }

    #[test]
    fn marker_drags_are_clamped_inside_the_plot() {
        let plot = Rect::from_min_max(Pos2::new(20.0, 40.0), Pos2::new(220.0, 240.0));
        assert_eq!(clamped_marker_y(plot, -100.0), 50.0);
        assert_eq!(clamped_marker_y(plot, 120.0), 120.0);
        assert_eq!(clamped_marker_y(plot, 900.0), 230.0);
    }

    #[test]
    fn the_quick_trade_tooltip_names_the_side_and_price() {
        assert_eq!(
            quick_trade_help(PaperOrderSide::Buy, "67,432.19"),
            "Buy 67,432.19 — opens a paper order ticket"
        );
    }

    #[test]
    fn replay_keeps_paper_entry_controls_visible_but_disabled() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(300.0, 60.0));
        let at = Pos2::new(12.0, 12.0);
        let mut block = Rect::NOTHING;
        let mut clicked = None;
        screen.run(
            vec![
                egui::Event::PointerMoved(at),
                press(at, true),
                press(at, false),
            ],
            |ui| {
                let drawn = ui.scope(|ui| {
                    quick_trade_buttons_with_state(
                        ui,
                        "No quote",
                        false,
                        Some(tr!("Paper orders are not available during replay.")),
                    )
                });
                block = drawn.response.rect;
                clicked = drawn.inner;
            },
        );

        assert!(block.width() > 0.0, "controls remain visible in replay");
        assert_eq!(clicked, None, "replay prices cannot start paper orders");
    }

    /// Draws the pills at the right end of a right-to-left row, the way a card header does, and
    /// returns the pills' block, the side clicked and the cursor the frame asked for.
    fn header_row(
        screen: &mut crate::ui::render_tests::Screen,
        price_text: &str,
        events: Vec<egui::Event>,
    ) -> (Rect, Option<PaperOrderSide>, egui::CursorIcon) {
        let mut block = Rect::NOTHING;
        let mut clicked = None;
        let output = screen.run(events, |ui| {
            crate::ui::theme::sync(ui.ctx());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let drawn =
                    ui.scope(|ui| quick_trade_buttons_with_state(ui, price_text, true, None));
                block = drawn.response.rect;
                clicked = drawn.inner;
            });
        });
        (block, clicked, output.platform_output.cursor_icon)
    }

    fn press(at: Pos2, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn bracket() -> PaperBracket {
        let instrument = instrument();
        PaperBracket {
            account_id: 1,
            instrument_key: instrument.key.clone(),
            instrument,
            currency: PaperCurrency::Usd,
            oco_group_id: 20,
            parent_order_id: 10,
            side: crate::model::paper::PaperPositionSide::Long,
            signed_position_quantity: 1.0,
            position_updated_at: 4,
            average_entry_price: 100.0,
            position_commission: 0.0,
            protected_quantity: 1.0,
            commission: crate::model::paper::PaperCommissionConfiguration::None,
            slippage_ticks: 0.0,
            take_profit: Some(crate::model::paper::PaperBracketLeg {
                order_id: 11,
                price: 120.0,
                remaining_quantity: 1.0,
                updated_at: 5,
            }),
            stop_loss: Some(crate::model::paper::PaperBracketLeg {
                order_id: 12,
                price: 80.0,
                remaining_quantity: 1.0,
                updated_at: 5,
            }),
        }
    }

    #[test]
    fn protection_remove_labels_explain_whether_a_sibling_remains() {
        let active = bracket();
        assert_eq!(
            bracket_pill(&active, PaperOrderRole::TakeProfit, 120.0).close_label,
            "Cancel this protection leg; the other remains active."
        );
        let mut active_solo = active;
        active_solo.stop_loss = None;
        assert_eq!(
            bracket_pill(&active_solo, PaperOrderRole::TakeProfit, 120.0).close_label,
            "Cancel this protection leg; no other protection remains."
        );

        let mut pending = pending_bracket();
        assert_eq!(
            pending_bracket_pill(&pending, PaperOrderRole::TakeProfit, 120.0, false).close_label,
            "Cancel this pending protection leg; the other remains attached to the entry."
        );
        pending.stop_loss = None;
        assert_eq!(
            pending_bracket_pill(&pending, PaperOrderRole::TakeProfit, 120.0, false).close_label,
            "Cancel this pending protection leg; the entry will have no attached protection."
        );
    }

    #[test]
    #[ignore = "writes chart pictures for visual review"]
    fn gallery_of_paper_bracket_editor() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(900.0, 600.0));
        let bracket = bracket();
        let position = PaperPosition {
            account_id: bracket.account_id,
            entry_order_ids: None,
            instrument: bracket.instrument.clone(),
            signed_quantity: bracket.signed_position_quantity,
            average_entry_price: bracket.average_entry_price,
            realized_gross_pnl: 0.0,
            commissions: bracket.position_commission,
            opened_at: 0,
            updated_at: bracket.position_updated_at,
        };
        let card = PaperCardState {
            show_markers: true,
            positions: vec![(position.clone(), 12.5)],
            brackets: vec![bracket.clone()],
            ..PaperCardState::default()
        };
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(900.0, 520.0));
        let scale = PriceScale::linear(50.0, 150.0, plot.top(), plot.height());
        let live = screen.run(vec![], |ui| {
            crate::ui::theme::sync(ui.ctx());
            ui.painter()
                .rect_filled(ui.max_rect(), 0.0, theme::background());
            card.paint_confirmed_zones(ui.painter(), plot, &scale);
            card.paint_markers(ui.painter(), plot, &scale, theme::text_primary());
        });
        screen.save("paper-bracket-editor", live);

        let proposal = bracket.edit(Some(130.0), Some(75.0));
        let preview = screen.run(vec![], |ui| {
            crate::ui::theme::sync(ui.ctx());
            ui.painter()
                .rect_filled(ui.max_rect(), 0.0, theme::background());
            if let Some(proposal) = proposal.as_ref() {
                let positions = [OverlayPosition {
                    position: &position,
                    unrealized_pnl: 12.5,
                }];
                let input = PaperOverlayInput {
                    chart_id: 1,
                    positions: &positions,
                    brackets: std::slice::from_ref(&bracket),
                    proposal: Some(proposal),
                    pending_brackets: &[],
                    pending_proposal: None,
                    bracket_edit_allowed: true,
                    position_bracket_edit_allowed: true,
                    order_edit_allowed: true,
                    orders: &[],
                    currency: PaperCurrency::Usd,
                };
                paint_bracket_zones(
                    ui.painter(),
                    plot,
                    &scale,
                    &bracket,
                    Some(proposal),
                    [None; 2],
                );
                let _ = show(ui, plot, &scale, &input);
            }
        });
        screen.save("paper-bracket-preview", preview);
    }

    #[test]
    #[ignore = "writes chart pictures for visual review"]
    fn gallery_of_first_protection_for_an_unprotected_position() {
        let _restore = theme::RestoreDefaultTheme;
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 300.0));
        let scale = PriceScale::linear(0.0, 200.0, plot.top(), plot.height());
        for light in [false, true] {
            let mut screen = crate::ui::render_tests::Screen::new(plot.size());
            screen.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let mut unprotected = bracket();
            unprotected.oco_group_id = crate::model::paper::UNPROTECTED_BRACKET_GROUP_ID;
            unprotected.take_profit = None;
            unprotected.stop_loss = None;
            let position = PaperPosition {
                account_id: unprotected.account_id,
                entry_order_ids: None,
                instrument: unprotected.instrument.clone(),
                signed_quantity: unprotected.signed_position_quantity,
                average_entry_price: unprotected.average_entry_price,
                realized_gross_pnl: 0.0,
                commissions: unprotected.position_commission,
                opened_at: 0,
                updated_at: unprotected.position_updated_at,
            };
            let card = PaperCardState {
                show_markers: true,
                positions: vec![(position, 12.5)],
                brackets: vec![unprotected],
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                ..PaperCardState::default()
            };
            let output = screen.run(vec![], |ui| {
                theme::sync(ui.ctx());
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, theme::background());
                let _ = card.show_markers(ui, plot, &scale, 1);
            });
            screen.save(
                &format!(
                    "first-protection-unprotected-position-{}",
                    if light { "light" } else { "dark" }
                ),
                output,
            );
        }
    }

    #[test]
    #[ignore = "writes chart pictures for visual review"]
    fn gallery_of_pending_paper_bracket_editor() {
        let _restore = theme::RestoreDefaultTheme;
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 300.0));
        let scale = PriceScale::linear(0.0, 200.0, plot.top(), plot.height());
        for light in [false, true] {
            let theme_name = if light { "light" } else { "dark" };
            let mut screen = crate::ui::render_tests::Screen::new(plot.size());
            screen.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let bracket = pending_bracket();
            let card = PaperCardState {
                show_markers: true,
                pending_brackets: vec![bracket.clone()],
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                order_edit_allowed: true,
                orders: vec![bracket.parent.clone()],
                ..PaperCardState::default()
            };
            let live = screen.run(vec![], |ui| {
                theme::sync(ui.ctx());
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, theme::background());
                let _ = card.show_markers(ui, plot, &scale, 7);
            });
            screen.save(&format!("pending-paper-brackets-{theme_name}"), live);

            let mut incomplete = bracket;
            incomplete.stop_loss = None;
            let card = PaperCardState {
                show_markers: true,
                pending_brackets: vec![incomplete.clone()],
                pending_bracket_proposal: Some(PaperPendingBracketEdit {
                    expected: incomplete.clone(),
                    role: PaperOrderRole::TakeProfit,
                    price: Some(130.0),
                }),
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                order_edit_allowed: true,
                orders: vec![incomplete.parent.clone()],
                ..PaperCardState::default()
            };
            let staged = screen.run(vec![], |ui| {
                theme::sync(ui.ctx());
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, theme::background());
                let _ = card.show_markers(ui, plot, &scale, 7);
            });
            screen.save(
                &format!("pending-paper-bracket-staged-{theme_name}"),
                staged,
            );
        }
    }

    #[test]
    #[ignore = "writes pictures for visual review"]
    fn gallery_of_bracket_action_circles() {
        let _restore = theme::RestoreDefaultTheme;
        let bracket = bracket();
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(700.0, 300.0));
        let scale = PriceScale::linear(50.0, 150.0, 0.0, 300.0);
        for light in [false, true] {
            let mut screen = crate::ui::render_tests::Screen::new(plot.size());
            screen.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let card = PaperCardState {
                show_markers: true,
                brackets: vec![bracket.clone()],
                bracket_proposal: bracket.edit(Some(130.0), None),
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                ..PaperCardState::default()
            };
            let mut output = None;
            for _ in 0..3 {
                output = Some(screen.run(vec![], |ui| {
                    theme::sync(ui.ctx());
                    ui.painter()
                        .rect_filled(ui.max_rect(), 0.0, theme::background());
                    card.paint_live_zones(ui, ui.painter(), plot, &scale, 1);
                    let _ = card.show_markers(ui, plot, &scale, 1);
                }));
            }
            screen.save(
                &format!(
                    "bracket-action-circles-{}",
                    if light { "light" } else { "dark" }
                ),
                output.unwrap(),
            );
            let mut incomplete = bracket.clone();
            incomplete.stop_loss = None;
            let card = PaperCardState {
                show_markers: true,
                brackets: vec![incomplete],
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                ..PaperCardState::default()
            };
            let output = screen.run(vec![], |ui| {
                theme::sync(ui.ctx());
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, theme::background());
                card.paint_live_zones(ui, ui.painter(), plot, &scale, 1);
                let _ = card.show_markers(ui, plot, &scale, 1);
            });
            screen.save(
                &format!(
                    "bracket-missing-stop-{}",
                    if light { "light" } else { "dark" }
                ),
                output,
            );
        }
    }

    #[test]
    #[ignore = "writes pictures for visual review"]
    fn gallery_of_paper_ticket_bracket_handles() {
        let _restore = theme::RestoreDefaultTheme;
        let instrument = instrument();
        let draft = PaperBracketDraft {
            chart_id: 7,
            account_id: Some(1),
            draft_key: "paper-ticket-draft".to_owned(),
            side: PaperOrderSide::Buy,
            instrument,
            quantity: Some(1.0),
            entry_reference: Some(100.0),
            levels: vec![
                PaperBracketDraftLevel {
                    field: Some(DraftField::TakeProfit),
                    label: "Take profit".to_owned(),
                    price: 100.0,
                    placeholder: true,
                },
                PaperBracketDraftLevel {
                    field: Some(DraftField::StopLoss),
                    label: "Stop loss".to_owned(),
                    price: 100.0,
                    placeholder: true,
                },
            ],
        };
        let plot = Rect::from_min_size(Pos2::new(0.0, 40.0), Vec2::new(760.0, 260.0));
        let scale = PriceScale::linear(0.0, 200.0, 40.0, 260.0);
        for light in [false, true] {
            let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(760.0, 300.0));
            screen.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let card = PaperCardState {
                ticket_bracket_draft: Some(draft.clone()),
                ticket_draft_edit_allowed: true,
                ..PaperCardState::default()
            };
            let mut output = None;
            for _ in 0..3 {
                output = Some(screen.run(vec![], |ui| {
                    theme::sync(ui.ctx());
                    ui.painter()
                        .rect_filled(ui.max_rect(), 0.0, theme::background());
                    let _ = card.show_markers(ui, plot, &scale, 7);
                }));
            }
            screen.save(
                &format!(
                    "paper-ticket-bracket-handles-{}",
                    if light { "light" } else { "dark" }
                ),
                output.unwrap(),
            );

            let mut narrow = crate::ui::render_tests::Screen::new(Vec2::new(280.0, 200.0));
            narrow.ctx.set_theme(if light {
                egui::ThemePreference::Light
            } else {
                egui::ThemePreference::Dark
            });
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(280.0, 200.0));
            let scale = PriceScale::linear(0.0, 200.0, 0.0, 200.0);
            let mut output = None;
            for _ in 0..3 {
                output = Some(narrow.run(vec![], |ui| {
                    theme::sync(ui.ctx());
                    ui.painter()
                        .rect_filled(ui.max_rect(), 0.0, theme::background());
                    let id = ticket_draft_drag_id(ui, 7).with("warning");
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(
                            id,
                            TicketDraftWarning {
                                revision: 0,
                                field: DraftField::TakeProfit,
                                message: tr!("Must be above {price}.", price = "100"),
                            },
                        );
                    });
                    let _ = card.show_markers(ui, plot, &scale, 7);
                }));
            }
            narrow.save(
                &format!(
                    "paper-ticket-bracket-warning-{}",
                    if light { "light" } else { "dark" }
                ),
                output.unwrap(),
            );
        }
    }

    fn draw_bracket(
        screen: &mut crate::ui::render_tests::Screen,
        bracket: &PaperBracket,
        proposal: &mut Option<PaperBracketEdit>,
        events: Vec<egui::Event>,
    ) -> (Vec<PaperOverlayAction>, Rect) {
        let mut actions = Vec::new();
        let mut target_rect = Rect::NOTHING;
        screen.run(events, |ui| {
            crate::ui::theme::sync(ui.ctx());
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let scale = scale();
            let price = proposal
                .as_ref()
                .and_then(|edit| edit.take_profit_price)
                .unwrap_or(120.0);
            let pill = bracket_pill(bracket, PaperOrderRole::TakeProfit, price);
            let label_y = bracket_label_y(
                plot,
                &scale,
                bracket,
                PaperOrderRole::TakeProfit,
                price,
                bracket.stop_loss.as_ref().map(|leg| leg.price),
            );
            target_rect = layout_pill(
                ui.painter(),
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                false,
            )
            .rect;
            let input = PaperOverlayInput {
                chart_id: 1,
                positions: &[],
                brackets: std::slice::from_ref(bracket),
                proposal: proposal.as_ref(),
                pending_brackets: &[],
                pending_proposal: None,
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                order_edit_allowed: true,
                orders: &[],
                currency: PaperCurrency::Usd,
            };
            actions = show(ui, plot, &scale, &input).0;
        });
        for action in &actions {
            if let PaperOverlayAction::UpdateBracketProposal(updated) = action {
                *proposal = updated.clone();
            }
        }
        (actions, target_rect)
    }

    fn draw_pending(
        screen: &mut crate::ui::render_tests::Screen,
        bracket: &PaperPendingBracket,
        proposal: &mut Option<PaperPendingBracketEdit>,
        role: PaperOrderRole,
        events: Vec<egui::Event>,
    ) -> (Vec<PaperOverlayAction>, Rect) {
        let mut actions = Vec::new();
        let mut target_rect = Rect::NOTHING;
        screen.run(events, |ui| {
            crate::ui::theme::sync(ui.ctx());
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let scale = scale();
            let proposed = proposal
                .as_ref()
                .filter(|edit| edit.role == role)
                .and_then(|edit| edit.price);
            let price = proposed
                .or_else(|| pending_leg_price(bracket, role))
                .or(bracket.reference_price)
                .unwrap_or_else(|| scale.price(plot.center().y));
            let placeholder = bracket.leg(role).is_none() && proposed.is_none();
            let pill = pending_bracket_pill(bracket, role, price, placeholder);
            let other = pending_leg_price(
                bracket,
                match role {
                    PaperOrderRole::TakeProfit => PaperOrderRole::StopLoss,
                    PaperOrderRole::StopLoss => PaperOrderRole::TakeProfit,
                    PaperOrderRole::Entry => unreachable!(),
                },
            );
            let label_y = pending_bracket_label_y(plot, &scale, bracket, role, price, other);
            target_rect = layout_pill(
                ui.painter(),
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                false,
            )
            .rect;
            let input = PaperOverlayInput {
                chart_id: 7,
                positions: &[],
                brackets: &[],
                proposal: None,
                pending_brackets: std::slice::from_ref(bracket),
                pending_proposal: proposal.as_ref(),
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                order_edit_allowed: true,
                orders: &[],
                currency: PaperCurrency::Usd,
            };
            actions = show(ui, plot, &scale, &input).0;
        });
        for action in &actions {
            if let PaperOverlayAction::UpdatePendingBracketProposal(updated) = action {
                *proposal = updated.clone();
            }
        }
        (actions, target_rect)
    }

    #[test]
    fn pending_missing_leg_drag_requires_apply_and_uses_the_pending_fingerprint() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut bracket = pending_bracket();
        bracket.stop_loss = None;
        let mut proposal = None;
        let (_, target) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![],
        );
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(50.0));
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![press(origin, true)],
        );
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );
        let staged = proposal.as_ref().unwrap();
        assert_eq!(staged.expected, bracket);
        assert_eq!(staged.role, PaperOrderRole::StopLoss);
        assert_eq!(staged.price, Some(50.0));
        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdatePendingBracketProposal(Some(edit))
                if edit == staged
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ApplyPendingBracket { .. }))
        );

        let (_, target) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![],
        );
        let check = Pos2::new(target.left() - 15.0, target.center().y);
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![egui::Event::PointerMoved(check)],
        );
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![press(check, true)],
        );
        let (actions, _) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::StopLoss,
            vec![press(check, false)],
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::ApplyPendingBracket { chart_id: 7, edit }
                if edit.expected == bracket
                    && edit.role == PaperOrderRole::StopLoss
                    && edit.price == Some(50.0)
        )));
    }

    #[test]
    fn pending_leg_remove_keeps_sibling_identity_and_unavailable_market_quote_disables_edits() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = pending_bracket();
        let mut proposal = None;
        let (_, target) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![],
        );
        let remove = Pos2::new(target.left() - 15.0, target.center().y);
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![egui::Event::PointerMoved(remove)],
        );
        draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![press(remove, true)],
        );
        let (actions, _) = draw_pending(
            &mut screen,
            &bracket,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![press(remove, false)],
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::CancelPendingBracket { chart_id: 7, edit }
                if edit.expected == bracket
                    && edit.role == PaperOrderRole::TakeProfit
                    && edit.price.is_none()
        )));

        let mut market = bracket.clone();
        market.parent.kind = PaperOrderType::Market;
        market.parent.limit_price = None;
        market.reference_price = None;
        let mut proposal = None;
        let (_, target) = draw_pending(
            &mut screen,
            &market,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![],
        );
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(170.0));
        draw_pending(
            &mut screen,
            &market,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_pending(
            &mut screen,
            &market,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![press(origin, true)],
        );
        draw_pending(
            &mut screen,
            &market,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_pending(
            &mut screen,
            &market,
            &mut proposal,
            PaperOrderRole::TakeProfit,
            vec![press(destination, false)],
        );
        assert!(proposal.is_none());
        assert!(!actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdatePendingBracketProposal(Some(_))
                | PaperOverlayAction::ApplyPendingBracket { .. }
        )));
    }

    #[test]
    fn a_missing_stop_handle_stages_then_applies_only_that_leg() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut bracket = bracket();
        bracket.stop_loss = None;
        let mut proposal: Option<PaperBracketEdit> = None;
        let mut frame = |proposal: &mut Option<PaperBracketEdit>, events| {
            let mut actions = Vec::new();
            let mut target = Rect::NOTHING;
            screen.run(events, |ui| {
                let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
                let scale = scale();
                let price = proposal
                    .as_ref()
                    .and_then(|edit| edit.stop_loss_price)
                    .unwrap_or(bracket.average_entry_price);
                let y = bracket_label_y(
                    plot,
                    &scale,
                    &bracket,
                    PaperOrderRole::StopLoss,
                    price,
                    bracket.take_profit.as_ref().map(|leg| leg.price),
                );
                let mut pill = bracket_pill(&bracket, PaperOrderRole::StopLoss, price);
                if proposal.is_none() {
                    pill.text = tr!("Drag to set").to_owned();
                    pill.pnl = None;
                }
                target = layout_pill(
                    ui.painter(),
                    plot,
                    y,
                    &pill,
                    ui.visuals().text_color(),
                    false,
                )
                .rect;
                let input = PaperOverlayInput {
                    chart_id: 1,
                    positions: &[],
                    brackets: std::slice::from_ref(&bracket),
                    proposal: proposal.as_ref(),
                    pending_brackets: &[],
                    pending_proposal: None,
                    bracket_edit_allowed: true,
                    position_bracket_edit_allowed: true,
                    order_edit_allowed: true,
                    orders: &[],
                    currency: PaperCurrency::Usd,
                };
                actions = show(ui, plot, &scale, &input).0;
            });
            for action in &actions {
                if let PaperOverlayAction::UpdateBracketProposal(updated) = action {
                    *proposal = updated.clone();
                }
            }
            (actions, target)
        };
        let (_, target) = frame(&mut proposal, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(50.0));
        frame(&mut proposal, vec![egui::Event::PointerMoved(origin)]);
        frame(&mut proposal, vec![press(origin, true)]);
        frame(&mut proposal, vec![egui::Event::PointerMoved(destination)]);
        let (actions, _) = frame(
            &mut proposal,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ApplyBracketLeg { .. }))
        );
        assert_eq!(proposal.as_ref().unwrap().stop_loss_price, Some(50.0));
        let (_, target) = frame(&mut proposal, vec![]);
        let check = Pos2::new(target.left() - 15.0, target.center().y);
        frame(&mut proposal, vec![egui::Event::PointerMoved(check)]);
        frame(&mut proposal, vec![press(check, true)]);
        let (actions, _) = frame(&mut proposal, vec![press(check, false)]);
        assert!(actions.iter().any(|action| matches!(
            action, PaperOverlayAction::ApplyBracketLeg {
                role: PaperOrderRole::StopLoss, edit, ..
            } if edit.stop_loss_price == Some(50.0)
        )));
    }

    #[test]
    fn invalid_working_bracket_drop_explains_why_it_was_not_staged() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = None;
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let origin = target.center();
        let invalid = Pos2::new(origin.x, scale().y(80.0));
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![press(origin, true)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(invalid)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![press(invalid, false)],
        );
        assert!(proposal.is_none());
        let output = screen.run(vec![], |ui| {
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let input = PaperOverlayInput {
                chart_id: 1,
                positions: &[],
                brackets: std::slice::from_ref(&bracket),
                proposal: None,
                pending_brackets: &[],
                pending_proposal: None,
                bracket_edit_allowed: true,
                position_bracket_edit_allowed: true,
                order_edit_allowed: true,
                orders: &[],
                currency: PaperCurrency::Usd,
            };
            let _ = show(ui, plot, &scale(), &input);
        });
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Must be above 100."
        )));
    }

    fn ticket_bracket_draft() -> PaperBracketDraft {
        PaperBracketDraft {
            chart_id: 7,
            account_id: Some(1),
            draft_key: "paper-ticket-draft".to_owned(),
            side: PaperOrderSide::Buy,
            instrument: instrument(),
            quantity: Some(1.0),
            entry_reference: Some(100.0),
            levels: vec![
                PaperBracketDraftLevel {
                    field: Some(DraftField::Price),
                    label: "Limit price".to_owned(),
                    price: 100.0,
                    placeholder: false,
                },
                PaperBracketDraftLevel {
                    field: Some(DraftField::TakeProfit),
                    label: "Take profit".to_owned(),
                    price: 150.0,
                    placeholder: false,
                },
                PaperBracketDraftLevel {
                    field: Some(DraftField::StopLoss),
                    label: "Stop loss".to_owned(),
                    price: 50.0,
                    placeholder: false,
                },
            ],
        }
    }

    fn draft_zones(
        draft: PaperBracketDraft,
        scale: &PriceScale,
        drag: Option<TicketDraftDrag>,
    ) -> Vec<(Rect, Color32)> {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::splat(200.0));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0));
        let card = PaperCardState {
            ticket_bracket_draft: Some(draft),
            ticket_draft_edit_allowed: true,
            ..PaperCardState::default()
        };
        let output = screen.run(vec![], |ui| {
            if let Some(drag) = &drag {
                let id = ticket_draft_drag_id(ui, 7);
                ui.ctx().data_mut(|data| data.insert_temp(id, drag.clone()));
            }
            card.paint_live_zones(ui, ui.painter(), plot, scale, 7);
        });
        output
            .shapes
            .into_iter()
            .filter_map(|clipped| {
                if let egui::Shape::Rect(rect) = clipped.shape
                    && (rect.fill == theme::with_alpha(theme::up(), 0.08)
                        || rect.fill == theme::with_alpha(theme::down(), 0.08))
                {
                    Some((rect.rect, rect.fill))
                } else {
                    None
                }
            })
            .collect()
    }

    #[test]
    fn draft_zones_follow_prices_sides_and_inverted_scale() {
        for inverted in [false, true] {
            for side in [PaperOrderSide::Buy, PaperOrderSide::Sell] {
                let mut draft = ticket_bracket_draft();
                draft.side = side;
                if side == PaperOrderSide::Sell {
                    draft.levels[1].price = 50.0;
                    draft.levels[2].price = 150.0;
                }
                let mut scale = scale();
                scale.inverted = inverted;
                let zones = draft_zones(draft, &scale, None);
                assert_eq!(zones.len(), 2);
                let upper = Rect::from_min_max(Pos2::new(0.0, 50.0), Pos2::new(200.0, 100.0));
                let lower = Rect::from_min_max(Pos2::new(0.0, 100.0), Pos2::new(200.0, 150.0));
                let tp_above = (side == PaperOrderSide::Buy) != inverted;
                assert_eq!(
                    zones[0],
                    (
                        if tp_above { upper } else { lower },
                        theme::with_alpha(theme::up(), 0.08)
                    )
                );
                assert_eq!(
                    zones[1],
                    (
                        if tp_above { lower } else { upper },
                        theme::with_alpha(theme::down(), 0.08)
                    )
                );
            }
        }
    }

    #[test]
    fn draft_zones_follow_valid_drags_and_exclude_blank_invalid_or_cancelled_levels() {
        let mut draft = ticket_bracket_draft();
        draft.levels[1].placeholder = true;
        assert_eq!(draft_zones(draft.clone(), &scale(), None).len(), 1);
        let drag = |field, price, cancelled| {
            Some(TicketDraftDrag {
                revision: 0,
                field,
                y: scale().y(price),
                cancelled,
            })
        };
        let zones = draft_zones(
            draft.clone(),
            &scale(),
            drag(DraftField::TakeProfit, 180.0, false),
        );
        assert_eq!(zones.len(), 2);
        assert!((zones[0].0.top() - 20.0).abs() < 0.001);
        assert!((zones[0].0.bottom() - 100.0).abs() < 0.001);
        assert_eq!(
            draft_zones(
                draft.clone(),
                &scale(),
                drag(DraftField::TakeProfit, 90.0, false)
            )
            .len(),
            1
        );
        assert_eq!(
            draft_zones(
                draft.clone(),
                &scale(),
                drag(DraftField::TakeProfit, 180.0, true)
            )
            .len(),
            1
        );
        draft.levels[1].placeholder = false;
        let zones = draft_zones(draft, &scale(), drag(DraftField::Price, 130.0, false));
        assert!((zones[0].0.top() - 50.0).abs() < 0.001);
        assert!((zones[0].0.bottom() - 70.0).abs() < 0.001);

        let mut offscreen = ticket_bracket_draft();
        offscreen.levels[1].price = 300.0;
        offscreen.levels[2].price = 110.0;
        let zones = draft_zones(offscreen, &scale(), None);
        assert_eq!(zones.len(), 1, "an invalid stop has no loss band");
        assert_eq!(zones[0].0.top(), 0.0, "an offscreen level is clipped");
    }

    #[test]
    fn working_bracket_zones_follow_the_staged_and_dragged_price() {
        let bracket = bracket();
        let card = PaperCardState {
            show_markers: true,
            bracket_edit_allowed: true,
            position_bracket_edit_allowed: true,
            bracket_proposal: bracket.edit(Some(130.0), Some(70.0)),
            brackets: vec![bracket.clone()],
            ..PaperCardState::default()
        };
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0));
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::splat(200.0));
        let mut draw = |drag_price: Option<f64>| {
            let output = screen.run(vec![], |ui| {
                let id = bracket_leg_id(
                    bracket_proposal_id(ui).with(1),
                    &bracket,
                    PaperOrderRole::TakeProfit,
                )
                .with("y");
                ui.ctx().data_mut(|data| {
                    if let Some(price) = drag_price {
                        data.insert_temp(id, scale().y(price));
                    } else {
                        data.remove::<f32>(id);
                    }
                });
                card.paint_live_zones(ui, ui.painter(), plot, &scale(), 1);
            });
            output
                .shapes
                .into_iter()
                .filter_map(|clipped| {
                    if let egui::Shape::Rect(rect) = clipped.shape
                        && rect.fill == theme::with_alpha(theme::up(), 0.08)
                    {
                        Some(rect.rect)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
        };
        let staged = draw(None);
        assert_eq!(staged.len(), 1);
        assert!((staged[0].top() - 70.0).abs() < 0.001);
        let moving = draw(Some(140.0));
        assert_eq!(moving.len(), 1, "the previous band is replaced");
        assert!((moving[0].top() - 60.0).abs() < 0.001);
        assert!(
            draw(Some(90.0)).is_empty(),
            "invalid placement has no profit band"
        );
    }

    #[test]
    fn docked_draft_exits_follow_side_and_scale_direction() {
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 200.0));
        let mut draft = ticket_bracket_draft();
        for level in &mut draft.levels {
            level.price = 100.0;
        }
        for inverted in [false, true] {
            let mut scale = scale();
            scale.inverted = inverted;
            for side in [PaperOrderSide::Buy, PaperOrderSide::Sell] {
                draft.side = side;
                let entry = ticket_draft_label_y(plot, &scale, &draft, 0, 100.0);
                let tp = ticket_draft_label_y(plot, &scale, &draft, 1, 100.0);
                let sl = ticket_draft_label_y(plot, &scale, &draft, 2, 100.0);
                let tp_above = (side == PaperOrderSide::Buy) != inverted;
                assert_eq!(tp < entry, tp_above);
                assert_eq!(sl > entry, tp_above);
            }
        }
    }

    #[test]
    fn protection_label_collision_follows_an_inverted_scale() {
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 200.0));
        let bracket = bracket();
        let mut scale = scale();
        scale.inverted = true;
        let entry = scale.y(bracket.average_entry_price);
        assert!(
            bracket_label_y(
                plot,
                &scale,
                &bracket,
                PaperOrderRole::TakeProfit,
                100.0,
                None,
            ) > entry
        );
        assert!(
            bracket_label_y(
                plot,
                &scale,
                &bracket,
                PaperOrderRole::StopLoss,
                100.0,
                None,
            ) < entry
        );
    }

    fn draw_ticket_bracket_draft(
        screen: &mut crate::ui::render_tests::Screen,
        draft: &PaperBracketDraft,
        events: Vec<egui::Event>,
    ) -> (Vec<PaperOverlayAction>, Rect) {
        draw_ticket_bracket_draft_for_field(screen, draft, DraftField::TakeProfit, events)
    }

    fn draw_ticket_bracket_draft_for_field(
        screen: &mut crate::ui::render_tests::Screen,
        draft: &PaperBracketDraft,
        field: DraftField,
        events: Vec<egui::Event>,
    ) -> (Vec<PaperOverlayAction>, Rect) {
        let mut actions = Vec::new();
        let mut target_rect = Rect::NOTHING;
        screen.run(events, |ui| {
            crate::ui::theme::sync(ui.ctx());
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let scale = scale();
            let index = draft
                .levels
                .iter()
                .position(|level| level.field == Some(field))
                .unwrap();
            let level = &draft.levels[index];
            let label_y = ticket_draft_label_y(plot, &scale, draft, index, level.price);
            let pill = ticket_draft_pill(draft, level, level.price, false);
            target_rect = layout_pill(
                ui.painter(),
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                false,
            )
            .rect;
            let card = PaperCardState {
                ticket_draft_edit_allowed: true,
                ..PaperCardState::default()
            };
            card.cancel_ticket_draft_drag(ui, draft.chart_id);
            actions = show_ticket_bracket_draft(ui, plot, &scale, draft, true, 0);
        });
        (actions, target_rect)
    }

    #[test]
    fn arrow_up_moves_a_focused_draft_handle_up_on_an_inverted_scale() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let mut scale = scale();
        scale.inverted = true;
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
        let target = std::cell::Cell::new(Rect::NOTHING);
        let actions = std::cell::RefCell::new(Vec::new());
        let mut frame = |events| {
            screen.run(events, |ui| {
                crate::ui::theme::sync(ui.ctx());
                let level = &draft.levels[1];
                let pill = ticket_draft_pill(&draft, level, level.price, false);
                let y = ticket_draft_label_y(plot, &scale, &draft, 1, level.price);
                target.set(
                    layout_pill(
                        ui.painter(),
                        plot,
                        y,
                        &pill,
                        ui.visuals().text_color(),
                        false,
                    )
                    .rect,
                );
                *actions.borrow_mut() =
                    show_ticket_bracket_draft(ui, plot, &scale, &draft, true, 0);
            });
        };
        frame(vec![]);
        let origin = target.get().center();
        frame(vec![egui::Event::PointerMoved(origin)]);
        frame(vec![press(origin, true)]);
        frame(vec![press(origin, false)]);
        frame(vec![egui::Event::Key {
            key: egui::Key::ArrowUp,
            physical_key: Some(egui::Key::ArrowUp),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(actions.borrow().iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdateTicketDraftPrice {
                field: DraftField::TakeProfit,
                price,
                ..
            } if (*price - 149.99).abs() < 1e-9
        )));
    }

    #[test]
    fn dragging_a_ticket_bracket_updates_only_the_transient_draft_action() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(140.0));

        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(origin), press(origin, true)],
        );
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );

        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdateTicketDraftPrice {
                chart_id: 7,
                account_id: 1,
                draft_key,
                field: DraftField::TakeProfit,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 140.0).abs() < 1e-9
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket { .. })),
            "draft preview never edits an accepted paper order"
        );
    }

    #[test]
    fn escape_cancels_a_draft_drag_and_release_does_not_change_the_ticket() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(140.0));
        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, true)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(actions.is_empty());
        let (actions, _) =
            draw_ticket_bracket_draft(&mut screen, &draft, vec![press(destination, false)]);
        assert!(
            actions.is_empty(),
            "releasing a canceled drag changes nothing"
        );
    }

    #[test]
    fn invalid_exit_drops_leave_the_draft_unchanged() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let invalid = Pos2::new(origin.x, scale().y(80.0));
        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, true)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(invalid)],
        );
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(invalid), press(invalid, false)],
        );
        assert!(actions.is_empty(), "a buy take profit must be above entry");
        for side in [PaperOrderSide::Buy, PaperOrderSide::Sell] {
            let mut draft = draft.clone();
            draft.side = side;
            let tp = if side == PaperOrderSide::Buy {
                110.0
            } else {
                90.0
            };
            let sl = if side == PaperOrderSide::Buy {
                90.0
            } else {
                110.0
            };
            assert!(draft.exit_issue(DraftField::TakeProfit, tp).is_none());
            assert!(draft.exit_issue(DraftField::StopLoss, sl).is_none());
            assert!(draft.exit_issue(DraftField::TakeProfit, sl).is_some());
            assert!(draft.exit_issue(DraftField::StopLoss, tp).is_some());
            assert!(draft.exit_issue(DraftField::TakeProfit, 100.0).is_some());
            assert!(draft.exit_issue(DraftField::StopLoss, 100.0).is_some());
        }
    }

    #[test]
    fn invalid_keyboard_adjustment_explains_the_boundary() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut draft = ticket_bracket_draft();
        draft.levels[1].price = 100.0;
        draft.levels[1].placeholder = true;
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, true)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, false)]);
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: Some(egui::Key::ArrowDown),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert!(actions.is_empty());
        let mut warning = None;
        screen.run(vec![], |ui| {
            let id = ticket_draft_drag_id(ui, draft.chart_id).with("warning");
            warning = ui
                .ctx()
                .data(|data| data.get_temp::<TicketDraftWarning>(id));
        });
        assert_eq!(warning.unwrap().message, "Must be above 100.");
    }

    #[test]
    fn losing_the_pointer_does_not_commit_a_draft_drag() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(140.0));
        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, true)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) =
            draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerGone]);
        assert!(actions.is_empty());
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );
        assert!(
            actions.is_empty(),
            "a lost pointer cannot later commit the drag"
        );
    }

    #[test]
    fn escape_cancels_only_the_drag_in_its_chart_scope() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let card = PaperCardState {
            ticket_draft_edit_allowed: true,
            ..PaperCardState::default()
        };
        screen.run(vec![], |ui| {
            ui.push_id("first-chart", |ui| {
                let id = ticket_draft_drag_id(ui, 7);
                ui.ctx().data_mut(|data| {
                    data.insert_temp(
                        id,
                        TicketDraftDrag {
                            revision: 0,
                            field: DraftField::TakeProfit,
                            y: 80.0,
                            cancelled: false,
                        },
                    );
                });
            });
        });
        let mut first = false;
        let mut second = false;
        screen.run(
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: Some(egui::Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            |ui| {
                ui.push_id("second-chart", |ui| {
                    second = card.cancel_ticket_draft_drag(ui, 7);
                });
                ui.push_id("first-chart", |ui| {
                    first = card.cancel_ticket_draft_drag(ui, 7);
                });
            },
        );
        assert!(!second);
        assert!(first);
    }

    #[test]
    fn closing_and_reopening_the_ticket_drops_an_in_progress_drag() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let draft = ticket_bracket_draft();
        let mut card = PaperCardState {
            ticket_draft_edit_allowed: true,
            ..PaperCardState::default()
        };
        card.set_ticket_bracket_draft(Some(draft.clone()));
        let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
        let scale = scale();
        let target = std::cell::Cell::new(Rect::NOTHING);
        let mut frame = |card: &PaperCardState, events| {
            let mut actions = Vec::new();
            screen.run(events, |ui| {
                let level = &draft.levels[1];
                let pill = ticket_draft_pill(&draft, level, level.price, false);
                let y = ticket_draft_label_y(plot, &scale, &draft, 1, level.price);
                target.set(
                    layout_pill(
                        ui.painter(),
                        plot,
                        y,
                        &pill,
                        ui.visuals().text_color(),
                        false,
                    )
                    .rect,
                );
                actions = card.show_markers(ui, plot, &scale, draft.chart_id).0;
            });
            actions
        };
        frame(&card, vec![]);
        let origin = target.get().center();
        let destination = Pos2::new(origin.x, scale.y(140.0));
        frame(&card, vec![egui::Event::PointerMoved(origin)]);
        frame(&card, vec![press(origin, true)]);
        frame(&card, vec![egui::Event::PointerMoved(destination)]);
        card.set_ticket_bracket_draft(None);
        frame(&card, vec![]);
        card.set_ticket_bracket_draft(Some(draft.clone()));
        let actions = frame(&card, vec![press(destination, false)]);
        assert!(
            actions.is_empty(),
            "the old gesture cannot reach a reopened ticket"
        );
    }

    #[test]
    fn dragging_a_blank_ticket_handle_adds_the_selected_exit_level() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut draft = ticket_bracket_draft();
        draft.levels = vec![
            PaperBracketDraftLevel {
                field: Some(DraftField::TakeProfit),
                label: "Take profit".to_owned(),
                price: 100.0,
                placeholder: true,
            },
            PaperBracketDraftLevel {
                field: Some(DraftField::StopLoss),
                label: "Stop loss".to_owned(),
                price: 100.0,
                placeholder: true,
            },
        ];
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(140.0));

        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(origin), press(origin, true)],
        );
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );

        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdateTicketDraftPrice {
                chart_id: 7,
                account_id: 1,
                draft_key,
                field: DraftField::TakeProfit,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 140.0).abs() < 1e-9
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket { .. })),
            "placing a blank draft handle never edits an accepted order"
        );
    }

    #[test]
    fn dragging_a_blank_exit_draws_its_preview_line_and_keeps_its_draft_label() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut draft = ticket_bracket_draft();
        draft.levels[1].price = 100.0;
        draft.levels[1].placeholder = true;
        let (_, target) = draw_ticket_bracket_draft(&mut screen, &draft, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(140.0));
        draw_ticket_bracket_draft(&mut screen, &draft, vec![egui::Event::PointerMoved(origin)]);
        draw_ticket_bracket_draft(&mut screen, &draft, vec![press(origin, true)]);
        draw_ticket_bracket_draft(
            &mut screen,
            &draft,
            vec![egui::Event::PointerMoved(destination)],
        );
        let output = screen.run(vec![], |ui| {
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let _ = show_ticket_bracket_draft(ui, plot, &scale(), &draft, true, 0);
        });
        assert!(output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "DRAFT TP")
        }));
        assert!(
            output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::LineSegment { points, .. }
                    if (points[0].y - scale().y(140.0)).abs() < 0.01
                        && (points[1].y - scale().y(140.0)).abs() < 0.01)
            }),
            "the dragged level has a dashed rule at the proposed price"
        );
    }

    #[test]
    fn dragging_the_stop_handle_updates_the_stop_loss_field() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut draft = ticket_bracket_draft();
        draft.levels = vec![
            PaperBracketDraftLevel {
                field: Some(DraftField::TakeProfit),
                label: "Take profit".to_owned(),
                price: 100.0,
                placeholder: true,
            },
            PaperBracketDraftLevel {
                field: Some(DraftField::StopLoss),
                label: "Stop loss".to_owned(),
                price: 100.0,
                placeholder: true,
            },
        ];
        let (_, target) =
            draw_ticket_bracket_draft_for_field(&mut screen, &draft, DraftField::StopLoss, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(70.0));

        draw_ticket_bracket_draft_for_field(
            &mut screen,
            &draft,
            DraftField::StopLoss,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_ticket_bracket_draft_for_field(
            &mut screen,
            &draft,
            DraftField::StopLoss,
            vec![egui::Event::PointerMoved(origin), press(origin, true)],
        );
        draw_ticket_bracket_draft_for_field(
            &mut screen,
            &draft,
            DraftField::StopLoss,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_ticket_bracket_draft_for_field(
            &mut screen,
            &draft,
            DraftField::StopLoss,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );

        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::UpdateTicketDraftPrice {
                chart_id: 7,
                account_id: 1,
                draft_key,
                field: DraftField::StopLoss,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 70.0).abs() < 1e-9
        )));
    }

    #[test]
    fn canceling_one_bracket_leg_keeps_the_other_leg_as_a_separate_order() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = None;
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let close = Pos2::new(target.left() - 15.0, target.center().y);
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(close)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(close), press(close, true)],
        );
        let (actions, _) = draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(close), press(close, false)],
        );

        assert!(actions.contains(&PaperOverlayAction::CancelOrder(
            bracket.take_profit.as_ref().unwrap().order_id
        )));
        assert!(!actions.contains(&PaperOverlayAction::CancelOrder(
            bracket.stop_loss.as_ref().unwrap().order_id
        )));
    }

    #[test]
    fn a_changed_bracket_leg_replaces_remove_with_apply_for_that_leg() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = bracket.edit(Some(130.0), Some(70.0));
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let at = Pos2::new(target.left() - 15.0, target.center().y);
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(at)],
        );
        draw_bracket(&mut screen, &bracket, &mut proposal, vec![press(at, true)]);
        let (actions, _) =
            draw_bracket(&mut screen, &bracket, &mut proposal, vec![press(at, false)]);
        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::ApplyBracketLeg {
                chart_id: 1,
                role: PaperOrderRole::TakeProfit,
                edit,
            } if edit.take_profit_price == Some(130.0) && edit.stop_loss_price == Some(70.0)
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::CancelOrder(_)))
        );
    }

    #[test]
    fn removing_an_unchanged_leg_keeps_the_other_leg_proposal_for_rebasing() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = bracket.edit(None, Some(70.0));
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let at = Pos2::new(target.left() - 15.0, target.center().y);
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(at)],
        );
        draw_bracket(&mut screen, &bracket, &mut proposal, vec![press(at, true)]);
        let (actions, _) =
            draw_bracket(&mut screen, &bracket, &mut proposal, vec![press(at, false)]);
        assert!(actions.iter().any(|action| matches!(
            action,
            PaperOverlayAction::CancelBracketLeg {
                chart_id: 1,
                role: PaperOrderRole::TakeProfit,
                edit,
            } if edit.stop_loss_price == Some(70.0)
        )));
        assert!(proposal.is_some());
    }

    #[test]
    fn draft_minus_removes_only_the_selected_exit_or_dismisses_the_ticket() {
        for field in [
            DraftField::TakeProfit,
            DraftField::StopLoss,
            DraftField::Price,
        ] {
            let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
            let draft = ticket_bracket_draft();
            let (_, target) =
                draw_ticket_bracket_draft_for_field(&mut screen, &draft, field, vec![]);
            let at = Pos2::new(target.left() - 15.0, target.center().y);
            draw_ticket_bracket_draft_for_field(
                &mut screen,
                &draft,
                field,
                vec![egui::Event::PointerMoved(at)],
            );
            draw_ticket_bracket_draft_for_field(&mut screen, &draft, field, vec![press(at, true)]);
            let (actions, _) = draw_ticket_bracket_draft_for_field(
                &mut screen,
                &draft,
                field,
                vec![press(at, false)],
            );
            let expected = if field == DraftField::Price {
                None
            } else {
                Some(field)
            };
            assert!(
                actions.iter().any(|action| matches!(
                    action,
                    PaperOverlayAction::RemoveTicketDraft {
                        chart_id: 7,
                        account_id: 1,
                        field,
                        ..
                    } if *field == expected
                )),
                "{field:?}: {actions:?}"
            );
        }
    }

    fn draw_order_markers(
        screen: &mut crate::ui::render_tests::Screen,
        order: &PaperOrder,
        order_edit_allowed: bool,
        events: Vec<egui::Event>,
    ) -> (Vec<PaperOverlayAction>, Rect) {
        let mut actions = Vec::new();
        let mut target_rect = Rect::NOTHING;
        screen.run(events, |ui| {
            crate::ui::theme::sync(ui.ctx());
            let plot = Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 300.0));
            let scale = scale();
            let price = marker_price(order).unwrap();
            let pill = order_pill(order, price);
            target_rect = layout_pill(
                ui.painter(),
                plot,
                scale.y(price),
                &pill,
                ui.visuals().text_color(),
                true,
            )
            .rect;
            let input = PaperOverlayInput {
                chart_id: 1,
                positions: &[],
                brackets: &[],
                proposal: None,
                pending_brackets: &[],
                pending_proposal: None,
                bracket_edit_allowed: false,
                position_bracket_edit_allowed: false,
                order_edit_allowed,
                orders: std::slice::from_ref(order),
                currency: PaperCurrency::Usd,
            };
            actions = show(ui, plot, &scale, &input).0;
        });
        (actions, target_rect)
    }

    #[test]
    fn replay_keeps_paper_order_lines_visible_but_not_draggable() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let order = order(PaperOrderType::Limit, PaperOrderRole::Entry);
        let (_, target) = draw_order_markers(&mut screen, &order, false, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(90.0));

        draw_order_markers(
            &mut screen,
            &order,
            false,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_order_markers(
            &mut screen,
            &order,
            false,
            vec![egui::Event::PointerMoved(origin), press(origin, true)],
        );
        draw_order_markers(
            &mut screen,
            &order,
            false,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_order_markers(
            &mut screen,
            &order,
            false,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );

        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyOrder { .. }))
        );
    }

    #[test]
    fn pending_protection_is_labeled_and_cannot_be_edited_as_a_working_order() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let mut order = order(PaperOrderType::Limit, PaperOrderRole::TakeProfit);
        order.status = PaperOrderStatus::AwaitingParent;
        assert_eq!(order_pill(&order, 95.0).pnl.as_ref().unwrap().0, "Pending");
        let (_, target) = draw_order_markers(&mut screen, &order, true, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(120.0));
        draw_order_markers(
            &mut screen,
            &order,
            true,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_order_markers(&mut screen, &order, true, vec![press(origin, true)]);
        draw_order_markers(
            &mut screen,
            &order,
            true,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_order_markers(
            &mut screen,
            &order,
            true,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );
        assert!(actions.is_empty());
    }

    #[test]
    fn dragging_a_protection_leg_requires_apply_before_it_changes_the_order() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = None;
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let origin = target.center();
        let destination = Pos2::new(origin.x, scale().y(130.0));

        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(origin)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(origin), press(origin, true)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(Pos2::new(
                origin.x,
                scale().y(125.0),
            ))],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(destination)],
        );
        let (actions, _) = draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![
                egui::Event::PointerMoved(destination),
                press(destination, false),
            ],
        );

        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket { .. })),
            "release creates a proposal, not an order change"
        );
        let pending = proposal.as_ref().expect("a proposed take-profit");
        assert_eq!(pending.take_profit_price, Some(130.0));
        assert_eq!(pending.stop_loss_price, None);

        let apply = Pos2::new(162.0, 26.0);
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(apply)],
        );
        draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(apply), press(apply, true)],
        );
        let (actions, _) = draw_bracket(
            &mut screen,
            &bracket,
            &mut proposal,
            vec![egui::Event::PointerMoved(apply), press(apply, false)],
        );
        assert!(
            actions.iter().any(|action| matches!(
                action,
                PaperOverlayAction::ModifyBracket { edit, chart_id: 1 }
                    if edit.take_profit_price == Some(130.0)
            )),
            "Apply emits the validated grouped edit action"
        );
        assert!(
            proposal.is_some(),
            "workspace clears the proposal after applying the chart action"
        );
    }

    #[test]
    fn sell_is_the_left_pill_and_buy_the_right_even_in_a_right_to_left_row() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 100.0));
        header_row(&mut screen, "64,348", vec![]);
        let (block, _, _) = header_row(&mut screen, "64,348", vec![]);
        for (x, side) in [
            (block.left() + 10.0, PaperOrderSide::Sell),
            (block.right() - 10.0, PaperOrderSide::Buy),
        ] {
            let at = Pos2::new(x, block.center().y);
            header_row(&mut screen, "64,348", vec![egui::Event::PointerMoved(at)]);
            header_row(&mut screen, "64,348", vec![press(at, true)]);
            let (_, clicked, _) = header_row(&mut screen, "64,348", vec![press(at, false)]);
            assert_eq!(clicked, Some(side), "a click at x = {x}");
        }
    }

    #[test]
    fn the_pills_show_a_pointing_hand() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 100.0));
        header_row(&mut screen, "64,348", vec![]);
        let (block, _, _) = header_row(&mut screen, "64,348", vec![]);
        let at = block.center();
        header_row(&mut screen, "64,348", vec![egui::Event::PointerMoved(at)]);
        let (_, _, cursor) = header_row(&mut screen, "64,348", vec![]);
        assert_eq!(cursor, egui::CursorIcon::PointingHand);
    }
}
