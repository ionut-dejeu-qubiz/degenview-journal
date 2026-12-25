use super::*;
use crate::model::trade_suggestion::{EntryType, Prices, Side, SignalTerms};
use std::collections::BTreeMap;

fn run() -> RunKey {
    RunKey {
        instance_id: "chart-script-1".into(),
        revision: "source-1".into(),
        listing: degenview_market_core::InstrumentId::new(
            degenview_market_core::DataSource::Binance,
            "BTCUSDT",
        )
        .key(),
        timeframe: "5m".into(),
        session: "regular".into(),
    }
}

fn cursor(close_ms: i64) -> RunCursor {
    RunCursor {
        close_ms,
        rules: BTreeMap::new(),
    }
}

fn signal(close_ms: i64) -> Suggestion {
    Suggestion {
        key: SignalKey {
            run: run(),
            rule_id: "long".into(),
            close_ms,
        },
        terms: SignalTerms {
            script_name: "Example".into(),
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
            reason: "Cross".into(),
            inputs: BTreeMap::new(),
        },
        observed_ms: close_ms + 1,
        window: EntryWindow::new(close_ms, 30, 3).unwrap(),
        paper_link: None,
    }
}

#[test]
fn suggestion_screenshots_store_local_metadata_and_load_the_blob_on_demand() {
    let store = Store::open_in_memory().unwrap();
    let key = signal(1_000).key;
    let captured_at = crate::clock::now_ms();
    let png = include_bytes!("../../../assets/brand/DegenView-512-rounded.png");
    store
        .begin_suggestion_screenshot(&key, 7, 11, 13, captured_at)
        .unwrap();
    assert_eq!(
        store
            .save_suggestion_screenshot(&key, 512, 512, png)
            .unwrap(),
        ScreenshotStatus::Captured
    );

    let saved = store.suggestion_screenshot(&key).unwrap().unwrap();
    assert_eq!(saved.status, ScreenshotStatus::Captured);
    assert_eq!(
        (
            saved.source_tab_id,
            saved.source_chart_id,
            saved.source_chart_generation,
        ),
        (7, 11, 13)
    );
    assert_eq!((saved.width, saved.height), (Some(512), Some(512)));
    assert_eq!(saved.byte_count, png.len());
    assert_eq!(saved.png.as_deref(), Some(png.as_slice()));
}

#[test]
fn accepted_scan_is_in_history_without_changing_the_live_signal() {
    let store = Store::open_in_memory().unwrap();
    let live = signal(1_000);
    let cursor = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor, &[live.clone()], &[])
        .unwrap();
    let mut scanned = live.clone();
    scanned.window.confirmed_bar(2_000, false);
    let expiry = scanned.window.expiry;
    assert!(expiry.is_some());
    let accepted = store.accept_scanned_suggestion(&scanned, 3_000).unwrap();
    assert_eq!(
        accepted.window.decision,
        Decision::Accepted { at_ms: 3_000 }
    );
    assert_eq!(accepted.window.expiry, expiry);
    assert_eq!(
        store.accept_scanned_suggestion(&scanned, 4_000).unwrap(),
        accepted
    );
    assert_eq!(store.suggestion(&live.key).unwrap(), Some(live));
    assert_eq!(store.suggestion_cursor(&run()).unwrap(), Some(cursor));
    let history = store
        .query_suggestions(&HistoryQuery {
            view: HistoryView::Accepted,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(history.entries, vec![accepted]);
}

#[test]
fn panel_history_filters_and_pages_equal_timestamps_without_losing_rows() {
    let store = Store::open_in_memory().unwrap();
    let first = signal(1_000);
    let mut second = signal(1_000);
    second.key.rule_id = "short-name".into();
    let latest = signal(2_000);
    let cursor = cursor(2_000);
    store
        .commit_suggestion_batch(
            &run(),
            None,
            &cursor,
            &[first.clone(), second.clone(), latest.clone()],
            &[],
        )
        .unwrap();
    let proof = evidence(cursor);
    for entry in [&first, &second] {
        assert!(matches!(
            store
                .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_001)
                .unwrap(),
            DecisionOutcome::Accepted { .. }
        ));
    }
    let active = store
        .query_suggestions(&HistoryQuery {
            view: HistoryView::Active,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(active.entries, vec![latest.clone()]);
    let opened_from_notification = store
        .query_suggestions(&HistoryQuery {
            signal_key: Some(latest.key.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(opened_from_notification.entries, vec![latest.clone()]);
    let other = store
        .query_suggestions(&HistoryQuery {
            view: HistoryView::Active,
            instance_ids: Some(vec!["another-instance".into()]),
            ..Default::default()
        })
        .unwrap();
    assert!(other.entries.is_empty());
    let mut query = HistoryQuery {
        view: HistoryView::Accepted,
        limit: 1,
        instance_id: Some(run().instance_id),
        ..Default::default()
    };
    let page = store.query_suggestions(&query).unwrap();
    assert_eq!(page.entries.len(), 1);
    query.before = page.next;
    let next = store.query_suggestions(&query).unwrap();
    assert_eq!(next.entries.len(), 1);
    assert_ne!(page.entries[0].key, next.entries[0].key);
    assert!(next.next.is_none());
    query.before = None;
    query.timeframe = Some("1m".into());
    assert!(store.query_suggestions(&query).unwrap().entries.is_empty());
    query.timeframe = Some("5m".into());
    query.from_ms = Some(1_001);
    assert!(store.query_suggestions(&query).unwrap().entries.is_empty());
    query.from_ms = None;
    query.listing = Some("another-listing".into());
    assert!(store.query_suggestions(&query).unwrap().entries.is_empty());
}

#[test]
fn panel_history_reports_a_damaged_index_instead_of_showing_a_wrong_row() {
    let store = Store::open_in_memory().unwrap();
    store
        .commit_suggestion_batch(&run(), None, &cursor(1_000), &[signal(1_000)], &[])
        .unwrap();
    store
        .raw_connection()
        .execute("UPDATE suggestion_event SET listing = 'wrong'", [])
        .unwrap();
    assert!(
        store
            .query_suggestions(&HistoryQuery {
                view: HistoryView::Active,
                ..Default::default()
            })
            .is_err()
    );
}

#[test]
fn active_pages_put_the_nearest_deadline_first() {
    let store = Store::open_in_memory().unwrap();
    let mut early = signal(1_000);
    early.terms.ttl_minutes = 1;
    early.window = EntryWindow::new(1_000, 1, early.terms.max_bars).unwrap();
    let latest = signal(2_000);
    store
        .commit_suggestion_batch(
            &run(),
            None,
            &cursor(2_000),
            &[early.clone(), latest.clone()],
            &[],
        )
        .unwrap();
    let mut query = HistoryQuery {
        view: HistoryView::Active,
        limit: 1,
        ..Default::default()
    };
    let first = store.query_suggestions(&query).unwrap();
    assert_eq!(first.entries, vec![early]);
    query.before = first.next;
    let second = store.query_suggestions(&query).unwrap();
    assert_eq!(second.entries, vec![latest]);
    assert!(second.next.is_none());
}

#[test]
fn atomic_batch_survives_reload_and_rejects_duplicate_delivery() {
    let path = crate::store::other_writer::database("suggestion-ledger");
    let store = Store::open(&path).unwrap();
    let entry = signal(1_000);
    let first = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &first, &[entry.clone()], &[])
        .unwrap();
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.suggestion_cursor(&run()).unwrap(),
        Some(first.clone())
    );
    assert_eq!(store.suggestion_history(10).unwrap(), vec![entry.clone()]);
    assert!(matches!(
        store.commit_suggestion_batch(&run(), None, &first, &[entry], &[]),
        Err(LedgerError::Conflict)
    ));
    assert_eq!(store.suggestion_history(10).unwrap().len(), 1);
}

#[test]
fn stale_window_rejects_all_changes_and_keeps_cursor() {
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    let first = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &first, &[entry.clone()], &[])
        .unwrap();
    let mut old = entry.window.clone();
    old.accept(1_001);
    let update = WindowUpdate {
        key: entry.key.clone(),
        before: old.clone(),
        after: old,
    };
    assert!(matches!(
        store.commit_suggestion_batch(
            &run(),
            Some(&first),
            &cursor(2_000),
            &[signal(2_000)],
            &[update]
        ),
        Err(LedgerError::Conflict)
    ));
    assert_eq!(store.suggestion_cursor(&run()).unwrap(), Some(first));
    assert_eq!(store.suggestion_history(10).unwrap(), vec![entry]);
}

#[test]
fn failed_cursor_write_rolls_back_insert_and_history_errors_are_visible() {
    let store = Store::open_in_memory().unwrap();
    store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_cursor BEFORE INSERT ON suggestion_cursor BEGIN SELECT RAISE(ABORT, 'write failed'); END;").unwrap();
    assert!(
        store
            .commit_suggestion_batch(&run(), None, &cursor(1_000), &[signal(1_000)], &[])
            .is_err()
    );
    assert!(store.suggestion_history(10).unwrap().is_empty());
    store.raw_connection().execute("INSERT INTO suggestion_event VALUES ('bad', 'run', 'instance', 'listing', 1, 'active', 'bad json')", []).unwrap();
    assert!(store.suggestion_history(10).is_err());
}

#[test]
fn a_signal_first_observed_at_its_deadline_is_not_persisted() {
    let store = Store::open_in_memory().unwrap();
    let mut entry = signal(1_000);
    entry.observed_ms = entry.window.deadline_ms.unwrap();
    assert!(matches!(
        store.commit_suggestion_batch(&run(), None, &cursor(1_000), &[entry], &[]),
        Err(LedgerError::InvalidBatch)
    ));
    assert!(store.suggestion_cursor(&run()).unwrap().is_none());
    assert!(store.suggestion_history(10).unwrap().is_empty());
}

#[test]
fn a_deadline_expires_without_another_bar() {
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor(1_000), &[entry.clone()], &[])
        .unwrap();
    let deadline = entry.window.deadline_ms.unwrap();
    let before = store
        .expire_suggestion_by_time(&entry.key, deadline - 1)
        .unwrap()
        .unwrap();
    assert!(before.window.expiry.is_none());
    let after = store
        .expire_suggestion_by_time(&entry.key, deadline)
        .unwrap()
        .unwrap();
    assert_eq!(
        after.window.expiry.unwrap().reason,
        crate::model::trade_suggestion::ExpiryReason::TimeLimit
    );
    assert_eq!(store.suggestion(&entry.key).unwrap(), Some(after));
    assert_eq!(
        store.suggestion_cursor(&run()).unwrap(),
        Some(cursor(1_000))
    );
}

#[test]
fn deadline_sweep_handles_pending_accepted_dismissed_and_bar_only_windows() {
    let store = Store::open_in_memory().unwrap();
    let first = signal(1_000);
    let accepted = signal(2_000);
    let dismissed = signal(3_000);
    let mut bar_only = signal(4_000);
    bar_only.terms.ttl_minutes = 0;
    bar_only.window = EntryWindow::new(4_000, 0, bar_only.terms.max_bars).unwrap();
    let cursor = cursor(4_000);
    store
        .commit_suggestion_batch(
            &run(),
            None,
            &cursor,
            &[
                first.clone(),
                accepted.clone(),
                dismissed.clone(),
                bar_only.clone(),
            ],
            &[],
        )
        .unwrap();
    let proof = evidence(cursor.clone());
    assert!(matches!(
        store
            .decide_suggestion(&accepted.key, DecisionCommand::Accept, Some(&proof), 5_000)
            .unwrap(),
        DecisionOutcome::Accepted { .. }
    ));
    assert!(matches!(
        store
            .decide_suggestion(&dismissed.key, DecisionCommand::Dismiss, None, 5_000)
            .unwrap(),
        DecisionOutcome::Dismissed { .. }
    ));
    let first_deadline = first.window.deadline_ms.unwrap();
    let accepted_deadline = accepted.window.deadline_ms.unwrap();
    assert_eq!(
        store.next_suggestion_deadline().unwrap(),
        Some(first_deadline)
    );
    assert_eq!(
        store
            .expire_due_suggestions(first_deadline - 1, 10)
            .unwrap(),
        0
    );
    assert_eq!(
        store.expire_due_suggestions(accepted_deadline, 1).unwrap(),
        1
    );
    assert_eq!(
        store.next_suggestion_deadline().unwrap(),
        Some(accepted_deadline)
    );
    assert_eq!(
        store.expire_due_suggestions(accepted_deadline, 10).unwrap(),
        1
    );
    assert_eq!(store.next_suggestion_deadline().unwrap(), None);
    let expired = store.suggestion(&first.key).unwrap().unwrap();
    assert_eq!(expired.window.expiry.unwrap().at_ms, first_deadline);
    let kept = store.suggestion(&accepted.key).unwrap().unwrap();
    assert!(matches!(kept.window.decision, Decision::Accepted { .. }));
    assert_eq!(kept.window.expiry.unwrap().at_ms, accepted_deadline);
    assert_eq!(
        store
            .suggestion(&dismissed.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .unwrap()
            .reason,
        ExpiryReason::Dismissed
    );
    assert!(
        store
            .suggestion(&bar_only.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .is_none()
    );
    assert_eq!(store.suggestion_cursor(&run()).unwrap(), Some(cursor));
}

#[test]
fn deadline_sweep_rolls_back_on_write_failure_and_reports_corrupt_open_rows() {
    let store = Store::open_in_memory().unwrap();
    let first = signal(1_000);
    let second = signal(2_000);
    store
        .commit_suggestion_batch(
            &run(),
            None,
            &cursor(2_000),
            &[first.clone(), second.clone()],
            &[],
        )
        .unwrap();
    let now = second.window.deadline_ms.unwrap();
    store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_deadline BEFORE UPDATE ON suggestion_event WHEN OLD.signal_close_ms = 2000 BEGIN SELECT RAISE(ABORT, 'write failed'); END;").unwrap();
    assert!(store.expire_due_suggestions(now, 10).is_err());
    assert!(
        store
            .suggestion(&first.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .is_none()
    );
    assert!(
        store
            .suggestion(&second.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .is_none()
    );
    store
        .raw_connection()
        .execute_batch("DROP TRIGGER fail_deadline")
        .unwrap();
    store.raw_connection().execute("INSERT INTO suggestion_event VALUES ('bad', 'run', 'instance', 'listing', 1, 'active', 'bad json')", []).unwrap();
    assert!(store.expire_due_suggestions(now, 10).is_err());
    assert!(
        store
            .suggestion(&first.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .is_none()
    );
}

fn evidence(cursor: RunCursor) -> DecisionEvidence {
    DecisionEvidence {
        run: run(),
        observed_at_ms: cursor.close_ms,
        cursor,
        fresh_until_ms: 2_000_000,
    }
}

fn linked_paper_fixture() -> (
    Store,
    Suggestion,
    DecisionEvidence,
    crate::model::paper::PaperTradingSnapshot,
    PaperLink,
) {
    use crate::model::paper::{
        PaperCurrency, PaperInstrument, PaperOrderRequest, PaperOrderSide, PaperOrderType,
        PaperQuote, PaperTimeInForce, PaperTradingSnapshot, engine::PaperTradingEngine,
    };
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    let cursor = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor, &[entry.clone()], &[])
        .unwrap();
    let proof = evidence(cursor);
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_000)
            .unwrap(),
        DecisionOutcome::Accepted { at_ms: 2_000 }
    );
    let mut engine = PaperTradingEngine::new(PaperTradingSnapshot::default());
    let account_id = engine
        .create_account("Test", PaperCurrency::Usd, 100_000.0, Default::default())
        .unwrap();
    let instrument = PaperInstrument::chart(
        "BTCUSDT",
        "BTCUSDT",
        degenview_market_core::DataSource::Binance,
    );
    engine
        .process(PaperQuote {
            instrument_key: instrument.key.clone(),
            bid: Some(109.0),
            ask: Some(110.0),
            last: Some(110.0),
            timestamp: crate::clock::now_ms(),
            is_market_open: true,
        })
        .unwrap();
    let parent_order_id = engine
        .submit(PaperOrderRequest {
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
        })
        .unwrap();
    (
        store,
        entry,
        proof,
        engine.snapshot().clone(),
        PaperLink {
            account_id,
            parent_order_id,
        },
    )
}

#[test]
fn paper_snapshot_and_suggestion_link_commit_once() {
    let (store, entry, proof, snapshot, link) = linked_paper_fixture();
    assert_eq!(
        store
            .commit_suggestion_paper(&entry.key, &proof, 2_001, &snapshot, link.clone())
            .unwrap(),
        PaperCommit::Linked(link.clone())
    );
    assert_eq!(store.paper_trading().unwrap().orders, snapshot.orders);
    assert_eq!(
        store.suggestion(&entry.key).unwrap().unwrap().paper_link,
        Some(link.clone())
    );
    assert_eq!(
        store
            .commit_suggestion_paper(&entry.key, &proof, 2_002, &snapshot, link.clone())
            .unwrap(),
        PaperCommit::AlreadyLinked(link)
    );
}

#[test]
fn paper_link_failure_rolls_back_the_real_paper_snapshot() {
    let (store, entry, proof, snapshot, link) = linked_paper_fixture();
    store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_suggestion_link BEFORE UPDATE ON suggestion_event WHEN json_type(NEW.payload, '$.paper_link') = 'object' BEGIN SELECT RAISE(ABORT, 'link failed'); END;").unwrap();
    assert!(
        store
            .commit_suggestion_paper(&entry.key, &proof, 2_001, &snapshot, link)
            .is_err()
    );
    assert!(store.paper_trading().unwrap().orders.is_empty());
    let saved = store.suggestion(&entry.key).unwrap().unwrap();
    assert!(saved.paper_link.is_none());
    assert_eq!(saved.window.decision, Decision::Accepted { at_ms: 2_000 });
}

#[test]
fn paper_link_requires_current_eligibility_and_both_protection_legs() {
    let (store, entry, proof, mut snapshot, link) = linked_paper_fixture();
    assert_eq!(
        store
            .commit_suggestion_paper(
                &entry.key,
                &proof,
                proof.fresh_until_ms,
                &snapshot,
                link.clone()
            )
            .unwrap(),
        PaperCommit::Ineligible
    );
    // Use a fresh fixture because the previous call correctly recorded the elapsed deadline.
    let (store, entry, mut proof, _, _) = linked_paper_fixture();
    proof.fresh_until_ms = 2_001;
    assert_eq!(
        store
            .commit_suggestion_paper(&entry.key, &proof, 2_001, &snapshot, link.clone())
            .unwrap(),
        PaperCommit::Stale
    );
    proof.fresh_until_ms = 2_000_000;
    snapshot
        .orders
        .retain(|order| order.role != PaperOrderRole::StopLoss);
    assert_eq!(
        store
            .commit_suggestion_paper(&entry.key, &proof, 2_001, &snapshot, link)
            .unwrap(),
        PaperCommit::InvalidOrder
    );
    assert!(store.paper_trading().unwrap().orders.is_empty());
}

#[test]
fn acceptance_is_idempotent_and_preserves_the_original_decision_after_expiry() {
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    let cursor = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor, &[entry.clone()], &[])
        .unwrap();
    let proof = evidence(cursor);
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_000)
            .unwrap(),
        DecisionOutcome::Accepted { at_ms: 2_000 }
    );
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, None, 2_000_000)
            .unwrap(),
        DecisionOutcome::Accepted { at_ms: 2_000 }
    );
    let saved = store.suggestion(&entry.key).unwrap().unwrap();
    assert_eq!(saved.window.decision, Decision::Accepted { at_ms: 2_000 });
    assert_eq!(saved.window.expiry.unwrap().reason, ExpiryReason::TimeLimit);
    assert_eq!(saved.terms, entry.terms);
}

#[test]
fn deadline_and_stale_feed_reject_acceptance_and_keep_expiry() {
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    let cursor = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor, &[entry.clone()], &[])
        .unwrap();
    let mut proof = evidence(cursor);
    proof.fresh_until_ms = 2_000;
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_000)
            .unwrap(),
        DecisionOutcome::Unavailable
    );
    assert_eq!(
        store
            .suggestion(&entry.key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Pending
    );
    proof.fresh_until_ms = 3_000_000;
    let deadline = entry.window.deadline_ms.unwrap();
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), deadline)
            .unwrap(),
        DecisionOutcome::Expired
    );
    assert_eq!(
        store
            .suggestion(&entry.key)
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
fn a_new_cursor_refuses_an_old_acceptance_but_offline_dismissal_is_recorded() {
    let store = Store::open_in_memory().unwrap();
    let entry = signal(1_000);
    let first = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &first, &[entry.clone()], &[])
        .unwrap();
    let proof = evidence(first.clone());
    store
        .commit_suggestion_batch(&run(), Some(&first), &cursor(2_000), &[], &[])
        .unwrap();
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_001)
            .unwrap(),
        DecisionOutcome::Changed
    );
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Dismiss, None, 2_001)
            .unwrap(),
        DecisionOutcome::Dismissed { at_ms: 2_001 }
    );
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Dismiss, None, 2_002)
            .unwrap(),
        DecisionOutcome::Dismissed { at_ms: 2_001 }
    );
    assert_eq!(
        store
            .suggestion(&entry.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .unwrap()
            .reason,
        ExpiryReason::Dismissed
    );
}

#[test]
fn accepted_decision_survives_restart_and_failed_write_does_not_publish_it() {
    let path = crate::store::other_writer::database("suggestion-decision");
    let store = Store::open(&path).unwrap();
    let entry = signal(1_000);
    let cursor = cursor(1_000);
    store
        .commit_suggestion_batch(&run(), None, &cursor, &[entry.clone()], &[])
        .unwrap();
    let proof = evidence(cursor);
    store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_decision BEFORE UPDATE ON suggestion_event BEGIN SELECT RAISE(ABORT, 'write failed'); END;").unwrap();
    assert!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_000)
            .is_err()
    );
    assert_eq!(
        store
            .suggestion(&entry.key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Pending
    );
    store
        .raw_connection()
        .execute_batch("DROP TRIGGER fail_decision")
        .unwrap();
    assert_eq!(
        store
            .decide_suggestion(&entry.key, DecisionCommand::Accept, Some(&proof), 2_000)
            .unwrap(),
        DecisionOutcome::Accepted { at_ms: 2_000 }
    );
    drop(store);
    let restored = Store::open(&path)
        .unwrap()
        .suggestion(&entry.key)
        .unwrap()
        .unwrap();
    assert_eq!(
        restored.window.decision,
        Decision::Accepted { at_ms: 2_000 }
    );
    assert_eq!(restored.terms, entry.terms);
}

#[test]
fn acceptance_racing_the_exact_deadline_cannot_win() {
    use degenview_market_core::lock::lock;
    use std::sync::{Arc, Barrier, Mutex};
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let entry = signal(1_000);
    let cursor = cursor(1_000);
    lock(&store)
        .commit_suggestion_batch(&run(), None, &cursor, &[entry.clone()], &[])
        .unwrap();
    let deadline = entry.window.deadline_ms.unwrap();
    let proof = evidence(cursor);
    let barrier = Arc::new(Barrier::new(3));
    let decision = {
        let store = store.clone();
        let barrier = barrier.clone();
        let key = entry.key.clone();
        std::thread::spawn(move || {
            barrier.wait();
            lock(&store)
                .decide_suggestion(&key, DecisionCommand::Accept, Some(&proof), deadline)
                .unwrap()
        })
    };
    let expiry = {
        let store = store.clone();
        let barrier = barrier.clone();
        let key = entry.key.clone();
        std::thread::spawn(move || {
            barrier.wait();
            lock(&store)
                .expire_suggestion_by_time(&key, deadline)
                .unwrap()
        })
    };
    barrier.wait();
    assert_eq!(decision.join().unwrap(), DecisionOutcome::Expired);
    expiry.join().unwrap();
    let window = lock(&store).suggestion(&entry.key).unwrap().unwrap().window;
    assert_eq!(window.decision, Decision::Pending);
    assert_eq!(window.expiry.unwrap().reason, ExpiryReason::TimeLimit);
}
