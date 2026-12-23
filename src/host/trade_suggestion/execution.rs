//! A settled-chart-only Pine controller, run on the script work queue.

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::host::trade_suggestion::RunDescription;
use crate::host::trade_suggestion::feed::Frame;
use crate::model::pine::instance::StoredInput;
use crate::model::trade_suggestion::RunKey;
use crate::service::notify::Notify;
use crate::service::work_queue::{Pending, SCRIPTS};
use crate::store::scripts::registry::LibraryRegistry;
use degenview_market_core::{InstrumentId, Kline, Timeframe, VenueSymbol};
use degenview_pine::compiler::program::{InputValue, SymbolInfo};
use degenview_pine::runtime::execution::{ExecutionController, SuggestionUpdate};
use degenview_pine::{Diagnostic, Limits};

#[derive(Clone)]
pub struct Configuration {
    source: Arc<str>,
    inputs: HashMap<String, InputValue>,
    market: VenueSymbol,
    timeframe: Timeframe,
    library_revision: u64,
    library_identity: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigurationError {
    #[error("the Pine library catalog is unavailable")]
    LibrariesUnavailable,
    #[error("an input is not a finite number")]
    NonFiniteInput,
    #[error("the run identity or market terms are invalid")]
    InvalidRun,
    #[error("the run configuration could not be encoded")]
    Encoding(#[from] serde_json::Error),
}

impl Configuration {
    /// Captures the exact library catalog used by this execution, including across app restarts.
    pub fn new(
        source: Arc<str>,
        inputs: HashMap<String, InputValue>,
        market: VenueSymbol,
        timeframe: Timeframe,
    ) -> Result<Self, ConfigurationError> {
        if inputs
            .values()
            .any(|value| matches!(value, InputValue::Float(n) if !n.is_finite()))
        {
            return Err(ConfigurationError::NonFiniteInput);
        }
        let (library_revision, library_identity) =
            LibraryRegistry::snapshot_identity().ok_or(ConfigurationError::LibrariesUnavailable)?;
        Ok(Self {
            source,
            inputs,
            market: market.for_timeframe(timeframe),
            timeframe,
            library_revision,
            library_identity,
        })
    }

    pub fn market(&self) -> &VenueSymbol {
        &self.market
    }
    pub fn timeframe(&self) -> Timeframe {
        self.timeframe
    }

    /// Builds the ledger identity and frozen inputs from the same values the executor uses.
    pub fn describe(
        &self,
        instance_id: String,
        script_name: String,
        quote_currency: String,
        tick_size: f64,
    ) -> Result<RunDescription, ConfigurationError> {
        if instance_id.trim().is_empty()
            || quote_currency.trim().is_empty()
            || !tick_size.is_finite()
            || tick_size <= 0.0
        {
            return Err(ConfigurationError::InvalidRun);
        }
        let inputs: BTreeMap<_, _> = self
            .inputs
            .iter()
            .map(|(name, value)| (name.clone(), StoredInput::from(value)))
            .collect();
        // Version the encoding so future changes cannot alias previously persisted identities.
        let encoded = serde_json::to_string(&(
            1,
            self.source.as_ref(),
            &inputs,
            &self.library_identity,
            &quote_currency,
            tick_size,
        ))?;
        let frozen = inputs
            .into_iter()
            .map(|(name, value)| Ok((name, serde_json::to_value(value)?)))
            .collect::<Result<_, serde_json::Error>>()?;
        Ok(RunDescription {
            key: RunKey {
                instance_id,
                revision: crate::store::scripts::hash_source(&encoded),
                listing: InstrumentId::new(self.market.source(), self.market.as_str()).key(),
                timeframe: self.timeframe.interval(),
                session: degenview_bars::session_choice::id(self.market.session()).to_owned(),
            },
            script_name,
            quote_currency,
            tick_size,
            inputs: frozen,
        })
    }

    #[cfg(test)]
    pub(crate) fn make_library_revision_stale(&mut self) {
        self.library_revision = self.library_revision.wrapping_add(1_u64 << 63);
    }
}

#[derive(Debug)]
pub enum Failure {
    Compile(Diagnostic),
    LibrariesChanged,
    WorkerStopped,
}

pub struct Output {
    pub frame: Frame,
    pub update: SuggestionUpdate,
}

struct Finished {
    output: Output,
    controller: ExecutionController,
}

/// A producer has at most one frame in flight. Its caller retains the returned frame on `Err`
/// instead of dropping a batch while the previous one is still being persisted.
pub struct Executor {
    config: Configuration,
    controller: Option<ExecutionController>,
    pending: Option<Pending<Result<Finished, Failure>>>,
    cancellation: Arc<AtomicBool>,
}

impl Executor {
    pub fn new(config: Configuration) -> Self {
        Self {
            config,
            controller: None,
            pending: None,
            cancellation: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn start(&mut self, frame: Frame, notify: Option<Notify>) -> Result<(), Frame> {
        if self.pending.is_some() {
            return Err(frame);
        }
        let config = self.config.clone();
        let controller = self.controller.take();
        let cancellation = Arc::clone(&self.cancellation);
        self.pending = Some(SCRIPTS.start(notify, move || {
            if LibraryRegistry::revision() != config.library_revision {
                return Err(Failure::LibrariesChanged);
            }
            let mut controller = match controller {
                Some(controller) => controller,
                None => {
                    let symbol = SymbolInfo::of_market(
                        config.market.source(),
                        config.market.as_str(),
                        config.market.session(),
                    );
                    ExecutionController::new(
                        &config.source,
                        config.inputs,
                        symbol,
                        None,
                        Limits::default(),
                        &LibraryRegistry,
                        None,
                        Some(cancellation),
                    )
                    .and_then(ExecutionController::with_suggestions)
                    .map_err(Failure::Compile)?
                    .with_timeframe(config.timeframe)
                    .with_settle_delay(config.market.source().settle_delay_ms())
                }
            };
            let update = controller
                .update_suggestions(
                    frame.settled_bars(),
                    frame.observed_ms,
                    Some(frame.as_of_ms),
                    frame.replay,
                )
                .expect("suggestion collection was enabled when the controller was built");
            if LibraryRegistry::revision() != config.library_revision {
                return Err(Failure::LibrariesChanged);
            }
            Ok(Finished {
                output: Output { frame, update },
                controller,
            })
        }));
        Ok(())
    }

    pub fn poll(&mut self) -> Option<Result<Output, Failure>> {
        let answer = self
            .pending
            .as_mut()?
            .poll_or(|| Err(Failure::WorkerStopped))?;
        self.pending = None;
        Some(answer.map(|finished| {
            self.controller = Some(finished.controller);
            finished.output
        }))
    }

    /// Cancels an in-flight execution and prevents its result from entering a replacement run.
    pub fn stop(&mut self) {
        self.cancellation.store(true, Ordering::Release);
        self.pending = None;
        self.controller = None;
        self.cancellation = Arc::new(AtomicBool::new(false));
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.cancellation.store(true, Ordering::Release);
    }
}

/// Historical scans drain the bounded Pine observation sink after each chunk. The caller supplies
/// a contiguous, settled snapshot and runs this function on the script work queue.
pub(crate) fn scan_history(
    config: &Configuration,
    description: RunDescription,
    bars: &[Kline],
    requested: usize,
    now_ms: i64,
    cancellation: Arc<AtomicBool>,
) -> Result<
    (
        Vec<crate::model::trade_suggestion::Suggestion>,
        Vec<(i64, super::Rejection)>,
    ),
    ScanFailure,
> {
    const CHUNK: usize = 512;
    if cancellation.load(Ordering::Acquire) {
        return Err(ScanFailure::Cancelled);
    }
    if requested == 0
        || bars.is_empty()
        || bars
            .windows(2)
            .any(|pair| pair[0].close_time >= pair[1].close_time)
    {
        return Err(ScanFailure::InvalidBars);
    }
    if LibraryRegistry::revision() != config.library_revision {
        return Err(ScanFailure::LibrariesChanged);
    }
    let first = bars.len().saturating_sub(requested);
    let mut scan = super::scan::Scan::new(description, bars[first].close_time);
    let symbol = SymbolInfo::of_market(
        config.market.source(),
        config.market.as_str(),
        config.market.session(),
    );
    let delay = config
        .market
        .source()
        .settle_delay_ms()
        .ok_or(ScanFailure::InvalidBars)?;
    if bars
        .last()
        .is_some_and(|bar| bar.close_time.saturating_add(delay) > symbol.market_time_ms(now_ms))
    {
        return Err(ScanFailure::InvalidBars);
    }
    let mut controller = ExecutionController::new(
        &config.source,
        config.inputs.clone(),
        symbol,
        None,
        Limits::default(),
        &LibraryRegistry,
        None,
        Some(Arc::clone(&cancellation)),
    )
    .and_then(ExecutionController::with_suggestions)
    .map_err(ScanFailure::Pine)?
    .with_timeframe(config.timeframe)
    .with_settle_delay(config.market.source().settle_delay_ms());
    let mut processed = 0;
    for end in (CHUNK..bars.len())
        .step_by(CHUNK)
        .chain(std::iter::once(bars.len()))
    {
        if cancellation.load(Ordering::Acquire) {
            return Err(ScanFailure::Cancelled);
        }
        let update = controller
            .update_suggestions(&bars[..end], now_ms, Some(now_ms), false)
            .expect("suggestion collection is enabled");
        if cancellation.load(Ordering::Acquire) {
            return Err(ScanFailure::Cancelled);
        }
        if let Some(error) = update.error {
            return Err(ScanFailure::Pine(error));
        }
        if update.batch.bars.len() != end - processed {
            return Err(ScanFailure::Observations(
                super::scan::ScanError::IncompleteObservations,
            ));
        }
        scan.push(&update.batch)
            .map_err(ScanFailure::Observations)?;
        processed = end;
    }
    if LibraryRegistry::revision() != config.library_revision {
        return Err(ScanFailure::LibrariesChanged);
    }
    Ok(scan.finish())
}

#[derive(Debug)]
pub(crate) enum ScanFailure {
    InvalidBars,
    Cancelled,
    LibrariesChanged,
    Pine(Diagnostic),
    Observations(super::scan::ScanError),
}

#[cfg(test)]
mod tests {
    use super::*;
    use degenview_market_core::{DataSource, market::session::SessionMode};

    fn config(
        source: &str,
        inputs: HashMap<String, InputValue>,
        market: VenueSymbol,
        timeframe: Timeframe,
    ) -> Configuration {
        Configuration::new(source.into(), inputs, market, timeframe).unwrap()
    }

    fn description(config: &Configuration) -> RunDescription {
        config
            .describe("instance".into(), "name".into(), "USD".into(), 0.01)
            .unwrap()
    }

    #[test]
    fn historical_execution_drains_more_than_one_thousand_bars_without_live_writes() {
        let source = "//@version=6\nindicator(\"Scan\")\n\
            degenview.suggest(\"long\", \"long\", bar_index % 2 == 1, true, \"limit\", close, close - 1, close + 2, ttl_minutes = 0, max_bars = 1)";
        let config = config(
            source,
            HashMap::new(),
            VenueSymbol::new(DataSource::Binance, "BTCUSDT"),
            Timeframe::MINUTE_1,
        );
        let bars: Vec<_> = (0..1300)
            .map(|i| Kline {
                open_time: i * 60_000,
                close_time: i * 60_000 + 59_999,
                open: 100.0,
                high: 101.0,
                low: 99.0,
                close: 100.0,
                volume: 1.0,
            })
            .collect();
        let (results, rejected) = scan_history(
            &config,
            description(&config),
            &bars,
            1300,
            100_000_000,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert!(rejected.is_empty());
        assert_eq!(results.len(), 650);
        assert_eq!(
            results.last().unwrap().key.close_ms,
            bars.last().unwrap().close_time
        );
        assert!(matches!(
            scan_history(
                &config,
                description(&config),
                &bars,
                1300,
                60_000,
                Arc::new(AtomicBool::new(false))
            ),
            Err(ScanFailure::InvalidBars)
        ));
        assert!(matches!(
            scan_history(
                &config,
                description(&config),
                &bars,
                1300,
                100_000_000,
                Arc::new(AtomicBool::new(true))
            ),
            Err(ScanFailure::Cancelled)
        ));
    }

    #[test]
    fn videa_example_emits_both_trend_reversals_with_protected_prices() {
        let source = include_str!("../../../sample-strategies/videa.pine");
        let symbol = SymbolInfo {
            min_tick: Some(0.01),
            ..SymbolInfo::default()
        };
        let mut controller = ExecutionController::new(
            source,
            HashMap::new(),
            symbol,
            None,
            Limits::default(),
            &degenview_pine::compiler::NoLibraries,
            None,
            None,
        )
        .unwrap()
        .with_suggestions()
        .unwrap()
        .with_timeframe(Timeframe::MINUTE_1);
        let bars: Vec<_> = (0..800)
            .map(|i| {
                let close = 100.0 + 10.0 * (i as f64 / 20.0).sin();
                degenview_market_core::Kline {
                    open_time: i * 60_000,
                    close_time: (i + 1) * 60_000 - 1,
                    open: close,
                    high: close + 0.5,
                    low: close - 0.5,
                    close,
                    volume: 1.0,
                }
            })
            .collect();
        let result = controller
            .update_suggestions(&bars, 800 * 60_000, Some(800 * 60_000), false)
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        let mut long = 0;
        let mut short = 0;
        for rule in result
            .batch
            .bars
            .iter()
            .flat_map(|bar| &bar.rules)
            .filter(|rule| rule.trigger == Some(true))
        {
            let (entry, stop, target) = (
                rule.entry.unwrap(),
                rule.stop_loss.unwrap(),
                rule.take_profit.unwrap(),
            );
            assert_eq!(rule.valid, Some(true));
            assert_eq!(rule.entry_type, "market");
            assert_eq!(rule.ttl_minutes, Some(30));
            match rule.id.as_str() {
                "vidya-long" => {
                    assert!(stop < entry && entry < target);
                    long += 1;
                }
                "vidya-short" => {
                    assert!(target < entry && entry < stop);
                    short += 1;
                }
                other => panic!("unexpected rule: {other}"),
            }
        }
        assert!(long > 0 && short > 0, "long={long}, short={short}");
    }

    #[test]
    fn run_key_tracks_execution_and_market_identity_with_stable_input_order() {
        let market = VenueSymbol::new(DataSource::Alpaca, "AAPL");
        let mut first = HashMap::new();
        first.insert("length".into(), InputValue::Int(5));
        first.insert("level".into(), InputValue::Float(1.0));
        let mut reordered = HashMap::new();
        reordered.insert("level".into(), InputValue::Float(1.0));
        reordered.insert("length".into(), InputValue::Int(5));
        let base = config("source", first.clone(), market.clone(), Timeframe::MINUTE_1);
        let base_description = description(&base);
        assert_eq!(
            base_description.key,
            description(&config(
                "source",
                reordered,
                market.clone(),
                Timeframe::MINUTE_1
            ))
            .key
        );
        assert_eq!(
            base_description.inputs["length"],
            serde_json::json!({"kind": "int", "value": 5})
        );
        assert_ne!(
            base_description.key,
            description(&config(
                "other",
                first.clone(),
                market.clone(),
                Timeframe::MINUTE_1
            ))
            .key
        );
        first.insert("length".into(), InputValue::Float(5.0));
        assert_ne!(
            base_description.key,
            description(&config(
                "source",
                first,
                market.clone(),
                Timeframe::MINUTE_1
            ))
            .key
        );
        assert_ne!(
            base_description.key,
            description(&config(
                "source",
                base.inputs.clone(),
                VenueSymbol::new(DataSource::Alpaca, "MSFT"),
                Timeframe::MINUTE_1
            ))
            .key
        );
        assert_ne!(
            base_description.key,
            description(&config(
                "source",
                base.inputs.clone(),
                market.clone(),
                Timeframe::MINUTE_5
            ))
            .key
        );
        assert_ne!(
            base_description.key,
            description(&config(
                "source",
                base.inputs.clone(),
                market.clone().in_session(SessionMode::Extended),
                Timeframe::MINUTE_1
            ))
            .key
        );
        assert_ne!(
            base_description.key,
            base.describe("instance".into(), "name".into(), "USD".into(), 0.05)
                .unwrap()
                .key
        );
        assert_ne!(
            base_description.key,
            base.describe("other".into(), "name".into(), "USD".into(), 0.01)
                .unwrap()
                .key
        );
        assert_eq!(
            base_description.key,
            base.describe("instance".into(), "renamed".into(), "USD".into(), 0.01)
                .unwrap()
                .key
        );
        let mut changed_library = base.clone();
        changed_library.library_identity = "different catalog".into();
        assert_ne!(base_description.key, description(&changed_library).key);
    }

    #[test]
    fn invalid_numbers_are_rejected_and_daily_session_is_normalized() {
        let market = VenueSymbol::new(DataSource::Alpaca, "AAPL").in_session(SessionMode::Extended);
        assert!(matches!(
            Configuration::new(
                "source".into(),
                HashMap::from([("n".into(), InputValue::Float(f64::NAN))]),
                market.clone(),
                Timeframe::MINUTE_1
            ),
            Err(ConfigurationError::NonFiniteInput)
        ));
        let daily = config("source", HashMap::new(), market, Timeframe::DAY_1);
        assert_eq!(description(&daily).key.session, "regular");
        assert!(matches!(
            daily.describe("".into(), "name".into(), "USD".into(), 0.01),
            Err(ConfigurationError::InvalidRun)
        ));
        assert!(matches!(
            daily.describe("id".into(), "name".into(), "USD".into(), f64::INFINITY),
            Err(ConfigurationError::InvalidRun)
        ));
    }
}
