//! The paper venue offers only markets its account can book. A file of its own: the venue's code
//! names no particular exchange.

use std::sync::{Arc, Mutex};

use degenview_brokers::MarketRef;

use super::backend::PaperBackend;
use crate::host::paper::PaperHost;
use crate::store::Store;
use crate::trading::backend::TradingBackend;
use crate::trading::model::{MarketAccess, UnavailableKind};

#[test]
fn a_ticket_submits_its_reflection_with_the_paper_order() {
    use crate::model::paper::trade_journal::TradeJournalAnchor;
    use crate::trading::draft::TradeDraft;
    use degenview_brokers::Side;

    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let host = Arc::new(Mutex::new(PaperHost::load(store)));
    let account = host
        .lock()
        .unwrap()
        .ensure_default_account()
        .unwrap()
        .unwrap();
    let backend = PaperBackend::new(host.clone());
    let market = MarketRef {
        source: "binance".into(),
        symbol: "BTCUSDT".into(),
    };
    let mut draft = TradeDraft::new(Side::Buy);
    draft.size_text = "1".into();
    draft.price_text = "100".into();
    assert!(backend.supports_order_reflections());
    let submitted = backend
        .submit_with_reflection(&market, &draft, &backend.binding(), "My plan", None)
        .wait()
        .unwrap();
    let order_id = submitted.id.parse().unwrap();
    let host = host.lock().unwrap();
    let entry = host
        .trade_reflection(account, TradeJournalAnchor::Order(order_id))
        .unwrap()
        .unwrap();
    assert_eq!(entry.description.as_deref(), Some("My plan"));
}

#[test]
fn a_ticket_can_submit_an_image_without_text_and_rejects_an_invalid_image_atomically() {
    use crate::model::paper::trade_journal::{DraftImage, TradeJournalAnchor};
    use crate::trading::draft::TradeDraft;
    use degenview_brokers::Side;

    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let host = Arc::new(Mutex::new(PaperHost::load(store.clone())));
    let account = host
        .lock()
        .unwrap()
        .ensure_default_account()
        .unwrap()
        .unwrap();
    let backend = PaperBackend::new(host.clone());
    let market = MarketRef {
        source: "binance".into(),
        symbol: "BTCUSDT".into(),
    };
    let mut draft = TradeDraft::new(Side::Buy);
    draft.size_text = "1".into();
    draft.price_text = "100".into();
    let png: &[u8] = include_bytes!("../../../assets/brand/DegenView-512-rounded.png");
    let image = DraftImage {
        png: Arc::from(png),
        captured_at: 42,
    };
    let submitted = backend
        .submit_with_reflection(&market, &draft, &backend.binding(), "", Some(&image))
        .wait()
        .unwrap();
    let anchor = TradeJournalAnchor::Order(submitted.id.parse().unwrap());
    let guard = store.lock().unwrap();
    let entry = guard
        .paper_trade_reflection(account, anchor)
        .unwrap()
        .unwrap();
    assert_eq!(entry.description, None);
    assert_eq!(entry.image_captured_at, Some(42));
    assert_eq!(
        guard.paper_trade_image(account, anchor).unwrap().unwrap(),
        png
    );
    drop(guard);
    let before = host.lock().unwrap().snapshot().orders.len();
    let invalid = DraftImage {
        png: Arc::from(b"invalid".as_slice()),
        captured_at: 43,
    };
    assert!(
        backend
            .submit_with_reflection(&market, &draft, &backend.binding(), "text", Some(&invalid))
            .wait()
            .is_err()
    );
    assert_eq!(host.lock().unwrap().snapshot().orders.len(), before);
}

#[test]
fn the_ticket_refuses_a_market_in_money_the_account_does_not_hold() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().expect("store")));
    let host = Arc::new(Mutex::new(PaperHost::load(store)));
    let backend = PaperBackend::new(host.clone());
    host.lock()
        .unwrap()
        .ensure_default_account()
        .expect("account");
    let market = |symbol: &str| MarketRef {
        source: "coinbase".to_owned(),
        symbol: symbol.to_owned(),
    };

    match backend.market(&market("BTC-EUR")) {
        MarketAccess::Unavailable(reason) => {
            assert_eq!(reason.kind, UnavailableKind::NotThisVenue);
            assert!(reason.text.contains("EUR paper account"), "{}", reason.text);
        }
        MarketAccess::Ready(_) => panic!("a euro market in a dollar account"),
    }
    match backend.market(&market("BTC-USD")) {
        MarketAccess::Ready(rules) => assert_eq!(rules.quote_asset, "USD"),
        MarketAccess::Unavailable(reason) => panic!("{}", reason.text),
    }
}

/// A future's step is not always one in its last place: gold is written `2,650.10` and steps by
/// 0.1, and a Treasury's step has more places than its price.
#[test]
fn a_future_is_offered_in_its_exchanges_step_and_written_in_its_own_places() {
    let store = Arc::new(Mutex::new(Store::open_in_memory().expect("store")));
    let host = Arc::new(Mutex::new(PaperHost::load(store)));
    let backend = PaperBackend::new(host.clone());
    host.lock()
        .unwrap()
        .ensure_default_account()
        .expect("account");
    for (symbol, step, precision) in [
        ("ES=F", "0.25", "0.01"),
        ("GC=F", "0.1", "0.01"),
        ("ZT=F", "0.00390625", "0.00001"),
        ("YM=F", "1", "1"),
    ] {
        let market = MarketRef {
            source: "yahoo".to_owned(),
            symbol: symbol.to_owned(),
        };
        match backend.market(&market) {
            MarketAccess::Ready(rules) => {
                assert_eq!(rules.price_increment, step.parse().unwrap(), "{symbol}");
                assert_eq!(
                    rules.price_precision,
                    precision.parse().unwrap(),
                    "{symbol}"
                );
            }
            MarketAccess::Unavailable(reason) => panic!("{symbol}: {}", reason.text),
        }
    }
}
