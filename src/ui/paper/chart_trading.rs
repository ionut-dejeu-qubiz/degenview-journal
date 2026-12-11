//! Paper trading on a chart card: the SELL / BUY pills in the card header, and the markers drawn
//! over the plot — one dashed rule and tag pill per open position and per working order, with a
//! close / cancel button, and the order pills draggable to a new price.
//!
//! Markers sit on the chart's own price scale (the one candles and drawings use), so a rule lies
//! exactly at its price when the chart zooms or the axis is dragged. Pure views returning actions;
//! the host applies them to the store.

use crate::i18n::tr;
use crate::model::chart::context::Target;
use crate::model::paper::format::{self as fmt, pnl_tone};
use crate::model::paper::ticket::rounded_to_tick;
use crate::model::paper::{
    PaperBracket, PaperBracketEdit, PaperCurrency, PaperOrder, PaperOrderRole, PaperOrderSide,
    PaperOrderType, PaperPosition,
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
    pub text: String,
    pub pnl: Option<(String, Color32)>,
    pub close_label: String,
}

pub fn position_pill(position: &PaperPosition, pnl: f64, currency: PaperCurrency) -> Pill {
    let side = position.side();
    let size = fmt::quantity(position.quantity(), &position.instrument);
    let entry = fmt::price(position.average_entry_price, &position.instrument);
    Pill {
        tag: side.badge_text().to_owned(),
        tint: position_tint(side),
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
        PaperOrderRole::TakeProfit => theme::UP,
        PaperOrderRole::StopLoss => theme::DOWN,
        PaperOrderRole::Entry => match order.kind {
            PaperOrderType::Stop | PaperOrderType::StopLimit => theme::REPLAY,
            _ => theme::ACCENT,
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
        text: format!("{} {quantity} @ {price}", order.side.badge_text()),
        pnl: None,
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
    ClosePosition {
        account_id: u64,
        instrument_key: String,
    },
    /// An order marker was dropped on a new price.
    ModifyOrder {
        order_id: u64,
        price: f64,
    },
    ModifyBracket(PaperBracketEdit),
    UpdateBracketProposal(Option<PaperBracketEdit>),
    UpdateTicketDraftPrice {
        chart_id: u64,
        draft_key: String,
        field: DraftField,
        price: f64,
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
    pub draft_key: String,
    pub side: PaperOrderSide,
    pub instrument: crate::model::paper::PaperInstrument,
    pub quantity: Option<f64>,
    pub levels: Vec<PaperBracketDraftLevel>,
}

pub struct PaperOverlayInput<'a> {
    pub chart_id: u64,
    pub positions: &'a [OverlayPosition<'a>],
    pub brackets: &'a [PaperBracket],
    pub proposal: Option<&'a PaperBracketEdit>,
    pub bracket_edit_allowed: bool,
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
    for bracket in input.brackets {
        let proposal = input
            .proposal
            .filter(|edit| bracket_proposal_matches(edit, bracket));
        paint_bracket_zones(
            &ui.painter().with_clip_rect(plot),
            plot,
            scale,
            bracket,
            proposal,
        );
    }
    for entry in input.positions {
        let pill = position_pill(entry.position, entry.unrealized_pnl, input.currency);
        let y = scale.y(entry.position.average_entry_price);
        let id = egui::Id::unique((
            "paper-position",
            entry.position.account_id,
            &entry.position.instrument.key,
        ));
        let result = marker(ui, plot, y, &pill, id, false);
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
            input.bracket_edit_allowed,
        );
        actions.extend(bracket_actions);
        if bracket_menu.is_some() {
            menu = bracket_menu;
        }
    }
    for order in input.orders {
        if bracket_order_ids.contains(&order.id) {
            continue;
        }
        let Some(price) = marker_price(order) else {
            continue;
        };
        let id = egui::Id::unique(("paper-order", order.id));
        let base_y = scale.y(price);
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
    let body_width = text.size().x
        + pnl.as_ref().map_or(0.0, |pnl| pnl.size().x + 6.0)
        + 6.0
        + 10.0
        + if closeable { 14.0 } else { 0.0 };
    let width = tag_width + body_width;
    let rect = Rect::from_min_size(
        Pos2::new(plot.right() - PILL_MARGIN - width, y - PILL_HEIGHT / 2.0),
        Vec2::new(width, PILL_HEIGHT),
    );
    let close_rect = closeable.then(|| {
        Rect::from_center_size(
            Pos2::new(rect.right() - 11.0, rect.center().y),
            Vec2::splat(PILL_HEIGHT - 2.0),
        )
    });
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
    paint_rule_at(painter, plot, layout.y, layout.rect.left(), pill);
}

fn paint_rule_at(painter: &egui::Painter, plot: Rect, y: f32, right: f32, pill: &Pill) {
    let rule = Stroke::new(1.0, pill.tint.gamma_multiply(0.7));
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
        match (bracket.side, role) {
            (crate::model::paper::PaperPositionSide::Long, PaperOrderRole::TakeProfit)
            | (crate::model::paper::PaperPositionSide::Short, PaperOrderRole::StopLoss) => -1.0,
            (crate::model::paper::PaperPositionSide::Long, PaperOrderRole::StopLoss)
            | (crate::model::paper::PaperPositionSide::Short, PaperOrderRole::TakeProfit) => 1.0,
            (_, PaperOrderRole::Entry) => 0.0,
        }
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
) -> PillLayout {
    let layout = layout_pill(painter, plot, label_y, pill, text_color, false);
    let level_y = scale.y(price);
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
    let layout = paint_bracket_rule(painter, plot, scale, price, label_y, pill, text_color);
    paint_pill(painter, layout, pill, false);
}

/// The pill itself; `hot` lights its close mark.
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
        let alpha = if hot { 1.0 } else { 0.55 };
        painter.text(
            close_rect.center(),
            Align2::CENTER_CENTER,
            "✕",
            FontId::proportional(9.0),
            Color32::from_gray(170).gamma_multiply(alpha),
        );
    }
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
        paint_rule_at(&painter, plot, level_y, layout.rect.left(), marker.pill);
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

    // Close first, so it takes the click over the draggable body.
    let close_response = close_rect.map(|close_rect| {
        ui.interact(close_rect, id.with("close"), Sense::click())
            .on_hover_text(&pill.close_label)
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
    paint_pill(&painter, layout, pill, body.hovered() || hot_close);

    // The body is registered after the close mark and so lies over it: a click on the mark may be
    // reported to either, so both are read.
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
        focused: body.has_focus(),
    }
}

fn paint_bracket_zones(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    proposal: Option<&PaperBracketEdit>,
) {
    let entry_y = scale.y(bracket.average_entry_price);
    for (role, leg, color) in [
        (
            PaperOrderRole::TakeProfit,
            bracket.take_profit.as_ref(),
            theme::UP,
        ),
        (
            PaperOrderRole::StopLoss,
            bracket.stop_loss.as_ref(),
            theme::DOWN,
        ),
    ] {
        let Some(leg) = leg else {
            continue;
        };
        let price = proposal
            .and_then(|edit| proposed_price(edit, role))
            .unwrap_or(leg.price);
        let level_y = scale.y(price);
        let zone = Rect::from_min_max(
            Pos2::new(plot.left(), entry_y.min(level_y)),
            Pos2::new(plot.right(), entry_y.max(level_y)),
        )
        .intersect(plot);
        if zone.height() > 0.0 {
            painter.rect_filled(zone, 0.0, color.gamma_multiply(0.08));
        }
    }
}

fn bracket_pill(bracket: &PaperBracket, role: PaperOrderRole, price: f64) -> Pill {
    let tint = match role {
        PaperOrderRole::TakeProfit => theme::UP,
        PaperOrderRole::StopLoss => theme::DOWN,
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
        text: format!(
            "{} @ {}",
            fmt::quantity(bracket.protected_quantity, &bracket.instrument),
            fmt::price(price, &bracket.instrument)
        ),
        pnl,
        close_label: tr!("Cancel this protection leg; the other remains active.").to_owned(),
    }
}

fn bracket_proposal_id(ui: &egui::Ui) -> egui::Id {
    ui.id().with("paper-bracket-proposal")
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
            .is_some_and(|leg| leg.price != *price)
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
            .is_some_and(|leg| leg.price != *price)
    });
    bracket.edit(take_profit, stop_loss)
}

fn show_bracket_leg(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    bracket: &PaperBracket,
    role: PaperOrderRole,
    leg: &crate::model::paper::PaperBracketLeg,
    proposal_id: egui::Id,
    proposal: Option<&PaperBracketEdit>,
    editable: bool,
    unavailable_reason: Option<String>,
) -> (Option<MarkerMenu>, Option<Option<PaperBracketEdit>>, bool) {
    let id = proposal_id.with((
        "leg",
        bracket.account_id,
        bracket.instrument_key.as_str(),
        bracket.parent_order_id,
        bracket.oco_group_id,
        role as u8,
    ));
    let drag_id = id.with("y");
    let proposed = proposal.and_then(|edit| proposed_price(edit, role));
    let dragging_y = ui.ctx().data(|data| data.get_temp::<f32>(drag_id));
    let base_price = proposed.unwrap_or(leg.price);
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
    if dragging_y.is_some() || proposed.is_some() {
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
    let pill = bracket_pill(bracket, role, shown_price);
    paint_bracket_rule(
        &painter,
        plot,
        scale,
        shown_price,
        label_y,
        &pill,
        ui.visuals().text_color(),
    );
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
        true,
        false,
        Some(accessible_label),
        unavailable_reason,
    );
    if result.closed {
        ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
        return (None, None, true);
    }
    let menu = if editable {
        result.secondary.map(|at| MarkerMenu {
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
            ui.ctx().data_mut(|data| data.insert_temp(drag_id, y));
        }
        Drag::Dropped(y) => {
            ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
            if let Some(price) = bracket_price_at(scale, y, bracket) {
                next_proposal = propose_bracket_price(bracket, proposal, role, price);
                proposal_update = Some(next_proposal.clone());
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
                .unwrap_or(leg.price);
            let price = rounded_to_tick(
                current + delta * bracket.instrument.tick_size,
                &bracket.instrument,
            );
            if price.is_finite() && price > 0.0 {
                next_proposal = propose_bracket_price(bracket, next_proposal.as_ref(), role, price);
                proposal_update = Some(next_proposal.clone());
            }
        }
    }
    (menu, proposal_update, false)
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
    let replay_disabled = !editing_allowed;
    let narrow_plot = plot.width() < 60.0;
    let editing_allowed = editing_allowed && plot.width() >= 60.0;
    let unavailable_reason = if replay_disabled {
        Some(tr!("Paper orders are not available during replay.").to_owned())
    } else if narrow_plot {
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
    if let Some(leg) = &bracket.take_profit {
        let (leg_menu, update, canceled) = show_bracket_leg(
            ui,
            plot,
            scale,
            bracket,
            PaperOrderRole::TakeProfit,
            leg,
            proposal_id,
            proposal.as_ref(),
            editing_allowed && !other_proposal_open,
            unavailable_reason.clone(),
        );
        menu = leg_menu.or(menu);
        if canceled {
            proposal = None;
            canceled_legs.push(leg.order_id);
            proposal_updates.push(None);
        }
        if let Some(update) = update {
            proposal = update.clone();
            proposal_updates.push(update);
        }
    }
    if let Some(leg) = &bracket.stop_loss {
        let (leg_menu, update, canceled) = show_bracket_leg(
            ui,
            plot,
            scale,
            bracket,
            PaperOrderRole::StopLoss,
            leg,
            proposal_id,
            proposal.as_ref(),
            editing_allowed && !other_proposal_open,
            unavailable_reason,
        );
        menu = leg_menu.or(menu);
        if canceled {
            proposal = None;
            canceled_legs.push(leg.order_id);
            proposal_updates.push(None);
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
    if editing_allowed
        && let Some(edit) = proposal.as_ref()
        && let Some(apply) = bracket_review(ui, plot, bracket, proposal_id, edit)
    {
        actions.push(PaperOverlayAction::UpdateBracketProposal(None));
        if apply {
            actions.push(PaperOverlayAction::ModifyBracket(edit.clone()));
        }
    }
    (actions, menu)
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
        Some(DraftField::TakeProfit) => theme::UP,
        Some(DraftField::StopLoss) => theme::DOWN,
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
    let centered_index = index as f32 - (draft.levels.len().saturating_sub(1) as f32 / 2.0);
    clamped_marker_y(plot, y + centered_index * (PILL_HEIGHT + 2.0))
}

fn show_ticket_bracket_draft(
    ui: &mut egui::Ui,
    plot: Rect,
    scale: &PriceScale,
    draft: &PaperBracketDraft,
    editing_allowed: bool,
) -> Vec<PaperOverlayAction> {
    let painter = ui.painter().with_clip_rect(plot);
    let mut actions = Vec::new();
    for (index, level) in draft.levels.iter().enumerate() {
        if !level.price.is_finite() || level.price <= 0.0 {
            continue;
        }
        let id = ui.id().with((
            "paper-ticket-bracket-draft",
            draft.chart_id,
            index,
            level.field,
        ));
        let drag_id = id.with("y");
        let dragging_y = ui.ctx().data(|data| data.get_temp::<f32>(drag_id));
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
        let pill = ticket_draft_pill(draft, level, shown_price, dragging);
        if level.placeholder {
            let layout = layout_pill(
                &painter,
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                false,
            );
            let level_y = scale.y(level.price);
            if !dragging && (layout.y - level_y).abs() > 1.0 {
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
        let Some(field) = level.field else {
            continue;
        };
        match result.drag {
            Drag::Moving(y) => {
                ui.ctx().data_mut(|data| data.insert_temp(drag_id, y));
            }
            Drag::Dropped(y) => {
                ui.ctx().data_mut(|data| data.remove::<f32>(drag_id));
                if editing_allowed
                    && let Some(price) = ticket_draft_price_at(scale, y, &draft.instrument)
                    && (price - level.price).abs() > f64::EPSILON
                {
                    actions.push(PaperOverlayAction::UpdateTicketDraftPrice {
                        chart_id: draft.chart_id,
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
                let price = rounded_to_tick(
                    shown_price + delta * draft.instrument.tick_size,
                    &draft.instrument,
                );
                if price.is_finite() && price > 0.0 && (price - level.price).abs() > f64::EPSILON {
                    actions.push(PaperOverlayAction::UpdateTicketDraftPrice {
                        chart_id: draft.chart_id,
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

/// Draws the markers as they rest, with nothing to point at: what a snapshot shows.
pub(in crate::ui) fn paint_markers(
    painter: &egui::Painter,
    plot: Rect,
    scale: &PriceScale,
    input: &PaperOverlayInput,
    text_color: Color32,
) {
    for bracket in input.brackets {
        paint_bracket_zones(painter, plot, scale, bracket, None);
    }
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
    for order in input.orders {
        if bracket_order_ids.contains(&order.id) {
            continue;
        }
        let Some(price) = marker_price(order) else {
            continue;
        };
        let pill = order_pill(order, price);
        let layout = layout_pill(painter, plot, scale.y(price), &pill, text_color, true);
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
    /// Transient proposal for one bracket edit on this chart; never persisted.
    pub bracket_proposal: Option<PaperBracketEdit>,
    /// In: bracket editing is disabled during replay.
    pub bracket_edit_allowed: bool,
    /// In: working paper orders cannot be edited from replay prices.
    pub order_edit_allowed: bool,
    /// In: the open paper ticket's transient bracket preview for this chart.
    pub ticket_bracket_draft: Option<PaperBracketDraft>,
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
            && (!self.positions.is_empty() || !self.orders.is_empty() || !self.brackets.is_empty());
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
                bracket_edit_allowed: self.bracket_edit_allowed,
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
            || (self.positions.is_empty() && self.orders.is_empty() && self.brackets.is_empty())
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
            bracket_edit_allowed: false,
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

    fn scale() -> PriceScale {
        PriceScale::linear(0.0, 200.0, 0.0, 200.0)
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
        assert_eq!(take_profit.tint, theme::UP);
        let stop_loss = order_pill(&order(PaperOrderType::Stop, PaperOrderRole::StopLoss), 90.0);
        assert_eq!(
            (stop_loss.tag.as_str(), stop_loss.tint),
            ("SL", theme::DOWN)
        );
    }

    #[test]
    fn entry_stops_are_orange_and_limits_use_the_accent() {
        assert_eq!(
            order_tint(&order(PaperOrderType::Stop, PaperOrderRole::Entry)),
            theme::REPLAY
        );
        assert_eq!(
            order_tint(&order(PaperOrderType::StopLimit, PaperOrderRole::Entry)),
            theme::REPLAY
        );
        assert_eq!(
            order_tint(&order(PaperOrderType::Limit, PaperOrderRole::Entry)),
            theme::ACCENT
        );
    }

    #[test]
    fn position_pills_show_size_entry_and_pnl() {
        let position = PaperPosition {
            account_id: 1,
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
        assert_eq!(pill.tint, theme::DOWN);
        assert_eq!(pill.text, "2 @ 100");
        assert_eq!(pill.pnl, Some(("+$12.50".to_owned(), theme::UP)));
        assert_eq!(pill.close_label, "Close paper short position, 2");
        let loss = position_pill(&position, -3.0, PaperCurrency::Usd);
        assert_eq!(loss.pnl, Some(("-$3.00".to_owned(), theme::DOWN)));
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
    fn an_unconfigured_card_draws_nothing() {
        let state = PaperCardState::default();
        assert!(!state.trading_enabled && !state.show_markers);
        assert!(state.positions.is_empty() && state.orders.is_empty() && state.actions.is_empty());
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
    #[ignore = "writes chart pictures for visual review"]
    fn gallery_of_paper_bracket_editor() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(900.0, 600.0));
        let bracket = bracket();
        let position = PaperPosition {
            account_id: bracket.account_id,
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
                    bracket_edit_allowed: true,
                    order_edit_allowed: true,
                    orders: &[],
                    currency: PaperCurrency::Usd,
                };
                let _ = show(ui, plot, &scale, &input);
            }
        });
        screen.save("paper-bracket-preview", preview);
    }

    #[test]
    #[ignore = "writes pictures for visual review"]
    fn gallery_of_paper_ticket_bracket_handles() {
        let _restore = theme::RestoreDefaultTheme;
        let instrument = instrument();
        let draft = PaperBracketDraft {
            chart_id: 7,
            draft_key: "paper-ticket-draft".to_owned(),
            side: PaperOrderSide::Buy,
            instrument,
            quantity: Some(1.0),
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
            let pill = bracket_pill(bracket, PaperOrderRole::TakeProfit, 120.0);
            let label_y = bracket_label_y(
                plot,
                &scale,
                bracket,
                PaperOrderRole::TakeProfit,
                120.0,
                bracket.stop_loss.as_ref().map(|leg| leg.price),
            );
            target_rect = layout_pill(
                ui.painter(),
                plot,
                label_y,
                &pill,
                ui.visuals().text_color(),
                true,
            )
            .rect;
            let input = PaperOverlayInput {
                chart_id: 1,
                positions: &[],
                brackets: std::slice::from_ref(bracket),
                proposal: proposal.as_ref(),
                bracket_edit_allowed: true,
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

    fn ticket_bracket_draft() -> PaperBracketDraft {
        PaperBracketDraft {
            chart_id: 7,
            draft_key: "paper-ticket-draft".to_owned(),
            side: PaperOrderSide::Buy,
            instrument: instrument(),
            quantity: Some(1.0),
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
            actions = show_ticket_bracket_draft(ui, plot, &scale, draft, true);
        });
        (actions, target_rect)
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
                draft_key,
                field: DraftField::TakeProfit,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 140.0).abs() < 1e-9
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket(_))),
            "draft preview never edits an accepted paper order"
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
                draft_key,
                field: DraftField::TakeProfit,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 140.0).abs() < 1e-9
        )));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket(_))),
            "placing a blank draft handle never edits an accepted order"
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
        let destination = Pos2::new(origin.x, scale().y(80.0));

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
                draft_key,
                field: DraftField::StopLoss,
                price,
            } if draft_key == "paper-ticket-draft" && (*price - 80.0).abs() < 1e-9
        )));
    }

    #[test]
    fn canceling_one_bracket_leg_keeps_the_other_leg_as_a_separate_order() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 300.0));
        let bracket = bracket();
        let mut proposal = None;
        let (_, target) = draw_bracket(&mut screen, &bracket, &mut proposal, vec![]);
        let close = Pos2::new(target.right() - 11.0, target.center().y);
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
                bracket_edit_allowed: false,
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
                .any(|action| matches!(action, PaperOverlayAction::ModifyBracket(_))),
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
                PaperOverlayAction::ModifyBracket(edit)
                    if edit.take_profit_price == Some(130.0)
            )),
            "Apply emits the validated grouped edit action"
        );
        assert!(proposal.is_none());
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

    #[test]
    fn the_pills_take_exactly_the_width_they_report() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 100.0));
        let mut reported = 0.0;
        screen.run(vec![], |ui| {
            reported = quick_trade_width(ui, "64,348");
        });
        let (block, _, _) = header_row(&mut screen, "64,348", vec![]);
        assert!((block.width() - reported).abs() < 0.5);
        assert_eq!(block.height(), QUICK_TRADE_HEIGHT);
    }

    #[test]
    fn the_width_grows_with_the_price() {
        let mut screen = crate::ui::render_tests::Screen::new(Vec2::new(600.0, 100.0));
        let mut widths = Vec::new();
        screen.run(vec![], |ui| {
            for price in ["0.54", "64,348", "64,348.12", "1,234,567.891"] {
                widths.push(quick_trade_width(ui, price));
            }
        });
        assert!(
            widths.windows(2).all(|pair| pair[0] < pair[1]),
            "{widths:?}"
        );
    }
}
