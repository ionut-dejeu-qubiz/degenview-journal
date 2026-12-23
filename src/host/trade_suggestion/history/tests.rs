use super::*;
use crate::store::Store;
use crate::store::trade_suggestion::HistoryView;
use std::sync::{Arc, Mutex};

#[test]
fn refresh_reports_bad_data_and_keeps_the_last_successful_page() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut host = HistoryHost::default();
    let query = HistoryQuery {
        view: HistoryView::Active,
        ..Default::default()
    };
    let now = Instant::now();
    work_queue::wait_until("initial history did not load", || {
        host.tick(store.clone(), query.clone(), now, None);
        host.page().is_some()
    });
    assert!(host.page().unwrap().entries.is_empty());
    lock(&store).raw_connection().execute("INSERT INTO suggestion_event VALUES ('bad', 'run', 'instance', 'listing', 1, 'active', 'bad json')", []).unwrap();
    let later = now + REFRESH_INTERVAL * 2;
    work_queue::wait_until("history failure did not arrive", || {
        host.tick(store.clone(), query.clone(), later, None);
        host.error().is_some()
    });
    assert!(host.page().unwrap().entries.is_empty());
    lock(&store)
        .raw_connection()
        .execute("DELETE FROM suggestion_event WHERE signal_key = 'bad'", [])
        .unwrap();
    let later = later + REFRESH_INTERVAL * 2;
    work_queue::wait_until("history did not recover", || {
        host.tick(store.clone(), query.clone(), later, None);
        host.error().is_none()
    });
    assert!(host.page().unwrap().entries.is_empty());
}

#[test]
fn an_old_filter_result_is_discarded_after_the_filter_changes() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut host = HistoryHost::default();
    let now = Instant::now();
    let held = lock(&store);
    host.tick(
        store.clone(),
        HistoryQuery {
            view: HistoryView::Active,
            ..Default::default()
        },
        now,
        None,
    );
    let history = HistoryQuery::default();
    host.tick(store.clone(), history.clone(), now, None);
    assert!(host.page().is_none());
    drop(held);
    work_queue::wait_until("new filter did not load", || {
        host.tick(store.clone(), history.clone(), now, None);
        host.page().is_some()
    });
    assert_eq!(host.cached.as_ref().unwrap().0, history);
}
