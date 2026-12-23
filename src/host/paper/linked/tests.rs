use super::*;
use crate::host::trade_suggestion::UnrestrictedTestPermit;
use crate::model::paper::{
    PaperAccountSettings, PaperCurrency, PaperInstrument, PaperOrderSide, PaperOrderType,
    PaperQuote, PaperTimeInForce,
};
use crate::model::trade_suggestion::{
    DecisionCommand, DecisionOutcome, EntryType, EntryWindow, Prices, RunCursor, RunKey, Side,
    SignalTerms, Suggestion,
};
use crate::store::{SharedStore, Store};
use degenview_market_core::{DataSource, lock::lock};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn fixture() -> (
    PaperHost,
    SharedStore,
    PaperOrderRequest,
    SignalKey,
    DecisionEvidence,
    i64,
) {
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
    let now = crate::clock::now_ms();
    let run = RunKey {
        instance_id: "instance".into(),
        revision: "revision".into(),
        listing: degenview_market_core::InstrumentId::new(DataSource::Binance, "BTCUSDT").key(),
        timeframe: "1m".into(),
        session: "regular".into(),
    };
    let key = SignalKey {
        run: run.clone(),
        rule_id: "long".into(),
        close_ms: now - 1_000,
    };
    let entry = Suggestion {
        key: key.clone(),
        terms: SignalTerms {
            script_name: "test".into(),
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
            reason: String::new(),
            inputs: BTreeMap::new(),
        },
        observed_ms: now,
        window: EntryWindow::new(key.close_ms, 30, 0).unwrap(),
        paper_link: None,
    };
    let cursor = RunCursor {
        close_ms: key.close_ms,
        rules: BTreeMap::new(),
    };
    let proof = DecisionEvidence {
        run: run.clone(),
        cursor: cursor.clone(),
        observed_at_ms: now,
        fresh_until_ms: now + 60_000,
    };
    {
        let store = lock(&store);
        store
            .commit_suggestion_batch(&run, None, &cursor, &[entry], &[])
            .unwrap();
        assert_eq!(
            store
                .decide_suggestion(&key, DecisionCommand::Accept, Some(&proof), now)
                .unwrap(),
            DecisionOutcome::Accepted { at_ms: now }
        );
    }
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
    (host, store, request, key, proof, now)
}

#[test]
fn linked_submission_is_published_once_and_survives_reload() {
    let (mut host, store, request, key, proof, now) = fixture();
    let result = host
        .submit_suggestion_with_clock(
            request.clone(),
            &key,
            &proof,
            &UnrestrictedTestPermit,
            || now,
        )
        .unwrap();
    let PaperCommit::Linked(link) = result else {
        panic!("expected linked order");
    };
    assert_eq!(host.snapshot().orders.len(), 3);
    assert_eq!(
        lock(&store).suggestion(&key).unwrap().unwrap().paper_link,
        Some(link.clone())
    );
    assert_eq!(
        host.submit_suggestion_with_clock(request, &key, &proof, &UnrestrictedTestPermit, || now)
            .unwrap(),
        PaperCommit::AlreadyLinked(link)
    );
    let reloaded = PaperHost::load(store);
    assert_eq!(reloaded.snapshot().orders.len(), 3);
}

#[test]
fn failed_takeover_rolls_back_the_link_and_order() {
    let (mut host, store, request, key, proof, now) = fixture();
    {
        let store = lock(&store);
        store
            .set_paper_owner(&request.account_id.to_string(), Some("other-mac"))
            .unwrap();
    }
    host.reload();
    assert!(host.owned_elsewhere(request.account_id).is_some());
    {
        let store = lock(&store);
        store.raw_connection().execute_batch("CREATE TEMP TRIGGER fail_owner_delete BEFORE DELETE ON paper_account_local BEGIN SELECT RAISE(ABORT, 'takeover failed'); END;").unwrap();
    }
    assert!(
        host.submit_suggestion_with_clock(
            request.clone(),
            &key,
            &proof,
            &UnrestrictedTestPermit,
            || now
        )
        .is_err()
    );
    assert!(host.snapshot().orders.is_empty());
    assert!(host.owned_elsewhere(request.account_id).is_some());
    let store = lock(&store);
    assert_eq!(
        store
            .paper_owner(&request.account_id.to_string())
            .unwrap()
            .as_deref(),
        Some("other-mac")
    );
    assert!(store.paper_trading().unwrap().orders.is_empty());
    assert!(
        store
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_none()
    );
}

#[test]
fn linked_submission_refuses_stale_proof_and_missing_protection() {
    let (mut host, store, mut request, key, proof, now) = fixture();
    assert_eq!(
        host.submit_suggestion_with_clock(
            request.clone(),
            &key,
            &proof,
            &UnrestrictedTestPermit,
            || proof.fresh_until_ms
        )
        .unwrap(),
        PaperCommit::Stale
    );
    request.stop_loss = None;
    assert_eq!(
        host.submit_suggestion_with_clock(request, &key, &proof, &UnrestrictedTestPermit, || now)
            .unwrap(),
        PaperCommit::InvalidOrder
    );
    assert!(host.snapshot().orders.is_empty());
    assert!(lock(&store).paper_trading().unwrap().orders.is_empty());
}

#[test]
fn linked_submission_refuses_a_revoked_workspace() {
    struct Revoked;
    impl CommitPermit for Revoked {
        fn with_permit(
            &self,
            _: CommitPurpose,
            transaction: &mut dyn FnMut(
                &mut dyn FnMut() -> Result<(), MonitorError>,
            ) -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError> {
            transaction(&mut || Err(MonitorError::Obsolete))
        }
    }
    let (mut host, store, request, key, proof, now) = fixture();
    assert!(matches!(
        host.submit_suggestion_with_clock(request, &key, &proof, &Revoked, || now),
        Err(LinkedSubmissionError::Monitor(MonitorError::Obsolete))
    ));
    assert!(host.snapshot().orders.is_empty());
    let store = lock(&store);
    assert!(store.paper_trading().unwrap().orders.is_empty());
    assert!(
        store
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .paper_link
            .is_none()
    );
}
