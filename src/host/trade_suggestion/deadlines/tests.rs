use super::*;
use crate::model::trade_suggestion::{
    EntryType, EntryWindow, ExpiryReason, Prices, RunCursor, RunKey, Side, SignalKey, SignalTerms,
    Suggestion,
};
use crate::service::work_queue::wait_until;
use crate::store::Store;
use std::collections::BTreeMap;
use std::sync::{
    Mutex,
    atomic::{AtomicI64, Ordering},
};

fn signal() -> Suggestion {
    let run = RunKey {
        instance_id: "instance".into(),
        revision: "one".into(),
        listing: "binance:BTCUSDT".into(),
        timeframe: "1m".into(),
        session: "regular".into(),
    };
    Suggestion {
        key: SignalKey {
            run,
            rule_id: "long".into(),
            close_ms: 1_000,
        },
        terms: SignalTerms {
            script_name: "T".into(),
            side: Side::Long,
            entry_type: EntryType::Limit,
            prices: Prices {
                entry: 100.0,
                stop_loss: 90.0,
                take_profit: 120.0,
            },
            quote_currency: "USDT".into(),
            ttl_minutes: 30,
            max_bars: 0,
            reason: "test".into(),
            inputs: BTreeMap::new(),
        },
        observed_ms: 1_001,
        window: EntryWindow::new(1_000, 30, 0).unwrap(),
        paper_link: None,
    }
}

#[test]
fn deadline_worker_uses_the_clock_after_queue_delay_without_a_chart() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let entry = signal();
    let deadline = entry.window.deadline_ms.unwrap();
    {
        let guard = lock(&store);
        guard
            .commit_suggestion_batch(
                &entry.key.run,
                None,
                &RunCursor {
                    close_ms: 1_000,
                    rules: BTreeMap::new(),
                },
                &[entry.clone()],
                &[],
            )
            .unwrap();
    }
    let clock = Arc::new(AtomicI64::new(deadline - 1));
    let sample = clock.clone();
    let mut host = DeadlineHost {
        clock: Arc::new(move || sample.load(Ordering::SeqCst)),
        ..Default::default()
    };
    let instant = Instant::now();
    let guard = lock(&store);
    let _ = host.tick(store.clone(), instant, None);
    clock.store(deadline, Ordering::SeqCst);
    drop(guard);
    wait_until("deadline worker did not answer", || {
        let _ = host.tick(store.clone(), instant, None);
        host.pending.is_none()
    });
    assert!(host.last_error.is_none());
    let saved = lock(&store).suggestion(&entry.key).unwrap().unwrap();
    let expiry = saved.window.expiry.unwrap();
    assert_eq!(expiry.reason, ExpiryReason::TimeLimit);
    assert_eq!(expiry.at_ms, deadline);
}

#[test]
fn next_scan_is_scheduled_at_a_nearby_deadline() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let entry = signal();
    let deadline = entry.window.deadline_ms.unwrap();
    lock(&store)
        .commit_suggestion_batch(
            &entry.key.run,
            None,
            &RunCursor {
                close_ms: 1_000,
                rules: BTreeMap::new(),
            },
            &[entry.clone()],
            &[],
        )
        .unwrap();
    let clock = Arc::new(AtomicI64::new(deadline - 100));
    let sample = clock.clone();
    let mut host = DeadlineHost {
        clock: Arc::new(move || sample.load(Ordering::SeqCst)),
        ..Default::default()
    };
    let instant = Instant::now();
    let _ = host.tick(store.clone(), instant, None);
    wait_until("deadline scan did not answer", || {
        let _ = host.tick(store.clone(), instant, None);
        host.pending.is_none()
    });
    assert_eq!(host.next_scan, Some(instant + Duration::from_millis(100)));
    assert!(
        lock(&store)
            .suggestion(&entry.key)
            .unwrap()
            .unwrap()
            .window
            .expiry
            .is_none()
    );
    clock.store(deadline, Ordering::SeqCst);
    let due = instant + Duration::from_millis(100);
    let _ = host.tick(store.clone(), due, None);
    wait_until("deadline scan did not expire the window", || {
        let _ = host.tick(store.clone(), due, None);
        host.pending.is_none()
    });
    assert_eq!(
        lock(&store)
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
fn unreadable_due_rows_surface_a_worker_error() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    lock(&store).raw_connection().execute("INSERT INTO suggestion_event VALUES ('bad', 'run', 'instance', 'listing', 1, 'active', 'bad json')", []).unwrap();
    let mut host = DeadlineHost {
        clock: Arc::new(|| 10_000),
        ..Default::default()
    };
    let instant = Instant::now();
    let _ = host.tick(store.clone(), instant, None);
    wait_until("deadline error was not reported", || {
        let _ = host.tick(store.clone(), instant, None);
        host.last_error.is_some()
    });
    assert!(matches!(host.last_error, Some(DeadlineError::Store(_))));
}
