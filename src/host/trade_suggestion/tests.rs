use super::*;
use crate::model::trade_suggestion::{Decision, ExpiryReason};
use degenview_pine::suggestion::BarObservations;

struct TestCommitPermit {
    current: Mutex<bool>,
}

impl CommitPermit for TestCommitPermit {
    fn with_permit(
        &self,
        _purpose: CommitPurpose,
        transaction: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError>,
    ) -> Result<(), MonitorError> {
        let mut held = None;
        let mut acquire = || {
            let guard = match self.current.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    return Err(MonitorError::WorkspaceBusy);
                }
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            };
            if !*guard {
                return Err(MonitorError::Obsolete);
            }
            held = Some(guard);
            Ok(())
        };
        let result = transaction(&mut acquire);
        drop(acquire);
        drop(held);
        result
    }
}

fn guarded_decision_fixture() -> (SharedStore, Monitor, Arc<TestCommitPermit>, SignalKey, i64) {
    let now = 120_001;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let (key, cursor) = {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(60_000, false, true, false)], true),
            Continuity::Verified,
            60_001,
        )
        .unwrap();
        apply(
            &guard,
            &description(),
            &batch(vec![bar(120_000, true, true, true)], false),
            Continuity::Verified,
            now,
        )
        .unwrap();
        (
            guard.suggestion_history(1).unwrap().remove(0).key,
            guard
                .suggestion_cursor(&description().key)
                .unwrap()
                .unwrap(),
        )
    };
    let permit = Arc::new(TestCommitPermit {
        current: Mutex::new(true),
    });
    let mut monitor = Monitor {
        clock: Arc::new(move || now),
        ..Default::default()
    };
    monitor.evidence = Some(DecisionEvidence {
        run: description().key,
        cursor,
        observed_at_ms: now,
        fresh_until_ms: now + 120_000,
    });
    monitor.set_commit_permit(permit.clone());
    (store, monitor, permit, key, now)
}

#[test]
fn acceptance_request_can_wait_for_a_fresh_in_flight_observation() {
    let (store, mut monitor, _permit, key, now) = guarded_decision_fixture();
    monitor.current_run = Some(key.run.clone());
    let held = lock(&store);
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                batch(vec![bar(180_000, true, true, true)], false),
                Continuity::Verified,
                now + 60_000,
                FeedFreshness {
                    as_of_ms: now + 60_000,
                    fresh_until_ms: now + 180_000
                },
                None,
            )
            .is_ok()
    );
    assert!(monitor.acceptance_request_available(now + 60_000));
    assert!(!monitor.acceptance_available(now + 60_000));
    assert!(
        monitor
            .start_decision(store.clone(), key, DecisionCommand::Accept, None)
            .is_err()
    );
    monitor.pause();
    assert!(!monitor.acceptance_request_available(now + 60_000));
    drop(held);
}

fn paper_fixture() -> (
    SharedStore,
    Monitor,
    Arc<Mutex<PaperHost>>,
    SignalKey,
    PaperOrderRequest,
) {
    use crate::model::paper::{
        PaperAccountSettings, PaperCurrency, PaperInstrument, PaperOrderSide, PaperOrderType,
        PaperQuote, PaperTimeInForce,
    };
    use degenview_market_core::DataSource;
    let now = crate::clock::now_ms();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut host = PaperHost::load(store.clone());
    let account = host
        .create_account(
            "Test",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    let (key, proof) = {
        let store = lock(&store);
        apply(
            &store,
            &description(),
            &batch(vec![bar(now - 60_001, false, true, false)], true),
            Continuity::Verified,
            now - 60_000,
        )
        .unwrap();
        apply(
            &store,
            &description(),
            &batch(vec![bar(now - 1, true, true, true)], false),
            Continuity::Verified,
            now,
        )
        .unwrap();
        let key = store.suggestion_history(1).unwrap().remove(0).key;
        let proof = DecisionEvidence {
            run: key.run.clone(),
            cursor: store.suggestion_cursor(&key.run).unwrap().unwrap(),
            observed_at_ms: now,
            fresh_until_ms: now + 60_000,
        };
        assert_eq!(
            store
                .decide_suggestion(&key, DecisionCommand::Accept, Some(&proof), now)
                .unwrap(),
            DecisionOutcome::Accepted { at_ms: now }
        );
        (key, proof)
    };
    let instrument = PaperInstrument::chart("BTCUSDT", "BTCUSDT", DataSource::Binance);
    host.process_quote(PaperQuote {
        instrument_key: instrument.key.clone(),
        bid: Some(109.0),
        ask: Some(110.0),
        last: Some(110.0),
        timestamp: now,
        is_market_open: true,
    })
    .unwrap();
    let request = PaperOrderRequest {
        account_id: account,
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
    let mut monitor = Monitor::default();
    monitor.evidence = Some(proof);
    monitor.set_commit_permit(Arc::new(UnrestrictedTestPermit));
    (store, monitor, Arc::new(Mutex::new(host)), key, request)
}

#[test]
fn monitor_submits_an_accepted_suggestion_on_the_worker() {
    let (store, mut monitor, host, key, request) = paper_fixture();
    assert!(
        monitor
            .start_paper(host.clone(), key.clone(), request, None, None)
            .is_ok()
    );
    work_queue::wait_until("linked submission did not finish", || {
        monitor.poll_paper().is_some_and(|result| {
            assert!(matches!(result.unwrap(), PaperCommit::Linked(_)));
            true
        })
    });
    assert_eq!(lock(&host).snapshot().orders.len(), 3);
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
fn pausing_a_queued_paper_submission_revokes_its_evidence() {
    let (store, mut monitor, host, key, request) = paper_fixture();
    let held = lock(&host);
    assert!(
        monitor
            .start_paper(host.clone(), key.clone(), request, None, None)
            .is_ok()
    );
    monitor.pause();
    drop(held);
    work_queue::wait_until("revoked submission did not finish", || {
        monitor.poll_paper().is_some_and(|result| {
            assert!(matches!(
                result,
                Err(LinkedSubmissionError::Monitor(MonitorError::Obsolete))
            ));
            true
        })
    });
    assert!(lock(&host).snapshot().orders.is_empty());
    assert!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_none()
    );
}

#[test]
fn acceptance_requires_the_current_workspace_but_dismissal_remains_available() {
    let (store, mut monitor, permit, key, _) = guarded_decision_fixture();
    *lock(&permit.current) = false;
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("stale acceptance did not answer", || {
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
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Dismiss, None)
            .is_ok()
    );
    work_queue::wait_until("offline dismissal did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert!(matches!(result.unwrap(), DecisionOutcome::Dismissed { .. }));
            true
        })
    });
}

#[test]
fn acceptance_without_a_workspace_permit_fails_closed() {
    let (store, mut monitor, _, key, now) = guarded_decision_fixture();
    monitor.commit_permit = None;
    assert!(!monitor.acceptance_available(now));
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("unguarded acceptance did not answer", || {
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

#[test]
fn a_busy_acceptance_can_retry_and_a_repeated_acceptance_remains_idempotent() {
    let (store, mut monitor, permit, key, now) = guarded_decision_fixture();
    let held = lock(&permit.current);
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("busy acceptance did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert!(matches!(result, Err(MonitorError::WorkspaceBusy)));
            true
        })
    });
    drop(held);
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("retried acceptance did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert_eq!(result.unwrap(), DecisionOutcome::Accepted { at_ms: now });
            true
        })
    });
    *lock(&permit.current) = false;
    assert!(
        monitor
            .start_decision(store.clone(), key, DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("repeated acceptance did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert_eq!(result.unwrap(), DecisionOutcome::Accepted { at_ms: now });
            true
        })
    });
}

#[test]
fn a_due_deadline_is_persisted_even_when_the_workspace_is_busy() {
    let (store, mut monitor, permit, key, _) = guarded_decision_fixture();
    let deadline = lock(&store)
        .suggestion(&key)
        .unwrap()
        .unwrap()
        .window
        .deadline_ms
        .unwrap();
    monitor.clock = Arc::new(move || deadline);
    let held = lock(&permit.current);
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("deadline decision did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert_eq!(result.unwrap(), DecisionOutcome::Expired);
            true
        })
    });
    drop(held);
    assert_eq!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .unwrap()
            .at_ms,
        deadline
    );
}

#[test]
fn a_workspace_edit_revokes_a_batch_waiting_for_the_ledger() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(60_000, false, true, false)], true),
            Continuity::Verified,
            60_001,
        )
        .unwrap();
    }
    let permit = Arc::new(TestCommitPermit {
        current: Mutex::new(true),
    });
    let mut monitor = Monitor {
        clock: Arc::new(|| 0),
        current_run: Some(description().key),
        ..Default::default()
    };
    monitor.set_commit_permit(permit.clone());
    let store_guard = lock(&store);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                batch(vec![bar(120_000, true, true, true)], false),
                Continuity::Verified,
                120_001,
                None
            )
            .is_ok()
    );
    *lock(&permit.current) = false;
    drop(store_guard);
    work_queue::wait_until("edited run did not finish", || {
        monitor.poll().is_some_and(|result| {
            assert!(matches!(result, Err(MonitorError::Obsolete)));
            true
        })
    });
    let guard = lock(&store);
    assert!(guard.suggestion_history(10).unwrap().is_empty());
    assert_eq!(
        guard
            .suggestion_cursor(&description().key)
            .unwrap()
            .unwrap()
            .close_ms,
        60_000
    );
}

#[test]
fn a_busy_workspace_retries_without_losing_the_live_baseline() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(60_000, false, true, false)], true),
            Continuity::Verified,
            60_001,
        )
        .unwrap();
    }
    let permit = Arc::new(TestCommitPermit {
        current: Mutex::new(true),
    });
    let mut monitor = Monitor {
        clock: Arc::new(|| 0),
        current_run: Some(description().key),
        ..Default::default()
    };
    monitor.set_commit_permit(permit.clone());
    let workspace_guard = lock(&permit.current);
    let live = batch(vec![bar(120_000, true, true, true)], false);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                live.clone(),
                Continuity::Verified,
                120_001,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("busy workspace did not answer", || {
        monitor.poll().is_some_and(|result| {
            assert!(matches!(result, Err(MonitorError::WorkspaceBusy)));
            true
        })
    });
    drop(workspace_guard);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                120_001,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("retried batch did not finish", || {
        monitor.poll().is_some_and(|result| {
            assert_eq!(result.unwrap().created, 1);
            true
        })
    });
    assert_eq!(lock(&store).suggestion_history(10).unwrap().len(), 1);
}

fn description() -> RunDescription {
    RunDescription {
        key: RunKey {
            instance_id: "chart-1-script-1".into(),
            revision: "revision-1".into(),
            listing: degenview_market_core::InstrumentId::new(
                degenview_market_core::DataSource::Binance,
                "BTCUSDT",
            )
            .key(),
            timeframe: "1m".into(),
            session: "regular".into(),
        },
        script_name: "Example".into(),
        quote_currency: "USDT".into(),
        tick_size: 0.01,
        inputs: BTreeMap::new(),
    }
}

fn bar(close_ms: i64, trigger: bool, valid: bool, eligible_live: bool) -> BarObservations {
    BarObservations {
        open_ms: close_ms - 60_000,
        close_ms,
        realtime: eligible_live,
        eligible_live,
        rules: vec![Observation {
            id: "long".into(),
            side: "long".into(),
            trigger: Some(trigger),
            valid: Some(valid),
            entry_type: "limit".into(),
            entry: Some(100.0),
            stop_loss: Some(90.0),
            take_profit: Some(120.0),
            ttl_minutes: Some(30),
            max_bars: Some(3),
            reason: "cross".into(),
        }],
    }
}

fn batch(bars: Vec<BarObservations>, rebuilt: bool) -> Batch {
    Batch {
        bars,
        rebuilt,
        overflowed: false,
    }
}

#[test]
fn historical_scan_reconstructs_windows_across_batches_without_touching_ledger() {
    let store = Store::open_in_memory().unwrap();
    let mut scan = scan::Scan::new(description(), 120_000);
    scan.push(&batch(vec![bar(60_000, false, true, false)], true))
        .unwrap();
    scan.push(&batch(vec![bar(120_000, true, true, false)], false))
        .unwrap();
    scan.push(&batch(vec![bar(180_000, true, false, false)], false))
        .unwrap();
    let (results, rejected) = scan.finish();
    assert!(rejected.is_empty());
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].key.close_ms, 120_000);
    assert_eq!(results[0].terms.prices.stop_loss, 90.0);
    assert_eq!(results[0].terms.prices.take_profit, 120.0);
    assert_eq!(
        results[0].window.expiry.unwrap().reason,
        ExpiryReason::ConditionFailed
    );
    assert!(store.suggestion_history(10).unwrap().is_empty());
}

#[test]
fn historical_scan_uses_warmup_and_rejects_incomplete_batches() {
    let mut scan = scan::Scan::new(description(), 180_000);
    scan.push(&batch(
        vec![
            bar(60_000, false, true, false),
            bar(120_000, true, true, false),
        ],
        true,
    ))
    .unwrap();
    let overflow = Batch {
        bars: vec![],
        rebuilt: false,
        overflowed: true,
    };
    assert_eq!(
        scan.push(&overflow),
        Err(scan::ScanError::IncompleteObservations)
    );
    assert_eq!(
        scan.push(&batch(vec![bar(120_000, true, true, false)], false)),
        Err(scan::ScanError::InvalidObservations)
    );
    scan.push(&batch(
        vec![
            bar(180_000, false, true, false),
            bar(240_000, true, true, false),
        ],
        false,
    ))
    .unwrap();
    let (results, _) = scan.finish();
    assert!(
        results.is_empty(),
        "the warm-up signal's open window consumes the later edge"
    );
}

#[test]
fn warmup_seeds_then_live_closes_create_and_expire_in_one_transaction() {
    let store = Store::open_in_memory().unwrap();
    let run = description();
    let initial = batch(vec![bar(60_000, false, true, false)], true);
    let warmed = apply(&store, &run, &initial, Continuity::Verified, 60_001).unwrap();
    assert_eq!(warmed.created, 0);
    assert!(warmed.published.is_empty());
    let closes = batch(
        vec![
            bar(120_000, true, true, true),
            bar(180_000, true, false, true),
        ],
        false,
    );
    let applied = apply(&store, &run, &closes, Continuity::Verified, 180_001).unwrap();
    assert_eq!(applied.created, 1);
    assert_eq!(applied.published.len(), 1);
    assert_eq!(applied.published[0].key.close_ms, 120_000);
    let duplicate = apply(&store, &run, &closes, Continuity::Verified, 180_001).unwrap();
    assert_eq!(duplicate.created, 0);
    assert!(duplicate.published.is_empty());
    let history = store.suggestion_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].window.decision, Decision::Pending);
    assert_eq!(
        history[0].window.expiry.unwrap().reason,
        ExpiryReason::ConditionFailed
    );
    assert_eq!(
        store.suggestion_cursor(&run.key).unwrap().unwrap().close_ms,
        180_000
    );
}

#[test]
fn simultaneous_rules_track_edges_and_windows_independently() {
    let store = Store::open_in_memory().unwrap();
    let run = description();
    let both = |close_ms, long, short, short_valid, live| {
        let mut bar = bar(close_ms, long, true, live);
        let mut second = bar.rules[0].clone();
        second.id = "short".into();
        second.side = "short".into();
        second.trigger = Some(short);
        second.valid = Some(short_valid);
        second.stop_loss = Some(110.0);
        second.take_profit = Some(80.0);
        bar.rules.push(second);
        bar
    };
    apply(
        &store,
        &run,
        &batch(vec![both(60_000, false, false, true, false)], true),
        Continuity::Verified,
        60_001,
    )
    .unwrap();
    let closes = batch(
        vec![
            both(120_000, true, true, true, true),
            both(180_000, true, true, false, true),
        ],
        false,
    );
    assert_eq!(
        apply(&store, &run, &closes, Continuity::Verified, 180_001)
            .unwrap()
            .created,
        2
    );
    let history = store.suggestion_history(10).unwrap();
    assert_eq!(history.len(), 2);
    assert!(
        history
            .iter()
            .find(|row| row.key.rule_id == "long")
            .unwrap()
            .window
            .expiry
            .is_none()
    );
    assert_eq!(
        history
            .iter()
            .find(|row| row.key.rule_id == "short")
            .unwrap()
            .window
            .expiry
            .unwrap()
            .reason,
        ExpiryReason::ConditionFailed
    );
}

#[test]
fn interruption_closes_window_and_requires_a_new_live_edge() {
    let store = Store::open_in_memory().unwrap();
    let run = description();
    apply(
        &store,
        &run,
        &batch(vec![bar(60_000, false, true, false)], true),
        Continuity::Verified,
        60_001,
    )
    .unwrap();
    apply(
        &store,
        &run,
        &batch(vec![bar(120_000, true, true, true)], false),
        Continuity::Verified,
        120_001,
    )
    .unwrap();
    let gap = batch(
        vec![
            bar(180_000, false, true, true),
            bar(240_000, true, true, true),
        ],
        false,
    );
    let result = apply(
        &store,
        &run,
        &gap,
        Continuity::Interrupted { at_ms: 150_000 },
        240_001,
    )
    .unwrap();
    assert!(result.interrupted);
    assert_eq!(result.created, 0);
    let history = store.suggestion_history(10).unwrap();
    assert_eq!(
        history[0].window.expiry.unwrap().reason,
        ExpiryReason::MonitoringInterrupted
    );
    let next = batch(
        vec![
            bar(300_000, true, true, true),
            bar(360_000, false, true, true),
            bar(420_000, true, true, true),
        ],
        false,
    );
    assert_eq!(
        apply(&store, &run, &next, Continuity::Verified, 420_001)
            .unwrap()
            .created,
        1
    );
    assert_eq!(store.suggestion_history(10).unwrap().len(), 2);
}

#[test]
fn off_increment_signal_is_rejected_without_rounding_or_retriggering() {
    let store = Store::open_in_memory().unwrap();
    let mut run = description();
    run.tick_size = 0.5;
    apply(
        &store,
        &run,
        &batch(vec![bar(60_000, false, true, false)], true),
        Continuity::Verified,
        60_001,
    )
    .unwrap();
    let mut candidate = bar(120_000, true, true, true);
    candidate.rules[0].entry = Some(100.1);
    let result = apply(
        &store,
        &run,
        &batch(vec![candidate], false),
        Continuity::Verified,
        120_001,
    )
    .unwrap();
    assert_eq!(result.rejected[0].reason, Rejection::OffIncrement);
    assert_eq!(result.rejected[0].observation.entry, Some(100.1));
    assert!(store.suggestion_history(10).unwrap().is_empty());
    assert_eq!(
        apply(
            &store,
            &run,
            &batch(vec![bar(180_000, true, true, true)], false),
            Continuity::Verified,
            180_001
        )
        .unwrap()
        .created,
        0
    );
}

#[test]
fn failure_to_persist_cursor_rolls_back_the_signal() {
    let store = Store::open_in_memory().unwrap();
    let run = description();
    apply(
        &store,
        &run,
        &batch(vec![bar(60_000, false, true, false)], true),
        Continuity::Verified,
        60_001,
    )
    .unwrap();
    store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_cursor BEFORE UPDATE ON suggestion_cursor BEGIN SELECT RAISE(ABORT, 'write failed'); END;").unwrap();
    assert!(
        apply(
            &store,
            &run,
            &batch(vec![bar(120_000, true, true, true)], false),
            Continuity::Verified,
            120_001
        )
        .is_err()
    );
    assert!(store.suggestion_history(10).unwrap().is_empty());
    assert_eq!(
        store.suggestion_cursor(&run.key).unwrap().unwrap().close_ms,
        60_000
    );
}

#[test]
fn late_confirmed_invalidation_precedes_an_already_recorded_timeout() {
    let store = Store::open_in_memory().unwrap();
    let run = description();
    apply(
        &store,
        &run,
        &batch(vec![bar(60_000, false, true, false)], true),
        Continuity::Verified,
        60_001,
    )
    .unwrap();
    let mut fired = bar(120_000, true, true, true);
    fired.rules[0].ttl_minutes = Some(1);
    apply(
        &store,
        &run,
        &batch(vec![fired], false),
        Continuity::Verified,
        120_001,
    )
    .unwrap();
    let key = store.suggestion_history(1).unwrap().remove(0).key;
    assert_eq!(store.expire_due_suggestions(200_000, 128).unwrap(), 1);
    apply(
        &store,
        &run,
        &batch(vec![bar(150_000, true, false, true)], false),
        Continuity::Verified,
        200_000,
    )
    .unwrap();
    let expired = store
        .suggestion(&key)
        .unwrap()
        .unwrap()
        .window
        .expiry
        .unwrap();
    assert_eq!(expired.reason, ExpiryReason::ConditionFailed);
    assert_eq!(expired.at_ms, 150_000);
}

#[test]
fn pine_output_reaches_the_ledger_on_the_background_worker() {
    use degenview_market_core::Kline;
    use degenview_pine::Limits;
    use degenview_pine::compiler::{NoLibraries, program::SymbolInfo};
    use degenview_pine::runtime::execution::ExecutionController;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    let source = "//@version=6\nindicator(\"T\")\n\
        degenview.suggest(\"long\", \"long\", close > 100, true, \"limit\", close, close - 1, close + 2)";
    let mut pine = ExecutionController::new(
        source,
        HashMap::new(),
        SymbolInfo::default(),
        None,
        Limits::default(),
        &NoLibraries,
        None,
        None,
    )
    .unwrap()
    .with_suggestions()
    .unwrap();
    let candle = |open_time: i64, close: f64| Kline {
        open_time,
        close_time: open_time + 60_000,
        open: close,
        high: close,
        low: close,
        close,
        volume: 1.0,
    };
    let bars = vec![candle(0, 90.0)];
    let warmup = pine
        .update_suggestions(&bars, 60_000, Some(60_000), false)
        .unwrap()
        .batch;
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut monitor = Monitor {
        clock: Arc::new(|| 0),
        ..Default::default()
    };
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                warmup,
                Continuity::Verified,
                60_000,
                None
            )
            .is_ok()
    );
    let waiting = batch(vec![bar(120_000, true, true, true)], false);
    let returned = monitor
        .start(
            store.clone(),
            description(),
            waiting,
            Continuity::Verified,
            120_000,
            None,
        )
        .err()
        .unwrap();
    assert_eq!(returned.bars[0].close_ms, 120_000);
    work_queue::wait_until("warmup was not saved", || {
        monitor.poll().is_some_and(|result| {
            result.unwrap();
            true
        })
    });
    let bars = vec![candle(0, 90.0), candle(60_000, 110.0)];
    let live = pine
        .update_suggestions(&bars, 120_000, Some(120_000), false)
        .unwrap()
        .batch;
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                120_000,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("signal was not saved", || {
        monitor.poll().is_some_and(|result| {
            assert_eq!(result.unwrap().created, 1);
            true
        })
    });
    let history = lock(&store).suggestion_history(10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].terms.prices.entry, 110.0);
}

#[test]
fn a_fresh_live_run_can_accept_on_the_decision_worker() {
    use std::sync::{Arc, Mutex};
    let now = crate::clock::now_ms();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut monitor = Monitor::default();
    monitor.set_commit_permit(Arc::new(UnrestrictedTestPermit));
    let freshness = FeedFreshness {
        as_of_ms: now,
        fresh_until_ms: now + 120_000,
    };
    let warmup = batch(vec![bar(now - 120_000, false, true, false)], true);
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                warmup,
                Continuity::Verified,
                now,
                freshness,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("warmup was not saved", || {
        monitor.poll().is_some_and(|answer| {
            answer.unwrap();
            true
        })
    });
    assert!(monitor.evidence.is_none());
    let live = batch(vec![bar(now - 60_000, true, true, true)], false);
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                now,
                freshness,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("signal was not saved", || {
        monitor.poll().is_some_and(|answer| {
            answer.unwrap();
            true
        })
    });
    assert!(monitor.acceptance_available(now));
    assert!(!monitor.acceptance_available(freshness.fresh_until_ms));
    let key = lock(&store).suggestion_history(1).unwrap().remove(0).key;
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("decision was not saved", || {
        monitor.poll_decision().is_some_and(|answer| {
            assert!(matches!(answer.unwrap(), DecisionOutcome::Accepted { .. }));
            true
        })
    });
    assert!(matches!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Accepted { .. }
    ));
}

#[test]
fn pausing_before_a_queued_decision_revokes_its_freshness() {
    use std::sync::{Arc, Mutex};
    let now = crate::clock::now_ms();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(now - 120_000, false, true, false)], true),
            Continuity::Verified,
            now,
        )
        .unwrap();
        apply(
            &guard,
            &description(),
            &batch(vec![bar(now - 60_000, true, true, true)], false),
            Continuity::Verified,
            now,
        )
        .unwrap();
    }
    let guard = lock(&store);
    let key = guard.suggestion_history(1).unwrap().remove(0).key;
    let cursor = guard
        .suggestion_cursor(&description().key)
        .unwrap()
        .unwrap();
    let mut monitor = Monitor::default();
    monitor.evidence = Some(DecisionEvidence {
        run: description().key,
        cursor,
        observed_at_ms: now,
        fresh_until_ms: now + 120_000,
    });
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    monitor.pause();
    drop(guard);
    work_queue::wait_until("paused decision did not finish", || {
        monitor.poll_decision().is_some_and(|answer| {
            assert_eq!(answer.unwrap(), DecisionOutcome::Unavailable);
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

#[test]
fn replaying_an_old_live_bar_cannot_restore_revoked_freshness() {
    use std::sync::{Arc, Mutex};
    let now = crate::clock::now_ms();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut monitor = Monitor::default();
    let freshness = FeedFreshness {
        as_of_ms: now,
        fresh_until_ms: now + 120_000,
    };
    let warmup = batch(vec![bar(now - 120_000, false, true, false)], true);
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                warmup,
                Continuity::Verified,
                now,
                freshness,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("warmup was not saved", || {
        monitor.poll().is_some_and(|answer| {
            answer.unwrap();
            true
        })
    });
    let live = batch(vec![bar(now - 60_000, true, true, true)], false);
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                live.clone(),
                Continuity::Verified,
                now,
                freshness,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("signal was not saved", || {
        monitor.poll().is_some_and(|answer| {
            answer.unwrap();
            true
        })
    });
    assert!(monitor.evidence.is_some());
    monitor.pause();
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                now,
                freshness,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("duplicate was not processed", || {
        monitor.poll().is_some_and(|answer| {
            answer.unwrap();
            true
        })
    });
    assert!(monitor.evidence.is_none());
    let key = lock(&store).suggestion_history(1).unwrap().remove(0).key;
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    work_queue::wait_until("decision did not finish", || {
        monitor.poll_decision().is_some_and(|answer| {
            assert_eq!(answer.unwrap(), DecisionOutcome::Expired);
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

#[test]
fn a_new_monitor_cannot_publish_an_edge_from_an_old_cursor_without_rebaseline() {
    use std::sync::{Arc, Mutex};
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(60_000, false, true, false)], true),
            Continuity::Verified,
            60_001,
        )
        .unwrap();
    }
    let mut monitor = Monitor {
        clock: Arc::new(|| 0),
        ..Default::default()
    };
    let live = batch(vec![bar(120_000, true, true, true)], false);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                120_001,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("restarted monitor did not finish", || {
        monitor.poll().is_some_and(|answer| {
            let result = answer.unwrap();
            assert!(result.interrupted);
            assert_eq!(result.created, 0);
            true
        })
    });
    assert!(lock(&store).suggestion_history(10).unwrap().is_empty());
}

#[test]
fn pausing_before_a_queued_batch_discards_its_live_signal() {
    use std::sync::{Arc, Mutex};
    let now = crate::clock::now_ms();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(now - 120_000, false, true, false)], true),
            Continuity::Verified,
            now,
        )
        .unwrap();
    }
    let guard = lock(&store);
    let mut monitor = Monitor::default();
    let live = batch(vec![bar(now - 60_000, true, true, true)], false);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                live,
                Continuity::Verified,
                now,
                None
            )
            .is_ok()
    );
    monitor.pause();
    drop(guard);
    work_queue::wait_until("paused batch did not finish", || {
        monitor.poll().is_some_and(|answer| {
            assert!(matches!(answer, Err(MonitorError::Obsolete)));
            true
        })
    });
    assert!(lock(&store).suggestion_history(10).unwrap().is_empty());
}

#[test]
fn queue_delay_past_deadline_cannot_publish_an_actionable_signal() {
    use std::sync::{Arc, Mutex};
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    {
        let guard = lock(&store);
        apply(
            &guard,
            &description(),
            &batch(vec![bar(60_000, false, true, false)], true),
            Continuity::Verified,
            60_001,
        )
        .unwrap();
    }
    let mut monitor = Monitor {
        clock: Arc::new(|| 180_000),
        current_run: Some(description().key),
        ..Default::default()
    };
    let mut live = bar(120_000, true, true, true);
    live.rules[0].ttl_minutes = Some(1);
    assert!(
        monitor
            .start(
                store.clone(),
                description(),
                batch(vec![live], false),
                Continuity::Verified,
                120_001,
                None
            )
            .is_ok()
    );
    work_queue::wait_until("delayed batch did not finish", || {
        monitor.poll().is_some_and(|answer| {
            let result = answer.unwrap();
            assert_eq!(result.created, 0);
            assert_eq!(result.rejected[0].reason, Rejection::DeadlinePassed);
            true
        })
    });
    assert!(lock(&store).suggestion_history(10).unwrap().is_empty());
}
