//! Prices paper exposure independently of chart visibility.

use super::PaperHost;
use crate::model::paper::PaperQuote;
use crate::model::watchlist::quote::{Freshness, WatchlistQuote};
use crate::service::watchlist_quotes::{WatchlistQuoteBook, WatchlistQuoteCoordinator};
use degenview_market_core::{DataSource, InstrumentId};
use std::collections::HashMap;

const PAPER_QUOTE_OWNER: u64 = 1 << 56;

#[derive(Default)]
pub struct BackgroundPrices {
    demand: Vec<InstrumentId>,
    seen: HashMap<String, WatchlistQuote>,
}

impl BackgroundPrices {
    pub fn tick(
        &mut self,
        host: &mut PaperHost,
        book: &WatchlistQuoteBook,
        coordinator: &WatchlistQuoteCoordinator,
        now: i64,
    ) {
        let instruments = host.tracked_instruments();
        let demand: Vec<_> = instruments
            .iter()
            .map(|instrument| InstrumentId::new(instrument.source, &instrument.symbol))
            .collect();
        if demand != self.demand {
            coordinator.set_demand(PAPER_QUOTE_OWNER, demand.clone(), true);
            self.demand = demand;
        }
        self.seen
            .retain(|key, _| instruments.iter().any(|instrument| &instrument.key == key));
        self.feed(host, book, instruments, now);
    }

    fn feed(
        &mut self,
        host: &mut PaperHost,
        book: &WatchlistQuoteBook,
        instruments: Vec<crate::model::paper::PaperInstrument>,
        now: i64,
    ) {
        for instrument in instruments {
            let market = InstrumentId::new(instrument.source, &instrument.symbol);
            let snapshot = book.get(&market);
            if snapshot
                .as_ref()
                .is_some_and(|quote| self.seen.get(&instrument.key) == Some(quote))
            {
                continue;
            }
            if let Some(quote) =
                snapshot_quote(instrument.key, instrument.source, snapshot.as_ref(), now)
            {
                let key = quote.instrument_key.clone();
                if host.process_quote(quote).is_ok() {
                    self.seen.insert(key, snapshot.unwrap());
                }
            }
        }
    }
}

/// Convert only usable, current snapshots into paper-engine marks.
pub fn snapshot_quote(
    key: String,
    source: DataSource,
    snapshot: Option<&WatchlistQuote>,
    now: i64,
) -> Option<PaperQuote> {
    let snapshot = snapshot?;
    let last = snapshot
        .last
        .filter(|price| price.is_finite() && *price > 0.0)?;
    let is_market_open = match snapshot.freshness {
        Freshness::Live => true,
        Freshness::MarketClosed => false,
        _ => return None,
    };
    let timestamp = snapshot
        .timestamp_ms
        .filter(|_| source.prices_age_from_their_tick())
        .map_or(now, |time| time.min(now));
    Some(PaperQuote {
        instrument_key: key,
        bid: None,
        ask: None,
        last: Some(last),
        timestamp,
        is_market_open,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::paper::{
        PaperAccountSettings, PaperCurrency, PaperInstrument, PaperOrderRequest, PaperOrderSide,
        PaperOrderType, PaperTimeInForce,
    };
    use crate::store::Store;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[test]
    fn stale_and_unavailable_quotes_are_not_executable() {
        for freshness in [
            Freshness::Stale,
            Freshness::Unavailable,
            Freshness::Unsupported,
        ] {
            let quote = WatchlistQuote {
                last: Some(100.0),
                freshness,
                ..Default::default()
            };
            assert!(
                snapshot_quote("market".into(), DataSource::Binance, Some(&quote), 100).is_none()
            );
        }
    }

    #[test]
    fn background_quote_fills_a_bracket_without_a_chart() {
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
        let instrument = PaperInstrument::chart("BTCUSDT", "Bitcoin", DataSource::Binance);
        let now = crate::clock::now_ms();
        host.process_quote(PaperQuote {
            instrument_key: instrument.key.clone(),
            bid: None,
            ask: None,
            last: Some(100.0),
            timestamp: now,
            is_market_open: true,
        })
        .unwrap();
        host.submit(PaperOrderRequest {
            account_id: account,
            instrument: instrument.clone(),
            side: PaperOrderSide::Buy,
            kind: PaperOrderType::Market,
            quantity: 1.0,
            limit_price: None,
            stop_price: None,
            time_in_force: PaperTimeInForce::GoodTilCanceled,
            take_profit: Some(120.0),
            stop_loss: Some(50.0),
        })
        .unwrap();
        assert_eq!(host.tracked_instruments().len(), 1);
        let market = InstrumentId::new(instrument.source, &instrument.symbol);
        let book = WatchlistQuoteBook::default();
        book.apply(HashMap::from([(
            market.key(),
            WatchlistQuote {
                last: Some(121.0),
                timestamp_ms: Some(now),
                freshness: Freshness::Live,
                ..Default::default()
            },
        )]));
        BackgroundPrices::default().feed(&mut host, &book, vec![instrument], now);
        assert!(host.snapshot().positions.is_empty());
        assert!(host.snapshot().working_brackets(account).is_empty());
        assert!(
            store
                .lock()
                .unwrap()
                .paper_trading()
                .unwrap()
                .positions
                .is_empty()
        );
        assert!(host.tracked_instruments().is_empty());
    }
}
