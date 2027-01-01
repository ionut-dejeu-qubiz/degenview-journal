use super::*;
use crate::host::tab::window::Placement;
use crate::host::trade_suggestion::{Continuity, FeedFreshness, Monitor};
use crate::model::pine::command::{NewScript, ScriptChange, ScriptCommand};
use crate::model::trade_suggestion::{Decision, DecisionCommand, DecisionOutcome};
use crate::service::watchlist_quotes::{WatchlistQuoteBook, WatchlistQuoteCoordinator};
use crate::service::work_queue::wait_until;
use crate::store::{SharedStore, Store, watchlist::WatchlistStore};
use crate::workspace::ChartWorkspace;
use degenview_market_core::{DataSource, InstrumentId, Timeframe, lock::lock};
use degenview_pine::compiler::program::InputValue;
use degenview_pine::suggestion::{BarObservations, Batch, Observation};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

fn fixture() -> (
    Arc<Mutex<TabContent>>,
    Arc<WorkspacePermit>,
    SharedStore,
    u64,
    u64,
) {
    fixture_for("PERMITTESTUSDT")
}

fn fixture_for(
    symbol: &str,
) -> (
    Arc<Mutex<TabContent>>,
    Arc<WorkspacePermit>,
    SharedStore,
    u64,
    u64,
) {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let book = WatchlistQuoteBook::default();
    let mut workspace = ChartWorkspace::empty(
        21,
        Timeframe::MINUTE_1,
        Arc::new(Mutex::new(WatchlistStore::new(store.clone()))),
        book.clone(),
        WatchlistQuoteCoordinator::new(book, Arc::new(|| {})),
        store.clone(),
    );
    let chart = workspace
        .add_chart_for(
            &InstrumentId::new(DataSource::Binance, symbol),
            &egui::Context::default(),
        )
        .chart_id;
    let script = workspace
        .insert_script(
            chart,
            NewScript::new(None, "T", "//@version=6\nindicator(\"T\")"),
        )
        .unwrap();
    workspace
        .set_suggestions_enabled(chart, script, true)
        .unwrap();
    let context = workspace
        .suggestion_context_for_test(chart, script)
        .unwrap();
    let chart_fence = ChartFence::new(context.market(), context.timeframe());
    let tab = Arc::new(Mutex::new(TabContent::Chart(Box::new(workspace))));
    let permit = Arc::new(WorkspacePermit {
        tab_id: 21,
        tab: Arc::downgrade(&tab),
        windows: TabWindowHost::restore([21, 22], Placement::default()),
        context,
        chart_fence,
        clock: Arc::new(crate::clock::now_ms),
    });
    (tab, permit, store, chart, script)
}

fn observations(close_ms: i64, trigger: bool, live: bool) -> Batch {
    Batch {
        rebuilt: !live,
        overflowed: false,
        bars: vec![BarObservations {
            open_ms: close_ms - 60_000,
            close_ms,
            realtime: live,
            eligible_live: live,
            rules: vec![Observation {
                id: "long".into(),
                side: "long".into(),
                trigger: Some(trigger),
                valid: Some(true),
                entry_type: "limit".into(),
                entry: Some(100.0),
                stop_loss: Some(90.0),
                take_profit: Some(120.0),
                ttl_minutes: Some(30),
                max_bars: Some(0),
                reason: "test".into(),
            }],
        }],
    }
}

fn candle(open_time: i64) -> degenview_market_core::Kline {
    degenview_market_core::Kline {
        open_time,
        close_time: open_time + 59_999,
        open: 100.0,
        high: 101.0,
        low: 99.0,
        close: 100.0,
        volume: 1.0,
    }
}

fn prepared_acceptance(
    symbol: &str,
) -> (
    Arc<Mutex<TabContent>>,
    SharedStore,
    crate::service::chart_series::ChartPublisher,
    Arc<AtomicI64>,
    crate::model::trade_suggestion::SignalKey,
) {
    use crate::host::trade_suggestion::feed::Read;
    use crate::host::trade_suggestion::runner::Runner;
    use crate::service::chart_series::{ChartPublisher, Freshness};
    let (tab, mut permit, store, chart, script) = fixture_for(symbol);
    let clock = Arc::new(AtomicI64::new(140_000));
    let permit_clock = clock.clone();
    Arc::get_mut(&mut permit).unwrap().clock =
        Arc::new(move || permit_clock.load(Ordering::SeqCst));
    let (id, config) = {
        let held = lock(&tab);
        let TabContent::Chart(workspace) = &*held else {
            panic!("chart");
        };
        let id = workspace.persisted().charts[0].pine_instances[0]
            .enabled_suggestion_id()
            .unwrap()
            .to_owned();
        let config = crate::host::trade_suggestion::execution::Configuration::new(
            "//@version=6\nindicator(\"T\")".into(),
            HashMap::new(),
            degenview_market_core::VenueSymbol::new(DataSource::Binance, symbol),
            Timeframe::MINUTE_1,
        )
        .unwrap();
        (id, config)
    };
    let mut runner = Runner::new(
        store.clone(),
        id,
        "T".into(),
        "USDT".into(),
        0.00000001,
        config,
        permit,
    )
    .unwrap();
    let runner_clock = clock.clone();
    runner.test_set_clock(Arc::new(move || runner_clock.load(Ordering::SeqCst)));
    let instant = Instant::now();
    let publication_time = instant + crate::service::work_queue::JOB_DEADLINE;
    let market = degenview_market_core::VenueSymbol::new(DataSource::Binance, symbol);
    let publisher = ChartPublisher::new(market, Timeframe::MINUTE_1, publication_time);
    assert!(matches!(
        runner.test_feed_mut().read(instant, 140_000, true, false),
        Read::Unavailable(_)
    ));
    for (bars, as_of, close, trigger, live) in [
        (vec![candle(0)], 140_000, 59_999, false, false),
        (
            vec![candle(0), candle(60_000)],
            200_000,
            119_999,
            true,
            true,
        ),
    ] {
        clock.store(as_of, Ordering::SeqCst);
        publisher.publish(
            publication_time,
            &bars,
            0,
            0,
            None,
            Freshness {
                as_of_ms: Some(as_of),
                gap: false,
            },
            true,
        );
        let frame = match runner.test_feed_mut().read(instant, as_of, true, false) {
            Read::Ready(frame) => frame,
            _ => panic!("expected a settled chart frame"),
        };
        let freshness = FeedFreshness {
            as_of_ms: frame.as_of_ms,
            fresh_until_ms: frame.fresh_until_ms,
        };
        let description = {
            let key = runner.run_key().clone();
            crate::host::trade_suggestion::RunDescription {
                key,
                script_name: "T".into(),
                quote_currency: "USDT".into(),
                tick_size: 0.00000001,
                inputs: Default::default(),
            }
        };
        assert!(
            runner
                .test_monitor_mut()
                .start_fresh(
                    store.clone(),
                    description,
                    observations(close, trigger, live),
                    Continuity::Verified,
                    as_of,
                    freshness,
                    None
                )
                .is_ok()
        );
        wait_until("observation did not persist", || {
            runner.test_monitor_mut().poll().is_some_and(|result| {
                result.unwrap();
                true
            })
        });
        assert!(runner.test_feed_mut().finish(&frame, true, as_of));
    }
    let key = lock(&store).suggestion_history(1).unwrap().remove(0).key;
    {
        let mut held = lock(&tab);
        let TabContent::Chart(workspace) = &mut *held else {
            panic!("chart");
        };
        workspace.install_suggestion_runner_for_test(chart, script, runner);
    }
    (tab, store, publisher, clock, key)
}

#[test]
fn workspace_acceptance_rejects_a_candle_settling_while_queued() {
    let (tab, store, publisher, clock, key) = prepared_acceptance("PERMITACCEPTNEWUSDT");
    let held = lock(&store);
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    {
        let mut tab = lock(&tab);
        let TabContent::Chart(workspace) = &mut *tab else {
            panic!("chart");
        };
        workspace
            .start_suggestion_acceptance(key.clone(), 200_000, Some(notify))
            .unwrap();
    }
    clock.store(210_000, Ordering::SeqCst);
    publisher.publish(
        Instant::now() + crate::service::work_queue::JOB_DEADLINE,
        &[candle(0), candle(60_000), candle(120_000)],
        0,
        0,
        None,
        crate::service::chart_series::Freshness {
            as_of_ms: Some(210_000),
            gap: false,
        },
        true,
    );
    drop(held);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart");
    };
    assert_eq!(
        workspace.poll_suggestion_decision(&key).unwrap().unwrap(),
        DecisionOutcome::Unavailable
    );
    assert_eq!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Pending
    );
}

#[test]
fn workspace_acceptance_succeeds_when_settled_feed_is_current() {
    let (tab, store, _publisher, _clock, key) = prepared_acceptance("PERMITACCEPTCURRENTUSDT");
    let held = lock(&store);
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    {
        let mut tab = lock(&tab);
        let TabContent::Chart(workspace) = &mut *tab else {
            panic!("chart");
        };
        workspace
            .start_suggestion_acceptance(key.clone(), 200_000, Some(notify))
            .unwrap();
    }
    drop(held);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart");
    };
    assert_eq!(
        workspace.poll_suggestion_decision(&key).unwrap().unwrap(),
        DecisionOutcome::Accepted { at_ms: 200_000 }
    );
}

fn prepared_paper(
    symbol: &str,
) -> (
    Arc<Mutex<TabContent>>,
    SharedStore,
    crate::service::chart_series::ChartPublisher,
    Arc<AtomicI64>,
    crate::model::trade_suggestion::SignalKey,
    Arc<Mutex<crate::host::paper::PaperHost>>,
    crate::model::paper::PaperOrderRequest,
) {
    use crate::model::paper::{
        PaperAccountSettings, PaperCurrency, PaperInstrument, PaperOrderRequest, PaperOrderSide,
        PaperOrderType, PaperQuote, PaperTimeInForce,
    };
    let (tab, store, publisher, clock, key) = prepared_acceptance(symbol);
    {
        let store = lock(&store);
        let proof = crate::store::trade_suggestion::DecisionEvidence {
            run: key.run.clone(),
            cursor: store.suggestion_cursor(&key.run).unwrap().unwrap(),
            observed_at_ms: 200_000,
            fresh_until_ms: 230_000,
        };
        assert_eq!(
            store
                .decide_suggestion(&key, DecisionCommand::Accept, Some(&proof), 200_000)
                .unwrap(),
            DecisionOutcome::Accepted { at_ms: 200_000 }
        );
    }
    let mut host = crate::host::paper::PaperHost::load(store.clone());
    let account_id = host
        .create_account(
            "Test",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    let instrument = PaperInstrument::chart(symbol, symbol, DataSource::Binance);
    host.process_quote(PaperQuote {
        instrument_key: instrument.key.clone(),
        bid: Some(109.0),
        ask: Some(110.0),
        last: Some(110.0),
        timestamp: crate::clock::now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let request = PaperOrderRequest {
        account_id,
        instrument,
        side: PaperOrderSide::Buy,
        kind: PaperOrderType::Limit,
        quantity: 1.0,
        limit_price: Some(100.0),
        stop_price: None,
        time_in_force: PaperTimeInForce::GoodTilCanceled,
        take_profit: Some(120.0),
        stop_loss: Some(90.0),
    };
    (
        tab,
        store,
        publisher,
        clock,
        key,
        Arc::new(Mutex::new(host)),
        request,
    )
}

#[test]
fn workspace_submits_a_paper_order_from_the_current_feed() {
    let (tab, store, _publisher, _clock, key, host, request) =
        prepared_paper("PERMITPAPERCURRENTUSDT");
    let held = lock(&host);
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    {
        let mut tab = lock(&tab);
        let TabContent::Chart(workspace) = &mut *tab else {
            panic!("chart");
        };
        workspace
            .start_suggestion_paper(
                host.clone(),
                key.clone(),
                request,
                None,
                200_000,
                Some(notify),
            )
            .unwrap();
    }
    drop(held);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart");
    };
    let result = workspace.poll_suggestion_paper(&key).unwrap().unwrap();
    assert!(
        matches!(
            result,
            crate::store::trade_suggestion::PaperCommit::Linked(_)
        ),
        "{result:?}"
    );
    assert!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_some()
    );
}

#[test]
fn edited_queued_suggestion_ticket_cannot_commit() {
    use crate::host::broker::{BrokerHost, store_journal, test_support};
    use crate::host::trading::TradingHub;
    use degenview_brokers::{Env, MemorySecretStore};
    let (tab, store, _publisher, _clock, key, host, _) = prepared_paper("PERMITPAPEREDITUSDT");
    let brokers = BrokerHost::new(
        Arc::new(MemorySecretStore::new()),
        Arc::new(store_journal(store.clone())),
        Some(store.clone()),
        Env::default(),
        test_support::runtime,
    );
    let hub = TradingHub::new(brokers, host.clone(), Some(store.clone()));
    let entry = lock(&store).suggestion(&key).unwrap().unwrap();
    let mut held_tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *held_tab else {
        panic!("chart")
    };
    workspace.set_trading_hub(&hub);
    workspace
        .stage_suggestion_ticket(&entry, &lock(&host), 200_000)
        .unwrap();
    workspace.set_suggestion_ticket_size_for_test("1");
    let review = workspace
        .review_suggestion_ticket(&entry, &lock(&host), 200_000)
        .unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    let held_store = lock(&store);
    workspace
        .submit_suggestion_ticket(&entry, &review, &host, 200_000, Some(notify))
        .unwrap();
    workspace.set_suggestion_ticket_size_for_test("2");
    workspace.revoke_changed_suggestion_ticket();
    // Returning to the reviewed value on a later frame cannot restore the old review.
    workspace.set_suggestion_ticket_size_for_test("1");
    drop(held_tab);
    drop(held_store);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart")
    };
    assert!(matches!(
        workspace.poll_suggestion_paper(&key).unwrap(),
        Err(crate::host::paper::linked::LinkedSubmissionError::Monitor(
            MonitorError::Obsolete
        ))
    ));
    assert!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_none()
    );
    assert!(lock(&host).snapshot().orders.is_empty());
}

#[test]
fn workspace_stages_only_an_eligible_suggestion_on_enabled_paper() {
    use crate::host::broker::{BrokerHost, store_journal, test_support};
    use crate::host::trading::TradingHub;
    use crate::model::broker::venue::TradingVenue;
    use degenview_brokers::{Env, MemorySecretStore};
    let (tab, store, _publisher, _clock, key, host, _) = prepared_paper("PERMITPAPERSTAGEUSDT");
    let brokers = BrokerHost::new(
        Arc::new(MemorySecretStore::new()),
        Arc::new(store_journal(store.clone())),
        Some(store.clone()),
        Env::default(),
        test_support::runtime,
    );
    let hub = TradingHub::new(brokers, host.clone(), Some(store.clone()));
    assert!(hub.is_enabled(TradingVenue::Paper));
    let entry = lock(&store).suggestion(&key).unwrap().unwrap();
    let mut held_tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *held_tab else {
        panic!("chart");
    };
    workspace.set_trading_hub(&hub);
    assert_eq!(workspace.trade_panel_visibility_for_test(), (false, false));
    assert!(
        workspace
            .open_accepted_suggestion_ticket(&entry, &lock(&host), 200_000)
            .is_ok()
    );
    assert_eq!(workspace.trade_panel_visibility_for_test(), (true, true));
    let draft = workspace.suggestion_ticket_draft_for_test().unwrap();
    assert_eq!(draft.price_text, entry.terms.prices.entry.to_string());
    assert_eq!(
        draft.stop_loss_text,
        entry.terms.prices.stop_loss.to_string()
    );
    assert_eq!(
        draft.take_profit_text,
        entry.terms.prices.take_profit.to_string()
    );
    assert!(draft.bracket);
    assert!(draft.size_text.is_empty());
    let mut expired = entry.clone();
    expired.window.interrupt(200_001);
    assert!(
        workspace
            .stage_suggestion_ticket(&expired, &lock(&host), 200_001)
            .is_err()
    );
    assert!(
        workspace
            .stage_historical_suggestion_ticket(&expired, &lock(&host))
            .is_ok()
    );
    assert_eq!(workspace.trade_panel_visibility_for_test(), (true, true));
    let historical = workspace.historical_draft_for_test().unwrap();
    assert_eq!(historical.price_text, entry.terms.prices.entry.to_string());
    assert_eq!(
        historical.stop_loss_text,
        entry.terms.prices.stop_loss.to_string()
    );
    assert_eq!(
        historical.take_profit_text,
        entry.terms.prices.take_profit.to_string()
    );
    assert!(historical.size_text.is_empty());
    workspace
        .open_accepted_suggestion_ticket(&entry, &lock(&host), 200_000)
        .unwrap();
    workspace.set_suggestion_ticket_size_for_test("1");
    let review = workspace
        .review_suggestion_ticket(&entry, &lock(&host), 200_000)
        .unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    let held_store = lock(&store);
    workspace
        .submit_suggestion_ticket(&entry, &review, &host, 200_000, Some(notify))
        .unwrap();
    drop(held_tab);
    drop(held_store);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart");
    };
    assert!(matches!(
        workspace.poll_suggestion_paper(&key).unwrap().unwrap(),
        crate::store::trade_suggestion::PaperCommit::Linked(_)
    ));
    assert!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_some()
    );
}

#[test]
fn workspace_rejects_a_paper_order_when_a_candle_settles_while_queued() {
    let (tab, store, publisher, clock, key, host, request) = prepared_paper("PERMITPAPERNEWUSDT");
    let held = lock(&host);
    let (sender, receiver) = std::sync::mpsc::channel();
    let notify = crate::service::notify::Notify::new(move || {
        let _ = sender.send(());
    });
    {
        let mut tab = lock(&tab);
        let TabContent::Chart(workspace) = &mut *tab else {
            panic!("chart");
        };
        workspace
            .start_suggestion_paper(
                host.clone(),
                key.clone(),
                request,
                None,
                200_000,
                Some(notify),
            )
            .unwrap();
    }
    clock.store(210_000, Ordering::SeqCst);
    publisher.publish(
        Instant::now() + crate::service::work_queue::JOB_DEADLINE,
        &[candle(0), candle(60_000), candle(120_000)],
        0,
        0,
        None,
        crate::service::chart_series::Freshness {
            as_of_ms: Some(210_000),
            gap: false,
        },
        true,
    );
    drop(held);
    receiver
        .recv_timeout(crate::service::work_queue::JOB_DEADLINE)
        .unwrap();
    let mut tab = lock(&tab);
    let TabContent::Chart(workspace) = &mut *tab else {
        panic!("chart");
    };
    assert!(matches!(
        workspace.poll_suggestion_paper(&key).unwrap(),
        Err(crate::host::paper::linked::LinkedSubmissionError::Monitor(
            MonitorError::Obsolete
        ))
    ));
    assert!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_none()
    );
    assert!(lock(&host).snapshot().orders.is_empty());
}

#[test]
fn actual_workspace_permit_holds_the_tab_and_rejects_hidden_or_edited_runs() {
    let (tab, permit, _, chart, script) = fixture();
    let mut transaction = |acquire: &mut dyn FnMut() -> Result<(), MonitorError>| {
        acquire()?;
        assert!(matches!(
            tab.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        assert!(matches!(
            permit.windows.try_hold_visible(21),
            Err(VisibleTabError::Busy)
        ));
        Ok(())
    };
    assert!(
        permit
            .with_permit(CommitPurpose::Observation, &mut transaction)
            .is_ok()
    );
    let held = lock(&tab);
    assert!(matches!(
        permit.with_permit(CommitPurpose::Observation, &mut |acquire| acquire()),
        Err(MonitorError::WorkspaceBusy)
    ));
    drop(held);
    permit.windows.select_tab(22);
    assert!(matches!(
        permit.with_permit(CommitPurpose::Observation, &mut |acquire| acquire()),
        Err(MonitorError::Obsolete)
    ));
    permit.windows.select_tab(21);
    let mut held = lock(&tab);
    let TabContent::Chart(workspace) = &mut *held else {
        panic!("chart");
    };
    workspace
        .set_suggestions_enabled(chart, script, false)
        .unwrap();
    drop(held);
    assert!(matches!(
        permit.with_permit(CommitPurpose::Observation, &mut |acquire| acquire()),
        Err(MonitorError::Obsolete)
    ));
}

#[test]
fn a_real_workspace_edit_revokes_a_queued_ledger_batch() {
    let (tab, permit, store, chart, script) = fixture();
    let now = crate::clock::now_ms();
    let description = {
        let held = lock(&tab);
        let TabContent::Chart(workspace) = &*held else {
            panic!("chart");
        };
        let id = workspace.persisted().charts[0].pine_instances[0]
            .enabled_suggestion_id()
            .unwrap()
            .to_owned();
        let config = crate::host::trade_suggestion::execution::Configuration::new(
            "//@version=6\nindicator(\"T\")".into(),
            HashMap::new(),
            degenview_market_core::VenueSymbol::new(DataSource::Binance, "PERMITTESTUSDT"),
            Timeframe::MINUTE_1,
        )
        .unwrap();
        config
            .describe(id, "T".into(), "USDT".into(), 0.00000001)
            .unwrap()
    };
    let mut monitor = Monitor::default();
    monitor.set_commit_permit(permit);
    assert!(
        monitor
            .start(
                store.clone(),
                description.clone(),
                observations(now - 120_000, false, false),
                Continuity::Verified,
                now,
                None
            )
            .is_ok()
    );
    wait_until("baseline did not finish", || {
        monitor.poll().is_some_and(|result| {
            result.unwrap();
            true
        })
    });
    let guard = lock(&store);
    assert!(
        monitor
            .start(
                store.clone(),
                description.clone(),
                observations(now - 60_000, true, true),
                Continuity::Verified,
                now,
                None
            )
            .is_ok()
    );
    {
        let mut held = lock(&tab);
        let TabContent::Chart(workspace) = &mut *held else {
            panic!("chart");
        };
        workspace
            .edit_script(
                chart,
                &ScriptCommand::Change(
                    script,
                    ScriptChange {
                        inputs: Some(HashMap::from([("length".into(), InputValue::Int(7))])),
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
    }
    drop(guard);
    wait_until("stale batch did not finish", || {
        monitor.poll().is_some_and(|result| {
            assert!(matches!(result, Err(MonitorError::Obsolete)));
            true
        })
    });
    assert!(lock(&store).suggestion_history(10).unwrap().is_empty());
    assert_eq!(
        lock(&store)
            .suggestion_cursor(&description.key)
            .unwrap()
            .unwrap()
            .close_ms,
        now - 120_000
    );
}

#[test]
fn a_real_workspace_edit_revokes_a_queued_acceptance() {
    let (tab, permit, store, chart, script) = fixture();
    let now = crate::clock::now_ms();
    let description = {
        let held = lock(&tab);
        let TabContent::Chart(workspace) = &*held else {
            panic!("chart");
        };
        let id = workspace.persisted().charts[0].pine_instances[0]
            .enabled_suggestion_id()
            .unwrap()
            .to_owned();
        let config = crate::host::trade_suggestion::execution::Configuration::new(
            "//@version=6\nindicator(\"T\")".into(),
            HashMap::new(),
            degenview_market_core::VenueSymbol::new(DataSource::Binance, "PERMITTESTUSDT"),
            Timeframe::MINUTE_1,
        )
        .unwrap();
        config
            .describe(id, "T".into(), "USDT".into(), 0.00000001)
            .unwrap()
    };
    let freshness = FeedFreshness {
        as_of_ms: now,
        fresh_until_ms: now + 120_000,
    };
    let mut monitor = Monitor::default();
    monitor.set_commit_permit(permit);
    for (close, trigger, live) in [(now - 120_000, false, false), (now - 60_000, true, true)] {
        assert!(
            monitor
                .start_fresh(
                    store.clone(),
                    description.clone(),
                    observations(close, trigger, live),
                    Continuity::Verified,
                    now,
                    freshness,
                    None
                )
                .is_ok()
        );
        wait_until("observation did not finish", || {
            monitor.poll().is_some_and(|result| {
                result.unwrap();
                true
            })
        });
    }
    let guard = lock(&store);
    let key = guard.suggestion_history(1).unwrap().remove(0).key;
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    {
        let mut held = lock(&tab);
        let TabContent::Chart(workspace) = &mut *held else {
            panic!("chart");
        };
        workspace
            .edit_script(
                chart,
                &ScriptCommand::Change(
                    script,
                    ScriptChange {
                        inputs: Some(HashMap::from([("length".into(), InputValue::Int(7))])),
                        ..Default::default()
                    },
                ),
            )
            .unwrap();
    }
    drop(guard);
    wait_until("stale acceptance did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert_eq!(result.unwrap(), DecisionOutcome::Unavailable);
            true
        })
    });
    assert_eq!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Pending
    );
}
