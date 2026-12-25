//! Price-alert persistence: the runtime snapshot, the GUI -> runtime command queue, and the
//! sidebar bell's "seen" timestamp. Ported from `AlertRuntimePersistence.swift` +
//! `UnseenAlertsStore.swift`.

use crate::model::alert::feed::LAST_SEEN_KEY;
use crate::model::alert::{
    AlertCommandRejection, AlertNotificationSettings, AlertPersistenceSnapshot,
    AlertRuntimeCommand, AlertRuntimeHealth, AlertTriggerEvent, PriceAlert,
};
use crate::store::{Document, Store};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;

const MAX_ALERT_SCREENSHOT_BYTES: usize = 8 * 1024 * 1024;
const MAX_ALERT_SCREENSHOT_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_ALERT_SCREENSHOT_STORAGE: i64 = 128 * 1024 * 1024;
const ALERT_SCREENSHOT_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AlertScreenshotStatus {
    Pending,
    Captured,
    Unavailable,
    TooLarge,
    Failed,
    Pruned,
}

#[derive(Clone, Debug)]
pub(crate) struct AlertScreenshot {
    pub status: AlertScreenshotStatus,
    pub source_tab_id: Option<u64>,
    pub source_chart_id: Option<u64>,
    pub source_chart_generation: Option<u64>,
    pub captured_at_ms: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub byte_count: usize,
    pub png: Option<Vec<u8>>,
}

const KEY_REVISION: &str = "alert.revision";
const KEY_SETTINGS: &str = "alert.settings";
const KEY_PROCESSED_COMMAND_IDS: &str = "alert.processedCommandIDs";
const KEY_REJECTED_COMMANDS: &str = "alert.rejectedCommands";
const KEY_HEALTH: &str = "alert.health";

impl Document for PriceAlert {
    fn document_id(&self) -> String {
        self.id.to_string()
    }
}

impl Store {
    pub(crate) fn begin_alert_screenshot(
        &self,
        event_id: &str,
        source: Option<(u64, u64, u64)>,
        captured_at_ms: i64,
    ) -> rusqlite::Result<()> {
        let exists: bool = if let Some(pine_id) = event_id.strip_prefix("pine:") {
            self.connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM pine_alert_history WHERE id = ?1)",
                [pine_id],
                |row| row.get(0),
            )?
        } else {
            self.connection.query_row(
                "SELECT EXISTS (SELECT 1 FROM alert_event
                 WHERE CAST(json_extract(payload, '$.id') AS TEXT) = ?1)",
                [event_id],
                |row| row.get(0),
            )?
        };
        if !exists {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        let (tab_id, chart_id, generation) = source
            .map(|(tab, chart, generation)| {
                (
                    Some(tab as i64),
                    Some(chart as i64),
                    Some(generation as i64),
                )
            })
            .unwrap_or((None, None, None));
        self.connection.execute(
            "INSERT INTO alert_screenshot
             (event_id, source_tab_id, source_chart_id, source_chart_generation,
              captured_at_ms, status, byte_count)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', 0)
             ON CONFLICT(event_id) DO NOTHING",
            params![event_id, tab_id, chart_id, generation, captured_at_ms],
        )?;
        Ok(())
    }

    pub(crate) fn fail_alert_screenshot(
        &self,
        event_id: &str,
        status: AlertScreenshotStatus,
        error: Option<&str>,
    ) -> rusqlite::Result<()> {
        self.in_transaction(|| {
            self.connection.execute(
                "UPDATE alert_screenshot SET status = ?2, error = ?3, width = NULL,
                    height = NULL, byte_count = 0 WHERE event_id = ?1",
                params![event_id, alert_screenshot_status(status), error],
            )?;
            self.connection.execute(
                "DELETE FROM alert_screenshot_blob WHERE event_id = ?1",
                [&event_id],
            )?;
            Ok(())
        })
    }

    pub(crate) fn save_alert_screenshot(
        &self,
        event_id: &str,
        width: u32,
        height: u32,
        png: &[u8],
    ) -> rusqlite::Result<AlertScreenshotStatus> {
        let valid_header = png.len() >= 24
            && png.starts_with(b"\x89PNG\r\n\x1a\n")
            && &png[12..16] == b"IHDR"
            && u32::from_be_bytes(png[16..20].try_into().unwrap()) == width
            && u32::from_be_bytes(png[20..24].try_into().unwrap()) == height;
        if !valid_header || width == 0 || height == 0 {
            return Ok(AlertScreenshotStatus::Failed);
        }
        if png.len() > MAX_ALERT_SCREENSHOT_BYTES
            || width > 8_192
            || height > 8_192
            || u64::from(width) * u64::from(height) > MAX_ALERT_SCREENSHOT_PIXELS
        {
            self.fail_alert_screenshot(event_id, AlertScreenshotStatus::TooLarge, None)?;
            return Ok(AlertScreenshotStatus::TooLarge);
        }
        self.in_transaction(|| {
            let changed = self.connection.execute(
                "UPDATE alert_screenshot SET status = 'captured', error = NULL,
                    width = ?2, height = ?3, byte_count = ?4 WHERE event_id = ?1",
                params![
                    event_id,
                    i64::from(width),
                    i64::from(height),
                    png.len() as i64
                ],
            )?;
            if changed == 0 {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            self.connection.execute(
                "INSERT INTO alert_screenshot_blob (event_id, png) VALUES (?1, ?2)
                 ON CONFLICT(event_id) DO UPDATE SET png = excluded.png",
                params![event_id, png],
            )?;
            let cutoff = crate::clock::now_ms().saturating_sub(ALERT_SCREENSHOT_RETENTION_MS);
            self.connection.execute(
                "UPDATE alert_screenshot SET status = 'pruned', byte_count = 0,
                    error = 'retention limit'
                 WHERE status = 'captured' AND captured_at_ms < ?1",
                [cutoff],
            )?;
            self.connection.execute(
                "DELETE FROM alert_screenshot_blob WHERE event_id IN
                 (SELECT event_id FROM alert_screenshot WHERE status = 'pruned')",
                [],
            )?;
            loop {
                let total: i64 = self.connection.query_row(
                    "SELECT COALESCE(SUM(byte_count), 0) FROM alert_screenshot
                     WHERE status = 'captured'",
                    [],
                    |row| row.get(0),
                )?;
                if total <= MAX_ALERT_SCREENSHOT_STORAGE {
                    break;
                }
                let oldest: Option<String> = self.connection.query_row(
                    "SELECT event_id FROM alert_screenshot WHERE status = 'captured'
                     ORDER BY captured_at_ms, event_id LIMIT 1",
                    [],
                    |row| row.get(0),
                )?;
                let Some(oldest) = oldest else { break };
                self.connection.execute(
                    "DELETE FROM alert_screenshot_blob WHERE event_id = ?1",
                    [&oldest],
                )?;
                self.connection.execute(
                    "UPDATE alert_screenshot SET status = 'pruned', byte_count = 0,
                        error = 'storage limit' WHERE event_id = ?1",
                    [&oldest],
                )?;
            }
            Ok(AlertScreenshotStatus::Captured)
        })
    }

    pub(crate) fn alert_screenshot(
        &self,
        event_id: &str,
    ) -> rusqlite::Result<Option<AlertScreenshot>> {
        self.connection
            .query_row(
                "SELECT e.status, e.source_tab_id, e.source_chart_id,
                        e.source_chart_generation, e.captured_at_ms, e.width, e.height,
                        e.byte_count, b.png
                 FROM alert_screenshot e LEFT JOIN alert_screenshot_blob b
                    ON b.event_id = e.event_id WHERE e.event_id = ?1",
                [event_id],
                |row| {
                    Ok(AlertScreenshot {
                        status: parse_alert_screenshot_status(&row.get::<_, String>(0)?),
                        source_tab_id: row
                            .get::<_, Option<i64>>(1)?
                            .map(|value| value.max(0) as u64),
                        source_chart_id: row
                            .get::<_, Option<i64>>(2)?
                            .map(|value| value.max(0) as u64),
                        source_chart_generation: row
                            .get::<_, Option<i64>>(3)?
                            .map(|value| value.max(0) as u64),
                        captured_at_ms: row.get(4)?,
                        width: row
                            .get::<_, Option<i64>>(5)?
                            .map(|value| value.max(0) as u32),
                        height: row
                            .get::<_, Option<i64>>(6)?
                            .map(|value| value.max(0) as u32),
                        byte_count: row.get::<_, i64>(7)?.max(0) as usize,
                        png: row.get(8)?,
                    })
                },
            )
            .optional()
    }

    /// Script delivery needs the global preferences without loading the entire price history.
    pub(crate) fn pine_notification_settings(&self) -> rusqlite::Result<AlertNotificationSettings> {
        Ok(self.setting_strict(KEY_SETTINGS)?.unwrap_or_default())
    }

    /// `None` until a runtime has saved once. An unreadable row or setting must stop the runtime
    /// from replacing the snapshot with incomplete data.
    pub fn load_alert_snapshot(&self) -> rusqlite::Result<Option<AlertPersistenceSnapshot>> {
        let Some(revision) = self.setting_strict::<u64>(KEY_REVISION)? else {
            return Ok(None);
        };
        Ok(Some(AlertPersistenceSnapshot {
            revision,
            alerts: self.documents_strict("price_alert")?,
            history: self.payloads_strict("SELECT payload FROM alert_event ORDER BY rowid")?,
            settings: self
                .setting_strict::<AlertNotificationSettings>(KEY_SETTINGS)?
                .unwrap_or_default(),
            processed_command_ids: self
                .setting_strict::<Vec<u64>>(KEY_PROCESSED_COMMAND_IDS)?
                .unwrap_or_default(),
            rejected_commands: self
                .setting_strict::<Vec<AlertCommandRejection>>(KEY_REJECTED_COMMANDS)?
                .unwrap_or_default(),
            health: self
                .setting_strict::<AlertRuntimeHealth>(KEY_HEALTH)?
                .unwrap_or_default(),
        }))
    }

    /// Writes the whole snapshot in one pass, bumping the revision so readers never see a
    /// half-saved state (see note in the module docstring about the lock owner).
    pub fn save_alert_snapshot_and_acknowledge(
        &self,
        snapshot: &AlertPersistenceSnapshot,
        command_ids: &[u64],
    ) -> rusqlite::Result<()> {
        self.in_transaction(|| {
            self.replace_documents("price_alert", &snapshot.alerts)?;
            self.payloads_strict::<AlertTriggerEvent>(
                "SELECT payload FROM alert_event ORDER BY rowid",
            )?;
            self.connection.execute("DELETE FROM alert_event", [])?;
            let mut event = self.connection.prepare(
                "INSERT INTO alert_event (alert_id, timestamp, payload) VALUES (?1, ?2, ?3)",
            )?;
            for value in &snapshot.history {
                event.execute(params![
                    value.alert_id.to_string(),
                    value.timestamp_ms,
                    json(value)?,
                ])?;
            }
            self.connection.execute(
                "DELETE FROM alert_screenshot_blob WHERE event_id NOT IN
                 (SELECT CAST(json_extract(payload, '$.id') AS TEXT) FROM alert_event)
                 AND event_id NOT LIKE 'pine:%'",
                [],
            )?;
            self.connection.execute(
                "DELETE FROM alert_screenshot WHERE event_id NOT IN
                 (SELECT CAST(json_extract(payload, '$.id') AS TEXT) FROM alert_event)
                 AND event_id NOT LIKE 'pine:%'",
                [],
            )?;
            self.set_setting(KEY_REVISION, &snapshot.revision)?;
            self.set_setting(KEY_SETTINGS, &snapshot.settings)?;
            self.set_setting(KEY_PROCESSED_COMMAND_IDS, &snapshot.processed_command_ids)?;
            self.set_setting(KEY_REJECTED_COMMANDS, &snapshot.rejected_commands)?;
            self.set_setting(KEY_HEALTH, &snapshot.health)?;
            for id in command_ids {
                self.connection.execute(
                    "DELETE FROM alert_command WHERE id = ?1",
                    params![id.to_string()],
                )?;
            }
            Ok(())
        })
    }

    /// Makes every later `enqueue_alert_command` fail, as a full disk or a locked database would.
    #[cfg(test)]
    pub(crate) fn break_alert_queue(&self) {
        self.connection
            .execute("DROP TABLE alert_command", [])
            .expect("drop the alert queue");
    }

    /// Enqueues a change for whoever owns the runtime. Idempotent by command id.
    pub fn enqueue_alert_command(&self, command: &AlertRuntimeCommand) -> rusqlite::Result<()> {
        self.connection.execute(
            "INSERT OR IGNORE INTO alert_command (id, created_at, payload) VALUES (?1, ?2, ?3)",
            params![
                command.id.to_string(),
                command.created_at_ms,
                json(command)?,
            ],
        )?;
        Ok(())
    }

    /// Oldest first. A row that no longer decodes is left queued (it can never be acknowledged)
    /// and simply omitted here.
    pub fn pending_alert_commands(&self) -> Vec<AlertRuntimeCommand> {
        self.payloads("SELECT payload FROM alert_command ORDER BY created_at, rowid")
    }

    /// The sidebar bell's last-seen timestamp, epoch ms. See `alert_feed::UnseenAlerts`.
    pub fn last_seen_at(&self) -> Option<i64> {
        self.setting(LAST_SEEN_KEY)
    }

    pub fn set_last_seen_at(&self, ms: i64) -> rusqlite::Result<()> {
        self.set_setting(LAST_SEEN_KEY, &ms)
    }
}

fn alert_screenshot_status(status: AlertScreenshotStatus) -> &'static str {
    match status {
        AlertScreenshotStatus::Pending => "pending",
        AlertScreenshotStatus::Captured => "captured",
        AlertScreenshotStatus::Unavailable => "unavailable",
        AlertScreenshotStatus::TooLarge => "too_large",
        AlertScreenshotStatus::Failed => "failed",
        AlertScreenshotStatus::Pruned => "pruned",
    }
}

fn parse_alert_screenshot_status(status: &str) -> AlertScreenshotStatus {
    match status {
        "pending" => AlertScreenshotStatus::Pending,
        "captured" => AlertScreenshotStatus::Captured,
        "too_large" => AlertScreenshotStatus::TooLarge,
        "failed" => AlertScreenshotStatus::Failed,
        "pruned" => AlertScreenshotStatus::Pruned,
        _ => AlertScreenshotStatus::Unavailable,
    }
}

fn json<T: Serialize>(value: &T) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::alert::{
        AlertAsset, AlertCondition, AlertEventOrigin, AlertRuntimeCommandPayload,
        AlertTriggerEvent, PriceUnit,
    };
    use degenview_market_core::{DataSource, InstrumentId};

    fn asset() -> AlertAsset {
        AlertAsset::new(
            InstrumentId::new(DataSource::Binance, "BTCUSDT"),
            "BTCUSDT",
            "Bitcoin",
        )
    }

    fn alert(id: u64) -> PriceAlert {
        let mut alert = PriceAlert::new(
            asset(),
            AlertCondition::CrossesAbove { target: 50_000.0 },
            1_000,
        );
        alert.id = id;
        alert
    }

    #[test]
    fn alert_screenshot_metadata_survives_a_missing_local_blob() {
        let store = Store::open_in_memory().expect("open");
        store
            .connection
            .execute(
                "INSERT INTO alert_event (alert_id, timestamp, payload)
                 VALUES ('7', 2000, json_object('id', 11))",
                [],
            )
            .expect("seed trigger");
        let captured_at = crate::clock::now_ms();
        store
            .begin_alert_screenshot("11", Some((3, 5, 8)), captured_at)
            .expect("begin capture");
        let png = include_bytes!("../../assets/brand/DegenView-512-rounded.png");
        assert_eq!(
            store.save_alert_screenshot("11", 512, 512, png).unwrap(),
            AlertScreenshotStatus::Captured
        );
        store
            .connection
            .execute(
                "DELETE FROM alert_screenshot_blob WHERE event_id = '11'",
                [],
            )
            .expect("simulate a missing blob");

        let screenshot = store.alert_screenshot("11").unwrap().unwrap();
        assert_eq!(screenshot.status, AlertScreenshotStatus::Captured);
        assert_eq!(
            (
                screenshot.source_tab_id,
                screenshot.source_chart_id,
                screenshot.source_chart_generation,
            ),
            (Some(3), Some(5), Some(8))
        );
        assert_eq!(screenshot.captured_at_ms, captured_at);
        assert_eq!(screenshot.byte_count, png.len());
        assert!(screenshot.png.is_none());
    }

    #[test]
    fn snapshot_is_none_until_saved_then_round_trips() {
        let store = Store::open_in_memory().expect("open");
        assert!(store.load_alert_snapshot().expect("load").is_none());

        let mut snapshot = AlertPersistenceSnapshot::default();
        snapshot.revision = 3;
        snapshot.alerts = vec![alert(7)];
        snapshot.history = vec![AlertTriggerEvent {
            id: 11,
            alert_id: 7,
            asset: snapshot.alerts[0].asset.clone(),
            observed_value: 50_001.0,
            target: 50_000.0,
            unit: PriceUnit::Quote,
            timestamp_ms: 2_000,
            quote_fingerprint: "fp".into(),
            origin: AlertEventOrigin::Live,
            delivery: Default::default(),
            sound: None,
            include_screenshot: false,
        }];
        snapshot.settings.macos_notifications_enabled = false;
        snapshot.processed_command_ids = vec![1, 2];
        store
            .save_alert_snapshot_and_acknowledge(&snapshot, &[])
            .expect("save");
        // Builds up to 0.6.0-rc.55 wrote a `candle` with each event, always null.
        let older = store
            .connection
            .execute(
                "UPDATE alert_event SET payload = json_set(payload, '$.candle', NULL)",
                [],
            )
            .expect("an event as an older build wrote it");
        assert_eq!(older, 1);

        let loaded = store.load_alert_snapshot().expect("load").expect("loaded");
        assert_eq!(loaded.revision, 3);
        assert_eq!(loaded.alerts.len(), 1);
        assert_eq!(loaded.history.len(), 1);
        assert!(!loaded.settings.macos_notifications_enabled);
        assert_eq!(loaded.processed_command_ids, vec![1, 2]);
    }

    #[test]
    fn snapshot_rewrite_preserves_an_unknown_condition_payload() {
        let store = Store::open_in_memory().expect("open");
        let payload = serde_json::json!({
            "tag": "rectangle",
            "start_ms": 1000,
            "end_ms": 2000,
            "bounds": {"low": 10, "high": 20}
        });
        let mut future = alert(7);
        future.condition = serde_json::from_value(payload.clone()).expect("condition");
        let snapshot = AlertPersistenceSnapshot {
            revision: 1,
            alerts: vec![future],
            ..Default::default()
        };
        store
            .save_alert_snapshot_and_acknowledge(&snapshot, &[])
            .expect("save");
        let loaded = store
            .load_alert_snapshot()
            .expect("load")
            .expect("snapshot");
        store
            .save_alert_snapshot_and_acknowledge(&loaded, &[])
            .expect("rewrite");
        let rewritten = store
            .load_alert_snapshot()
            .expect("load")
            .expect("snapshot");
        assert_eq!(
            serde_json::to_value(&rewritten.alerts[0].condition).unwrap(),
            payload
        );
    }

    #[test]
    fn commands_are_acknowledged_only_with_a_saved_snapshot() {
        let store = Store::open_in_memory().expect("open");
        let command = AlertRuntimeCommand::new(AlertRuntimeCommandPayload::Delete(9), 1_000);
        store.enqueue_alert_command(&command).expect("enqueue");
        store.enqueue_alert_command(&command).expect("idempotent");
        assert_eq!(store.pending_alert_commands().len(), 1);
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER reject_alert_revision BEFORE INSERT ON setting
             WHEN NEW.key = 'alert.revision' BEGIN SELECT RAISE(ABORT, 'save failed'); END;",
            )
            .expect("trigger");
        let snapshot = AlertPersistenceSnapshot::default();
        assert!(
            store
                .save_alert_snapshot_and_acknowledge(&snapshot, &[command.id])
                .is_err()
        );
        assert_eq!(store.pending_alert_commands().len(), 1);
        assert!(store.load_alert_snapshot().expect("load").is_none());
        store
            .connection
            .execute_batch("DROP TRIGGER reject_alert_revision")
            .expect("drop trigger");
        store
            .save_alert_snapshot_and_acknowledge(&snapshot, &[command.id])
            .expect("save");
        assert!(store.pending_alert_commands().is_empty());
    }

    #[test]
    fn unreadable_event_prevents_snapshot_replacement() {
        let store = Store::open_in_memory().expect("open");
        let snapshot = AlertPersistenceSnapshot::default();
        store
            .save_alert_snapshot_and_acknowledge(&snapshot, &[])
            .expect("seed snapshot");
        store
            .connection
            .execute(
                "INSERT INTO alert_event (alert_id, timestamp, payload) VALUES ('7', 1, 'bad')",
                [],
            )
            .expect("seed bad event");
        assert!(store.load_alert_snapshot().is_err());
        assert!(
            store
                .save_alert_snapshot_and_acknowledge(&snapshot, &[])
                .is_err()
        );
        let count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM alert_event", [], |row| row.get(0))
            .expect("count");
        assert_eq!(count, 1);
    }

    #[test]
    fn last_seen_round_trips() {
        let store = Store::open_in_memory().expect("open");
        assert_eq!(store.last_seen_at(), None);
        store.set_last_seen_at(5_000).expect("write");
        assert_eq!(store.last_seen_at(), Some(5_000));
    }
}
