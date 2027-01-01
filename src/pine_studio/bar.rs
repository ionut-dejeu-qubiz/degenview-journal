//! The Pine Studio's bar, on the shared flat bar (`ui::kit::bar`) so it is as tall and looks like
//! the chart's toolbar. Left to right: the market, timeframe (with the favorite timeframes) and
//! history range the script is tried on (the preview chart's own controls, which used to sit over it) and the
//! script button, which opens the indicator picker over the scripts. The camera saves a gallery
//! preview on the right. The panels and the
//! preview chart's place are on the editor's rail (`rail`).

use super::PineStudio;
use super::commands::Cmd;
use super::library::transfer::Direction;
use super::preview::{self, BacktestRange};
use crate::i18n::tr;
use crate::model::pine::script::ScriptType;
use crate::store::timeframe_picker::TimeframeEdit;
use crate::ui::icons::Icon;
use crate::ui::kit::bar::{self, Button, Item};
use crate::ui::kit::timeframe_picker::{self, TimeframePick};
use crate::ui::kit::{self, BOLD};
use crate::ui::shortcut;
use degenview_market_core::Timeframe;
use eframe::egui::{RectAlign, Response, Ui};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BarAction {
    Market,
    Scripts,
    CaptureGalleryPreview,
    Transfer(Direction),
    Timeframe(TimeframePick),
    Range(BacktestRange),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BarMenu {
    Timeframe,
    Range,
    Transfer,
}

type BarItem = Item<BarAction, BarMenu>;
type BarButton = Button<BarAction, BarMenu>;

/// What the bar shows, from the studio's state.
struct BarState {
    /// The open script's name.
    script_name: Option<String>,
    picker_open: bool,
    market_picker_open: bool,
    chart_visible: bool,
    can_capture: bool,
    capture_saved: bool,
    transfer_available: bool,
    transfer_busy: bool,
    can_export_indicators: bool,
    market: preview::Summary,
    /// The custom timeframes pinned in the picker.
    pinned: Vec<Timeframe>,
    hidden: Vec<Timeframe>,
    /// The favorite timeframes, shown as buttons.
    favorites: Vec<Timeframe>,
}

fn items(state: &BarState) -> (Vec<BarItem>, Vec<BarItem>) {
    // The market, timeframe and range act on the preview chart: there has to be one on screen.
    let script_open = state.script_name.is_some();
    let preview_shown = script_open && state.chart_visible;

    let mut market = BarButton::new("market", tr!("Choose the market to test on"))
        .icon(Icon::Magnifier)
        .label(state.market.title.as_str())
        .enabled(preview_shown)
        .active(state.market_picker_open)
        .on_click(BarAction::Market);
    market.weight = BOLD;
    market.keep_label = true;

    let mut left = vec![Item::Button(market), Item::Separator];
    let timeframes = timeframe_picker::bar_buttons(
        state.market.timeframe,
        &state.favorites,
        BarMenu::Timeframe,
        |timeframe| BarAction::Timeframe(TimeframePick::Chart(timeframe)),
    );
    left.extend(
        timeframes
            .into_iter()
            .map(|button| Item::Button(button.enabled(preview_shown))),
    );
    left.push(Item::Separator);
    let range = BarButton::new("range", tr!("How much history the script runs over"))
        .icon(Icon::Clock)
        .label(state.market.range.label())
        .enabled(preview_shown)
        .chevron()
        .with_menu(BarMenu::Range);
    left.push(Item::Button(range));
    left.push(Item::Separator);
    let mut scripts = BarButton::new(
        "scripts",
        shortcut::OPEN_SCRIPT_PICKER.hint(tr!("Open a script")),
    )
    .icon(Icon::DocText)
    .label(state.script_name.as_deref().unwrap_or(tr!("Scripts")))
    .active(state.picker_open)
    .chevron()
    .on_click(BarAction::Scripts);
    scripts.keep_label = true;
    left.push(Item::Button(scripts));
    let capture = BarButton::new(
        "gallery-preview",
        if state.capture_saved {
            tr!("Indicator screenshot saved")
        } else {
            tr!("Save chart screenshot to the indicator gallery")
        },
    )
    .icon(if state.capture_saved {
        Icon::Check
    } else {
        Icon::Camera
    })
    .enabled(state.can_capture)
    .on_click(BarAction::CaptureGalleryPreview);
    let transfer = BarButton::new("indicator-transfer", tr!("Import or export indicators"))
        .icon(Icon::Folder)
        .busy(state.transfer_busy)
        .enabled(state.transfer_available && !state.transfer_busy)
        .chevron()
        .with_menu(BarMenu::Transfer);
    (left, vec![Item::Button(transfer), Item::Button(capture)])
}

fn transfer_menu(ui: &Ui, response: &Response, can_export: bool) -> Option<Direction> {
    let directions = [Direction::Import, Direction::Export];
    let mut picked = None;
    kit::fitted_menu(
        ui,
        response,
        RectAlign::BOTTOM_END,
        &directions.map(Direction::label),
        |ui| {
            for direction in directions {
                if kit::menu_item(
                    ui,
                    direction.icon(),
                    direction.label(),
                    direction == Direction::Import || can_export,
                    false,
                ) {
                    picked = Some(direction);
                    ui.close();
                }
            }
        },
    );
    picked
}

/// The pull-down of the history ranges; the one picked this frame.
fn range_menu(ui: &Ui, response: &Response, current: BacktestRange) -> Option<BacktestRange> {
    let labels = BacktestRange::ALL.map(BacktestRange::label);
    let mut picked = None;
    kit::fitted_menu(ui, response, RectAlign::BOTTOM_START, &labels, |ui| {
        for range in BacktestRange::ALL {
            if kit::menu_item_marked(ui, Icon::Check, range.label(), range == current) {
                picked = Some(range);
                ui.close();
            }
        }
    });
    picked
}

impl PineStudio {
    pub(super) fn show_bar(&mut self, ui: &mut Ui) {
        let (pinned, hidden, favorites) = self
            .shared
            .lock()
            .map(|store| {
                (
                    store.pinned_timeframes_cached().to_vec(),
                    store.hidden_timeframes_cached().to_vec(),
                    store.favorite_timeframes_cached().to_vec(),
                )
            })
            .unwrap_or_default();
        let state = BarState {
            script_name: self.open.as_ref().map(|open| open.name.clone()),
            picker_open: self.picker.is_open(),
            market_picker_open: self.preview.picking_market(),
            chart_visible: self.prefs.chart_visible,
            can_capture: self.can_capture_gallery_preview(),
            capture_saved: self
                .gallery_saved_at
                .is_some_and(|at| at.elapsed().as_secs() < 3),
            transfer_available: self.script_store.is_some(),
            transfer_busy: self.transfer.busy(),
            can_export_indicators: self
                .scripts
                .iter()
                .any(|script| script.script_type == ScriptType::Indicator),
            market: self.preview.summary(),
            pinned,
            hidden,
            favorites,
        };
        let (left, right) = items(&state);
        let actions = bar::show(
            ui,
            &left,
            &right,
            |ui, menu, response, actions| match menu {
                BarMenu::Timeframe => {
                    let input = timeframe_picker::TimeframePickerInput {
                        current: state.market.timeframe,
                        pinned: &state.pinned,
                        hidden: &state.hidden,
                        favorites: &state.favorites,
                        sources: &[state.market.listing],
                    };
                    if let Some(pick) = timeframe_picker::show(ui, response, &input) {
                        actions.push(BarAction::Timeframe(pick));
                    }
                }
                BarMenu::Range => {
                    if let Some(range) = range_menu(ui, response, state.market.range) {
                        actions.push(BarAction::Range(range));
                    }
                }
                BarMenu::Transfer => {
                    if let Some(direction) =
                        transfer_menu(ui, response, state.can_export_indicators)
                    {
                        actions.push(BarAction::Transfer(direction));
                    }
                }
            },
        );
        for action in actions {
            match action {
                BarAction::Market => self.preview.open_market_picker(),
                BarAction::Scripts => self.cmds.push(Cmd::OpenScriptPicker),
                BarAction::CaptureGalleryPreview => self.cmds.push(Cmd::CaptureGalleryPreview),
                BarAction::Transfer(direction) => {
                    self.cmds.push(Cmd::TransferIndicators(direction))
                }
                BarAction::Range(range) => self.preview.select_range(range),
                BarAction::Timeframe(TimeframePick::Chart(timeframe)) => {
                    self.preview.select_timeframe(timeframe);
                }
                BarAction::Timeframe(TimeframePick::ChartAndKeep(timeframe)) => {
                    self.edit_timeframes(TimeframeEdit::Keep(timeframe));
                    self.preview.select_timeframe(timeframe);
                }
                BarAction::Timeframe(TimeframePick::Edit(edit)) => self.edit_timeframes(edit),
            }
        }
    }
}

impl PineStudio {
    /// Changes the timeframe picker's lists, shared with the chart tabs. A preference: a write
    /// that fails leaves them as they were.
    fn edit_timeframes(&self, edit: TimeframeEdit) {
        if let Ok(store) = self.shared.lock() {
            let _ = store.edit_timeframes(edit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::kit::bar::HEIGHT;
    use degenview_market_core::DataSource;
    use eframe::egui::{self, Rect, pos2, vec2};

    /// Longer than the bar lets a label be: it is cut, and nothing else gives way.
    const LONG_NAME: &str = "Multi timeframe adaptive volatility breakout with trailing stop";

    fn state(script_open: bool, chart_visible: bool) -> BarState {
        BarState {
            script_name: script_open.then(|| "Trend Bands".to_owned()),
            picker_open: false,
            market_picker_open: false,
            chart_visible,
            can_capture: script_open && chart_visible,
            capture_saved: false,
            transfer_available: true,
            transfer_busy: false,
            can_export_indicators: script_open,
            market: preview::Summary {
                title: "BTCUSDT".to_owned(),
                timeframe: Timeframe::DAY_1,
                listing: DataSource::Binance.into(),
                range: BacktestRange::default(),
            },
            pinned: Vec::new(),
            hidden: Vec::new(),
            favorites: Vec::new(),
        }
    }

    fn buttons(items: &[BarItem]) -> Vec<&BarButton> {
        items
            .iter()
            .filter_map(|item| match item {
                Item::Button(button) => Some(button),
                Item::Separator => None,
            })
            .collect()
    }

    #[test]
    fn the_market_timeframe_and_range_act_only_on_a_preview_chart_that_is_shown() {
        for (open, visible, enabled) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
        ] {
            let (left, _) = items(&state(open, visible));
            let preview_controls: Vec<_> = buttons(&left)
                .into_iter()
                .filter(|button| button.menu.is_some() || button.action == Some(BarAction::Market))
                .collect();
            assert_eq!(preview_controls.len(), 3, "market, timeframe and range");
            for button in preview_controls {
                assert_eq!(button.enabled, enabled, "{:?}", button.label);
            }
        }
    }

    fn script_button(left: &[BarItem]) -> &BarButton {
        buttons(left)
            .into_iter()
            .find(|b| b.action == Some(BarAction::Scripts))
            .expect("a script button")
    }

    #[test]
    fn the_script_button_follows_the_timeframes_and_is_always_enabled() {
        for open in [true, false] {
            let (left, _) = items(&state(open, true));
            let script = script_button(&left);
            assert!(script.enabled, "open: {open}");
            assert!(script.keep_label && script.chevron);
            assert_eq!(
                script.label.as_deref(),
                Some(if open { "Trend Bands" } else { "Scripts" })
            );
            assert!(
                matches!(left.last(), Some(Item::Button(b)) if b.action == Some(BarAction::Scripts))
            );
            assert!(matches!(left[left.len() - 2], Item::Separator));
        }
    }

    #[test]
    fn the_script_button_is_lit_while_the_picker_is_up() {
        let mut up = state(true, true);
        up.picker_open = true;
        assert!(script_button(&items(&up).0).active);
        assert!(!script_button(&items(&state(true, true)).0).active);
    }
    #[test]
    fn one_button_names_the_current_timeframe_and_opens_the_picker() {
        let (left, _) = items(&state(true, true));
        let timeframes: Vec<_> = buttons(&left)
            .into_iter()
            .filter(|button| button.menu == Some(BarMenu::Timeframe))
            .collect();
        assert_eq!(timeframes.len(), 1);
        let button = timeframes[0];
        assert_eq!(button.label.as_deref(), Some("1D"));
        assert!(button.chevron && button.keep_label);
        assert!(button.action.is_none(), "the picker asks, not the button");
    }

    #[test]
    fn favorites_follow_the_timeframe_button_and_need_a_preview_chart() {
        for (visible, enabled) in [(true, true), (false, false)] {
            let mut bar_state = state(true, visible);
            bar_state.favorites = vec![Timeframe::HOUR_4];
            let (left, _) = items(&bar_state);
            let favorite = buttons(&left)
                .into_iter()
                .find(|button| button.label.as_deref() == Some("4h"))
                .expect("a button for the favorite");
            assert_eq!(favorite.enabled, enabled);
            assert_eq!(
                favorite.action,
                Some(BarAction::Timeframe(TimeframePick::Chart(
                    Timeframe::HOUR_4
                )))
            );
        }
    }

    /// Opens the range button's menu with the pointer and picks its second row.
    #[test]
    fn the_range_menu_opens_under_its_button_and_picks_a_range() {
        use crate::ui::render_tests::Screen;
        let mut screen = Screen::new(vec2(960.0, 160.0));
        let (left, right) = items(&state(true, true));
        let mut anchor = Rect::NOTHING;
        let mut picked = None;
        let mut frame = |screen: &mut Screen, anchor: &mut Rect, events| {
            screen.run(events, |ui| {
                let strip = Rect::from_min_size(pos2(0.0, 0.0), vec2(960.0, HEIGHT));
                let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(strip));
                bar::show(&mut ui, &left, &right, |ui, menu, response, _| {
                    if menu == BarMenu::Range {
                        *anchor = response.rect;
                        picked = range_menu(ui, response, BacktestRange::Recent).or(picked);
                    }
                });
            })
        };
        let click = |at| {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            [
                vec![egui::Event::PointerMoved(at)],
                vec![button(true)],
                vec![button(false)],
            ]
        };

        frame(&mut screen, &mut anchor, Vec::new());
        for events in click(anchor.center()) {
            frame(&mut screen, &mut anchor, events);
        }
        frame(&mut screen, &mut anchor, Vec::new());
        let opened = frame(&mut screen, &mut anchor, Vec::new());
        assert!(egui::Popup::is_any_open(&screen.ctx));
        screen.save("pine-bar-range-menu", opened);

        // The menu's gap and margin, then half of its second row.
        let second = pos2(anchor.left() + 40.0, anchor.bottom() + 4.0 + 5.0 + 36.0);
        for events in click(second) {
            frame(&mut screen, &mut anchor, events);
        }
        assert_eq!(picked, Some(BacktestRange::Medium));
    }

    #[test]
    fn indicator_import_is_available_without_an_open_script() {
        use crate::ui::render_tests::Clicker;
        use std::cell::Cell;

        let picked = Cell::new(None);
        for can_export in [false, true] {
            let mut screen = Clicker::new(vec2(740.0, 144.0));
            let mut bar_state = state(can_export, true);
            bar_state.can_export_indicators = can_export;
            let (left, right) = items(&bar_state);
            let mut draw = |ui: &mut Ui| {
                let strip = Rect::from_min_size(pos2(0.0, 0.0), vec2(740.0, HEIGHT));
                let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(strip));
                bar::show(&mut ui, &left, &right, |ui, menu, response, _| {
                    if menu == BarMenu::Transfer
                        && let Some(direction) = transfer_menu(ui, response, can_export)
                    {
                        picked.set(Some(direction));
                    }
                });
            };
            screen.frame(Vec::new(), &mut draw);
            screen.click("Import or export indicators", &mut draw);
            assert!(screen.popup_open());
            if can_export {
                screen.save("pine-indicator-transfer-menu", &mut draw);
                screen.click_text(Direction::Export.label(), &mut draw);
                assert_eq!(picked.get(), Some(Direction::Export));
            } else {
                screen.click_text(Direction::Export.label(), &mut draw);
                assert_eq!(picked.get(), None);
                if !screen.popup_open() {
                    screen.click("Import or export indicators", &mut draw);
                }
                screen.click_text(Direction::Import.label(), &mut draw);
                assert_eq!(picked.get(), Some(Direction::Import));
            }
        }
    }

    /// Pictures of the bar at two widths in both themes, to compare with the chart toolbar's.
    #[test]
    #[ignore = "writes images for a person to look at"]
    fn gallery_of_the_bar() {
        use crate::ui::render_tests::{Screen, gallery_dir};
        use crate::ui::theme;
        if gallery_dir().is_none() {
            return;
        }
        let _theme = theme::RestoreDefaultTheme;
        for (theme_name, app_theme) in [
            ("dark", theme::AppTheme::Dark),
            ("light", theme::AppTheme::Light),
        ] {
            for (width, name) in [
                (1400.0_f32, "Trend Bands"),
                (960.0, "Trend Bands"),
                (960.0, LONG_NAME),
            ] {
                let mut screen = Screen::new(vec2(width, HEIGHT));
                theme::apply(&screen.ctx, app_theme);
                let mut bar_state = state(true, true);
                bar_state.script_name = Some(name.to_owned());
                let (left, right) = items(&bar_state);
                let mut last = None;
                for _ in 0..3 {
                    last = Some(screen.run(Vec::new(), |ui| {
                        bar::show(ui, &left, &right, |_, _, _, _| {});
                    }));
                }
                screen.save(
                    &format!(
                        "pine-bar-{width}{}-{theme_name}",
                        if name == LONG_NAME { "-long" } else { "" }
                    ),
                    last.expect("a frame"),
                );
            }
        }
    }
}
