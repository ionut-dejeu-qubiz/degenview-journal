use super::*;
use crate::clock::now_ms;
use crate::model::paper::{PaperAccountSettings, PaperCurrency, PaperQuote};
use crate::model::trade_suggestion::{EntryWindow, Expiry, ExpiryReason, Prices, RunKey};
use crate::store::Store;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn fixture(side: SuggestionSide, kind: EntryType) -> (Suggestion, MarketRef, PaperHost, u64, i64) {
    let now = now_ms();
    let market = MarketRef {
        source: "binance".into(),
        symbol: "BTCUSDT".into(),
    };
    let prices = match side {
        SuggestionSide::Long => Prices {
            entry: 100.12345678,
            stop_loss: 90.0,
            take_profit: 120.0,
        },
        SuggestionSide::Short => Prices {
            entry: 100.12345678,
            stop_loss: 110.0,
            take_profit: 80.0,
        },
    };
    let mut window = EntryWindow::new(now - 1_000, 30, 3).unwrap();
    assert!(window.accept(now));
    let entry = Suggestion {
        key: SignalKey {
            run: RunKey {
                instance_id: "chart-script".into(),
                revision: "revision".into(),
                listing: InstrumentId::new(DataSource::Binance, "BTCUSDT").key(),
                timeframe: "1m".into(),
                session: "regular".into(),
            },
            rule_id: "test".into(),
            close_ms: now - 1_000,
        },
        terms: SignalTerms {
            script_name: "Test".into(),
            side,
            entry_type: kind,
            prices,
            quote_currency: "USDT".into(),
            ttl_minutes: 30,
            max_bars: 3,
            reason: String::new(),
            inputs: BTreeMap::new(),
        },
        observed_ms: now,
        window,
        paper_link: None,
    };
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut host = PaperHost::load(store);
    let account = host
        .create_account(
            "Test",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    host.process_quote(PaperQuote {
        instrument_key: "Binance:BTCUSDT".into(),
        bid: Some(99.0),
        ask: Some(101.0),
        last: Some(100.0),
        timestamp: now,
        is_market_open: true,
    })
    .unwrap();
    (entry, market, host, account, now)
}

fn context<'a>(market: &'a MarketRef, account_id: u64, now_ms: i64) -> TicketContext<'a> {
    TicketContext {
        venue: TradingVenue::Paper,
        market,
        chart_id: 7,
        account_id,
        now_ms,
    }
}

#[test]
fn review_preserves_frozen_prices_and_requires_a_new_review_after_an_edit() {
    let (entry, market, host, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    assert_eq!(ticket.draft.price_text, "100.12345678");
    assert!(ticket.draft.size_text.is_empty());
    assert!(matches!(
        ticket.review(&entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::InvalidDraft)
    ));
    ticket.draft.size_text = "1".into();
    let review = ticket
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    let request = ticket
        .submission_request(&review, &entry, &context(&market, account, now), &host)
        .unwrap();
    assert_eq!(request.limit_price, Some(100.12345678));
    assert_eq!(request.stop_loss, Some(90.0));
    assert_eq!(request.take_profit, Some(120.0));
    assert!(host.snapshot().orders.is_empty());
    ticket.draft.take_profit_text = "125".into();
    assert!(matches!(
        ticket.submission_request(&review, &entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::ReviewChanged)
    ));
    let updated = ticket
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    assert_eq!(
        ticket
            .submission_request(&updated, &entry, &context(&market, account, now), &host)
            .unwrap()
            .take_profit,
        Some(125.0)
    );
}

#[test]
fn staged_suggestion_cannot_use_the_generic_submission_path() {
    let (entry, market, _, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    let mut sheet = crate::ui::trade::order_sheet::SheetState::default();
    sheet.start_suggestion(&ticket);
    assert_eq!(sheet.draft.price_text, "100.12345678");
    assert_eq!(sheet.chart_draft_market(TradingVenue::Paper), Some(market));
    assert!(!sheet.permits_generic_submission());
    sheet.start(Side::Buy, Some(OrderClass::Limit), None);
    assert!(sheet.permits_generic_submission());
}

#[test]
fn context_and_protection_cannot_fall_back_to_another_order() {
    let (entry, market, host, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let other_market = MarketRef {
        source: "binance".into(),
        symbol: "ETHUSDT".into(),
    };
    assert!(matches!(
        SuggestionTicket::prepare(&entry, other_market.clone(), 7, account, now),
        Err(SuggestionTicketError::ContextChanged)
    ));
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    ticket.draft.size_text = "1".into();
    let mut ctx = context(&market, account, now);
    ctx.venue = TradingVenue::Broker(degenview_brokers::BrokerId::new("test"));
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::ContextChanged)
    ));
    ctx.venue = TradingVenue::Paper;
    ctx.market = &other_market;
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::ContextChanged)
    ));
    ctx.market = &market;
    ctx.chart_id = 8;
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::ContextChanged)
    ));
    ctx.chart_id = 7;
    ctx.account_id += 1;
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::ContextChanged)
    ));
    ctx.account_id = account;
    ticket.draft.class = OrderClass::Market;
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::OrderChanged)
    ));
    ticket.draft.class = OrderClass::Limit;
    ticket.draft.stop_loss_text.clear();
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::MissingProtection)
    ));
    ticket.draft.stop_loss_text = "90.000000001".into();
    assert!(matches!(
        ticket.review(&entry, &ctx, &host),
        Err(SuggestionTicketError::InvalidDraft)
    ));
    assert!(host.snapshot().orders.is_empty());
}

#[test]
fn changing_the_selected_paper_account_invalidates_the_review() {
    let (entry, market, mut host, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    ticket.draft.size_text = "1".into();
    let review = ticket
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    let another = host
        .create_account(
            "Other",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    host.select_account(another).unwrap();
    assert!(matches!(
        ticket.submission_request(&review, &entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::ContextChanged)
    ));
    assert!(host.snapshot().orders.is_empty());
}

#[test]
fn a_review_cannot_be_reused_for_another_suggestion_with_identical_terms() {
    let (entry, market, host, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let mut first = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    first.draft.size_text = "1".into();
    let review = first
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    let mut other = entry.clone();
    other.key.rule_id = "another-rule".into();
    let mut second = SuggestionTicket::prepare(&other, market.clone(), 7, account, now).unwrap();
    second.draft.size_text = "1".into();
    assert!(matches!(
        second.submission_request(&review, &other, &context(&market, account, now), &host),
        Err(SuggestionTicketError::ReviewChanged)
    ));
    assert!(host.snapshot().orders.is_empty());
}

#[test]
fn an_unreadable_paper_ledger_is_reported_as_a_paper_error() {
    let (entry, market, _, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let store = Store::open_in_memory().unwrap();
    store
        .raw_connection()
        .execute(
            "INSERT INTO paper_account (id, position, payload) VALUES ('bad', 0, 'not json')",
            [],
        )
        .unwrap();
    let host = PaperHost::load(Arc::new(Mutex::new(store)));
    assert!(host.load_failed());
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    ticket.draft.size_text = "1".into();
    assert!(matches!(
        ticket.review(&entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::Paper(_))
    ));
}

#[test]
fn an_expired_or_linked_suggestion_cannot_be_reviewed_or_submitted() {
    let (mut entry, market, host, account, now) = fixture(SuggestionSide::Long, EntryType::Limit);
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    ticket.draft.size_text = "1".into();
    let review = ticket
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    entry.window.expiry = Some(Expiry {
        at_ms: now,
        reason: ExpiryReason::ConditionFailed,
    });
    assert!(matches!(
        ticket.submission_request(&review, &entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::Ineligible)
    ));
    assert!(matches!(
        SuggestionTicket::prepare(&entry, market.clone(), 7, account, now),
        Err(SuggestionTicketError::Ineligible)
    ));
    entry.window.expiry = None;
    let deadline = entry.window.deadline_ms.unwrap();
    assert!(matches!(
        ticket.submission_request(&review, &entry, &context(&market, account, deadline), &host),
        Err(SuggestionTicketError::Ineligible)
    ));
    entry.paper_link = Some(crate::model::trade_suggestion::PaperLink {
        account_id: account,
        parent_order_id: 5,
    });
    assert!(matches!(
        ticket.submission_request(&review, &entry, &context(&market, account, now), &host),
        Err(SuggestionTicketError::Ineligible)
    ));
    assert!(host.snapshot().orders.is_empty());
}

#[test]
fn a_short_market_ticket_uses_a_fresh_paper_quote_and_keeps_both_exits() {
    let (entry, market, host, account, now) = fixture(SuggestionSide::Short, EntryType::Market);
    let mut ticket = SuggestionTicket::prepare(&entry, market.clone(), 7, account, now).unwrap();
    assert!(ticket.draft.price_text.is_empty());
    ticket.draft.size_text = "1".into();
    let review = ticket
        .review(&entry, &context(&market, account, now), &host)
        .unwrap();
    let request = ticket
        .submission_request(&review, &entry, &context(&market, account, now), &host)
        .unwrap();
    assert_eq!(request.side, crate::model::paper::PaperOrderSide::Sell);
    assert_eq!(request.kind, crate::model::paper::PaperOrderType::Market);
    assert_eq!(
        (request.take_profit, request.stop_loss),
        (Some(80.0), Some(110.0))
    );
    let mut stale_host = PaperHost::load(Arc::new(Mutex::new(Store::open_in_memory().unwrap())));
    let stale_account = stale_host
        .create_account(
            "Test",
            PaperCurrency::Usd,
            100_000.0,
            PaperAccountSettings::default(),
        )
        .unwrap();
    stale_host
        .process_quote(PaperQuote {
            instrument_key: "Binance:BTCUSDT".into(),
            bid: Some(99.0),
            ask: Some(101.0),
            last: Some(100.0),
            timestamp: now - 60_000,
            is_market_open: true,
        })
        .unwrap();
    let mut stale_ticket =
        SuggestionTicket::prepare(&entry, market.clone(), 7, stale_account, now).unwrap();
    stale_ticket.draft.size_text = "1".into();
    assert!(matches!(
        stale_ticket.review(&entry, &context(&market, stale_account, now), &stale_host),
        Err(SuggestionTicketError::Paper(_))
    ));
    assert!(host.snapshot().orders.is_empty());
}
