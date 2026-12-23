//! Device-local suggestion history and confirmed execution cursors.

use crate::model::paper::{
    PaperOrderRole, PaperOrderSide, PaperOrderStatus, PaperOrderType, PaperTradingSnapshot,
};
use crate::model::trade_suggestion::{
    Decision, DecisionCommand, DecisionOutcome, EntryWindow, ExpiryReason, PaperLink, RunCursor,
    RunKey, SignalKey, Suggestion,
};
use crate::model::trade_suggestion::{EntryType, Side};
use crate::store::Store;
use rusqlite::{OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

// Invalid deadline metadata sorts first so a damaged open row is reported rather than silently
// omitted. Already-closed accepted rows and bar-only windows have no timer entry.
const DEADLINE_EXPRESSION: &str = "CASE
    WHEN NOT json_valid(payload) THEN -9223372036854775808
    WHEN json_type(payload, '$.window') IS NOT 'object' THEN -9223372036854775808
    WHEN json_type(payload, '$.window.expiry') IS NULL THEN -9223372036854775808
    WHEN json_type(payload, '$.window.expiry') = 'null' THEN CASE
        WHEN json_type(payload, '$.window.deadline_ms') = 'null' THEN NULL
        WHEN json_type(payload, '$.window.deadline_ms') = 'integer'
            THEN json_extract(payload, '$.window.deadline_ms')
        ELSE -9223372036854775808 END
    WHEN status = 'active' THEN -9223372036854775808
    ELSE NULL END";

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error(transparent)]
    Storage(#[from] rusqlite::Error),
    #[error("the suggestion ledger changed")]
    Conflict,
    #[error("invalid suggestion batch")]
    InvalidBatch,
}

/// A conditional update protects decisions from an older worker result.
pub struct WindowUpdate {
    pub key: SignalKey,
    pub before: EntryWindow,
    pub after: EntryWindow,
}

/// A monitor's most recently persisted observation and its feed freshness bound.
#[derive(Clone)]
pub(crate) struct DecisionEvidence {
    pub run: RunKey,
    pub cursor: RunCursor,
    pub observed_at_ms: i64,
    pub fresh_until_ms: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PaperCommit {
    Linked(PaperLink),
    AlreadyLinked(PaperLink),
    NotFound,
    Ineligible,
    Stale,
    InvalidOrder,
}

/// A panel query is independent of the currently open charts, so deleted scripts remain visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HistoryQuery {
    pub view: HistoryView,
    pub instance_id: Option<String>,
    pub instance_ids: Option<Vec<String>>,
    pub listing: Option<String>,
    pub timeframe: Option<String>,
    pub from_ms: Option<i64>,
    pub through_ms: Option<i64>,
    pub before: Option<SignalKey>,
    pub limit: u32,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            view: HistoryView::History,
            instance_id: None,
            instance_ids: None,
            listing: None,
            timeframe: None,
            from_ms: None,
            through_ms: None,
            before: None,
            limit: 100,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HistoryView {
    Active,
    #[default]
    History,
    Accepted,
    Dismissed,
    Expired,
}

#[derive(Debug)]
pub(crate) struct HistoryPage {
    pub entries: Vec<Suggestion>,
    /// Pass this key as `before` to continue without skipping equal timestamps.
    pub next: Option<SignalKey>,
}

impl Store {
    /// Strict, stable pages for the suggestions panel. The extra row detects another page; a
    /// malformed selected row is an error rather than an incomplete or misleading history.
    pub(crate) fn query_suggestions(&self, query: &HistoryQuery) -> rusqlite::Result<HistoryPage> {
        let statuses = match query.view {
            HistoryView::Active => ("active", "active", "active"),
            HistoryView::History => ("accepted", "dismissed", "expired"),
            HistoryView::Accepted => ("accepted", "accepted", "accepted"),
            HistoryView::Dismissed => ("dismissed", "dismissed", "dismissed"),
            HistoryView::Expired => ("expired", "expired", "expired"),
        };
        let before = query.before.as_ref().map(encode).transpose()?;
        let limit = query.limit.clamp(1, 500) as usize;
        let active = query.view == HistoryView::Active;
        let deadline_order = if active {
            format!("COALESCE(({DEADLINE_EXPRESSION}), 9223372036854775807)")
        } else {
            "(0 + 0)".into()
        };
        let before_deadline = if active {
            query
                .before
                .as_ref()
                .map(|key| {
                    self.suggestion(key)?
                        .map(|entry| entry.window.deadline_ms.unwrap_or(i64::MAX))
                        .ok_or(rusqlite::Error::QueryReturnedNoRows)
                })
                .transpose()?
        } else {
            Some(0)
        };
        let source = if active {
            "suggestion_event"
        } else {
            "(SELECT signal_key, run_key, instance_id, listing, signal_close_ms, status, payload FROM suggestion_event e WHERE NOT EXISTS (SELECT 1 FROM suggestion_scan_acceptance h WHERE h.signal_key = e.signal_key) UNION ALL SELECT signal_key, run_key, instance_id, listing, signal_close_ms, status, payload FROM suggestion_scan_acceptance)"
        };
        let sql = format!(
            "SELECT signal_key, run_key, instance_id, listing, signal_close_ms, status, payload
             FROM {source} WHERE status IN (?1, ?2, ?3)
               AND (?4 IS NULL OR instance_id = ?4)
               AND (?12 IS NULL OR instance_id IN (SELECT value FROM json_each(?12)))
               AND (?5 IS NULL OR listing = ?5)
               AND (?11 IS NULL OR CASE WHEN json_valid(run_key) THEN
                   COALESCE(json_extract(run_key, '$.timeframe') = ?11, 1) ELSE 1 END)
               AND (?6 IS NULL OR signal_close_ms >= ?6)
               AND (?7 IS NULL OR signal_close_ms <= ?7)
               AND (?8 IS NULL OR {deadline_order} > ?13 OR ({deadline_order} = ?13 AND
                    (signal_close_ms < ?8 OR (signal_close_ms = ?8 AND signal_key > ?9))))
             ORDER BY {deadline_order} ASC, signal_close_ms DESC, signal_key ASC LIMIT ?10"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(
            params![
                statuses.0,
                statuses.1,
                statuses.2,
                query.instance_id,
                query.listing,
                query.from_ms,
                query.through_ms,
                query.before.as_ref().map(|key| key.close_ms),
                before,
                limit as i64 + 1,
                query.timeframe,
                query.instance_ids.as_ref().map(encode).transpose()?,
                before_deadline
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )?;
        let mut entries = Vec::new();
        for row in rows {
            let (stored_key, stored_run, instance, listing, close, stored_status, payload) = row?;
            let entry: Suggestion = decode(&payload)?;
            if encode(&entry.key)? != stored_key
                || encode(&entry.key.run)? != stored_run
                || entry.key.run.instance_id != instance
                || entry.key.run.listing != listing
                || entry.key.close_ms != close
                || status(&entry.window) != stored_status
            {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "suggestion history index disagrees with its payload",
                    )),
                ));
            }
            entries.push(entry);
        }
        let next = if entries.len() > limit {
            entries.pop();
            entries.last().map(|entry| entry.key.clone())
        } else {
            None
        };
        Ok(HistoryPage { entries, next })
    }
    /// Commits a Paper snapshot and its suggestion link together. The caller must hold the
    /// workspace and chart-publication permit through this transaction, as for acceptance.
    pub(crate) fn commit_suggestion_paper(
        &self,
        key: &SignalKey,
        proof: &DecisionEvidence,
        now_ms: i64,
        snapshot: &PaperTradingSnapshot,
        link: PaperLink,
    ) -> rusqlite::Result<PaperCommit> {
        self.in_transaction(|| {
            let Some(mut entry) = self.suggestion(key)? else {
                return Ok(PaperCommit::NotFound);
            };
            if let Some(existing) = &entry.paper_link {
                return Ok(PaperCommit::AlreadyLinked(existing.clone()));
            }
            let before = entry.window.clone();
            entry.window.advance_time(now_ms);
            if entry.window != before {
                self.write_suggestion(&entry)?;
            }
            if !matches!(entry.window.decision, Decision::Accepted { at_ms } if at_ms <= now_ms)
                || entry.window.expiry.is_some()
                || now_ms < entry.window.last_bar_ms
            {
                return Ok(PaperCommit::Ineligible);
            }
            if proof.run != key.run
                || proof.observed_at_ms > now_ms
                || now_ms >= proof.fresh_until_ms
                || proof.observed_at_ms < proof.cursor.close_ms
                || proof.cursor.close_ms < entry.window.last_bar_ms
                || self.suggestion_cursor(&key.run)?.as_ref() != Some(&proof.cursor)
            {
                return Ok(PaperCommit::Stale);
            }
            let previous = self.paper_trading()?;
            let Some(parent) = snapshot
                .orders
                .iter()
                .find(|order| order.id == link.parent_order_id)
            else {
                return Ok(PaperCommit::InvalidOrder);
            };
            let side = match entry.terms.side {
                Side::Long => PaperOrderSide::Buy,
                Side::Short => PaperOrderSide::Sell,
            };
            let kind = match entry.terms.entry_type {
                EntryType::Limit => PaperOrderType::Limit,
                EntryType::Market => PaperOrderType::Market,
            };
            let child = |role| {
                snapshot.orders.iter().any(|order| {
                    order.parent_order_id == Some(parent.id)
                        && order.account_id == parent.account_id
                        && order.instrument.key == parent.instrument.key
                        && order.role == role
                        && !matches!(
                            order.status,
                            PaperOrderStatus::Rejected
                                | PaperOrderStatus::Canceled
                                | PaperOrderStatus::Expired
                        )
                })
            };
            if parent.account_id != link.account_id
                || degenview_market_core::InstrumentId::new(
                    parent.instrument.source,
                    &parent.instrument.symbol,
                )
                .key()
                    != key.run.listing
                || parent.role != PaperOrderRole::Entry
                || parent.parent_order_id.is_some()
                || parent.side != side
                || parent.kind != kind
                || matches!(
                    parent.status,
                    PaperOrderStatus::Rejected
                        | PaperOrderStatus::Canceled
                        | PaperOrderStatus::Expired
                )
                || previous.orders.iter().any(|order| order.id == parent.id)
                || !child(PaperOrderRole::StopLoss)
                || !child(PaperOrderRole::TakeProfit)
            {
                return Ok(PaperCommit::InvalidOrder);
            }
            self.save_paper_trading(snapshot)?;
            entry.paper_link = Some(link.clone());
            self.write_suggestion(&entry)?;
            Ok(PaperCommit::Linked(link))
        })
    }
    pub(super) fn create_trade_suggestion_schema(&self) -> rusqlite::Result<()> {
        // These are device-local runtime and history tables, not sync entities.
        self.connection.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS suggestion_cursor (
                run_key TEXT PRIMARY KEY, payload TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS suggestion_event (
                signal_key TEXT PRIMARY KEY, run_key TEXT NOT NULL,
                instance_id TEXT NOT NULL, listing TEXT NOT NULL,
                signal_close_ms INTEGER NOT NULL, status TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS suggestion_scan_acceptance (
                signal_key TEXT PRIMARY KEY, run_key TEXT NOT NULL,
                instance_id TEXT NOT NULL, listing TEXT NOT NULL,
                signal_close_ms INTEGER NOT NULL, status TEXT NOT NULL,
                payload TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS suggestion_scan_acceptance_recent
                ON suggestion_scan_acceptance (signal_close_ms DESC, signal_key);
            CREATE INDEX IF NOT EXISTS suggestion_event_recent
                ON suggestion_event (signal_close_ms DESC, signal_key);
            CREATE INDEX IF NOT EXISTS suggestion_event_status
                ON suggestion_event (status, signal_close_ms DESC);
            CREATE INDEX IF NOT EXISTS suggestion_event_instance
                ON suggestion_event (instance_id, signal_close_ms DESC);
            CREATE INDEX IF NOT EXISTS suggestion_event_listing
                ON suggestion_event (listing, signal_close_ms DESC);
            CREATE INDEX IF NOT EXISTS suggestion_event_run_status
                ON suggestion_event (run_key, status, signal_close_ms);
            CREATE INDEX IF NOT EXISTS suggestion_event_deadline
                ON suggestion_event ({DEADLINE_EXPRESSION}, signal_key)
                WHERE status IN ('active', 'accepted');",
        ))
    }

    /// Record a manual acceptance of a reconstructed signal without changing a live run or its cursor.
    pub(crate) fn accept_scanned_suggestion(
        &self,
        scanned: &Suggestion,
        now_ms: i64,
    ) -> rusqlite::Result<Suggestion> {
        if now_ms < scanned.key.close_ms
            || now_ms < scanned.window.last_bar_ms
            || !scanned.terms.prices.valid_for(scanned.terms.side)
            || scanned.paper_link.is_some()
        {
            return Err(rusqlite::Error::InvalidParameterName(
                "invalid scanned suggestion".into(),
            ));
        }
        self.in_transaction(|| {
            let mut accepted = scanned.clone();
            if accepted.window.expiry.is_none() {
                accepted.window.interrupt(accepted.window.last_bar_ms);
            }
            accepted.window.decision = Decision::Accepted { at_ms: now_ms };
            self.connection.execute(
                "INSERT OR IGNORE INTO suggestion_scan_acceptance (signal_key, run_key, instance_id, listing, signal_close_ms, status, payload) VALUES (?1, ?2, ?3, ?4, ?5, 'accepted', ?6)",
                params![encode(&accepted.key)?, encode(&accepted.key.run)?, accepted.key.run.instance_id, accepted.key.run.listing, accepted.key.close_ms, encode(&accepted)?],
            )?;
            let payload: String = self.connection.query_row("SELECT payload FROM suggestion_scan_acceptance WHERE signal_key = ?1", [encode(&accepted.key)?], |row| row.get(0))?;
            let stored: Suggestion = decode(&payload)?;
            if stored.key != accepted.key || stored.terms != accepted.terms || !matches!(stored.window.decision, Decision::Accepted { .. }) {
                return Err(rusqlite::Error::InvalidParameterName("scanned suggestion identity changed".into()));
            }
            Ok(stored)
        })
    }

    pub(crate) fn scanned_acceptance(
        &self,
        key: &SignalKey,
    ) -> rusqlite::Result<Option<Suggestion>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM suggestion_scan_acceptance WHERE signal_key = ?1",
                [encode(key)?],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|payload| {
                let entry: Suggestion = decode(&payload)?;
                if &entry.key != key || !matches!(entry.window.decision, Decision::Accepted { .. })
                {
                    return Err(rusqlite::Error::InvalidParameterName(
                        "invalid scanned acceptance".into(),
                    ));
                }
                Ok(entry)
            })
            .transpose()
    }

    pub fn suggestion_cursor(&self, run: &RunKey) -> rusqlite::Result<Option<RunCursor>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM suggestion_cursor WHERE run_key = ?1",
                [encode(run)?],
                |row| row.get(0),
            )
            .optional()?;
        payload.map(|payload| decode(&payload)).transpose()
    }

    pub fn suggestion(&self, key: &SignalKey) -> rusqlite::Result<Option<Suggestion>> {
        let payload: Option<String> = self
            .connection
            .query_row(
                "SELECT payload FROM suggestion_event WHERE signal_key = ?1",
                [encode(key)?],
                |row| row.get(0),
            )
            .optional()?;
        payload
            .map(|payload| {
                let entry: Suggestion = decode(&payload)?;
                if &entry.key != key {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "suggestion identity does not match its stored key",
                        )),
                    ));
                }
                Ok(entry)
            })
            .transpose()
    }

    /// Reads newest first; an unreadable row is an error, never an empty history.
    pub fn suggestion_history(&self, limit: u32) -> rusqlite::Result<Vec<Suggestion>> {
        let mut query = self.connection.prepare(
            "SELECT payload FROM suggestion_event ORDER BY signal_close_ms DESC, signal_key LIMIT ?1",
        )?;
        let rows = query.query_map([limit], |row| row.get::<_, String>(0))?;
        rows.map(|row| decode(&row?)).collect()
    }

    /// Windows that can still be affected by an ordered close, including a timeout recorded
    /// before an earlier candle settled.
    pub fn open_suggestions_for_run(
        &self,
        run: &RunKey,
        cursor_ms: i64,
    ) -> rusqlite::Result<Vec<Suggestion>> {
        let mut query = self.connection.prepare(
            "SELECT signal_key, payload, status FROM suggestion_event WHERE run_key = ?1 AND
             (status = 'active' OR (status IN ('accepted', 'expired') AND
              CASE WHEN NOT json_valid(payload) THEN 1
              WHEN json_type(payload, '$.window.expiry') = 'null' THEN 1
              WHEN json_type(payload, '$.window.expiry.reason') = 'text'
                AND json_type(payload, '$.window.expiry.at_ms') = 'integer' THEN
                json_extract(payload, '$.window.expiry.reason') = 'TimeLimit' AND
                json_extract(payload, '$.window.expiry.at_ms') > ?2
              ELSE 1 END)) ORDER BY signal_close_ms, signal_key",
        )?;
        let rows = query.query_map(params![encode(run)?, cursor_ms], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut open = Vec::new();
        for row in rows {
            let (stored_key, payload, stored_status) = row?;
            let entry: Suggestion = decode(&payload)?;
            if &entry.key.run != run
                || encode(&entry.key)? != stored_key
                || status(&entry.window) != stored_status
            {
                return Err(rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "suggestion run does not match its stored key",
                    )),
                ));
            }
            if entry.window.expiry.is_none()
                || entry.window.expiry.is_some_and(|expiry| {
                    expiry.reason == ExpiryReason::TimeLimit && expiry.at_ms > cursor_ms
                })
            {
                open.push(entry);
            }
        }
        Ok(open)
    }

    /// Advances a deadline even when no new candle arrives. The decision and frozen terms stay as
    /// stored, and the same transaction serializes this with confirmed-bar updates.
    pub fn expire_suggestion_by_time(
        &self,
        key: &SignalKey,
        now_ms: i64,
    ) -> rusqlite::Result<Option<Suggestion>> {
        self.in_transaction(|| {
            let Some(mut entry) = self.suggestion(key)? else {
                return Ok(None);
            };
            let before = entry.window.clone();
            entry.window.advance_time(now_ms);
            if entry.window != before {
                self.write_suggestion(&entry)?;
            }
            Ok(Some(entry))
        })
    }

    /// The earliest open deadline (or a damaged open row, which the sweep will report).
    pub(crate) fn next_suggestion_deadline(&self) -> rusqlite::Result<Option<i64>> {
        self.connection
            .query_row(
                &format!(
                    "SELECT {DEADLINE_EXPRESSION} FROM suggestion_event
                WHERE status IN ('active', 'accepted') AND ({DEADLINE_EXPRESSION}) IS NOT NULL
                ORDER BY {DEADLINE_EXPRESSION}, signal_key LIMIT 1"
                ),
                [],
                |row| row.get(0),
            )
            .optional()
    }

    /// Expires a bounded batch under the write lock, serialized with decisions and live bars.
    pub(crate) fn expire_due_suggestions(
        &self,
        now_ms: i64,
        limit: u32,
    ) -> rusqlite::Result<usize> {
        self.in_transaction(|| {
            let rows = {
                let mut statement = self.connection.prepare(&format!(
                    "SELECT signal_key, run_key, instance_id, listing, signal_close_ms, status, payload
                     FROM suggestion_event WHERE status IN ('active', 'accepted')
                     AND ({DEADLINE_EXPRESSION}) <= ?1
                     ORDER BY {DEADLINE_EXPRESSION}, signal_key LIMIT ?2"
                ))?;
                let rows = statement.query_map(params![now_ms, limit.max(1)], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?, row.get::<_, i64>(4)?, row.get::<_, String>(5)?, row.get::<_, String>(6)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };
            let mut expired = 0;
            for (key, run, instance, listing, close, stored_status, payload) in rows {
                let mut entry: Suggestion = decode(&payload)?;
                let expected_deadline = EntryWindow::new(
                    entry.key.close_ms, entry.terms.ttl_minutes, entry.terms.max_bars,
                ).map(|window| window.deadline_ms);
                if encode(&entry.key)? != key || encode(&entry.key.run)? != run
                    || entry.key.run.instance_id != instance || entry.key.run.listing != listing
                    || entry.key.close_ms != close || status(&entry.window) != stored_status
                    || expected_deadline != Some(entry.window.deadline_ms)
                    || entry.window.last_bar_ms < entry.key.close_ms
                    || entry.observed_ms < entry.key.close_ms {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        0, rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, "suggestion deadline row has inconsistent identity or status")),
                    ));
                }
                let before = entry.window.clone();
                entry.window.advance_time(now_ms);
                if entry.window == before {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        0, rusqlite::types::Type::Text,
                        Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid open suggestion deadline")),
                    ));
                }
                self.write_suggestion(&entry)?;
                expired += 1;
            }
            Ok(expired)
        })
    }

    /// Retires all still-monitored windows and their trigger baselines on a feed interruption.
    pub(crate) fn interrupt_suggestion_run(
        &self,
        run: &RunKey,
        at_ms: i64,
    ) -> Result<(), LedgerError> {
        self.in_transaction(|| {
            let Some(previous) = self.suggestion_cursor(run)? else {
                return Ok(());
            };
            let entries = self.open_suggestions_for_run(run, previous.close_ms)?;
            let mut cursor = previous.clone();
            cursor.rules.clear();
            let mut updates = Vec::new();
            for entry in entries {
                let before = entry.window;
                let mut after = before.clone();
                after.interrupt(at_ms.max(before.last_bar_ms));
                if before != after {
                    updates.push(WindowUpdate {
                        key: entry.key,
                        before,
                        after,
                    });
                }
            }
            if cursor != previous || !updates.is_empty() {
                self.commit_suggestion_batch(run, Some(&previous), &cursor, &[], &updates)?;
            }
            Ok(())
        })
    }

    /// Commits a decision against the latest ledger state. A deadline reached while the command
    /// waited is persisted even when the requested decision is refused.
    pub(crate) fn decide_suggestion(
        &self,
        key: &SignalKey,
        command: DecisionCommand,
        evidence: Option<&DecisionEvidence>,
        now_ms: i64,
    ) -> rusqlite::Result<DecisionOutcome> {
        self.in_transaction(|| {
            let Some(mut entry) = self.suggestion(key)? else {
                return Ok(DecisionOutcome::NotFound);
            };
            let before = entry.window.clone();
            entry.window.advance_time(now_ms);
            let outcome = match (command, entry.window.decision) {
                (DecisionCommand::Accept, Decision::Accepted { at_ms }) => {
                    DecisionOutcome::Accepted { at_ms }
                }
                (DecisionCommand::Dismiss, Decision::Dismissed { at_ms }) => {
                    DecisionOutcome::Dismissed { at_ms }
                }
                (_, Decision::Accepted { .. } | Decision::Dismissed { .. }) => {
                    DecisionOutcome::AlreadyDecided
                }
                (_, Decision::Pending) if entry.window.expiry.is_some() => DecisionOutcome::Expired,
                (_, Decision::Pending) if now_ms < entry.window.last_bar_ms => {
                    DecisionOutcome::Unavailable
                }
                (DecisionCommand::Dismiss, Decision::Pending) => {
                    if entry.window.dismiss(now_ms) {
                        DecisionOutcome::Dismissed { at_ms: now_ms }
                    } else {
                        DecisionOutcome::Unavailable
                    }
                }
                (DecisionCommand::Accept, Decision::Pending) => match evidence {
                    None => DecisionOutcome::Unavailable,
                    Some(proof)
                        if proof.run != key.run
                            || proof.observed_at_ms > now_ms
                            || now_ms >= proof.fresh_until_ms
                            || proof.observed_at_ms < proof.cursor.close_ms =>
                    {
                        DecisionOutcome::Unavailable
                    }
                    Some(proof)
                        if proof.cursor.close_ms < entry.window.last_bar_ms
                            || self.suggestion_cursor(&key.run)?.as_ref()
                                != Some(&proof.cursor) =>
                    {
                        DecisionOutcome::Changed
                    }
                    Some(_) => {
                        if entry.window.accept(now_ms) {
                            DecisionOutcome::Accepted { at_ms: now_ms }
                        } else {
                            DecisionOutcome::Unavailable
                        }
                    }
                },
            };
            if entry.window != before {
                self.write_suggestion(&entry)?;
            }
            Ok(outcome)
        })
    }

    /// Atomically advances a run and records the changes produced by its confirmed bars.
    /// A stale cursor or window rejects the entire batch, including new signals.
    pub fn commit_suggestion_batch(
        &self,
        run: &RunKey,
        expected: Option<&RunCursor>,
        cursor: &RunCursor,
        inserted: &[Suggestion],
        updates: &[WindowUpdate],
    ) -> Result<(), LedgerError> {
        if expected.is_some_and(|old| cursor.close_ms < old.close_ms)
            || inserted.iter().any(|entry| {
                &entry.key.run != run
                    || entry.key.close_ms > cursor.close_ms
                    || expected.is_some_and(|old| entry.key.close_ms <= old.close_ms)
                    || entry.observed_ms < entry.key.close_ms
                    || entry
                        .window
                        .deadline_ms
                        .is_some_and(|deadline| entry.observed_ms >= deadline)
                    || !entry.terms.prices.valid_for(entry.terms.side)
                    || EntryWindow::new(
                        entry.key.close_ms,
                        entry.terms.ttl_minutes,
                        entry.terms.max_bars,
                    )
                    .as_ref()
                        != Some(&entry.window)
                    || entry.paper_link.is_some()
            })
            || updates.iter().any(|update| {
                &update.key.run != run
                    || update.before.decision != update.after.decision
                    || update.after.last_bar_ms > cursor.close_ms
            })
        {
            return Err(LedgerError::InvalidBatch);
        }
        self.in_transaction(|| {
            if self.suggestion_cursor(run)?.as_ref() != expected {
                return Err(LedgerError::Conflict);
            }
            let run_key = encode(run)?;
            for entry in inserted {
                let changed = self.connection.execute(
                    "INSERT OR IGNORE INTO suggestion_event
                     (signal_key, run_key, instance_id, listing, signal_close_ms, status, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        encode(&entry.key)?,
                        run_key,
                        run.instance_id,
                        run.listing,
                        entry.key.close_ms,
                        status(&entry.window),
                        encode(entry)?
                    ],
                )?;
                if changed == 0 {
                    return Err(LedgerError::Conflict);
                }
            }
            for update in updates {
                let Some(mut entry) = self.suggestion(&update.key)? else {
                    return Err(LedgerError::Conflict);
                };
                if entry.window != update.before {
                    return Err(LedgerError::Conflict);
                }
                entry.window = update.after.clone();
                self.write_suggestion(&entry)?;
            }
            self.connection.execute(
                "INSERT INTO suggestion_cursor (run_key, payload) VALUES (?1, ?2)
                 ON CONFLICT(run_key) DO UPDATE SET payload = excluded.payload",
                params![run_key, encode(cursor)?],
            )?;
            Ok(())
        })
    }

    fn write_suggestion(&self, entry: &Suggestion) -> rusqlite::Result<()> {
        let changed = self.connection.execute(
            "UPDATE suggestion_event SET status = ?2, payload = ?3 WHERE signal_key = ?1",
            params![encode(&entry.key)?, status(&entry.window), encode(entry)?],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    }
}

fn status(window: &EntryWindow) -> &'static str {
    match window.decision {
        Decision::Accepted { .. } => "accepted",
        Decision::Dismissed { .. } => "dismissed",
        Decision::Pending if window.expiry.is_some() => "expired",
        Decision::Pending => "active",
    }
}

fn encode(value: &impl Serialize) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn decode<T: DeserializeOwned>(payload: &str) -> rusqlite::Result<T> {
    serde_json::from_str(payload).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(error))
    })
}

#[cfg(test)]
mod tests;
