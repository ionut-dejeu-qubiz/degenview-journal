use super::*;
use crate::service::chart_series::{ChartPublisher, Freshness, Snapshot};
use degenview_market_core::DataSource;

fn candle(open: i64) -> Kline {
    Kline {
        open_time: open,
        close_time: open + 59_999,
        open: 100.0,
        high: 101.0,
        low: 99.0,
        close: 100.0,
        volume: 1.0,
    }
}

fn market() -> VenueSymbol {
    VenueSymbol::new(DataSource::Binance, "BTCUSDT")
}

fn snapshot(bars: Vec<Kline>, as_of_ms: i64, restated: u64) -> ChartSnapshot {
    ChartSnapshot {
        warmed: true,
        snapshot: Snapshot {
            bars: Arc::new(bars),
            restated,
            feed: 0,
            error: None,
            freshness: Freshness {
                as_of_ms: Some(as_of_ms),
                gap: false,
            },
        },
    }
}

fn ready(read: Read) -> Frame {
    match read {
        Read::Ready(frame) => frame,
        _ => panic!("expected a usable chart snapshot"),
    }
}

#[test]
fn chart_reader_waits_for_publication_and_releases_demand_when_hidden() {
    let instant = Instant::now();
    let publisher = ChartPublisher::new(market(), Timeframe::MINUTE_1, instant);
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    assert!(matches!(
        feed.read(instant, 120_000, true, false),
        Read::Unavailable(Unavailable::Loading)
    ));
    assert!(publisher.has_readers());
    publisher.publish(
        instant,
        &[candle(0), candle(60_000)],
        0,
        0,
        None,
        Freshness {
            as_of_ms: Some(120_000),
            gap: false,
        },
        true,
    );
    let frame = ready(feed.read(instant, 120_000, true, false));
    assert_eq!(
        frame.settled_len, 1,
        "the newest bar is still within the venue's settlement delay"
    );
    assert_eq!(frame.settled_bars().len(), 1);
    assert!(frame.replay);
    assert!(matches!(
        feed.read(instant, 120_000, true, false),
        Read::Busy
    ));
    assert!(matches!(
        feed.read(instant, 120_000, false, false),
        Read::Unavailable(Unavailable::Hidden)
    ));
    assert!(!publisher.has_readers());
    assert!(
        !feed.finish(&frame, true, 120_000),
        "a hidden workspace invalidates its in-flight result"
    );
}

#[test]
fn acknowledged_snapshot_is_not_offered_repeatedly_but_still_expires() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let chart = snapshot(vec![candle(0)], 90_000, 1);
    let frame = ready(feed.offer(Some(chart.clone()), 90_000));
    let expires = frame.fresh_until_ms;
    assert!(feed.finish(&frame, true, 90_000));
    assert!(matches!(
        feed.offer(Some(chart.clone()), 90_001),
        Read::Unchanged
    ));
    assert!(matches!(
        feed.offer(Some(chart), expires),
        Read::Unavailable(Unavailable::Stale)
    ));
}

#[test]
fn acceptance_requires_all_newly_settled_bars_to_be_processed() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let base = snapshot(vec![candle(0), candle(60_000)], 90_000, 1);
    let frame = ready(feed.offer(Some(base.clone()), 90_000));
    assert!(feed.finish(&frame, true, 90_000));
    assert!(feed.acceptance_snapshot_current(Some(&base), 90_000));

    let mut forming = candle(60_000);
    forming.close = 100.5;
    let updated = snapshot(vec![candle(0), forming.clone()], 120_000, 1);
    assert!(feed.acceptance_snapshot_current(Some(&updated), 120_000));
    let settled = snapshot(vec![candle(0), forming.clone()], 150_000, 1);
    assert!(!feed.acceptance_snapshot_current(Some(&settled), 150_000));

    let mut corrected = candle(0);
    corrected.close = 100.5;
    let correction = snapshot(vec![corrected, forming], 120_000, 1);
    assert!(!feed.acceptance_snapshot_current(Some(&correction), 120_000));
    let mut gap = updated.clone();
    gap.snapshot.freshness.gap = true;
    assert!(!feed.acceptance_snapshot_current(Some(&gap), 120_000));
    assert!(!feed.acceptance_snapshot_current(None, 120_000));
    assert!(matches!(
        feed.offer(Some(updated.clone()), 120_000),
        Read::Ready(_)
    ));
    assert!(!feed.acceptance_snapshot_current(Some(&updated), 120_000));
    feed.suspend(120_000);
    assert!(!feed.acceptance_snapshot_current(Some(&base), 120_000));
}

#[test]
fn chart_fence_keeps_publications_stable_until_it_is_released() {
    use crate::service::chart_series::ChartFence;
    use std::sync::mpsc;
    use std::time::Duration;
    let market = VenueSymbol::new(DataSource::Binance, "SUGGESTIONFENCETESTUSDT");
    let now = Instant::now();
    let publisher = Arc::new(ChartPublisher::new(
        market.clone(),
        Timeframe::MINUTE_1,
        now,
    ));
    let _reader = Reader::new(&market, Timeframe::MINUTE_1);
    publisher.publish(
        now,
        &[candle(0)],
        0,
        0,
        None,
        Freshness {
            as_of_ms: Some(90_000),
            gap: false,
        },
        true,
    );
    let fence = ChartFence::new(&market, Timeframe::MINUTE_1);
    let held = fence.try_hold().unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let other = publisher.clone();
    let worker = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        other.publish(
            Instant::now(),
            &[candle(0), candle(60_000)],
            0,
            0,
            None,
            Freshness {
                as_of_ms: Some(150_000),
                gap: false,
            },
            true,
        );
        done_tx.send(()).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(
        held.chart(Instant::now())
            .unwrap()
            .unwrap()
            .snapshot
            .bars
            .len(),
        1
    );
    drop(held);
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert_eq!(
        fence
            .try_hold()
            .unwrap()
            .chart(Instant::now())
            .unwrap()
            .unwrap()
            .snapshot
            .bars
            .len(),
        2
    );
}

#[test]
fn a_new_settled_bar_blocks_a_queued_acceptance_until_it_is_processed() {
    use crate::host::trade_suggestion::{
        CommitPermit, CommitPurpose, Continuity, FeedFreshness, Monitor, MonitorError,
        RunDescription,
    };
    use crate::model::trade_suggestion::{
        Decision, DecisionCommand, DecisionOutcome, ExpiryReason, RunKey,
    };
    use crate::service::chart_series::ChartFence;
    use crate::service::work_queue::wait_until;
    use crate::store::Store;
    use degenview_market_core::lock::lock;
    use degenview_pine::suggestion::{BarObservations, Batch, Observation};
    use std::collections::BTreeMap;
    use std::sync::{
        Mutex,
        atomic::{AtomicI64, Ordering},
    };

    struct FeedPermit {
        feed: Arc<Mutex<ChartFeed>>,
        fence: ChartFence,
        clock: Arc<AtomicI64>,
    }
    impl CommitPermit for FeedPermit {
        fn with_permit(
            &self,
            purpose: CommitPurpose,
            transaction: &mut dyn FnMut(
                &mut dyn FnMut() -> Result<(), MonitorError>,
            ) -> Result<(), MonitorError>,
        ) -> Result<(), MonitorError> {
            let mut feed_guard = None;
            let mut fence_guard = None;
            let mut acquire = || {
                if purpose == CommitPurpose::Observation {
                    return Ok(());
                }
                let feed = self
                    .feed
                    .try_lock()
                    .map_err(|_| MonitorError::WorkspaceBusy)?;
                let fence = self.fence.try_hold().ok_or(MonitorError::WorkspaceBusy)?;
                let chart = fence
                    .chart(Instant::now())
                    .map_err(|()| MonitorError::WorkspaceBusy)?;
                if !feed
                    .acceptance_snapshot_current(chart.as_ref(), self.clock.load(Ordering::SeqCst))
                {
                    return Err(MonitorError::Obsolete);
                }
                feed_guard = Some(feed);
                fence_guard = Some(fence);
                Ok(())
            };
            let result = transaction(&mut acquire);
            drop(acquire);
            drop(fence_guard);
            drop(feed_guard);
            result
        }
    }
    let batch = |close_ms: i64, trigger: bool, valid: bool, live: bool| Batch {
        rebuilt: !live,
        overflowed: false,
        bars: vec![BarObservations {
            open_ms: close_ms - 59_999,
            close_ms,
            realtime: live,
            eligible_live: live,
            rules: vec![Observation {
                id: "long".into(),
                side: "long".into(),
                trigger: Some(trigger),
                valid: Some(valid),
                entry_type: "limit".into(),
                entry: Some(100.0),
                stop_loss: Some(90.0),
                take_profit: Some(120.0),
                ttl_minutes: Some(30),
                max_bars: Some(0),
                reason: "test".into(),
            }],
        }],
    };
    let market = VenueSymbol::new(DataSource::Binance, "SUGGESTIONACCEPTTESTUSDT");
    let instant = Instant::now();
    let publisher = ChartPublisher::new(market.clone(), Timeframe::MINUTE_1, instant);
    let feed = Arc::new(Mutex::new(ChartFeed::new(
        market.clone(),
        Timeframe::MINUTE_1,
    )));
    assert!(matches!(
        lock(&feed).read(instant, 140_000, true, false),
        Read::Unavailable(Unavailable::Loading)
    ));
    let clock = Arc::new(AtomicI64::new(140_000));
    let sample = clock.clone();
    let permit = Arc::new(FeedPermit {
        feed: feed.clone(),
        fence: ChartFence::new(&market, Timeframe::MINUTE_1),
        clock: clock.clone(),
    });
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let description = RunDescription {
        key: RunKey {
            instance_id: "chart-script".into(),
            revision: "one".into(),
            listing: "binance:SUGGESTIONACCEPTTESTUSDT".into(),
            timeframe: "1m".into(),
            session: "regular".into(),
        },
        script_name: "T".into(),
        quote_currency: "USDT".into(),
        tick_size: 0.01,
        inputs: BTreeMap::new(),
    };
    let mut monitor = Monitor {
        clock: Arc::new(move || sample.load(Ordering::SeqCst)),
        ..Default::default()
    };
    monitor.set_commit_permit(permit);
    for (bars, as_of, close, trigger, live) in [
        (vec![candle(0)], 140_000, 59_999, false, false),
        (
            vec![candle(0), candle(60_000)],
            200_000,
            119_999,
            true,
            true,
        ),
    ] {
        clock.store(as_of, Ordering::SeqCst);
        publisher.publish(
            Instant::now(),
            &bars,
            0,
            0,
            None,
            Freshness {
                as_of_ms: Some(as_of),
                gap: false,
            },
            true,
        );
        let frame = ready(lock(&feed).read(Instant::now(), as_of, true, false));
        let freshness = FeedFreshness {
            as_of_ms: frame.as_of_ms,
            fresh_until_ms: frame.fresh_until_ms,
        };
        assert!(
            monitor
                .start_fresh(
                    store.clone(),
                    description.clone(),
                    batch(close, trigger, true, live),
                    Continuity::Verified,
                    as_of,
                    freshness,
                    None
                )
                .is_ok()
        );
        wait_until("observation did not persist", || {
            monitor.poll().is_some_and(|result| {
                result.unwrap();
                true
            })
        });
        assert!(lock(&feed).finish(&frame, true, as_of));
    }
    let held = lock(&store);
    let key = held.suggestion_history(1).unwrap().remove(0).key;
    assert!(
        monitor
            .start_decision(store.clone(), key.clone(), DecisionCommand::Accept, None)
            .is_ok()
    );
    clock.store(210_000, Ordering::SeqCst);
    publisher.publish(
        Instant::now(),
        &[candle(0), candle(60_000), candle(120_000)],
        0,
        0,
        None,
        Freshness {
            as_of_ms: Some(210_000),
            gap: false,
        },
        true,
    );
    drop(held);
    wait_until("stale acceptance did not answer", || {
        monitor.poll_decision().is_some_and(|result| {
            assert_eq!(result.unwrap(), DecisionOutcome::Unavailable);
            true
        })
    });
    assert_eq!(
        lock(&store)
            .suggestion(&key)
            .unwrap()
            .unwrap()
            .window
            .decision,
        Decision::Pending
    );
    let frame = ready(lock(&feed).read(Instant::now(), 210_000, true, false));
    let freshness = FeedFreshness {
        as_of_ms: frame.as_of_ms,
        fresh_until_ms: frame.fresh_until_ms,
    };
    assert!(
        monitor
            .start_fresh(
                store.clone(),
                description,
                batch(179_999, true, false, true),
                Continuity::Verified,
                210_000,
                freshness,
                None
            )
            .is_ok()
    );
    wait_until("invalidation did not persist", || {
        monitor.poll().is_some_and(|result| {
            result.unwrap();
            true
        })
    });
    assert!(lock(&feed).finish(&frame, true, 210_000));
    let saved = lock(&store).suggestion(&key).unwrap().unwrap();
    assert_eq!(
        saved.window.expiry.unwrap().reason,
        ExpiryReason::ConditionFailed
    );
}

#[test]
fn a_feed_without_a_known_settlement_bound_is_unsupported() {
    let mut feed = ChartFeed::new(
        VenueSymbol::new(DataSource::CoinGecko, "BTC"),
        Timeframe::MINUTE_1,
    );
    assert!(matches!(
        feed.read(Instant::now(), 120_000, true, false),
        Read::Unavailable(Unavailable::Unsupported)
    ));
}

#[test]
fn a_normal_weekend_is_not_a_missing_stock_candle() {
    use degenview_market_core::calendar::days_from_civil;
    let utc = |year: i64, month: i64, day: i64, hour: i64, minute: i64| {
        days_from_civil(year, month, day) * 86_400_000 + hour * 3_600_000 + minute * 60_000
    };
    let friday = utc(2026, 11, 20, 20, 30);
    let monday = utc(2026, 11, 23, 14, 30);
    let stock_bar = |open| Kline {
        open_time: open,
        close_time: open + 1_800_000 - 1,
        open: 100.0,
        high: 101.0,
        low: 99.0,
        close: 100.0,
        volume: 1.0,
    };
    let market = VenueSymbol::new(DataSource::Alpaca, "AAPL");
    let mut feed = ChartFeed::new(market, Timeframe::MINUTE_30);
    let friday_as_of = friday + 1_860_000;
    let first = ready(feed.offer(
        Some(snapshot(vec![stock_bar(friday)], friday_as_of, 1)),
        friday_as_of,
    ));
    assert!(feed.finish(&first, true, friday_as_of));
    let monday_as_of = monday + 1_860_000;
    let next = ready(feed.offer(
        Some(snapshot(
            vec![stock_bar(friday), stock_bar(monday)],
            monday_as_of,
            1,
        )),
        monday_as_of,
    ));
    assert!(!next.replay);
    assert!(next.interrupted_at_ms.is_none());
}

#[test]
fn a_result_that_finishes_after_feed_freshness_is_not_acknowledged() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let frame = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(!feed.finish(&frame, true, frame.fresh_until_ms));
    let next = ready(feed.offer(Some(snapshot(vec![candle(0)], 150_000, 1)), 150_000));
    assert!(next.replay);
}

#[test]
fn a_missing_confirmed_candle_requests_replay_from_the_last_known_close() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let first = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 150_000, 1)),
        150_000,
    ));
    assert!(feed.finish(&first, true, 150_000));
    let next = ready(feed.offer(
        Some(snapshot(
            vec![candle(0), candle(60_000), candle(180_000)],
            300_000,
            1,
        )),
        300_000,
    ));
    assert!(next.replay);
    assert_eq!(next.interrupted_at_ms, Some(179_999));
}

#[test]
fn a_failed_result_does_not_advance_the_continuity_baseline() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let first = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(feed.finish(&first, true, 90_000));
    let next = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 150_000, 1)),
        150_000,
    ));
    assert!(!next.replay);
    assert!(!feed.finish(&next, false, 150_000));
    let retry = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 150_000, 1)),
        150_000,
    ));
    assert!(retry.replay);
    assert_eq!(retry.interrupted_at_ms, Some(150_000));
}

#[test]
fn stale_or_gapped_feed_revokes_an_inflight_snapshot() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let first = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(feed.finish(&first, true, 90_000));
    let pending = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 150_000, 1)),
        150_000,
    ));
    let mut broken = snapshot(vec![candle(0), candle(60_000)], 150_000, 1);
    broken.snapshot.freshness.gap = true;
    assert!(matches!(
        feed.offer(Some(broken), 150_000),
        Read::Unavailable(Unavailable::Gap)
    ));
    assert!(!feed.finish(&pending, true, 150_000));
    assert!(matches!(
        feed.offer(Some(snapshot(vec![candle(0)], 150_000, 1)), 195_000),
        Read::Unavailable(Unavailable::Stale)
    ));
}

#[test]
fn a_correction_to_a_settled_bar_revokes_inflight_work() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let first = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(feed.finish(&first, true, 90_000));
    let pending = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 150_000, 1)),
        150_000,
    ));
    let mut corrected = candle(0);
    corrected.close = 100.5;
    assert!(matches!(
        feed.offer(
            Some(snapshot(vec![corrected, candle(60_000)], 151_000, 1)),
            151_000
        ),
        Read::Unavailable(Unavailable::Gap)
    ));
    assert!(!feed.is_current(&pending, 151_000));
    assert!(!feed.finish(&pending, true, 151_000));
}

#[test]
fn a_forming_bar_change_does_not_invalidate_settled_work() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let pending = ready(feed.offer(
        Some(snapshot(vec![candle(0), candle(60_000)], 120_000, 1)),
        120_000,
    ));
    let mut forming = candle(60_000);
    forming.close = 100.5;
    assert!(matches!(
        feed.offer(
            Some(snapshot(vec![candle(0), forming], 121_000, 1)),
            121_000
        ),
        Read::Busy
    ));
    assert!(feed.finish(&pending, true, 121_000));
}

#[test]
fn an_overdue_missing_candle_blocks_the_feed_even_without_a_later_candle() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let first = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(feed.finish(&first, true, 90_000));
    assert!(matches!(
        feed.offer(Some(snapshot(vec![candle(0)], 150_000, 1)), 150_000),
        Read::Unavailable(Unavailable::Gap)
    ));
    assert_eq!(feed.interrupted_at_ms, Some(119_999));
}

#[test]
fn an_overdue_gap_revokes_a_batch_still_in_flight() {
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let pending = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    assert!(matches!(
        feed.offer(Some(snapshot(vec![candle(0)], 150_000, 1)), 150_000),
        Read::Unavailable(Unavailable::Gap)
    ));
    assert!(!feed.is_current(&pending, 150_000));
    assert_eq!(feed.interrupted_at_ms, Some(119_999));
}

#[test]
fn historical_scan_job_uses_settled_chart_data_and_rejects_gaps() {
    use crate::host::trade_suggestion::execution::Configuration;
    use crate::host::trade_suggestion::scan::{JobError, ScanJob};
    use crate::service::work_queue::wait_until;
    use std::collections::HashMap;

    let source = "//@version=6\nindicator(\"T\")\n\
        degenview.suggest(\"long\", \"long\", close > 100, true, \"limit\", close, close - 1, close + 2)";
    let config =
        Configuration::new(source.into(), HashMap::new(), market(), Timeframe::MINUTE_1).unwrap();
    let description = config
        .describe("instance".into(), "T".into(), "USDT".into(), 0.01)
        .unwrap();
    let mut second = candle(60_000);
    second.close = 110.0;
    let mut job = ScanJob::start(
        config.clone(),
        description.clone(),
        snapshot(vec![candle(0), second, candle(120_000)], 150_000, 0),
        100,
        150_000,
        None,
        None,
    );
    wait_until("historical scan did not finish", || {
        job.poll().is_some_and(|answer| {
            let result = answer.unwrap();
            assert_eq!(result.requested_bars, 100);
            assert_eq!(result.available_bars, 2);
            assert_eq!(result.suggestions.len(), 1);
            assert!(result.rejected.is_empty());
            true
        })
    });
    let mut job = ScanJob::start(
        config,
        description,
        snapshot(vec![candle(0), candle(120_000)], 240_000, 0),
        100,
        240_000,
        None,
        None,
    );
    wait_until("historical gap check did not finish", || {
        job.poll().is_some_and(|answer| {
            assert!(matches!(answer, Err(JobError::Gap)));
            true
        })
    });
}

#[test]
fn settled_chart_snapshots_reach_pine_and_the_ledger_in_order() {
    use crate::host::trade_suggestion::execution::{Configuration, Executor};
    use crate::host::trade_suggestion::{Continuity, FeedFreshness, Monitor, RunDescription};
    use crate::model::trade_suggestion::RunKey;
    use crate::service::work_queue::wait_until;
    use crate::store::Store;
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;

    let source = "//@version=6\nindicator(\"T\")\n\
        degenview.suggest(\"long\", \"long\", close > 100, true, \"limit\", close, close - 1, close + 2)";
    let config =
        Configuration::new(source.into(), HashMap::new(), market(), Timeframe::MINUTE_1).unwrap();
    let description = RunDescription {
        key: RunKey {
            instance_id: "chart-script".into(),
            revision: "one".into(),
            listing: "Binance:BTCUSDT".into(),
            timeframe: "1m".into(),
            session: "regular".into(),
        },
        script_name: "T".into(),
        quote_currency: "USDT".into(),
        tick_size: 0.01,
        inputs: BTreeMap::new(),
    };
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let mut monitor = Monitor {
        clock: Arc::new(|| 0),
        ..Default::default()
    };
    monitor.set_commit_permit(Arc::new(
        crate::host::trade_suggestion::UnrestrictedTestPermit,
    ));
    let mut executor = Executor::new(config);
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let mut next = candle(60_000);
    next.open = 110.0;
    next.high = 111.0;
    next.low = 109.0;
    next.close = 110.0;
    for (bars, now, expected) in [
        (vec![candle(0)], 90_000, 0),
        (vec![candle(0), next], 150_000, 1),
    ] {
        let frame = ready(feed.offer(Some(snapshot(bars, now, 0)), now));
        assert!(executor.start(frame, None).is_ok());
        let mut output = None;
        wait_until("Pine run did not finish", || {
            if let Some(result) = executor.poll() {
                output = Some(result.unwrap());
            }
            output.is_some()
        });
        let output = output.unwrap();
        assert!(feed.is_current(&output.frame, now));
        assert!(output.update.error.is_none());
        let continuity = output
            .frame
            .interrupted_at_ms
            .map_or(Continuity::Verified, |at_ms| Continuity::Interrupted {
                at_ms,
            });
        let freshness = FeedFreshness {
            as_of_ms: output.frame.as_of_ms,
            fresh_until_ms: output.frame.fresh_until_ms,
        };
        assert!(
            monitor
                .start_fresh(
                    store.clone(),
                    description.clone(),
                    output.update.batch,
                    continuity,
                    now,
                    freshness,
                    None
                )
                .is_ok()
        );
        wait_until("ledger write did not finish", || {
            monitor.poll().is_some_and(|result| {
                assert_eq!(result.unwrap().created, expected);
                true
            })
        });
        assert!(feed.finish(&output.frame, true, now));
        assert_eq!(monitor.acceptance_available(now), expected == 1);
    }
    let history = degenview_market_core::lock::lock(&store)
        .suggestion_history(10)
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].terms.prices.entry, 110.0);
}

#[test]
fn a_changed_library_revision_refuses_the_run() {
    use crate::host::trade_suggestion::execution::{Configuration, Executor, Failure};
    use crate::service::work_queue::wait_until;
    use std::collections::HashMap;
    let mut feed = ChartFeed::new(market(), Timeframe::MINUTE_1);
    let frame = ready(feed.offer(Some(snapshot(vec![candle(0)], 90_000, 1)), 90_000));
    let mut config = Configuration::new(
        "//@version=6\nindicator(\"T\")".into(),
        HashMap::new(),
        market(),
        Timeframe::MINUTE_1,
    )
    .unwrap();
    config.make_library_revision_stale();
    let mut executor = Executor::new(config);
    assert!(executor.start(frame, None).is_ok());
    wait_until("stale run did not finish", || {
        executor.poll().is_some_and(|result| {
            assert!(matches!(result, Err(Failure::LibrariesChanged)));
            true
        })
    });
    feed.suspend(90_000);
}
