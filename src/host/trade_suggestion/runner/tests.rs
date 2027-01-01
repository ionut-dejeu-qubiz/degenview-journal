use super::*;
use crate::model::trade_suggestion::ExpiryReason;
use crate::service::chart_series::{ChartPublisher, Freshness};
use crate::service::work_queue::wait_until;
use crate::store::Store;
use degenview_market_core::{DataSource, Kline, Timeframe, VenueSymbol, lock::lock};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn candle(open_time: i64, close: f64) -> Kline {
    Kline {
        open_time,
        close_time: open_time + 59_999,
        open: close,
        high: close + 1.0,
        low: close - 1.0,
        close,
        volume: 1.0,
    }
}

#[test]
fn coordinator_keeps_loading_subscription_and_closes_windows_on_hide() {
    let instant = Instant::now();
    let market = VenueSymbol::new(DataSource::Binance, "BTCUSDT");
    let publisher = ChartPublisher::new(market.clone(), Timeframe::MINUTE_1, instant);
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let config = Configuration::new(
        "//@version=6\nindicator(\"T\")\ndegenview.suggest(\"long\", \"long\", close > 100, true, \"limit\", close, close - 1, close + 2)".into(),
        HashMap::new(), market, Timeframe::MINUTE_1,
    ).unwrap();
    let mut runner = Runner::new(
        store.clone(),
        "chart-script".into(),
        "T".into(),
        "USDT".into(),
        0.01,
        config,
        Arc::new(crate::host::trade_suggestion::UnrestrictedTestPermit),
    )
    .unwrap();
    runner.monitor.clock = Arc::new(|| 0);
    runner.tick(instant, 90_000, true, false, None);
    assert!(
        publisher.has_readers(),
        "loading retains the shared chart reader"
    );
    for (bars, now, expected) in [
        (vec![candle(0, 100.0)], 90_000, 0),
        (vec![candle(0, 100.0), candle(60_000, 110.0)], 150_000, 1),
    ] {
        publisher.publish(
            instant,
            &bars,
            0,
            0,
            None,
            Freshness {
                as_of_ms: Some(now),
                gap: false,
            },
            true,
        );
        wait_until("coordinator did not persist the chart frame", || {
            runner.tick(instant, now, true, false, None);
            matches!(runner.status, Status::Monitoring)
                && matches!(runner.work, Work::Idle)
                && lock(&store).suggestion_history(10).unwrap().len() == expected
        });
    }
    runner.tick(instant, 151_000, false, false, None);
    assert!(!publisher.has_readers());
    wait_until("hiding did not close the open entry window", || {
        let history = lock(&store).suggestion_history(10).unwrap();
        history[0]
            .window
            .expiry
            .as_ref()
            .is_some_and(|expiry| expiry.reason == ExpiryReason::MonitoringInterrupted)
    });
}

#[test]
fn retirement_keeps_a_paper_result_until_the_workspace_receives_it() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let config = Configuration::new(
        "//@version=6\nindicator(\"T\")".into(),
        HashMap::new(),
        VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
        Timeframe::MINUTE_1,
    )
    .unwrap();
    let mut runner = Runner::new(
        store,
        "script".into(),
        "T".into(),
        "USDT".into(),
        0.01,
        config,
        Arc::new(crate::host::trade_suggestion::UnrestrictedTestPermit),
    )
    .unwrap();
    let key = crate::model::trade_suggestion::SignalKey {
        run: runner.run_key().clone(),
        rule_id: "rule".into(),
        close_ms: 60_000,
    };
    runner.paper_key = Some(key.clone());
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    runner.monitor.paper = Some(crate::service::work_queue::start(Some(notify), || {
        Ok(PaperCommit::Linked(
            crate::model::trade_suggestion::PaperLink {
                account_id: 1,
                parent_order_id: 2,
            },
        ))
    }));
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    runner.suspend(120_000, None);
    assert!(runner.poll_retirement().is_none());
    assert!(matches!(
        runner.poll_paper(&key),
        Some(Ok(PaperCommit::Linked(_)))
    ));
    wait_until(
        "retirement did not finish after reporting the order",
        || {
            runner
                .poll_retirement()
                .is_some_and(|result| result.is_ok())
        },
    );
}

#[test]
fn retirement_waits_for_the_ledger_interruption_worker() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let config = Configuration::new(
        "//@version=6\nindicator(\"T\")".into(),
        HashMap::new(),
        VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
        Timeframe::MINUTE_1,
    )
    .unwrap();
    let mut runner = Runner::new(
        store.clone(),
        "script".into(),
        "T".into(),
        "USDT".into(),
        0.01,
        config,
        Arc::new(crate::host::trade_suggestion::UnrestrictedTestPermit),
    )
    .unwrap();
    let guard = lock(&store);
    runner.suspend(120_000, None);
    assert!(runner.poll_retirement().is_none());
    drop(guard);
    wait_until("retirement did not finish", || {
        runner.poll_retirement().is_some_and(|result| {
            result.unwrap();
            true
        })
    });
}
