use super::*;
use crate::service::chart_series::ChartPublisher;
use crate::service::work_queue::wait_until;
use crate::workspace::test_support::empty_workspace;
use degenview_market_core::{DataSource, InstrumentId, lock::lock};
use degenview_pine::compiler::program::InputValue;

fn permit(_: CommitContext) -> Arc<dyn CommitPermit> {
    Arc::new(crate::host::trade_suggestion::UnrestrictedTestPermit)
}

#[test]
fn chart_scan_uses_only_enabled_scripts_and_rejects_changed_inputs() {
    use crate::service::chart_series::Freshness;
    use degenview_market_core::Kline;

    let mut workspace = empty_workspace(124);
    workspace.shared_timeframe = Timeframe::MINUTE_1;
    let ctx = eframe::egui::Context::default();
    workspace.add_chart_for(
        &InstrumentId::new(DataSource::Binance, "SCANTESTUSDT"),
        &ctx,
    );
    let source = "//@version=6\nindicator(\"T\")\n\
        degenview.suggest(\"long\", \"long\", close > 100, true, \"limit\", close, close - 1, close + 2)";
    let first = workspace.charts[0]
        .chart
        .add_pine_instance(None, "First", source);
    let second = workspace.charts[0]
        .chart
        .add_pine_instance(None, "Second", source);
    workspace.charts[0]
        .chart
        .add_pine_instance(None, "Disabled", source);
    for script in [first, second] {
        workspace.charts[0]
            .chart
            .set_suggestions_enabled(script, true)
            .unwrap();
    }
    let now = Instant::now();
    let publisher = ChartPublisher::new(
        VenueSymbol::new(DataSource::Binance, "SCANTESTUSDT"),
        Timeframe::MINUTE_1,
        now,
    );
    workspace.tick_suggestions(now, 150_000, true, 1, |_, _, _| true, permit, None);
    let candle = |open, price| Kline {
        open_time: open,
        close_time: open + 59_999,
        open: price,
        high: price + 1.0,
        low: price - 1.0,
        close: price,
        volume: 1.0,
    };
    publisher.publish(
        now,
        &[candle(0, 100.0), candle(60_000, 110.0)],
        0,
        0,
        None,
        Freshness {
            as_of_ms: Some(150_000),
            gap: false,
        },
        true,
    );
    let mut scan = scan::ChartScan::start(&workspace, 100, now, 150_000, None).unwrap();
    let mut first_signal = None;
    wait_until("chart scan did not finish", || {
        scan.poll(&workspace).is_some_and(|answer| {
            let results = answer.unwrap();
            assert_eq!(results.len(), 2);
            assert!(results.iter().all(|result| result.suggestions.len() == 1));
            first_signal = Some(results[0].suggestions[0].clone());
            true
        })
    });
    lock(&workspace.store)
        .accept_scanned_suggestion(&first_signal.unwrap(), 150_000)
        .unwrap();
    let mut rescanned = scan::ChartScan::start(&workspace, 100, now, 150_000, None).unwrap();
    wait_until("chart rescan did not finish", || {
        rescanned.poll(&workspace).is_some_and(|answer| {
            let results = answer.unwrap();
            assert_eq!(
                results
                    .iter()
                    .flat_map(|result| &result.suggestions)
                    .filter(|entry| matches!(
                        entry.window.decision,
                        crate::model::trade_suggestion::Decision::Accepted { .. }
                    ))
                    .count(),
                1
            );
            true
        })
    });
    let mut scan = scan::ChartScan::start(&workspace, 100, now, 150_000, None).unwrap();
    workspace.charts[0].chart.set_pine_instance_inputs(
        first,
        &HashMap::from([("length".into(), InputValue::Int(7))]),
    );
    assert!(matches!(
        scan.poll(&workspace),
        Some(Err(scan::ScanError::Changed))
    ));
}

#[test]
fn saved_visible_runs_retire_before_a_replacement_can_read_the_chart() {
    let mut workspace = empty_workspace(123);
    let ctx = eframe::egui::Context::default();
    let chart = workspace
        .add_chart_for(
            &InstrumentId::new(DataSource::Binance, "SUGGESTIONTESTUSDT"),
            &ctx,
        )
        .chart_id;
    let script =
        workspace.charts[0]
            .chart
            .add_pine_instance(None, "T", "//@version=6\nindicator(\"T\")");
    workspace.charts[0]
        .chart
        .set_suggestions_enabled(script, true)
        .unwrap();
    let now = Instant::now();
    let publisher = ChartPublisher::new(
        VenueSymbol::new(DataSource::Binance, "SUGGESTIONTESTUSDT"),
        workspace.shared_timeframe,
        now,
    );
    assert!(workspace.tick_suggestions(now, 90_000, true, 0, |_, _, _| false, permit, None));
    assert!(!publisher.has_readers());
    let store = workspace.store.clone();
    let guard = lock(&store);
    assert!(!workspace.tick_suggestions(now, 90_000, true, 1, |_, _, _| true, permit, None));
    assert!(publisher.has_readers());

    let mut appearance = workspace.charts[0].chart.appearance();
    appearance.style.chart_type = crate::model::ChartType::Bars;
    workspace.charts[0].chart.set_appearance(appearance);
    assert!(!workspace.tick_suggestions(now, 90_000, true, 1, |_, _, _| false, permit, None));
    assert!(publisher.has_readers());

    workspace.charts[0].chart.set_pine_instance_inputs(
        script,
        &HashMap::from([("length".into(), InputValue::Int(7))]),
    );
    assert!(workspace.tick_suggestions(now, 91_000, true, 1, |_, _, _| false, permit, None));
    assert!(!publisher.has_readers());
    assert_eq!(workspace.suggestion_runs.retired.len(), 1);
    assert!(!workspace.tick_suggestions(now, 91_000, true, 2, |_, _, _| true, permit, None));
    assert!(
        workspace.suggestion_runs.slots[&(chart, script)]
            .runner
            .is_none()
    );
    drop(guard);
    wait_until("replacement did not wait for retirement", || {
        workspace.tick_suggestions(now, 91_000, true, 2, |_, _, _| true, permit, None);
        workspace.suggestion_runs.slots[&(chart, script)]
            .runner
            .is_some()
    });
    workspace.tick_suggestions(now, 92_000, false, 2, |_, _, _| true, permit, None);
    assert!(!publisher.has_readers());
}

#[test]
fn a_chart_generation_change_revokes_the_suggestion_commit_context() {
    let mut workspace = empty_workspace(125);
    let ctx = eframe::egui::Context::default();
    let chart = workspace
        .add_chart_for(
            &InstrumentId::new(DataSource::Binance, "SUGGESTIONGENERATIONUSDT"),
            &ctx,
        )
        .chart_id;
    let script =
        workspace.charts[0]
            .chart
            .add_pine_instance(None, "T", "//@version=6\nindicator(\"T\")");
    workspace.charts[0]
        .chart
        .set_suggestions_enabled(script, true)
        .unwrap();

    let context = workspace
        .suggestion_context_for_test(chart, script)
        .expect("enabled script has a commit context");
    assert!(workspace.suggestion_context_is_current(&context));

    workspace.charts[0].generation += 1;
    assert!(!workspace.suggestion_context_is_current(&context));
}
