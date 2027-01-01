use super::*;
use crate::clock::now_ms;
use crate::model::paper::{PaperInstrument, PaperOrderStatus};
use crate::store::Store;
use degenview_market_core::DataSource;
use std::sync::{Arc, Mutex};

fn store() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().expect("open store")))
}

fn account(host: &mut PaperHost) -> u64 {
    host.create_account(
        "Main",
        PaperCurrency::Usd,
        100_000.0,
        PaperAccountSettings::default(),
    )
    .expect("account")
}

fn market_request(account_id: u64) -> PaperOrderRequest {
    PaperOrderRequest {
        account_id,
        instrument: PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance),
        side: PaperOrderSide::Buy,
        kind: PaperOrderType::Market,
        quantity: 1.0,
        limit_price: None,
        stop_price: None,
        time_in_force: PaperTimeInForce::GoodTilCanceled,
        take_profit: None,
        stop_loss: None,
    }
}

#[test]
fn a_replay_quote_does_not_expire_while_reviewing_an_unsent_order() {
    let mut host = PaperHost::load(store());
    let ordinary = account(&mut host);
    let replay = host
        .create_account(
            "Replay challenge",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    let owner = Arc::new(());
    let symbol = VenueSymbol::new(DataSource::Binance, "BTCUSDT");
    host.claim_challenge_replay(&owner, replay, &symbol, Some(100.0))
        .unwrap();
    let key = market_request(replay).instrument.key;
    let mut snapshot = host.snapshot().clone();
    snapshot.quotes.get_mut(&key).unwrap().timestamp = now_ms() - 120_000;
    host.engine = PaperTradingEngine::new(snapshot);

    host.check_order(market_request(replay)).unwrap();
    assert!(host.snapshot().orders.is_empty());
    assert!(matches!(
        host.check_order(market_request(ordinary)),
        Err(PaperHostError::Engine(PaperTradingError::NoMarketData))
    ));
    host.submit(market_request(replay)).unwrap();
    assert_eq!(host.snapshot().fills[0].price, 100.0);
    drop(owner);
    assert!(matches!(
        host.check_order(market_request(replay)),
        Err(PaperHostError::Engine(PaperTradingError::NoMarketData))
    ));
}

#[test]
fn failed_challenge_accounts_reject_new_risk_in_every_order_check_path() {
    let shared = store();
    let mut host = PaperHost::load(shared.clone());
    let mut challenges = crate::host::challenge::ChallengeHost::load(shared);
    let id = challenges
        .start(
            &mut host,
            crate::model::challenge::verified_presets().remove(0),
            "Practice challenge".into(),
            now_ms(),
        )
        .unwrap();
    let account_id = challenges.attempts()[0].paper_account_id;
    challenges
        .record_observation(
            id,
            crate::model::challenge::ChallengeObservation {
                equity: 89_000.0,
                session_balance: 100_000.0,
                high_eod_balance: 100_000.0,
                high_equity: 100_000.0,
                equity_available: true,
                ..Default::default()
            },
            now_ms(),
        )
        .unwrap();
    let request = market_request(account_id);
    assert!(matches!(
        host.check_order(request.clone()),
        Err(PaperHostError::ChallengeAccountLocked)
    ));
    assert!(matches!(
        host.submit(request),
        Err(PaperHostError::ChallengeAccountLocked)
    ));
    assert!(matches!(
        host.reset_account(
            account_id,
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default()
        ),
        Err(PaperHostError::ChallengeAccountLocked)
    ));
    assert!(matches!(
        host.delete_account(account_id),
        Err(PaperHostError::ChallengeAccountLocked)
    ));
    assert!(host.snapshot().orders.is_empty());
}

#[test]
fn confirmed_challenge_deletion_removes_its_accounts_and_runs_atomically() {
    let shared = store();
    let mut host = PaperHost::load(shared.clone());
    let ordinary = account(&mut host);
    let mut challenges = crate::host::challenge::ChallengeHost::load(shared.clone());
    let attempt = challenges
        .start(
            &mut host,
            crate::model::challenge::verified_presets().remove(0),
            "Practice challenge".into(),
            now_ms(),
        )
        .unwrap();
    let challenge_account = challenges.attempts()[0].paper_account_id;
    let prior_phase = account(&mut host);
    let mut attempts = challenges.attempts().to_vec();
    attempts[0].paper_account_ids.push(prior_phase);
    shared
        .lock()
        .unwrap()
        .save_challenge_attempts(&attempts)
        .unwrap();
    host.select_account(challenge_account).unwrap();
    let mut request = market_request(challenge_account);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(100.0);
    let order = host
        .submit_with_reflection(
            request,
            Some("challenge trade note".into()),
            crate::model::paper::trade_journal::JournalImageChange::Keep,
        )
        .unwrap();

    let run = host
        .replay_paper_mut()
        .unwrap()
        .start_challenge_run(
            VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
            degenview_market_core::Timeframe::MINUTE_1,
            &Kline {
                open_time: 60_000,
                close_time: 119_999,
                open: 100.0,
                high: 100.0,
                low: 100.0,
                close: 100.0,
                volume: 1.0,
            },
            attempt,
        )
        .unwrap();
    let owner = host.replay_paper_mut().unwrap().attach(run).unwrap();
    let replay = host.replay_paper().unwrap().state().clone();
    let before = host.snapshot().clone();

    // Fail the last part of the cascade and check that none of the earlier writes survived.
    shared
        .lock()
        .unwrap()
        .set_setting("paper.replay.local", &false)
        .unwrap();
    assert!(host.delete_confirmed_account(challenge_account).is_err());
    assert_eq!(host.snapshot(), &before);
    assert_eq!(shared.lock().unwrap().paper_trading().unwrap(), before);
    assert_eq!(
        shared.lock().unwrap().challenge_attempts().unwrap(),
        attempts
    );

    shared
        .lock()
        .unwrap()
        .set_setting("paper.replay.local", &replay)
        .unwrap();
    let removed = host.delete_confirmed_account(challenge_account).unwrap();
    challenges.forget_deleted_attempts(&removed);
    assert_eq!(removed, vec![attempt]);
    assert!(challenges.attempts().is_empty());
    assert_eq!(host.snapshot().selected_account_id, Some(ordinary));
    assert_eq!(host.snapshot().accounts.len(), 1);
    assert!(host.snapshot().orders.is_empty());
    assert!(host.replay_paper().unwrap().state().runs.is_empty());
    assert!(!host.replay_paper().unwrap().is_attached(run));
    drop(owner);
    let store = shared.lock().unwrap();
    assert!(store.challenge_attempts().unwrap().is_empty());
    assert_eq!(store.paper_trading().unwrap(), *host.snapshot());
    assert!(
        store
            .paper_trade_reflection(
                challenge_account,
                crate::model::paper::trade_journal::TradeJournalAnchor::Order(order),
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(store.last_deleted_challenge_id().unwrap(), attempt);
}

#[test]
fn history_deletion_never_deletes_an_active_attempt_and_can_remove_one_without_its_account() {
    let shared = store();
    let mut paper = PaperHost::load(shared.clone());
    let mut challenges = crate::host::challenge::ChallengeHost::load(shared.clone());
    let preset = crate::model::challenge::verified_presets().remove(0);
    let id = challenges
        .start(&mut paper, preset, "History".into(), now_ms())
        .unwrap();
    let account = challenges.attempts()[0].paper_account_id;
    assert!(challenges.delete_confirmed_history(&mut paper, id).is_err());
    assert!(paper.delete_confirmed_historical_attempt(id).is_err());
    assert_eq!(paper.snapshot().accounts[0].id, account);

    challenges.abandon(id, now_ms()).unwrap();
    // Older history can still reference an account removed outside the Challenge Hub.
    paper
        .apply(|engine| engine.delete_account(account))
        .unwrap();
    challenges.delete_confirmed_history(&mut paper, id).unwrap();
    assert!(challenges.attempts().is_empty());
    assert!(
        shared
            .lock()
            .unwrap()
            .challenge_attempts()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn submitting_a_reflection_is_atomic_with_the_order() {
    use crate::model::paper::trade_journal::{JournalImageChange, TradeJournalAnchor};

    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    let mut request = market_request(account_id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(100.0);

    store
        .lock()
        .unwrap()
        .raw_connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_reflection BEFORE INSERT ON paper_trade_reflection
         BEGIN SELECT RAISE(ABORT, 'reflection write failed'); END;",
        )
        .unwrap();
    assert!(
        host.submit_with_reflection(
            request.clone(),
            Some("note".into()),
            JournalImageChange::Keep
        )
        .is_err()
    );
    assert!(host.snapshot().orders.is_empty());
    assert!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .orders
            .is_empty()
    );

    store
        .lock()
        .unwrap()
        .raw_connection()
        .execute_batch("DROP TRIGGER fail_reflection")
        .unwrap();
    let order = host
        .submit_with_reflection(request, Some("note".into()), JournalImageChange::Keep)
        .unwrap();
    let reloaded = PaperHost::load(store);
    assert!(
        reloaded
            .snapshot()
            .orders
            .iter()
            .any(|entry| entry.id == order)
    );
    assert_eq!(
        reloaded
            .trade_reflection(account_id, TradeJournalAnchor::Order(order))
            .unwrap()
            .unwrap()
            .description
            .as_deref(),
        Some("note")
    );
}

#[test]
fn a_closed_trade_keeps_each_entry_orders_reflection() {
    use crate::model::paper::trade_journal::JournalImageChange;
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    for text in ["first", "second"] {
        host.submit_with_reflection(
            market_request(account_id),
            Some(text.into()),
            JournalImageChange::Keep,
        )
        .unwrap();
    }
    let mut close = market_request(account_id);
    close.side = PaperOrderSide::Sell;
    host.submit(close).unwrap();
    let trade_id = host.snapshot().closed_trades[0].id;
    let reloaded = PaperHost::load(store);
    let entries = reloaded
        .closed_trade_reflections(account_id, trade_id)
        .unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.description.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
}

#[test]
fn an_open_position_loads_every_verified_entry_reflection() {
    use crate::host::paper::trade_journal::JournalImage;
    use crate::model::paper::trade_journal::JournalImageChange;

    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    for text in ["first entry", "scale in"] {
        host.submit_with_reflection(
            market_request(account_id),
            Some(text.into()),
            JournalImageChange::Keep,
        )
        .unwrap();
    }
    let mut load = host
        .load_position_reflections(account_id, "Binance:BTCUSDT", None)
        .unwrap();
    let mut result = None;
    crate::service::work_queue::wait_until("load open position journal", || {
        result = load.poll_or(|| Err(PaperHostError::StoreUnavailable));
        result.is_some()
    });
    let rows = result.unwrap().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .map(|row| row.entry.description.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["first entry", "scale in"]
    );
    assert!(
        rows.iter()
            .all(|row| matches!(row.image, JournalImage::None))
    );
}

#[test]
fn loading_a_trade_keeps_text_when_its_image_is_missing_or_corrupt() {
    use crate::host::paper::trade_journal::JournalImage;
    use crate::model::paper::trade_journal::{DraftImage, JournalImageChange, TradeJournalAnchor};
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let png = include_bytes!("../../../assets/brand/DegenView-512-rounded.png");
    let order_id = host
        .submit_with_reflection(
            market_request(account_id),
            Some("private".into()),
            JournalImageChange::Replace {
                png,
                captured_at: 5,
            },
        )
        .unwrap();
    let mut close = market_request(account_id);
    close.side = PaperOrderSide::Sell;
    host.submit(close).unwrap();
    let trade_id = host.snapshot().closed_trades[0].id;
    let mut order_load = host
        .load_order_reflection(account_id, order_id, None)
        .unwrap();
    let mut order_result = None;
    crate::service::work_queue::wait_until("load order journal", || {
        order_result = order_load.poll_or(|| Err(PaperHostError::StoreUnavailable));
        order_result.is_some()
    });
    let order_entries = order_result.unwrap().unwrap();
    assert_eq!(order_entries.len(), 1);
    assert_eq!(
        order_entries[0].entry.description.as_deref(),
        Some("private")
    );
    assert!(matches!(order_entries[0].image, JournalImage::Ready(_)));
    assert!(
        host.load_order_reflection(account_id + 1, order_id, None)
            .is_err()
    );
    let load = |host: &PaperHost| {
        let mut pending = host
            .load_trade_reflections(account_id, trade_id, None)
            .unwrap();
        let mut result = None;
        crate::service::work_queue::wait_until("load trade journal", || {
            result = pending.poll_or(|| Err(PaperHostError::StoreUnavailable));
            result.is_some()
        });
        result.unwrap().unwrap().remove(0)
    };
    assert!(matches!(load(&host).image, JournalImage::Ready(_)));
    store
        .lock()
        .unwrap()
        .raw_connection()
        .execute(
            "UPDATE paper_trade_image SET png = ?1",
            [b"invalid".as_slice()],
        )
        .unwrap();
    let corrupt = load(&host);
    assert!(matches!(corrupt.image, JournalImage::Corrupt));
    assert_eq!(corrupt.entry.description.as_deref(), Some("private"));
    store
        .lock()
        .unwrap()
        .raw_connection()
        .execute("DELETE FROM paper_trade_image", [])
        .unwrap();
    let missing = load(&host);
    assert!(matches!(missing.image, JournalImage::Missing));
    assert_eq!(missing.entry.description.as_deref(), Some("private"));
    let anchor = TradeJournalAnchor::Order(order_id);
    host.save_trade_reflection(
        account_id,
        anchor,
        Some("updated".into()),
        JournalImageChange::Keep,
    )
    .unwrap();
    let image = DraftImage {
        png: Arc::from(png.as_slice()),
        captured_at: 10,
    };
    let mut pending = host
        .replace_trade_reflection_image(account_id, anchor, image, None)
        .unwrap();
    let mut result = None;
    crate::service::work_queue::wait_until("replace trade image", || {
        result = pending.poll_or(|| Err(PaperHostError::StoreUnavailable));
        result.is_some()
    });
    result.unwrap().unwrap();
    let replaced = load(&host);
    assert!(matches!(replaced.image, JournalImage::Ready(_)));
    assert_eq!(replaced.entry.description.as_deref(), Some("updated"));
    assert_eq!(replaced.entry.image_captured_at, Some(10));
    host.save_trade_reflection(account_id, anchor, None, JournalImageChange::Keep)
        .unwrap();
    let image_only = load(&host);
    assert_eq!(image_only.entry.description, None);
    assert!(matches!(image_only.image, JournalImage::Ready(_)));
    assert_eq!(image_only.entry.image_captured_at, Some(10));

    let direct = TradeJournalAnchor::ClosedTrade(trade_id);
    let image = DraftImage {
        png: Arc::from(png.as_slice()),
        captured_at: 11,
    };
    let mut pending = host
        .replace_trade_reflection_image(account_id, direct, image, None)
        .unwrap();
    let mut result = None;
    crate::service::work_queue::wait_until("add trade image", || {
        result = pending.poll_or(|| Err(PaperHostError::StoreUnavailable));
        result.is_some()
    });
    result.unwrap().unwrap();
    let entry = host.trade_reflection(account_id, direct).unwrap().unwrap();
    assert_eq!(entry.description, None);
    assert_eq!(entry.image_captured_at, Some(11));
}

#[test]
fn order_journal_remains_accessible_when_closed_trade_lineage_is_unknown() {
    use crate::model::paper::trade_journal::JournalImageChange;
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let order_id = host
        .submit_with_reflection(
            market_request(account_id),
            Some("entry note".into()),
            JournalImageChange::Keep,
        )
        .unwrap();
    let mut close = market_request(account_id);
    close.side = PaperOrderSide::Sell;
    host.submit(close).unwrap();
    let mut snapshot = host.snapshot().clone();
    let trade_id = snapshot.closed_trades[0].id;
    snapshot.closed_trades[0].entry_order_ids = None;
    store.lock().unwrap().save_paper_trading(&snapshot).unwrap();
    let host = PaperHost::load(store);
    assert!(
        host.closed_trade_reflections(account_id, trade_id)
            .unwrap()
            .is_empty()
    );
    let mut pending = host
        .load_order_reflection(account_id, order_id, None)
        .unwrap();
    let mut result = None;
    crate::service::work_queue::wait_until("load unknown-lineage order journal", || {
        result = pending.poll_or(|| Err(PaperHostError::StoreUnavailable));
        result.is_some()
    });
    let entries = result.unwrap().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry.description.as_deref(), Some("entry note"));
}

#[test]
fn failed_order_save_does_not_take_over_a_mirrored_account() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = account(&mut host);
    {
        let store = store.lock().unwrap();
        store
            .set_paper_owner(&id.to_string(), Some("other-mac"))
            .unwrap();
    }
    host.reload();
    assert!(host.owned_elsewhere(id).is_some());
    {
        let store = store.lock().unwrap();
        store
            .raw_connection()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_paper_order BEFORE INSERT ON paper_order
             BEGIN SELECT RAISE(ABORT, 'order write failed'); END;
             CREATE TEMP TRIGGER fail_owner_restore BEFORE INSERT ON paper_account_local
             BEGIN SELECT RAISE(ABORT, 'owner write failed'); END;",
            )
            .unwrap();
    }
    let mut request = market_request(id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(100.0);
    assert!(host.submit(request).is_err());
    assert!(host.snapshot().orders.is_empty());
    assert!(host.owned_elsewhere(id).is_some());
    let store = store.lock().unwrap();
    assert_eq!(
        store.paper_owner(&id.to_string()).unwrap().as_deref(),
        Some("other-mac")
    );
    assert!(store.paper_trading().unwrap().orders.is_empty());
}

#[test]
fn grouped_bracket_edit_is_persisted_as_one_paper_snapshot() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    let now = now_ms();
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".to_owned(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now,
        is_market_open: true,
    })
    .unwrap();
    let mut request = market_request(account_id);
    request.take_profit = Some(120.0);
    request.stop_loss = Some(50.0);
    host.submit(request).unwrap();
    let bracket = host.snapshot().working_brackets(account_id).remove(0);
    let revision = host.revision();

    host.modify_bracket(bracket.edit(Some(125.0), Some(45.0)).unwrap())
        .unwrap();

    assert!(host.revision() > revision);
    let stored = store.lock().unwrap().paper_trading().unwrap();
    let bracket = stored.working_brackets(account_id).remove(0);
    assert_eq!(
        bracket.take_profit.as_ref().map(|leg| leg.price),
        Some(125.0)
    );
    assert_eq!(bracket.stop_loss.as_ref().map(|leg| leg.price), Some(45.0));
}

#[test]
fn adding_a_missing_bracket_leg_is_persisted_and_invalid_edits_leave_it_unchanged() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".to_owned(),
        bid: Some(99.5),
        ask: Some(100.5),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let mut request = market_request(account_id);
    request.take_profit = Some(120.0);
    host.submit(request).unwrap();
    let bracket = host.snapshot().working_brackets(account_id).remove(0);
    host.modify_bracket(bracket.edit(None, Some(50.0)).unwrap())
        .unwrap();
    let stored = store.lock().unwrap().paper_trading().unwrap();
    let bracket = stored.working_brackets(account_id).remove(0);
    assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 50.0);
    let before = host.snapshot().clone();
    assert!(
        host.modify_bracket(bracket.edit(None, Some(130.0)).unwrap())
            .is_err()
    );
    assert_eq!(host.snapshot(), &before);
    assert_eq!(store.lock().unwrap().paper_trading().unwrap(), before);
}

#[test]
fn pending_entry_protection_survives_restart_before_filling() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    let mut request = market_request(account_id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(100.0);
    request.take_profit = Some(120.0);
    request.stop_loss = Some(50.0);
    let parent = host.submit(request).unwrap();
    assert!(host.snapshot().orders.iter().any(|order| {
        order.parent_order_id == Some(parent) && order.status == PaperOrderStatus::AwaitingParent
    }));
    let expected = host.snapshot().pending_brackets(account_id).remove(0);
    let edit = crate::model::paper::PaperPendingBracketEdit {
        expected,
        role: crate::model::paper::PaperOrderRole::TakeProfit,
        price: Some(125.0),
    };
    host.modify_pending_bracket(edit.clone()).unwrap();
    let saved = host.snapshot().clone();
    assert!(host.modify_pending_bracket(edit).is_err());
    assert_eq!(host.snapshot(), &saved);
    assert_eq!(store.lock().unwrap().paper_trading().unwrap(), saved);
    drop(host);
    let mut restored = PaperHost::load(store);
    restored
        .process_quote(PaperQuote {
            instrument_key: "Binance:BTCUSDT".to_owned(),
            bid: Some(94.5),
            ask: Some(95.0),
            last: Some(95.0),
            timestamp: now_ms(),
            is_market_open: true,
        })
        .unwrap();
    let bracket = restored.snapshot().working_brackets(account_id).remove(0);
    assert_eq!(bracket.take_profit.as_ref().unwrap().price, 125.0);
    assert_eq!(bracket.stop_loss.as_ref().unwrap().price, 50.0);
}

#[test]
fn a_tick_that_fills_nothing_changes_no_list_and_saves_nothing() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let account_id = account(&mut host);
    let key = "Binance:BTCUSDT";
    let tick = |last: f64, timestamp: i64| PaperQuote {
        instrument_key: key.to_owned(),
        bid: None,
        ask: None,
        last: Some(last),
        timestamp,
        is_market_open: true,
    };
    let now = crate::clock::now_ms();
    let before = host.revision();
    host.process_quote(tick(100.0, now)).unwrap();
    host.process_quote(tick(101.0, now + 1)).unwrap();
    assert_eq!(
        host.revision(),
        before,
        "no order to evaluate: only the mark moves"
    );
    assert_eq!(host.snapshot().quotes[key].last, Some(101.0));
    assert!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .quotes
            .is_empty(),
        "a bare tick is not saved"
    );

    // With a resting order the tick is evaluated, but while nothing fills nothing is saved
    // or counted either.
    let mut request = market_request(account_id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(50.0);
    host.submit(request).unwrap();
    let after_submit = host.revision();
    host.process_quote(tick(102.0, now + 2)).unwrap();
    assert_eq!(host.revision(), after_submit);
    assert_eq!(host.snapshot().quotes[key].last, Some(102.0));

    // A tick that fills it is saved and counted.
    host.process_quote(tick(40.0, now + 3)).unwrap();
    assert!(host.revision() > after_submit);
    assert_eq!(host.snapshot().positions.len(), 1);
    assert_eq!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .positions
            .len(),
        1
    );
}

#[test]
fn data_that_disagrees_with_itself_is_not_loaded() {
    let store = store();
    {
        let mut host = PaperHost::load(store.clone());
        let id = account(&mut host);
        host.submit(market_request(id)).ok();
    }
    {
        let guard = store.lock().unwrap();
        let mut snapshot = guard.paper_trading().unwrap();
        snapshot.accounts[0].id = 424_242;
        guard.save_paper_trading(&snapshot).unwrap();
    }
    let mut host = PaperHost::load(store);
    assert!(host.load_failed(), "orders now point at a missing account");
    assert!(matches!(
        host.last_error(),
        Some(PaperHostError::Integrity(_))
    ));
    assert!(host.submit(market_request(424_242)).is_err());
}

/// `cargo test --lib paper_host_cost -- --ignored --nocapture`
#[test]
#[ignore = "timing"]
fn paper_host_cost() {
    use std::time::Instant;
    for fills in [100usize, 1_000, 5_000] {
        let store = store();
        let mut host = PaperHost::load(store.clone());
        let id = account(&mut host);
        let key = "Binance:BTCUSDT";
        let now = crate::clock::now_ms();
        let tick = |last: f64, n: i64| PaperQuote {
            instrument_key: key.to_owned(),
            bid: Some(last - 0.5),
            ask: Some(last + 0.5),
            last: Some(last),
            timestamp: now + n,
            is_market_open: true,
        };
        host.process_quote(tick(100.0, 0)).unwrap();
        // Build the history inside one engine, then save it once.
        let mut engine = PaperTradingEngine::new(host.snapshot().clone());
        for index in 0..fills {
            let mut request = market_request(id);
            request.side = if index % 2 == 0 {
                PaperOrderSide::Buy
            } else {
                PaperOrderSide::Sell
            };
            engine.submit(request).unwrap();
        }
        store
            .lock()
            .unwrap()
            .save_paper_trading(engine.snapshot())
            .unwrap();
        let mut host = PaperHost::load(store.clone());
        host.process_quote(tick(100.0, 1_000_000)).unwrap();

        let started = Instant::now();
        for n in 0..100 {
            host.process_quote(tick(100.0 + n as f64, 2_000_000 + n))
                .unwrap();
        }
        let bare_tick = started.elapsed() / 100;

        let mut request = market_request(id);
        request.kind = PaperOrderType::Limit;
        request.limit_price = Some(50.0);
        let started = Instant::now();
        host.submit(request).unwrap();
        let submit = started.elapsed();

        let started = Instant::now();
        for n in 0..10 {
            host.process_quote(tick(100.0 + n as f64, 3_000_000 + n))
                .unwrap();
        }
        let evaluated_tick = started.elapsed() / 10;

        let started = Instant::now();
        let view = crate::ui::paper::panel::PanelView::build(&host);
        let build_view = started.elapsed();
        println!(
            "{fills:>5} fills: bare tick {bare_tick:?}, tick with a working order {evaluated_tick:?}, submit {submit:?}, panel view build {build_view:?} ({} events)",
            view.events.len()
        );
    }
}

#[test]
fn tracks_only_instruments_with_a_working_order_or_a_position() {
    let mut host = PaperHost::load(store());
    let account_id = account(&mut host);
    let instrument = PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance);
    assert!(!host.tracks(&instrument.key));

    host.process_quote(PaperQuote {
        instrument_key: instrument.key.clone(),
        bid: None,
        ask: None,
        last: Some(100.0),
        timestamp: crate::clock::now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let mut request = market_request(account_id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(50.0);
    let order = host.submit(request).unwrap();
    assert!(host.tracks(&instrument.key), "a resting order is tracked");
    assert!(!host.tracks("binance:ETHUSDT"));

    host.cancel(order).unwrap();
    assert!(!host.tracks(&instrument.key));

    host.submit(market_request(account_id)).unwrap();
    assert!(host.tracks(&instrument.key), "an open position is tracked");
}

#[test]
fn the_note_for_a_mirrored_account_names_the_mac_or_says_it_is_paused() {
    let named = Elsewhere {
        name: "Studio".into(),
        paused: false,
    };
    assert_eq!(
        owner_text(&named),
        "Running on Studio. Placing an order here takes it over."
    );
    let unknown = Elsewhere {
        name: String::new(),
        paused: false,
    };
    assert!(owner_text(&unknown).starts_with("Running on another Mac."));
    let paused = Elsewhere {
        name: String::new(),
        paused: true,
    };
    assert!(owner_text(&paused).starts_with("Paused"));
}

#[test]
fn reload_picks_up_what_sync_wrote_and_keeps_live_quotes() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = host
        .create_account(
            "Mine",
            PaperCurrency::Usd,
            1_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(1.0),
        ask: Some(2.0),
        last: Some(1.5),
        timestamp: 5,
        is_market_open: true,
    })
    .unwrap();
    {
        let guard = store.lock().unwrap();
        let mut snapshot = guard.paper_trading().unwrap();
        snapshot
            .accounts
            .push(crate::model::paper::PaperAccount::new(77, "From iCloud", 1));
        snapshot.selected_account_id = Some(999);
        guard.save_paper_trading(&snapshot).unwrap();
        guard.set_paper_owner("77", Some("other-mac")).unwrap();
    }
    host.reload();
    assert_eq!(host.snapshot().accounts.len(), 2);
    assert_eq!(host.snapshot().selected_account_id, Some(id));
    assert!(host.snapshot().quotes.contains_key("Binance:BTCUSDT"));
    assert!(host.owned_elsewhere(77).is_some());
    assert!(host.owned_elsewhere(id).is_none());
}

#[test]
fn account_mutations_are_durable() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let first = account(&mut host);
    let second = host
        .create_account(
            "Second",
            PaperCurrency::Eur,
            50_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    host.select_account(first).unwrap();
    host.delete_account(first).unwrap();

    assert_eq!(host.snapshot().selected_account_id, Some(second));
    assert_eq!(
        store.lock().unwrap().paper_trading().unwrap(),
        *host.snapshot()
    );
}

#[test]
fn default_account_is_created_once_and_persisted() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = host.ensure_default_account().unwrap().expect("new account");
    assert_eq!(host.ensure_default_account().unwrap(), None);
    assert_eq!(host.snapshot().selected_account_id, Some(id));
    assert_eq!(host.snapshot().accounts[0].name, "Paper Trading");
    assert_eq!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .accounts
            .len(),
        1
    );
}

#[test]
fn a_rejected_order_is_saved_before_its_error_is_returned() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = account(&mut host);
    let error = host.submit(market_request(id)).expect_err("no quote");
    assert!(matches!(
        error,
        PaperHostError::Engine(PaperTradingError::NoMarketData)
    ));
    assert_eq!(host.snapshot().orders.len(), 1);
    assert_eq!(host.snapshot().orders[0].status, PaperOrderStatus::Rejected);
    assert_eq!(
        store.lock().unwrap().paper_trading().unwrap().orders[0].status,
        PaperOrderStatus::Rejected
    );
}

#[test]
fn quotes_and_fills_persist_together() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(49_999.0),
        ask: Some(50_001.0),
        last: Some(50_000.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    host.submit(market_request(id)).unwrap();

    assert_eq!(host.snapshot().positions.len(), 1);
    assert_eq!(host.snapshot().fills.len(), 1);
    assert_eq!(
        store.lock().unwrap().paper_trading().unwrap(),
        *host.snapshot()
    );
}

#[test]
fn a_quote_that_crosses_a_working_order_persists_the_fill() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    let id = account(&mut host);
    let initial_timestamp = now_ms();
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: None,
        ask: None,
        last: Some(50_000.0),
        timestamp: initial_timestamp,
        is_market_open: true,
    })
    .unwrap();
    let mut request = market_request(id);
    request.kind = PaperOrderType::Limit;
    request.limit_price = Some(40_000.0);
    host.submit(request).expect("working limit");
    assert!(host.snapshot().orders[0].status.is_working());

    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: None,
        ask: None,
        last: Some(39_000.0),
        timestamp: now_ms() + 1_000,
        is_market_open: true,
    })
    .expect("crossing quote");

    assert_eq!(host.snapshot().orders[0].status, PaperOrderStatus::Filled);
    assert_eq!(
        store.lock().unwrap().paper_trading().unwrap(),
        *host.snapshot()
    );
}

#[test]
fn marks_use_the_executable_side_and_returns_use_entry_value() {
    let store = store();
    let mut host = PaperHost::load(store);
    let id = account(&mut host);
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(90.0),
        ask: Some(110.0),
        last: Some(100.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let instrument = PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance);
    let long = PaperPosition {
        account_id: id,
        entry_order_ids: None,
        instrument: instrument.clone(),
        signed_quantity: 2.0,
        average_entry_price: 100.0,
        realized_gross_pnl: 0.0,
        commissions: 0.0,
        opened_at: now_ms(),
        updated_at: now_ms(),
    };
    let short = PaperPosition {
        signed_quantity: -2.0,
        ..long.clone()
    };

    assert_eq!(host.mark(&long), Some(90.0));
    assert_eq!(host.mark(&short), Some(110.0));
    assert_eq!(host.return_ratio(&long), Some(-0.1));
    assert_eq!(host.return_ratio(&short), Some(-0.1));
}

#[test]
fn restored_quotes_are_discarded_as_stale() {
    let store = store();
    let mut host = PaperHost::load(store.clone());
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(49_999.0),
        ask: Some(50_001.0),
        last: Some(50_000.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    assert!(!host.snapshot().quotes.is_empty());
    assert!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .quotes
            .is_empty(),
        "a mark with no working order stays transient"
    );

    let restored = PaperHost::load(store);
    assert!(restored.snapshot().quotes.is_empty());
}

mod fill_sound {
    use super::*;
    use crate::model::paper::prefs::PaperPrefs;
    use crate::service::sound::{Sound, Sounder};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY: &str = "Binance:BTCUSDT";

    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl Counting {
        fn played(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl Sounder for Counting {
        fn play(&self, sound: Sound) {
            assert_eq!(sound, Sound::OrderFilled);
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        fn play_alert(&self, _: crate::model::alert::AlertSoundChoice) {
            panic!("a paper fill never plays a price-alert sound");
        }
    }

    fn quote(last: f64, offset: i64) -> PaperQuote {
        PaperQuote {
            instrument_key: KEY.into(),
            bid: None,
            ask: None,
            last: Some(last),
            timestamp: now_ms() + offset,
            is_market_open: true,
        }
    }

    fn small_market(account_id: u64) -> PaperOrderRequest {
        let mut request = market_request(account_id);
        request.quantity = 0.1;
        request
    }

    fn limit_buy(account_id: u64, price: f64) -> PaperOrderRequest {
        let mut request = market_request(account_id);
        request.kind = PaperOrderType::Limit;
        request.limit_price = Some(price);
        request
    }

    #[test]
    fn a_market_order_counts_one_fill() {
        let mut host = PaperHost::load(store());
        let id = account(&mut host);
        host.process_quote(quote(50_000.0, 0)).unwrap();
        assert_eq!(host.drain_fills(), 0, "a mark is not a fill");
        host.submit(market_request(id)).unwrap();
        assert_eq!(host.drain_fills(), 1);
        assert_eq!(host.drain_fills(), 0, "each fill is taken once");
    }

    #[test]
    fn a_limit_order_counts_once_when_a_quote_crosses_it() {
        let mut host = PaperHost::load(store());
        let id = account(&mut host);
        host.process_quote(quote(50_000.0, 0)).unwrap();
        host.submit(limit_buy(id, 40_000.0)).unwrap();
        assert_eq!(host.drain_fills(), 0, "resting is not filled");
        host.process_quote(quote(45_000.0, 500)).unwrap();
        assert_eq!(host.drain_fills(), 0, "not crossed yet");
        host.process_quote(quote(39_000.0, 1_000)).unwrap();
        assert_eq!(host.drain_fills(), 1);
        host.process_quote(quote(38_000.0, 1_500)).unwrap();
        assert_eq!(host.drain_fills(), 0);
    }

    #[test]
    fn a_reload_of_what_another_mac_filled_counts_nothing() {
        let store = store();
        let mut other = PaperHost::load(store.clone());
        let id = account(&mut other);
        other.process_quote(quote(50_000.0, 0)).unwrap();
        other.submit(market_request(id)).unwrap();
        assert_eq!(other.snapshot().fills.len(), 1);

        let mut host = PaperHost::load(store);
        host.reload();
        assert_eq!(host.snapshot().fills.len(), 1);
        assert_eq!(host.drain_fills(), 0);
    }

    #[test]
    fn an_account_another_mac_runs_is_not_filled_here() {
        let store = store();
        let mut host = PaperHost::load(store.clone());
        let id = account(&mut host);
        host.process_quote(quote(50_000.0, 0)).unwrap();
        host.submit(limit_buy(id, 40_000.0)).unwrap();
        store
            .lock()
            .unwrap()
            .set_paper_owner(&id.to_string(), Some("other-mac"))
            .unwrap();
        host.reload();
        host.process_quote(quote(39_000.0, 1_000)).unwrap();
        assert_eq!(host.drain_fills(), 0);
        assert!(host.snapshot().orders[0].status.is_working());
    }

    #[test]
    fn the_choice_is_on_by_default_and_remembered() {
        let store = store();
        let mut host = PaperHost::load(store.clone());
        assert!(host.prefs().fill_sound);
        let muted = PaperPrefs { fill_sound: false };
        host.set_prefs(&store.lock().unwrap(), muted).unwrap();
        assert_eq!(host.prefs(), muted);
        assert_eq!(PaperHost::load(store).prefs(), muted);
    }

    #[test]
    fn a_burst_of_fills_plays_once_and_a_muted_host_never_plays() {
        let store = store();
        let mut host = PaperHost::load(store.clone());
        let id = account(&mut host);
        host.process_quote(quote(50_000.0, 0)).unwrap();
        let sounder = Counting::default();

        host.announce_fills(&sounder);
        assert_eq!(sounder.played(), 0, "nothing was filled");

        host.submit(small_market(id)).unwrap();
        host.submit(small_market(id)).unwrap();
        host.announce_fills(&sounder);
        assert_eq!(sounder.played(), 1, "two fills, one sound");
        host.announce_fills(&sounder);
        assert_eq!(sounder.played(), 1);

        host.set_prefs(&store.lock().unwrap(), PaperPrefs { fill_sound: false })
            .unwrap();
        host.submit(small_market(id)).unwrap();
        host.announce_fills(&sounder);
        assert_eq!(sounder.played(), 1, "muted");
        host.set_prefs(&store.lock().unwrap(), PaperPrefs::default())
            .unwrap();
        host.announce_fills(&sounder);
        assert_eq!(
            sounder.played(),
            1,
            "a fill heard-as-muted is not played later"
        );
    }
}

#[test]
fn the_owner_line_follows_the_language_and_keeps_the_mac_name() {
    use crate::i18n::{Locale, with_locale};
    use crate::store::sync::Elsewhere;
    let named = Elsewhere {
        name: "Studio".to_owned(),
        paused: false,
    };
    let english = owner_text(&named);
    let pseudo = with_locale(Locale::PSEUDO, || owner_text(&named));
    assert_ne!(english, pseudo);
    assert!(pseudo.contains("Studio"));
}

/// A dollar account holding a euro position, as a build that priced every market in dollars saved
/// it.
fn save_euro_position_in_a_dollar_account(store: &SharedStore) -> u64 {
    let mut host = PaperHost::load(store.clone());
    let id = host
        .create_account(
            "Euro",
            PaperCurrency::Eur,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    host.process_quote(PaperQuote {
        instrument_key: "Coinbase:BTC-EUR".to_owned(),
        bid: None,
        ask: None,
        last: Some(55_197.0),
        timestamp: now_ms(),
        is_market_open: true,
    })
    .unwrap();
    let mut request = market_request(id);
    request.instrument = PaperInstrument::chart("BTC-EUR", "BTC-EUR", DataSource::Coinbase);
    request.quantity = 0.1;
    host.submit(request).unwrap();
    let mut snapshot = host.snapshot().clone();
    snapshot.accounts[0].base_currency = PaperCurrency::Usd;
    store.lock().unwrap().save_paper_trading(&snapshot).unwrap();
    id
}

#[test]
fn loading_retires_a_position_in_another_currency_and_saves_it() {
    let store = store();
    let id = save_euro_position_in_a_dollar_account(&store);

    let host = PaperHost::load(store.clone());

    assert!(host.snapshot().positions.is_empty());
    assert_eq!(host.metrics(id).position_margin, 0.0);
    assert!(host.last_error().is_none());
    assert!(
        store
            .lock()
            .unwrap()
            .paper_trading()
            .unwrap()
            .positions
            .is_empty()
    );
}

#[test]
fn a_mirror_is_left_alone_until_it_is_taken_over() {
    let store = store();
    let id = save_euro_position_in_a_dollar_account(&store);
    store
        .lock()
        .unwrap()
        .set_paper_owner(&id.to_string(), Some("other-mac"))
        .unwrap();

    let mut host = PaperHost::load(store.clone());
    assert_eq!(host.snapshot().positions.len(), 1);

    // Any action takes the account over, and the sweep runs first.
    host.submit(market_request(id)).unwrap_err();
    assert!(host.snapshot().positions.is_empty());
    assert!(host.owned_elsewhere(id).is_none());
}
