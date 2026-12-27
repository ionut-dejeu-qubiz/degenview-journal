use super::*;
use crate::host::broker::{BrokerHost, store_journal};
use crate::host::trading::TradingHub;
use crate::model::paper::{PaperOrderRequest, PaperOrderType, PaperQuote, PaperTimeInForce};
use crate::workspace::test_support::empty_workspace;
use degenview_brokers::{Env, MemorySecretStore};
use degenview_market_core::{DataSource, InstrumentId, lock::lock};
use std::sync::{Arc, Mutex};

fn workspace() -> (ChartWorkspace, Arc<TradingHub>, Arc<Mutex<PaperHost>>) {
    let mut workspace = empty_workspace(42);
    let store = workspace.store.clone();
    let host = Arc::new(Mutex::new(PaperHost::load(store.clone())));
    lock(&host).ensure_default_account().unwrap();
    let brokers = BrokerHost::new(
        Arc::new(MemorySecretStore::new()),
        Arc::new(store_journal(store.clone())),
        Some(store.clone()),
        Env::default(),
        |config| config.fast(),
    );
    let hub = TradingHub::new(brokers, host.clone(), Some(store));
    hub.enable(TradingVenue::Paper);
    workspace.set_trading_hub(&hub);
    let ctx = eframe::egui::Context::default();
    workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "ETHUSDT"), &ctx);
    workspace.add_chart_for(&InstrumentId::new(DataSource::Binance, "BTCUSDT"), &ctx);
    workspace.trade.open_panel();
    (workspace, hub, host)
}

fn order(
    workspace: &ChartWorkspace,
    host: &PaperHost,
    chart: usize,
    side: PaperOrderSide,
    limit_price: Option<f64>,
) -> PaperOrderRequest {
    PaperOrderRequest {
        account_id: host.snapshot().selected_account_id.unwrap(),
        instrument: ChartWorkspace::paper_instrument(&workspace.charts[chart]),
        side,
        kind: if limit_price.is_some() {
            PaperOrderType::Limit
        } else {
            PaperOrderType::Market
        },
        quantity: 1.0,
        limit_price,
        stop_price: None,
        time_in_force: PaperTimeInForce::GoodTilCanceled,
        take_profit: None,
        stop_loss: None,
    }
}

fn quote(host: &mut PaperHost, instrument_key: &str, price: f64) {
    host.process_quote(PaperQuote {
        instrument_key: instrument_key.to_owned(),
        bid: Some(price),
        ask: Some(price),
        last: Some(price),
        timestamp: crate::clock::now_ms(),
        is_market_open: true,
    })
    .unwrap();
}

#[test]
fn acceptance_dismisses_the_ticket_and_only_its_fill_opens_the_editor() {
    let (mut workspace, hub, host) = workspace();
    let binding = hub.backend(TradingVenue::Paper).unwrap().binding();
    workspace.track_trade_submission(binding);
    let (id, instrument_key) = {
        let mut host = lock(&host);
        let existing = order(&workspace, &host, 0, PaperOrderSide::Buy, None);
        quote(&mut host, &existing.instrument.key, 100.0);
        host.submit(existing).unwrap();
        let submitted = order(&workspace, &host, 1, PaperOrderSide::Buy, Some(90.0));
        let key = submitted.instrument.key.clone();
        quote(&mut host, &key, 100.0);
        (host.submit(submitted).unwrap(), key)
    };
    workspace.finish_trade_submission(Some(id.to_string()));
    workspace.poll_trade_position(&host);
    assert!(!workspace.trade.sheet_visible);
    assert!(workspace.trade.paper_position.is_none());
    assert!(workspace.trade.submission.is_some());

    quote(&mut lock(&host), &instrument_key, 85.0);
    workspace.poll_trade_position(&host);
    workspace.configure_paper_cards(&lock(&host));
    let focused = workspace.trade.paper_position.as_ref().unwrap();
    assert_eq!(focused.instrument_key, instrument_key);
    assert!(
        workspace.charts[1]
            .chart
            .paper
            .position_bracket_edit_allowed
    );
    assert!(
        !workspace.charts[0]
            .chart
            .paper
            .position_bracket_edit_allowed
    );
    assert!(workspace.trade.submission.is_none());

    use crate::ui::render_tests::Screen;
    use eframe::egui::{self, Event, Modifiers, PointerButton};

    let other_symbol = ChartWorkspace::paper_instrument(&workspace.charts[0])
        .written()
        .to_owned();
    let mut screen = Screen::new(egui::vec2(1250.0, 900.0));
    let mut body = |ui: &mut egui::Ui| {
        workspace.show_trade_panels(ui, &host);
    };
    screen.run(Vec::new(), &mut body);
    let panel = screen.run(Vec::new(), &mut body);
    let at = Screen::rect_of(&panel, &other_symbol)
        .expect("other position row")
        .center();
    let click = |pressed| Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    screen.run(vec![Event::PointerMoved(at)], &mut body);
    screen.run(vec![click(true)], &mut body);
    screen.run(vec![click(false)], &mut body);
    screen.run(vec![click(true)], &mut body);
    screen.run(vec![click(false)], &mut body);
    let panel = screen.run(Vec::new(), &mut body);
    let words = Screen::words(&panel);
    assert!(
        words
            .iter()
            .any(|text| text == crate::i18n::tr!("Take profit"))
    );
    assert!(
        words
            .iter()
            .any(|text| text == crate::i18n::tr!("Stop loss"))
    );
    screen.save("paper-position-bracket-editor", panel);
    workspace.configure_paper_cards(&lock(&host));
    assert!(
        workspace.charts[0]
            .chart
            .paper
            .position_bracket_edit_allowed
    );
    assert!(
        !workspace.charts[1]
            .chart
            .paper
            .position_bracket_edit_allowed
    );
}

#[test]
fn immediate_fill_focuses_but_rejection_and_late_results_keep_the_current_context() {
    let (mut workspace, hub, host) = workspace();
    let binding = hub.backend(TradingVenue::Paper).unwrap().binding();
    workspace.track_trade_submission(binding.clone());
    workspace.finish_trade_submission(None);
    assert!(workspace.trade.sheet_visible);
    let id = {
        let mut host = lock(&host);
        let request = order(&workspace, &host, 1, PaperOrderSide::Buy, None);
        quote(&mut host, &request.instrument.key, 100.0);
        host.submit(request).unwrap()
    };
    workspace.track_trade_submission(binding.clone());
    workspace.finish_trade_submission(Some(id.to_string()));
    workspace.poll_trade_position(&host);
    assert!(workspace.trade.paper_position.is_some());
    workspace.trade.open_panel();
    workspace.track_trade_submission(binding);
    workspace.focus_chart(workspace.charts[0].id);
    workspace.finish_trade_submission(Some(id.to_string()));
    workspace.poll_trade_position(&host);
    assert!(workspace.trade.sheet_visible);
    assert!(workspace.trade.paper_position.is_none());
    assert!(workspace.trade.submission.is_none());
}

#[test]
fn a_reduction_and_a_closed_then_reopened_position_do_not_match_the_original_order() {
    let (workspace, _hub, host) = workspace();
    let mut host = lock(&host);
    let mut buy = order(&workspace, &host, 1, PaperOrderSide::Buy, None);
    buy.quantity = 2.0;
    quote(&mut host, &buy.instrument.key, 100.0);
    let opening = host.submit(buy.clone()).unwrap();
    let sell = order(&workspace, &host, 1, PaperOrderSide::Sell, None);
    let reduction = host.submit(sell.clone()).unwrap();
    let find = |snapshot: &PaperTradingSnapshot, id| {
        snapshot
            .orders
            .iter()
            .find(|order| order.id == id)
            .unwrap()
            .clone()
    };
    let mut partial = find(host.snapshot(), opening);
    partial.status = PaperOrderStatus::PartiallyFilled;
    partial.original_quantity += 1.0;
    assert_eq!(
        position_opened_by(host.snapshot(), &partial)
            .unwrap()
            .quantity(),
        1.0
    );
    assert!(position_opened_by(host.snapshot(), &find(host.snapshot(), reduction)).is_none());
    host.submit(sell).unwrap();
    host.submit(buy).unwrap();
    assert!(position_opened_by(host.snapshot(), &find(host.snapshot(), opening)).is_none());
}
