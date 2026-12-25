use super::*;
use crate::model::trade_suggestion::{EntryType, EntryWindow, Prices, RunKey, SignalTerms};
use crate::ui::render_tests::{Screen, gallery_dir};
use crate::ui::theme::AppTheme;
use std::collections::BTreeMap;

#[test]
fn accepted_history_row_requests_a_linked_paper_ticket() {
    let close = 1_767_268_800_000;
    let mut window = EntryWindow::new(close, 30, 3).unwrap();
    assert!(window.accept(close + 1));
    let entry = Suggestion {
        key: SignalKey {
            run: RunKey {
                instance_id: "chart-script".into(),
                revision: "revision".into(),
                listing: "BINANCE:BTCUSDT".into(),
                timeframe: "5m".into(),
                session: "regular".into(),
            },
            rule_id: "ema-long".into(),
            close_ms: close,
        },
        terms: SignalTerms {
            script_name: "EMA setup".into(),
            side: Side::Long,
            entry_type: EntryType::Limit,
            prices: Prices {
                entry: 100.0,
                stop_loss: 90.0,
                take_profit: 120.0,
            },
            quote_currency: "USDT".into(),
            ttl_minutes: 30,
            max_bars: 3,
            reason: String::new(),
            inputs: BTreeMap::new(),
        },
        observed_ms: close,
        window,
        paper_link: None,
    };
    let rows = [Row {
        suggestion: &entry,
        can_accept: false,
        can_paper: true,
    }];
    let mut state = State {
        view: View::History,
        all_charts: false,
        scan_bars: 0,
    };
    let mut actions = Vec::new();
    let mut screen = crate::ui::render_tests::Clicker::new(egui::vec2(400.0, 1000.0));
    let mut draw = |ui: &mut Ui| {
        actions.extend(show(
            ui,
            &mut state,
            Input {
                scripts: &[],
                rows: &rows,
                loading: false,
                error: false,
                notice: None,
                busy: false,
                has_next: false,
                has_previous: false,
                scan_status: ScanStatus::Idle,
                screenshot_key: None,
                screenshot_status: None,
                screenshot_notification_status: None,
                screenshot_loading: false,
                screenshot_texture: None,
            },
        ))
    };
    screen.frame(Vec::new(), &mut draw);
    let button = screen.rects_of("Place a paper order")[0];
    screen.click_at(button.center(), &mut draw);
    assert!(
        actions
            .iter()
            .any(|action| matches!(action, Action::Paper(key) if key == &entry.key))
    );
    let mut expired = entry.clone();
    expired.window.interrupt(close + 2);
    let scan_rows = [Row {
        suggestion: &expired,
        can_accept: false,
        can_paper: false,
    }];
    let scripts = [Script {
        chart: 7,
        id: 8,
        name: "EMA setup".into(),
        enabled: true,
        alerts_enabled: false,
        status: ScriptStatus::Monitoring,
    }];
    let mut scan_state = State {
        scan_bars: 100,
        ..State::default()
    };
    let mut scan_actions = Vec::new();
    let mut scan_screen = crate::ui::render_tests::Clicker::new(egui::vec2(400.0, 1000.0));
    let mut scan_draw = |ui: &mut Ui| {
        scan_actions.extend(show(
            ui,
            &mut scan_state,
            Input {
                scripts: &scripts,
                rows: &scan_rows,
                loading: false,
                error: false,
                notice: None,
                busy: false,
                has_next: false,
                has_previous: false,
                scan_status: ScanStatus::Complete {
                    requested: 100,
                    available: 100,
                    rejected: 0,
                },
                screenshot_key: None,
                screenshot_status: None,
                screenshot_notification_status: None,
                screenshot_loading: false,
                screenshot_texture: None,
            },
        ));
    };
    scan_screen.frame(Vec::new(), &mut scan_draw);
    assert!(!scan_screen.rects_of("EMA setup").is_empty());
    scan_screen.click("Accept", &mut scan_draw);
    assert!(
        scan_actions
            .iter()
            .any(|action| matches!(action, Action::AcceptScanned(key) if key == &expired.key))
    );
}

#[test]
fn selecting_a_range_then_scanning_requests_a_historical_scan() {
    let mut state = State::default();
    let mut actions = Vec::new();
    let mut screen = crate::ui::render_tests::Clicker::new(egui::vec2(400.0, 720.0));
    let mut draw = |ui: &mut Ui| {
        actions.extend(show(
            ui,
            &mut state,
            Input {
                scripts: &[],
                rows: &[],
                loading: false,
                error: false,
                notice: None,
                busy: false,
                has_next: false,
                has_previous: false,
                scan_status: ScanStatus::Idle,
                screenshot_key: None,
                screenshot_status: None,
                screenshot_notification_status: None,
                screenshot_loading: false,
                screenshot_texture: None,
            },
        ));
    };
    screen.frame(Vec::new(), &mut draw);
    screen.click("100", &mut draw);
    screen.click("Scan", &mut draw);
    drop(draw);
    assert_eq!(state.scan_bars, 100);
    assert!(actions.iter().any(|action| matches!(action, Action::Scan)));
}

#[test]
fn close_icon_closes_the_panel() {
    let mut state = State::default();
    let mut actions = Vec::new();
    let mut screen = crate::ui::render_tests::Clicker::new(egui::vec2(400.0, 720.0));
    let mut draw = |ui: &mut Ui| {
        actions.extend(show(
            ui,
            &mut state,
            Input {
                scripts: &[],
                rows: &[],
                loading: false,
                error: false,
                notice: None,
                busy: false,
                has_next: false,
                has_previous: false,
                scan_status: ScanStatus::Idle,
                screenshot_key: None,
                screenshot_status: None,
                screenshot_notification_status: None,
                screenshot_loading: false,
                screenshot_texture: None,
            },
        ));
    };
    screen.frame(Vec::new(), &mut draw);
    screen.frame(Vec::new(), &mut draw);
    screen.click("Close", &mut draw);
    assert!(actions.iter().any(|action| matches!(action, Action::Close)));
}

#[test]
fn script_switch_requests_enabling_that_instance() {
    let scripts = [Script {
        chart: 7,
        id: 8,
        name: "EMA setup".into(),
        enabled: false,
        alerts_enabled: false,
        status: ScriptStatus::Disabled,
    }];
    let mut state = State::default();
    let mut actions = Vec::new();
    let mut screen = crate::ui::render_tests::Clicker::new(egui::vec2(320.0, 720.0));
    let mut draw = |ui: &mut Ui| {
        actions.extend(show(
            ui,
            &mut state,
            Input {
                scripts: &scripts,
                rows: &[],
                loading: false,
                error: false,
                notice: None,
                busy: false,
                has_next: false,
                has_previous: false,
                scan_status: ScanStatus::Idle,
                screenshot_key: None,
                screenshot_status: None,
                screenshot_notification_status: None,
                screenshot_loading: false,
                screenshot_texture: None,
            },
        ));
    };
    screen.frame(Vec::new(), &mut draw);
    let label = screen.rects_of("EMA setup")[0];
    screen.click_at(egui::pos2(304.0, label.center().y), &mut draw);
    assert!(actions.iter().any(|action| matches!(
        action,
        Action::Enable {
            chart: 7,
            script: 8,
            enabled: true
        }
    )));
}

#[test]
#[ignore = "writes images for a person to look at"]
fn gallery_of_trade_suggestions() {
    if gallery_dir().is_none() {
        return;
    }
    let _restore = theme::RestoreDefaultTheme;
    let entry = Suggestion {
        key: SignalKey {
            run: RunKey {
                instance_id: "chart-script".into(),
                revision: "revision".into(),
                listing: "BINANCE:BTCUSDT".into(),
                timeframe: "5m".into(),
                session: "regular".into(),
            },
            rule_id: "ema-long".into(),
            close_ms: 1_767_268_800_000,
        },
        terms: SignalTerms {
            script_name: "EMA setup".into(),
            side: Side::Long,
            entry_type: EntryType::Limit,
            prices: Prices {
                entry: 100.0,
                stop_loss: 90.0,
                take_profit: 120.0,
            },
            quote_currency: "USDT".into(),
            ttl_minutes: 30,
            max_bars: 3,
            reason: "Fast EMA crossed above slow EMA".into(),
            inputs: BTreeMap::new(),
        },
        observed_ms: 1_767_268_800_001,
        window: EntryWindow::new(1_767_268_800_000, 30, 3).unwrap(),
        paper_link: None,
    };
    let scripts = [Script {
        chart: 1,
        id: 1,
        name: "EMA setup".into(),
        enabled: true,
        alerts_enabled: false,
        status: ScriptStatus::Monitoring,
    }];
    let rows = [Row {
        suggestion: &entry,
        can_accept: true,
        can_paper: false,
    }];
    let mut accepted = entry.clone();
    assert!(accepted.window.accept(accepted.key.close_ms + 1));
    let history_rows = [Row {
        suggestion: &accepted,
        can_accept: false,
        can_paper: true,
    }];
    for (name, app_theme, pseudo, width) in [
        ("dark", AppTheme::Dark, false, 296.0),
        ("light", AppTheme::Light, false, 296.0),
        ("pseudo-narrow", AppTheme::Dark, true, 236.0),
    ] {
        let mut screen = Screen::new(egui::vec2(width, 720.0));
        theme::apply(&screen.ctx, app_theme);
        let mut state = State::default();
        let mut last = None;
        let mut draw = || {
            for _ in 0..2 {
                last = Some(screen.run(Vec::new(), |ui| {
                    show(
                        ui,
                        &mut state,
                        Input {
                            scripts: &scripts,
                            rows: &rows,
                            loading: false,
                            error: false,
                            notice: None,
                            busy: false,
                            has_next: false,
                            has_previous: false,
                            scan_status: ScanStatus::Idle,
                            screenshot_key: None,
                            screenshot_status: None,
                            screenshot_notification_status: None,
                            screenshot_loading: false,
                            screenshot_texture: None,
                        },
                    );
                }));
            }
        };
        if pseudo {
            crate::i18n::with_locale(crate::i18n::Locale::PSEUDO, draw);
        } else {
            draw();
        }
        screen.save(&format!("trade-suggestions-{name}"), last.unwrap());
        let mut history_screen = Screen::new(egui::vec2(width, 720.0));
        theme::apply(&history_screen.ctx, app_theme);
        let mut history_state = State {
            view: View::History,
            all_charts: false,
            scan_bars: 0,
        };
        let mut last = None;
        let mut draw = || {
            for _ in 0..2 {
                last = Some(history_screen.run(Vec::new(), |ui| {
                    show(
                        ui,
                        &mut history_state,
                        Input {
                            scripts: &[],
                            rows: &history_rows,
                            loading: false,
                            error: false,
                            notice: None,
                            busy: false,
                            has_next: false,
                            has_previous: false,
                            scan_status: ScanStatus::Idle,
                            screenshot_key: None,
                            screenshot_status: None,
                            screenshot_notification_status: None,
                            screenshot_loading: false,
                            screenshot_texture: None,
                        },
                    );
                }));
            }
        };
        if pseudo {
            crate::i18n::with_locale(crate::i18n::Locale::PSEUDO, draw);
        } else {
            draw();
        }
        history_screen.save(&format!("trade-suggestions-history-{name}"), last.unwrap());
        let mut scan_screen = Screen::new(egui::vec2(width, 720.0));
        theme::apply(&scan_screen.ctx, app_theme);
        let mut scan_state = State {
            scan_bars: 100,
            ..State::default()
        };
        let mut last = None;
        let mut draw = || {
            for _ in 0..2 {
                last = Some(scan_screen.run(Vec::new(), |ui| {
                    show(
                        ui,
                        &mut scan_state,
                        Input {
                            scripts: &[],
                            rows: &rows,
                            loading: false,
                            error: false,
                            notice: None,
                            busy: false,
                            has_next: false,
                            has_previous: false,
                            scan_status: ScanStatus::Complete {
                                requested: 100,
                                available: 75,
                                rejected: 0,
                            },
                            screenshot_key: None,
                            screenshot_status: None,
                            screenshot_notification_status: None,
                            screenshot_loading: false,
                            screenshot_texture: None,
                        },
                    );
                }));
            }
        };
        if pseudo {
            crate::i18n::with_locale(crate::i18n::Locale::PSEUDO, draw);
        } else {
            draw();
        }
        scan_screen.save(&format!("trade-suggestions-scan-{name}"), last.unwrap());
    }
}
