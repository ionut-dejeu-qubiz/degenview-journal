//! Raw Pine outputs and bounded alert summaries for scanner consumers. Chart rendering keeps using
//! `VisualOutput` and its display transforms; scanner data is captured before those transforms.

use std::collections::HashMap;

/// Which Pine output family a scanner column reads.
#[derive(Clone, Copy, Debug, serde::Deserialize, Eq, Hash, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Plot,
    Marker,
    Arrow,
    AlertCondition,
    Alert,
}
use crate::compiler::program::InputSchema;
use crate::outputs::{ArrowOutput, MarkerOutput, PlotOutput};
use crate::runtime::session::Session;
use crate::runtime::state::AlertEvent;
use crate::syntax::ast::{Expression, Literal, Route};
use crate::syntax::token::{Diagnostic, DiagnosticSeverity, Limits, SourceRange};
use crate::syntax::traversal::{CallSite, for_each_call_site};
use crate::{compiler, compiler::LibraryResolver};

use compiler::program::CompiledProgram;

/// One selectable Pine output source, identified by the parser's call-site id.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PineSource {
    pub kind: SourceKind,
    pub site: usize,
    pub title: Option<String>,
    pub fingerprint: String,
}

#[derive(Clone, Debug)]
pub struct PineSourceCatalog {
    pub input_schema: InputSchema,
    pub sources: Vec<PineSource>,
}

/// Compiles a saved script and catalogs its selectable output sources and input schema without
/// running it on market data. Only compiler-resolved Pine outputs are exposed.
pub fn compile_source_catalog(
    source: &str,
    limits: Limits,
    libraries: &dyn LibraryResolver,
) -> Result<PineSourceCatalog, Diagnostic> {
    let mut program = compiler::compile(source, limits, libraries);
    if !program.is_valid() || program.statements.is_empty() {
        return Err(program
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
            .cloned()
            .unwrap_or_else(|| {
                Diagnostic::error(
                    "PINE3001",
                    crate::DiagnosticCategory::Semantic,
                    "A script must contain an executable declaration.",
                    SourceRange::ZERO,
                )
            }));
    }
    crate::runtime::call_binding::bind(&mut program);
    let sources = sources_in(&program, source);
    Ok(PineSourceCatalog {
        input_schema: program.input_schema,
        sources,
    })
}

fn sources_in(program: &CompiledProgram, source: &str) -> Vec<PineSource> {
    let mut sources = Vec::new();
    for_each_call_site(&program.statements, &mut |call| {
        let Some(kind) = source_kind(&call) else {
            return;
        };
        let title = title_for(&call);
        let fingerprint = source
            .get(call.range.start.offset..call.range.end.offset)
            .unwrap_or_default()
            .trim()
            .to_owned();
        sources.push(PineSource {
            kind,
            site: call.site,
            title,
            fingerprint,
        });
    });
    sources.sort_by_key(|source| source.site);
    sources
}

fn source_kind(call: &CallSite<'_>) -> Option<SourceKind> {
    if call.method || call.target.is_some() {
        return None;
    }
    match (call.route, call.name) {
        (Some(Route::Visuals), "plot") => Some(SourceKind::Plot),
        (Some(Route::Visuals), "plotshape" | "plotchar") => Some(SourceKind::Marker),
        (Some(Route::Visuals), "plotarrow") => Some(SourceKind::Arrow),
        (Some(Route::Alert), "alertcondition") => Some(SourceKind::AlertCondition),
        (Some(Route::Alert), "alert") => Some(SourceKind::Alert),
        _ => None,
    }
}

fn title_for(call: &CallSite<'_>) -> Option<String> {
    let positional = call
        .arguments
        .iter()
        .filter(|argument| argument.name.is_none())
        .nth(1);
    let title = call
        .arguments
        .iter()
        .find(|argument| argument.name.as_deref() == Some("title"))
        .or(positional)?;
    literal_string(&title.value)
}

fn literal_string(expression: &Expression) -> Option<String> {
    match expression {
        Expression::Literal(Literal::String(text), _) if !text.trim().is_empty() => {
            Some(text.clone())
        }
        _ => None,
    }
}

/// Latest recorded alert information, bounded by the script's number of alert call sites rather
/// than by the interpreter's rolling event limit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlertSummary {
    confirmed: HashMap<usize, AlertEvent>,
    provisional: HashMap<usize, AlertEvent>,
}

impl AlertSummary {
    /// The newest event for a source, preferring its current provisional event when present.
    pub fn latest(&self, source_site: usize) -> Option<&AlertEvent> {
        self.provisional
            .get(&source_site)
            .or_else(|| self.confirmed.get(&source_site))
    }

    /// Starts evaluating a new realtime snapshot. The previous tick's unconfirmed events are
    /// replaced because Pine rolls that bar back before evaluating its next tick.
    pub(crate) fn begin_realtime_tick(&mut self) {
        self.provisional.clear();
    }

    pub(crate) fn record(&mut self, source_site: usize, event: AlertEvent) {
        if event.is_confirmed {
            self.provisional.remove(&source_site);
            self.confirmed.insert(source_site, event);
        } else if event.is_realtime {
            self.provisional.insert(source_site, event);
        }
    }
}

/// An execution snapshot for scanner projections. These series are unshifted and retain samples
/// hidden by chart-only `offset` and `show_last` styling.
#[derive(Clone, Debug, PartialEq)]
pub struct ScannerSnapshot {
    pub bar_count: usize,
    pub plots: Vec<PlotOutput>,
    pub markers: Vec<MarkerOutput>,
    pub arrows: Vec<ArrowOutput>,
    /// Present only when this execution opted into scanner alert observation.
    pub alerts: Option<AlertSummary>,
}

impl Session {
    /// Enables per-call-site alert observation. Disabled for chart and other ordinary Pine runs.
    pub(crate) fn enable_scanner_observer(&mut self) {
        self.scanner_alerts = Some(AlertSummary::default());
    }

    pub(crate) fn begin_scanner_realtime_tick(&mut self) {
        if let Some(alerts) = &mut self.scanner_alerts {
            alerts.begin_realtime_tick();
        }
    }

    pub(crate) fn observe_scanner_alert(&mut self, source_site: usize, event: AlertEvent) {
        if let Some(alerts) = &mut self.scanner_alerts {
            alerts.record(source_site, event);
        }
    }

    pub(crate) fn retract_scanner_provisional_alerts(&mut self) {
        if let Some(alerts) = &mut self.scanner_alerts {
            alerts.begin_realtime_tick();
        }
    }

    /// Copies the raw per-bar outputs before display offsets and visibility transforms are applied.
    pub fn scanner_snapshot(&self) -> ScannerSnapshot {
        let mut plots: Vec<_> = self.working.plots.values().cloned().collect();
        let mut markers: Vec<_> = self.working.markers.values().cloned().collect();
        let mut arrows: Vec<_> = self.working.arrows.values().cloned().collect();
        plots.sort_by_key(|output| output.id);
        markers.sort_by_key(|output| output.id);
        arrows.sort_by_key(|output| output.id);
        ScannerSnapshot {
            bar_count: (self.working.bar_index + 1).max(0) as usize,
            plots,
            markers,
            arrows,
            alerts: self.scanner_alerts.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::alert::frequency::AlertFrequency;
    use crate::compiler::NoLibraries;
    use crate::runtime::execution::ExecutionController;
    use crate::syntax::token::Limits;
    use degenview_market_core::Kline;
    use std::collections::HashMap;

    fn event(site: usize, bar: usize, is_realtime: bool, is_confirmed: bool) -> AlertEvent {
        AlertEvent {
            id: bar,
            site,
            kind: degenview_alert_core::PineAlertSignalKind::AlertCall,
            signal_site: site,
            context: None,
            bar,
            time: bar as i64,
            close_time: bar as i64,
            message: format!("event {bar}"),
            frequency: AlertFrequency::All,
            is_realtime,
            is_confirmed,
        }
    }

    fn candle(open_time: i64, open: f64, close: f64) -> Kline {
        Kline {
            open_time,
            close_time: open_time + 59_999,
            open,
            high: open.max(close),
            low: open.min(close),
            close,
            volume: 1.0,
        }
    }

    fn controller(source: &str) -> ExecutionController {
        ExecutionController::new(
            source,
            HashMap::new(),
            Default::default(),
            None,
            Limits::default(),
            &NoLibraries,
            None,
            None,
        )
        .expect("valid Pine script")
        .with_scanner_outputs()
    }

    #[test]
    fn source_catalog_lists_only_compiler_resolved_value_and_signal_sources() {
        let source = r#"//@version=6
indicator("Scanner")
plot(close, title = "Close")
plotshape(close > open, title = "Up")
plotchar(close < open, "Down")
plotarrow(close - open, title = "Direction")
alertcondition(close > open, title = "Rise", message = "up")
alert("live")
"#;
        let catalog = compile_source_catalog(source, Limits::default(), &NoLibraries)
            .expect("valid script source catalog");

        assert_eq!(
            catalog
                .sources
                .iter()
                .map(|source| source.kind)
                .collect::<Vec<_>>(),
            [
                SourceKind::Plot,
                SourceKind::Marker,
                SourceKind::Marker,
                SourceKind::Arrow,
                SourceKind::AlertCondition,
                SourceKind::Alert,
            ]
        );
        assert_eq!(
            catalog
                .sources
                .iter()
                .map(|source| source.title.as_deref())
                .collect::<Vec<_>>(),
            [
                Some("Close"),
                Some("Up"),
                Some("Down"),
                Some("Direction"),
                Some("Rise"),
                None,
            ]
        );
        assert!(
            catalog
                .sources
                .windows(2)
                .all(|pair| pair[0].site < pair[1].site)
        );
        assert!(
            catalog
                .sources
                .iter()
                .all(|source| !source.fingerprint.is_empty())
        );
    }

    fn alert_site(source: &str) -> usize {
        compile_source_catalog(source, Limits::default(), &NoLibraries)
            .unwrap()
            .sources
            .into_iter()
            .find(|source| matches!(source.kind, SourceKind::Alert | SourceKind::AlertCondition))
            .unwrap()
            .site
    }

    #[test]
    fn summary_keeps_only_the_latest_confirmed_event_per_source() {
        let mut summary = AlertSummary::default();
        summary.record(10, event(10, 1, false, true));
        summary.record(11, event(11, 2, false, true));
        summary.record(10, event(10, 3, false, true));

        assert_eq!(summary.confirmed.get(&10).map(|event| event.bar), Some(3));
        assert_eq!(summary.confirmed.get(&11).map(|event| event.bar), Some(2));
    }

    #[test]
    fn a_new_tick_retracts_only_provisional_events() {
        let mut summary = AlertSummary::default();
        summary.record(10, event(10, 1, false, true));
        summary.record(10, event(10, 2, true, false));
        summary.begin_realtime_tick();

        assert_eq!(summary.latest(10).map(|event| event.bar), Some(1));
        assert!(summary.provisional.is_empty());
    }

    #[test]
    fn scanner_snapshot_keeps_raw_values_before_chart_offsets_and_show_last() {
        let source = r#"//@version=6
indicator("Scanner")
plot(close, "Close", offset = 1)
plotshape(close > open, "Up", offset = 1, show_last = 1, text = "up")
plotarrow(close - open, "Direction", offset = 1, show_last = 1)
"#;
        let bars = [candle(0, 9.0, 10.0), candle(60_000, 10.0, 8.0)];
        let mut controller = controller(source);
        let update = controller.update(&bars, None, 180_000);
        assert!(update.error.is_none(), "{:?}", update.error);

        assert_eq!(update.output.plots[0].values, vec![None, Some(10.0)]);
        let snapshot = controller.scanner_snapshot();
        assert_eq!(snapshot.plots[0].values, vec![Some(10.0), Some(8.0)]);
        assert_eq!(snapshot.markers[0].values, vec![true, false]);
        assert_eq!(snapshot.markers[0].texts[0].as_deref(), Some("up"));
        assert_eq!(snapshot.arrows[0].values, vec![Some(1.0), Some(-2.0)]);
    }

    #[test]
    fn alert_summary_keeps_latest_event_per_source_beyond_the_runtime_tail() {
        let source = r#"//@version=6
indicator("Scanner")
alert("bar " + str.tostring(bar_index), alert.freq_all)
"#;
        let source_site = alert_site(source);
        let bars: Vec<_> = (0..250)
            .map(|index| candle(index * 60_000, 10.0, 11.0))
            .collect();
        let mut controller = controller(source);
        let update = controller.update(&bars, None, 250 * 60_000);
        assert!(update.error.is_none(), "{:?}", update.error);
        assert_eq!(update.output.alerts.len(), 200);

        let summary = controller
            .scanner_snapshot()
            .alerts
            .expect("scanner alert observer enabled");
        let latest = summary.confirmed.get(&source_site).unwrap_or_else(|| {
            panic!(
                "latest event for source site {source_site}; observed sites: {:?}",
                summary.confirmed.keys().collect::<Vec<_>>()
            )
        });
        assert_eq!(latest.bar, 249);
        assert_eq!(latest.message, "bar 249");
        assert!(!latest.is_realtime && latest.is_confirmed);
    }

    #[test]
    fn a_retracted_live_alert_keeps_the_last_confirmed_event() {
        let source = r#"//@version=6
indicator("Scanner")
alertcondition(close > open, "Up", "up")
"#;
        let source_site = alert_site(source);
        let mut controller = controller(source);
        let history = [candle(0, 1.0, 2.0)];
        controller.update(&history, None, 60_000);
        let forming = [history[0].clone(), candle(60_000, 1.0, 2.0)];
        controller.update(&forming, None, 80_000);
        let snapshot = controller.scanner_snapshot();
        let alerts = snapshot.alerts.as_ref().expect("scanner alerts");
        assert_eq!(
            alerts.latest(source_site).map(|event| event.bar),
            Some(1),
            "source site {source_site}; observed sites: {:?}",
            alerts.provisional.keys().collect::<Vec<_>>()
        );
        assert!(!alerts.latest(source_site).unwrap().is_confirmed);

        let retracted = [history[0].clone(), candle(60_000, 3.0, 2.0)];
        controller.update(&retracted, None, 90_000);
        let alerts = controller
            .scanner_snapshot()
            .alerts
            .expect("scanner alerts");
        assert_eq!(alerts.latest(source_site).map(|event| event.bar), Some(0));
        assert!(alerts.latest(source_site).unwrap().is_confirmed);
        assert!(alerts.provisional.is_empty());
    }
}
