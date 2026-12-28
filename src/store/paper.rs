//! Paper-trading storage. `PaperTradingEngine` persists whole snapshots, so each save replaces
//! the paper tables in one transaction. Ported from `AppDatabase+PaperTrading.swift`.

use crate::model::paper::{PaperAccount, PaperTradingSnapshot};
use crate::store::{Document, Store};
use rusqlite::params;
use serde::Serialize;

const KEY_SELECTED_ACCOUNT: &str = "paper.selectedAccountID";
const KEY_QUOTES: &str = "paper.quotes";

impl Document for PaperAccount {
    fn document_id(&self) -> String {
        self.id.to_string()
    }
}

impl Store {
    /// Removes only the image, preserving the description as it exists inside the transaction.
    pub fn remove_paper_trade_image(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    ) -> rusqlite::Result<()> {
        self.in_transaction(|| {
            if let Some(entry) = self.paper_trade_reflection(account, anchor)? {
                self.save_paper_trade_reflection(
                    account,
                    anchor,
                    entry.description,
                    crate::model::paper::trade_journal::JournalImageChange::Remove,
                )?;
            }
            Ok(())
        })
    }

    /// Replaces only the image, preserving any description changed by another window.
    pub fn replace_paper_trade_image(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
        png: &[u8],
        captured_at: i64,
    ) -> rusqlite::Result<()> {
        self.in_transaction(|| {
            let description = self
                .paper_trade_reflection(account, anchor)?
                .and_then(|entry| entry.description);
            self.save_paper_trade_reflection(
                account,
                anchor,
                description,
                crate::model::paper::trade_journal::JournalImageChange::Replace {
                    png,
                    captured_at,
                },
            )
        })
    }

    /// A row that no longer decodes fails the read: dropping a fill or order would silently
    /// change the account's cash and positions.
    pub fn paper_trading(&self) -> rusqlite::Result<PaperTradingSnapshot> {
        Ok(PaperTradingSnapshot {
            accounts: self.documents_strict("paper_account")?,
            orders: self.payloads_strict("SELECT payload FROM paper_order ORDER BY rowid")?,
            fills: self.payloads_strict("SELECT payload FROM paper_fill ORDER BY rowid")?,
            positions: self.payloads_strict("SELECT payload FROM paper_position ORDER BY rowid")?,
            order_events: self
                .payloads_strict("SELECT payload FROM paper_order_event ORDER BY rowid")?,
            closed_trades: self
                .payloads_strict("SELECT payload FROM paper_closed_trade ORDER BY rowid")?,
            journal: self.payloads_strict("SELECT payload FROM paper_journal ORDER BY rowid")?,
            selected_account_id: self.setting_strict(KEY_SELECTED_ACCOUNT)?,
            quotes: self.setting_strict(KEY_QUOTES)?.unwrap_or_default(),
        })
    }

    pub fn save_paper_trading(&self, snapshot: &PaperTradingSnapshot) -> rusqlite::Result<()> {
        self.in_transaction(|| {
            self.replace_documents("paper_account", &snapshot.accounts)?;
            self.replace_paper_rows("paper_order", &snapshot.orders, |order| order.account_id)?;
            self.replace_paper_rows("paper_fill", &snapshot.fills, |fill| fill.account_id)?;
            self.replace_paper_rows("paper_position", &snapshot.positions, |position| {
                position.account_id
            })?;
            self.replace_paper_rows("paper_order_event", &snapshot.order_events, |event| {
                event.account_id
            })?;
            self.replace_paper_rows("paper_closed_trade", &snapshot.closed_trades, |trade| {
                trade.account_id
            })?;
            self.replace_paper_rows("paper_journal", &snapshot.journal, |entry| entry.account_id)?;

            match snapshot.selected_account_id {
                Some(id) => self.set_setting(KEY_SELECTED_ACCOUNT, &id)?,
                None => self.remove_setting(KEY_SELECTED_ACCOUNT)?,
            }
            if snapshot.quotes.is_empty() {
                self.remove_setting(KEY_QUOTES)?;
            } else {
                self.set_setting(KEY_QUOTES, &snapshot.quotes)?;
            }
            self.prune_paper_trade_reflections()?;
            self.track_paper(snapshot)?;
            Ok(())
        })
    }

    /// Replaces one account-scoped collection, kept in engine order via the rowid.
    fn replace_paper_rows<T: Serialize>(
        &self,
        table: &str,
        items: &[T],
        account_id: impl Fn(&T) -> u64,
    ) -> rusqlite::Result<()> {
        self.connection
            .execute(&format!("DELETE FROM {table}"), [])?;
        let mut statement = self.connection.prepare(&format!(
            "INSERT INTO {table} (account_id, payload) VALUES (?1, ?2)"
        ))?;
        for item in items {
            statement.execute(params![account_id(item).to_string(), json(item)?])?;
        }
        Ok(())
    }
}

impl Store {
    /// Remove reflections only after the replacement account and history rows are in place.
    pub(crate) fn prune_paper_trade_reflections(&self) -> rusqlite::Result<()> {
        self.connection.execute_batch(
            "DELETE FROM paper_trade_reflection
             WHERE account_id NOT IN (SELECT id FROM paper_account)
                OR (anchor_kind = 'order' AND NOT EXISTS (
                    SELECT 1 FROM paper_order o
                    WHERE o.account_id = paper_trade_reflection.account_id
                      AND CAST(json_extract(o.payload, '$.id') AS TEXT) = paper_trade_reflection.anchor_id
                ))
                OR (anchor_kind = 'trade' AND NOT EXISTS (
                    SELECT 1 FROM paper_closed_trade t
                    WHERE t.account_id = paper_trade_reflection.account_id
                      AND CAST(json_extract(t.payload, '$.id') AS TEXT) = paper_trade_reflection.anchor_id
                ));
             DELETE FROM paper_trade_image
             WHERE NOT EXISTS (
                 SELECT 1 FROM paper_trade_reflection r
                 WHERE r.account_id = paper_trade_image.account_id
                   AND r.anchor_kind = paper_trade_image.anchor_kind
                   AND r.anchor_id = paper_trade_image.anchor_id
             );",
        )
    }

    /// Read only metadata; image bytes are fetched separately when a detail is opened.
    pub fn paper_trade_reflection(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    ) -> rusqlite::Result<Option<crate::model::paper::trade_journal::PaperTradeJournal>> {
        use rusqlite::OptionalExtension;
        let (kind, id) = anchor.parts();
        let payload: Option<String> = self.connection.query_row(
            "SELECT payload FROM paper_trade_reflection WHERE account_id=?1 AND anchor_kind=?2 AND anchor_id=?3",
            params![account.to_string(), kind, id.to_string()], |row| row.get(0),
        ).optional()?;
        payload
            .map(|value| {
                serde_json::from_str(&value).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .transpose()
    }

    pub fn paper_trade_image(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
    ) -> rusqlite::Result<Option<Vec<u8>>> {
        use rusqlite::OptionalExtension;
        let (kind, id) = anchor.parts();
        self.connection.query_row("SELECT png FROM paper_trade_image WHERE account_id=?1 AND anchor_kind=?2 AND anchor_id=?3", params![account.to_string(), kind, id.to_string()], |row| row.get(0)).optional()
    }

    /// Writes metadata and image atomically. No reflection is stored when both fields are absent.
    pub fn save_paper_trade_reflection(
        &self,
        account: u64,
        anchor: crate::model::paper::trade_journal::TradeJournalAnchor,
        description: Option<String>,
        image: crate::model::paper::trade_journal::JournalImageChange<'_>,
    ) -> rusqlite::Result<()> {
        use crate::model::paper::trade_journal::{
            JournalImageChange, MAX_DESCRIPTION_BYTES, PaperTradeJournal,
        };
        let invalid =
            || rusqlite::Error::InvalidParameterName("invalid trade journal content".into());
        if description
            .as_ref()
            .is_some_and(|text| text.len() > MAX_DESCRIPTION_BYTES)
        {
            return Err(invalid());
        }
        if let JournalImageChange::Replace { png, .. } = &image {
            validate_trade_png(png)?;
        }
        let description = description.filter(|text| !text.trim().is_empty());
        let (kind, id) = anchor.parts();
        let account_key = account.to_string();
        let id_key = id.to_string();
        self.in_transaction(|| {
            let snapshot = self.paper_trading()?;
            let exists = match anchor {
                crate::model::paper::trade_journal::TradeJournalAnchor::Order(id) => snapshot.orders.iter().any(|o| o.account_id == account && o.id == id),
                crate::model::paper::trade_journal::TradeJournalAnchor::ClosedTrade(id) => snapshot.closed_trades.iter().any(|t| t.account_id == account && t.id == id),
            };
            if !exists { return Err(invalid()); }
            let old = self.paper_trade_reflection(account, anchor)?;
            let captured_at = match image {
                JournalImageChange::Keep => old.and_then(|entry| entry.image_captured_at),
                JournalImageChange::Remove => {
                    self.connection.execute("DELETE FROM paper_trade_image WHERE account_id=?1 AND anchor_kind=?2 AND anchor_id=?3", params![account_key, kind, id_key])?;
                    None
                }
                JournalImageChange::Replace { png, captured_at } => {
                    self.connection.execute("INSERT INTO paper_trade_image (account_id, anchor_kind, anchor_id, png) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(account_id, anchor_kind, anchor_id) DO UPDATE SET png=excluded.png", params![account_key, kind, id_key, png])?;
                    Some(captured_at)
                }
            };
            if description.is_none() && captured_at.is_none() {
                self.connection.execute("DELETE FROM paper_trade_reflection WHERE account_id=?1 AND anchor_kind=?2 AND anchor_id=?3", params![account_key, kind, id_key])?;
            } else {
                let entry = PaperTradeJournal { account_id: account, anchor, schema_version: 1, description, image_captured_at: captured_at };
                self.connection.execute("INSERT INTO paper_trade_reflection (account_id, anchor_kind, anchor_id, payload) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(account_id, anchor_kind, anchor_id) DO UPDATE SET payload=excluded.payload", params![account_key, kind, id_key, json(&entry)?])?;
            }
            Ok(())
        })
    }
}

pub(crate) fn decode_trade_png(png: &[u8]) -> rusqlite::Result<image::RgbaImage> {
    use crate::model::paper::trade_journal::MAX_IMAGE_BYTES;
    let invalid = || rusqlite::Error::InvalidParameterName("invalid trade journal PNG".into());
    if png.len() > MAX_IMAGE_BYTES {
        return Err(invalid());
    }
    let reader =
        image::ImageReader::with_format(std::io::Cursor::new(png), image::ImageFormat::Png);
    let (width, height) = reader.into_dimensions().map_err(|_| invalid())?;
    if !trade_png_dimensions_fit(width, height) {
        return Err(invalid());
    }
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map(|image| image.into_rgba8())
        .map_err(|_| invalid())
}

/// Whether a PNG of `width` by `height` is within the journal's dimension and pixel limits.
fn trade_png_dimensions_fit(width: u32, height: u32) -> bool {
    use crate::model::paper::trade_journal::{MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS};
    width > 0
        && height > 0
        && width <= MAX_IMAGE_DIMENSION
        && height <= MAX_IMAGE_DIMENSION
        && u64::from(width) * u64::from(height) <= MAX_IMAGE_PIXELS
}

fn validate_trade_png(png: &[u8]) -> rusqlite::Result<()> {
    decode_trade_png(png).map(|_| ())
}

fn json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::paper::PaperQuote;
    use std::collections::HashMap;

    #[test]
    fn paper_snapshot_round_trips() {
        let store = Store::open_in_memory().expect("open");
        let snapshot = PaperTradingSnapshot {
            accounts: vec![PaperAccount::new(3, "Main", 1_000)],
            selected_account_id: Some(3),
            quotes: HashMap::from([(
                "binance:BTCUSDT".to_owned(),
                PaperQuote {
                    instrument_key: "binance:BTCUSDT".to_owned(),
                    bid: Some(49_999.0),
                    ask: Some(50_001.0),
                    last: Some(50_000.0),
                    timestamp: 2_000,
                    is_market_open: true,
                },
            )]),
            ..Default::default()
        };
        store.save_paper_trading(&snapshot).expect("save");

        let loaded = store.paper_trading().expect("load");
        assert_eq!(loaded.accounts.len(), 1);
        assert_eq!(loaded.accounts[0].id, 3);
        assert_eq!(loaded.selected_account_id, Some(3));
        assert_eq!(loaded.quotes.len(), 1);
        assert_eq!(loaded.quotes["binance:BTCUSDT"].last, Some(50_000.0));
    }

    // MARK: Sync tracking

    use crate::model::paper::engine::PaperTradingEngine;
    use crate::model::paper::{
        PaperCurrency, PaperInstrument, PaperOrderRequest, PaperOrderSide, PaperOrderType,
        PaperTimeInForce,
    };
    use crate::store::sync::{Load, OutboxOp, OutboxState};
    use crate::sync::record::policy::EntityKind;

    fn syncing_store() -> Store {
        let store = Store::open_in_memory().expect("open");
        let mut state = store.ensure_sync_state("Mac", "hw").expect("state");
        state.enabled = true;
        store.save_sync_state(&state).expect("enable");
        store
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as i64)
    }

    fn quote(last: f64, timestamp: i64) -> PaperQuote {
        PaperQuote {
            instrument_key: "Binance:BTCUSDT".to_owned(),
            bid: Some(last - 0.5),
            ask: Some(last + 0.5),
            last: Some(last),
            timestamp,
            is_market_open: true,
        }
    }

    fn market_buy(account_id: u64) -> PaperOrderRequest {
        PaperOrderRequest {
            account_id,
            instrument: PaperInstrument::chart(
                "BTCUSDT",
                "BTCUSDT",
                degenview_market_core::DataSource::Binance,
            ),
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

    /// A snapshot with `names` as accounts, the first one holding a fill.
    fn traded(names: &[&str]) -> (PaperTradingSnapshot, Vec<u64>) {
        let mut engine = PaperTradingEngine::new(PaperTradingSnapshot::default());
        let accounts: Vec<u64> = names
            .iter()
            .map(|name| {
                engine
                    .create_account(name, PaperCurrency::Usd, 100_000.0, Default::default())
                    .unwrap()
            })
            .collect();
        engine.process(quote(100.0, now())).unwrap();
        engine.submit(market_buy(accounts[0])).unwrap();
        (engine.snapshot().clone(), accounts)
    }

    #[test]
    fn a_failed_suggestion_link_rolls_back_the_paper_order_and_sync_intent() {
        let store = syncing_store();
        let (candidate, _) = traded(&["Paper"]);
        assert!(!candidate.orders.is_empty());
        let before = store.paper_trading().unwrap();
        let outbox_before = store.outbox().unwrap();
        // Model the future link write with a constraint failure after the real Paper
        // snapshot and its sync intent have been saved inside the outer transaction.
        store
            .connection
            .execute_batch(
                "CREATE TEMP TABLE suggestion_link_spike (order_id INTEGER CHECK (order_id > 0));",
            )
            .unwrap();
        let result: rusqlite::Result<()> = store.in_transaction(|| {
            store.save_paper_trading(&candidate)?;
            store.connection.execute(
                "INSERT INTO suggestion_link_spike (order_id) VALUES (0)",
                [],
            )?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(
            serde_json::to_value(store.paper_trading().unwrap()).unwrap(),
            serde_json::to_value(before).unwrap(),
        );
        assert_eq!(store.outbox().unwrap(), outbox_before);
    }

    fn outbox_ids(store: &Store) -> Vec<(String, OutboxOp, OutboxState)> {
        store
            .outbox()
            .unwrap()
            .into_iter()
            .filter(|row| row.kind == EntityKind::PaperAccount)
            .map(|row| (row.sync_id, row.op, row.state))
            .collect()
    }

    fn bundle(store: &Store, local: u64) -> serde_json::Value {
        let sync_id = store.id_space().to_global(local).to_string();
        let Load::Found(entity) = store
            .load_projected(EntityKind::PaperAccount, &sync_id)
            .unwrap()
        else {
            panic!("account {local} has no bundle");
        };
        serde_json::from_slice(&entity.payload).unwrap()
    }

    #[test]
    fn reflection_is_local_and_image_changes_are_atomic() {
        use crate::model::paper::trade_journal::{JournalImageChange as Image, TradeJournalAnchor};
        let store = syncing_store();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let anchor = TradeJournalAnchor::Order(snapshot.orders[0].id);
        let before = store.outbox().unwrap();
        let png = include_bytes!("../../assets/brand/DegenView-512-rounded.png");
        store
            .save_paper_trade_reflection(
                accounts[0],
                anchor,
                Some("private".into()),
                Image::Replace {
                    png,
                    captured_at: 5,
                },
            )
            .unwrap();
        assert_eq!(store.outbox().unwrap(), before);
        assert!(!bundle(&store, accounts[0]).to_string().contains("private"));
        assert_eq!(
            store
                .paper_trade_image(accounts[0], anchor)
                .unwrap()
                .unwrap(),
            png
        );
        assert!(
            store
                .save_paper_trade_reflection(
                    accounts[0],
                    anchor,
                    None,
                    Image::Replace {
                        png: b"invalid",
                        captured_at: 6
                    }
                )
                .is_err()
        );
        assert_eq!(
            store
                .paper_trade_reflection(accounts[0], anchor)
                .unwrap()
                .unwrap()
                .description
                .as_deref(),
            Some("private")
        );
        store
            .save_paper_trade_reflection(accounts[0], anchor, None, Image::Keep)
            .unwrap();
        let image_only = store
            .paper_trade_reflection(accounts[0], anchor)
            .unwrap()
            .unwrap();
        assert_eq!(image_only.description, None);
        assert_eq!(image_only.image_captured_at, Some(5));
        assert_eq!(
            store
                .paper_trade_image(accounts[0], anchor)
                .unwrap()
                .unwrap(),
            png
        );
        store
            .save_paper_trade_reflection(accounts[0], anchor, Some("private".into()), Image::Remove)
            .unwrap();
        assert!(
            store
                .paper_trade_image(accounts[0], anchor)
                .unwrap()
                .is_none()
        );
        store
            .save_paper_trade_reflection(accounts[0], anchor, None, Image::Keep)
            .unwrap();
        assert!(
            store
                .paper_trade_reflection(accounts[0], anchor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn removing_an_order_removes_its_local_reflection_and_image() {
        use crate::model::paper::trade_journal::{JournalImageChange, TradeJournalAnchor};
        let store = Store::open_in_memory().unwrap();
        let (mut snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let anchor = TradeJournalAnchor::Order(snapshot.orders[0].id);
        let png = include_bytes!("../../assets/brand/DegenView-512-rounded.png");
        store
            .save_paper_trade_reflection(
                accounts[0],
                anchor,
                Some("note".into()),
                JournalImageChange::Replace {
                    png,
                    captured_at: 5,
                },
            )
            .unwrap();
        snapshot.orders.clear();
        store.save_paper_trading(&snapshot).unwrap();
        assert!(
            store
                .paper_trade_reflection(accounts[0], anchor)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .paper_trade_image(accounts[0], anchor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn removing_an_image_preserves_a_description_changed_after_the_view_loaded() {
        use crate::model::paper::trade_journal::{JournalImageChange as Image, TradeJournalAnchor};
        let store = Store::open_in_memory().unwrap();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let anchor = TradeJournalAnchor::Order(snapshot.orders[0].id);
        let png = include_bytes!("../../assets/brand/DegenView-512-rounded.png");
        store
            .save_paper_trade_reflection(
                accounts[0],
                anchor,
                Some("old".into()),
                Image::Replace {
                    png,
                    captured_at: 5,
                },
            )
            .unwrap();
        let stale_view = store
            .paper_trade_reflection(accounts[0], anchor)
            .unwrap()
            .unwrap();
        store
            .save_paper_trade_reflection(accounts[0], anchor, Some("updated".into()), Image::Keep)
            .unwrap();
        assert_eq!(stale_view.description.as_deref(), Some("old"));
        store
            .replace_paper_trade_image(accounts[0], anchor, png, 6)
            .unwrap();
        let replaced = store
            .paper_trade_reflection(accounts[0], anchor)
            .unwrap()
            .unwrap();
        assert_eq!(replaced.description.as_deref(), Some("updated"));
        assert_eq!(replaced.image_captured_at, Some(6));
        store.remove_paper_trade_image(accounts[0], anchor).unwrap();
        let entry = store
            .paper_trade_reflection(accounts[0], anchor)
            .unwrap()
            .unwrap();
        assert_eq!(entry.description.as_deref(), Some("updated"));
        assert_eq!(entry.image_captured_at, None);
        assert!(
            store
                .paper_trade_image(accounts[0], anchor)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn journal_limits_reject_oversized_descriptions_and_images() {
        use crate::model::paper::trade_journal::{
            JournalImageChange as Image, MAX_DESCRIPTION_BYTES, MAX_IMAGE_BYTES,
            MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS, TradeJournalAnchor,
        };
        let store = Store::open_in_memory().unwrap();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let anchor = TradeJournalAnchor::Order(snapshot.orders[0].id);
        let png = include_bytes!("../../assets/brand/DegenView-512-rounded.png");
        store
            .save_paper_trade_reflection(
                accounts[0],
                anchor,
                Some("kept".into()),
                Image::Replace {
                    png,
                    captured_at: 5,
                },
            )
            .unwrap();

        let too_long = "x".repeat(MAX_DESCRIPTION_BYTES + 1);
        assert!(
            store
                .save_paper_trade_reflection(accounts[0], anchor, Some(too_long), Image::Keep)
                .is_err()
        );
        assert_eq!(
            store
                .paper_trade_reflection(accounts[0], anchor)
                .unwrap()
                .unwrap()
                .description
                .as_deref(),
            Some("kept")
        );

        let too_many_bytes = vec![0u8; MAX_IMAGE_BYTES + 1];
        let too_wide = png_header(MAX_IMAGE_DIMENSION + 1, 1);
        let too_tall = png_header(1, MAX_IMAGE_DIMENSION + 1);
        let too_many_pixels = png_header(MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION);
        assert!(u64::from(MAX_IMAGE_DIMENSION) * u64::from(MAX_IMAGE_DIMENSION) > MAX_IMAGE_PIXELS);
        for rejected in [&too_many_bytes, &too_wide, &too_tall, &too_many_pixels] {
            assert!(
                store
                    .save_paper_trade_reflection(
                        accounts[0],
                        anchor,
                        Some("kept".into()),
                        Image::Replace {
                            png: rejected,
                            captured_at: 6,
                        },
                    )
                    .is_err()
            );
            assert_eq!(
                store
                    .paper_trade_image(accounts[0], anchor)
                    .unwrap()
                    .unwrap(),
                png
            );
            assert_eq!(
                store
                    .paper_trade_reflection(accounts[0], anchor)
                    .unwrap()
                    .unwrap()
                    .image_captured_at,
                Some(5)
            );
        }
    }

    #[test]
    fn a_png_is_checked_by_bytes_dimensions_and_pixels_before_decoding() {
        use crate::model::paper::trade_journal::{
            MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS,
        };
        assert!(decode_trade_png(&vec![0u8; MAX_IMAGE_BYTES + 1]).is_err());
        assert!(decode_trade_png(&png_header(MAX_IMAGE_DIMENSION + 1, 1)).is_err());
        assert!(decode_trade_png(&png_header(1, MAX_IMAGE_DIMENSION + 1)).is_err());
        assert!(decode_trade_png(&png_header(0, 1)).is_err());
        assert!(decode_trade_png(&png_header(1, 0)).is_err());
        assert!(!trade_png_dimensions_fit(0, 1));
        assert!(!trade_png_dimensions_fit(1, 0));
        assert!(!trade_png_dimensions_fit(MAX_IMAGE_DIMENSION + 1, 1));
        assert!(!trade_png_dimensions_fit(1, MAX_IMAGE_DIMENSION + 1));
        assert!(!trade_png_dimensions_fit(
            MAX_IMAGE_DIMENSION,
            MAX_IMAGE_DIMENSION
        ));
        let wide = MAX_IMAGE_DIMENSION;
        let tall = (MAX_IMAGE_PIXELS / u64::from(wide)) as u32 + 1;
        assert!(tall <= MAX_IMAGE_DIMENSION);
        assert!(u64::from(wide) * u64::from(tall) > MAX_IMAGE_PIXELS);
        assert!(!trade_png_dimensions_fit(wide, tall));
        assert!(trade_png_dimensions_fit(wide, tall - 1));
    }

    /// A PNG signature and IHDR chunk only: enough for the dimension check, which runs before
    /// the pixels are decoded.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in bytes {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        png
    }

    #[test]
    fn an_account_syncs_as_one_bundle_under_shared_ids() {
        let store = syncing_store();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let ids = store.id_space();
        let shared = ids.to_global(accounts[0]).to_string();
        assert_eq!(
            outbox_ids(&store),
            [(shared, OutboxOp::Upsert, OutboxState::Pending)]
        );
        let bundle = bundle(&store, accounts[0]);
        let device = store.sync_state().unwrap().unwrap().device_id;
        assert_eq!(bundle["owner"], device.as_str());
        assert_eq!(bundle["account"]["id"], ids.to_global(accounts[0]));
        assert_eq!(bundle["orders"].as_array().unwrap().len(), 1);
        assert_eq!(
            bundle["orders"][0]["account_id"],
            ids.to_global(accounts[0])
        );
        assert_eq!(bundle["fills"][0]["order_id"], bundle["orders"][0]["id"]);
        assert!(bundle["orders"][0]["id"].as_u64().unwrap() >= crate::model::ids::GLOBAL_BASE);
        // The tables keep the small ids.
        assert_eq!(store.paper_trading().unwrap().accounts[0].id, accounts[0]);
    }

    #[test]
    fn a_save_that_changes_nothing_about_an_account_queues_nothing() {
        let store = syncing_store();
        let (snapshot, _) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let before = store.outbox().unwrap();
        // A quote moving is not a change to the account.
        let mut moved = snapshot.clone();
        moved
            .quotes
            .insert("Binance:BTCUSDT".into(), quote(150.0, 5));
        store.save_paper_trading(&moved).unwrap();
        assert_eq!(store.outbox().unwrap(), before);
    }

    #[test]
    fn a_burst_of_fills_uploads_once_after_the_first_deadline() {
        let store = syncing_store();
        let (snapshot, _) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let first = store.outbox().unwrap()[0]
            .next_attempt_ms
            .expect("debounced");
        let mut changed = snapshot.clone();
        changed.accounts[0].cash_balance -= 1.0;
        store.save_paper_trading(&changed).unwrap();
        let rows = store.outbox().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].next_attempt_ms, Some(first), "the deadline holds");
        assert!(first >= now());
    }

    #[test]
    fn deleting_an_account_queues_its_delete_and_keeps_the_others() {
        let store = syncing_store();
        let (snapshot, accounts) = traded(&["One", "Two"]);
        store.save_paper_trading(&snapshot).unwrap();
        for row in store.outbox().unwrap() {
            store.remove_outbox(row.seq).unwrap();
            store
                .ack_saved(
                    row.seq,
                    row.kind,
                    &row.sync_id,
                    "h",
                    crate::store::sync::CloudVersion {
                        system_fields: &[1],
                        server_modified_ms: None,
                    },
                    0,
                )
                .unwrap();
        }
        let mut after = snapshot.clone();
        after.accounts.retain(|a| a.id != accounts[1]);
        store.save_paper_trading(&after).unwrap();
        let ids = store.id_space();
        let deleted: Vec<_> = outbox_ids(&store)
            .into_iter()
            .filter(|row| row.1 == OutboxOp::Delete)
            .collect();
        assert_eq!(
            deleted,
            [(
                ids.to_global(accounts[1]).to_string(),
                OutboxOp::Delete,
                OutboxState::Pending
            )]
        );
    }

    #[test]
    fn the_owner_is_part_of_the_bundle_and_absent_means_this_mac() {
        let store = syncing_store();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        store
            .set_paper_owner(&accounts[0].to_string(), Some("other-mac"))
            .unwrap();
        assert_eq!(bundle(&store, accounts[0])["owner"], "other-mac");
        // Taking it back: absent means this Mac.
        store
            .set_paper_owner(&accounts[0].to_string(), None)
            .unwrap();
        let device = store.sync_state().unwrap().unwrap().device_id;
        assert_eq!(bundle(&store, accounts[0])["owner"], device.as_str());
    }

    #[test]
    fn reconcile_finds_accounts_written_before_sync_was_on() {
        let store = Store::open_in_memory().unwrap();
        let (snapshot, accounts) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        let mut state = store.ensure_sync_state("Mac", "hw").unwrap();
        state.enabled = true;
        store.save_sync_state(&state).unwrap();
        assert!(outbox_ids(&store).is_empty());
        let done = store.reconcile_stored().unwrap();
        assert_eq!(done.upserts, 1);
        assert_eq!(
            outbox_ids(&store)[0].0,
            store.id_space().to_global(accounts[0]).to_string()
        );
    }

    #[test]
    fn the_paper_trading_switch_stops_tracking() {
        let store = syncing_store();
        store
            .set_category_enabled(crate::sync::record::policy::Category::PaperTrading, false)
            .unwrap();
        let (snapshot, _) = traded(&["Paper"]);
        store.save_paper_trading(&snapshot).unwrap();
        assert!(outbox_ids(&store).is_empty());
    }

    #[test]
    fn an_empty_snapshot_is_clean() {
        let store = Store::open_in_memory().expect("open");
        store
            .save_paper_trading(&PaperTradingSnapshot::default())
            .expect("save empty");
        let loaded = store.paper_trading().expect("load");
        assert!(loaded.accounts.is_empty());
        assert_eq!(loaded.selected_account_id, None);
        assert!(loaded.quotes.is_empty());
    }

    #[test]
    fn unreadable_paper_setting_fails_the_load() {
        let store = Store::open_in_memory().expect("open");
        store
            .connection
            .execute(
                "INSERT INTO setting (key, value) VALUES ('paper.selectedAccountID', 'bad')",
                [],
            )
            .expect("seed");
        assert!(store.paper_trading().is_err());
    }
}
