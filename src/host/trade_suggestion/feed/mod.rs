//! Reads the chart's shared candle publication and verifies continuity for suggestion runs.
//! This reader never opens a feed or starts a fetch of its own.

use std::sync::Arc;
use std::time::Instant;

use crate::model::watchlist::quote::maximum_age_secs;
use crate::service::chart_series::{ChartSnapshot, Reader};
use degenview_market_core::market::bucket::Calendar;
use degenview_market_core::{Kline, Timeframe, VenueSymbol};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    Hidden,
    Replay,
    Unsupported,
    Loading,
    FeedError,
    Gap,
    Stale,
}

/// A feed snapshot becomes the continuity baseline only once the consumer has processed it.
pub struct Frame {
    bars: Arc<Vec<Kline>>,
    /// Only this prefix is settled. A suggestion controller must not be handed later bars:
    /// the chart controller otherwise closes a predecessor when its successor appears.
    settled_len: usize,
    pub as_of_ms: i64,
    pub fresh_until_ms: i64,
    pub observed_ms: i64,
    pub replay: bool,
    pub interrupted_at_ms: Option<i64>,
    token: u64,
    restated: u64,
    last_confirmed: Option<(i64, i64)>,
}

impl Frame {
    /// Only confirmed bars may enter the suggestion controller.
    pub fn settled_bars(&self) -> &[Kline] {
        &self.bars[..self.settled_len]
    }
}

pub enum Read {
    Ready(Frame),
    Busy,
    Unchanged,
    Unavailable(Unavailable),
}

pub struct ChartFeed {
    market: VenueSymbol,
    timeframe: Timeframe,
    reader: Option<Reader>,
    generation: u64,
    pending: Option<PendingSnapshot>,
    restated: Option<u64>,
    last_confirmed: Option<(i64, i64)>,
    interrupted_at_ms: Option<i64>,
    has_baseline: bool,
    acknowledged: Option<(Arc<Vec<Kline>>, i64)>,
}

struct PendingSnapshot {
    token: u64,
    restated: u64,
    as_of_ms: i64,
    bars: Arc<Vec<Kline>>,
    settled_len: usize,
}

impl ChartFeed {
    pub fn new(market: VenueSymbol, timeframe: Timeframe) -> Self {
        Self {
            market: market.for_timeframe(timeframe),
            timeframe,
            reader: None,
            generation: 0,
            pending: None,
            restated: None,
            last_confirmed: None,
            interrupted_at_ms: None,
            has_baseline: false,
            acknowledged: None,
        }
    }

    /// Dropping the reader releases chart demand. Any outstanding frame is invalid after this.
    pub fn suspend(&mut self, now_ms: i64) {
        if self.interrupted_at_ms.is_none() {
            self.interrupted_at_ms = Some(now_ms);
        }
        self.interrupt(now_ms);
        self.reader = None;
    }

    /// The earliest known interruption, for closing previously persisted windows on a worker.
    pub fn interrupted_at_ms(&self) -> Option<i64> {
        self.interrupted_at_ms
    }

    fn interrupt(&mut self, now_ms: i64) {
        if self.has_baseline && self.interrupted_at_ms.is_none() {
            self.interrupted_at_ms = Some(now_ms);
        }
        self.generation = self.generation.wrapping_add(1);
        self.pending = None;
    }

    /// Call before consuming an in-flight worker result on each tick. This revokes that result
    /// if a settled candle was corrected or the feed became unavailable in the meantime.
    pub fn read(&mut self, now: Instant, now_ms: i64, visible: bool, replay: bool) -> Read {
        if !visible {
            self.suspend(now_ms);
            return Read::Unavailable(Unavailable::Hidden);
        }
        if replay {
            self.suspend(now_ms);
            return Read::Unavailable(Unavailable::Replay);
        }
        let source = self.market.source();
        if source
            .bars_delay(self.market.as_str(), self.market.session())
            .is_some_and(|delay| !delay.is_zero())
            || source.settle_delay_ms().is_none()
            || matches!(
                source,
                degenview_market_core::DataSource::Custom
                    | degenview_market_core::DataSource::Formula
            )
        {
            self.suspend(now_ms);
            return Read::Unavailable(Unavailable::Unsupported);
        }
        let reader = self
            .reader
            .get_or_insert_with(|| Reader::new(&self.market, self.timeframe));
        let snapshot = reader.chart(now);
        self.offer(snapshot, now_ms)
    }

    fn offer(&mut self, snapshot: Option<ChartSnapshot>, now_ms: i64) -> Read {
        let Some(chart) = snapshot else {
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Loading);
        };
        let data = chart.snapshot;
        let reason = if data.freshness.gap {
            Some(Unavailable::Gap)
        } else if data.error.is_some() {
            Some(Unavailable::FeedError)
        } else if !chart.warmed || data.bars.is_empty() {
            Some(Unavailable::Loading)
        } else {
            None
        };
        if let Some(reason) = reason {
            self.interrupt(now_ms);
            return Read::Unavailable(reason);
        }
        let Some(as_of_ms) = data.freshness.as_of_ms.filter(|as_of| *as_of <= now_ms) else {
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Stale);
        };
        let fresh_until_ms =
            as_of_ms.saturating_add(maximum_age_secs(self.market.source()).saturating_mul(1_000));
        if now_ms >= fresh_until_ms {
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Stale);
        }
        if self.pending.is_none()
            && self.interrupted_at_ms.is_none()
            && self.restated == Some(data.restated)
            && self
                .acknowledged
                .as_ref()
                .is_some_and(|(bars, as_of)| *as_of == as_of_ms && Arc::ptr_eq(bars, &data.bars))
        {
            return Read::Unchanged;
        }
        if data
            .bars
            .windows(2)
            .any(|pair| pair[0].open_time >= pair[1].open_time)
            || data.bars.iter().any(|bar| bar.close_time <= bar.open_time)
        {
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Gap);
        }
        let calendar = Calendar {
            grid: self.market.grid(),
            timeframe: self.timeframe,
        };
        let delay = self.market.source().settle_delay_ms();
        if let Some(pending) = &self.pending {
            let changed = pending.restated != data.restated
                || as_of_ms < pending.as_of_ms
                || data.bars.len() < pending.settled_len
                || (!Arc::ptr_eq(&pending.bars, &data.bars)
                    && pending.bars[..pending.settled_len] != data.bars[..pending.settled_len]);
            if changed {
                self.interrupt(now_ms);
                return Read::Unavailable(Unavailable::Gap);
            }
            let last_open = pending.bars[pending.settled_len - 1].open_time;
            if let Some(at) = overdue_missing(calendar, last_open, &data.bars, as_of_ms, delay) {
                self.interrupted_at_ms = Some(self.interrupted_at_ms.map_or(at, |old| old.min(at)));
                self.interrupt(now_ms);
                return Read::Unavailable(Unavailable::Gap);
            }
            return Read::Busy;
        }
        let settled_len = data
            .bars
            .iter()
            .enumerate()
            .take_while(|(index, bar)| {
                delay.is_some_and(|delay| bar.close_time.saturating_add(delay) <= as_of_ms)
                    || (delay.is_none() && *index + 1 < data.bars.len())
            })
            .count();
        if settled_len == 0 {
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Loading);
        }
        let mut last = self.last_confirmed;
        let mut missing_at_ms = None;
        for bar in &data.bars[..settled_len] {
            if let Some((open, close)) = last {
                if bar.open_time <= open {
                    continue;
                }
                let expected = calendar.after(open, 1.0);
                if expected != bar.open_time {
                    let missed_close = calendar
                        .grid
                        .session_end_ms(self.timeframe, expected)
                        .saturating_sub(1)
                        .max(close);
                    missing_at_ms =
                        Some(missing_at_ms.map_or(missed_close, |at: i64| at.min(missed_close)));
                }
            }
            last = Some((bar.open_time, bar.close_time));
        }
        if self.has_baseline
            && let Some((open, _)) = last
            && let Some(at) = overdue_missing(calendar, open, &data.bars, as_of_ms, delay)
        {
            self.interrupted_at_ms = Some(self.interrupted_at_ms.map_or(at, |old| old.min(at)));
            self.interrupt(now_ms);
            return Read::Unavailable(Unavailable::Gap);
        }
        let restated = self
            .restated
            .is_some_and(|previous| previous != data.restated);
        let interrupted_at_ms = self.interrupted_at_ms.or_else(|| {
            self.has_baseline
                .then_some(missing_at_ms)
                .flatten()
                .or_else(|| (self.has_baseline && restated).then_some(now_ms))
        });
        self.generation = self.generation.wrapping_add(1);
        let token = self.generation;
        self.pending = Some(PendingSnapshot {
            token,
            restated: data.restated,
            as_of_ms,
            bars: Arc::clone(&data.bars),
            settled_len,
        });
        Read::Ready(Frame {
            bars: data.bars,
            settled_len,
            as_of_ms,
            fresh_until_ms,
            observed_ms: now_ms,
            replay: !self.has_baseline
                || missing_at_ms.is_some()
                || restated
                || self.interrupted_at_ms.is_some(),
            interrupted_at_ms,
            token,
            restated: data.restated,
            last_confirmed: last,
        })
    }

    /// A failed or replaced worker result does not advance the baseline.
    pub fn is_current(&self, frame: &Frame, now_ms: i64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|pending| pending.token == frame.token)
            && now_ms < frame.fresh_until_ms
    }

    /// Checks the latest fenced publication against the settled bars already persisted by this
    /// run. Forming-bar changes are harmless; a newly settled bar must be processed first.
    pub fn acceptance_snapshot_current(&self, chart: Option<&ChartSnapshot>, now_ms: i64) -> bool {
        if !self.has_baseline || self.pending.is_some() || self.interrupted_at_ms.is_some() {
            return false;
        }
        let Some(chart) = chart else {
            return false;
        };
        let data = &chart.snapshot;
        let Some((acknowledged, acknowledged_as_of)) = &self.acknowledged else {
            return false;
        };
        let Some((last_open, last_close)) = self.last_confirmed else {
            return false;
        };
        let Some(as_of_ms) = data.freshness.as_of_ms else {
            return false;
        };
        let Some(delay) = self.market.source().settle_delay_ms() else {
            return false;
        };
        if !chart.warmed
            || data.error.is_some()
            || data.freshness.gap
            || self.restated != Some(data.restated)
            || as_of_ms < *acknowledged_as_of
            || as_of_ms > now_ms
            || now_ms
                >= as_of_ms
                    .saturating_add(maximum_age_secs(self.market.source()).saturating_mul(1_000))
            || data
                .bars
                .windows(2)
                .any(|pair| pair[0].open_time >= pair[1].open_time)
            || data.bars.iter().any(|bar| bar.close_time <= bar.open_time)
        {
            return false;
        }
        let Some(last_index) = acknowledged
            .iter()
            .position(|bar| bar.open_time == last_open && bar.close_time == last_close)
        else {
            return false;
        };
        let settled_len = data
            .bars
            .iter()
            .take_while(|bar| bar.close_time.saturating_add(delay) <= as_of_ms)
            .count();
        if settled_len != last_index + 1 || data.bars[..settled_len] != acknowledged[..=last_index]
        {
            return false;
        }
        let calendar = Calendar {
            grid: self.market.grid(),
            timeframe: self.timeframe,
        };
        overdue_missing(calendar, last_open, &data.bars, as_of_ms, Some(delay)).is_none()
    }

    /// Call only after the resulting batch has been persisted.
    pub fn finish(&mut self, frame: &Frame, saved: bool, now_ms: i64) -> bool {
        if self
            .pending
            .as_ref()
            .is_none_or(|pending| pending.token != frame.token)
        {
            return false;
        }
        self.pending = None;
        if !saved || now_ms >= frame.fresh_until_ms {
            self.suspend(now_ms);
            return false;
        }
        self.restated = Some(frame.restated);
        self.last_confirmed = frame.last_confirmed;
        self.acknowledged = Some((Arc::clone(&frame.bars), frame.as_of_ms));
        self.has_baseline = true;
        self.interrupted_at_ms = None;
        true
    }
}

fn overdue_missing(
    calendar: Calendar,
    previous_open: i64,
    bars: &[Kline],
    as_of_ms: i64,
    delay_ms: Option<i64>,
) -> Option<i64> {
    let delay = delay_ms?;
    let expected_open = calendar.after(previous_open, 1.0);
    let expected_close = calendar
        .grid
        .session_end_ms(calendar.timeframe, expected_open)
        .saturating_sub(1);
    (expected_open > previous_open
        && as_of_ms >= expected_close.saturating_add(delay)
        && !bars.iter().any(|bar| bar.open_time == expected_open))
    .then_some(expected_close)
}

#[cfg(test)]
mod tests;
