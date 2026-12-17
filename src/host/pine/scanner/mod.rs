//! Multi-instrument Pine execution and live candle demand for the Pine Scanner tab.

mod worker;

use crate::model::pine::instance::StoredInput;
use crate::model::pine::scanner::{
    Column, ColumnId, ConfigIssue, InputProfile, ProfileId, ScannerConfig, SourceKind,
};
use crate::service::live::LiveFeed;
use crate::service::work_queue::{self, Pending};
use crate::store::scripts::registry::LibraryRegistry;
use crate::store::scripts::{ScriptStore, hash_source};
use crate::ui::icons::Icon;
use degenview_market_core::market::live::{LiveFold, apply_live};
use degenview_market_core::{DataSource, InstrumentId, Kline, Listing, Timeframe};
use degenview_pine::compiler::program::{InputSchema, InputValue, SymbolInfo};
use degenview_pine::runtime::scanner::{PineSource, ScannerSnapshot, compile_source_catalog};
use degenview_pine::runtime::state::AlertEvent;
use degenview_pine::syntax::token::{Diagnostic, Limits};
use eframe::egui;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

const HISTORY_LIMIT: u32 = 500;
const FAST_REFRESH: Duration = Duration::from_secs(5);
const PACED_REFRESH: Duration = Duration::from_secs(15);
const ERROR_RETRY: Duration = Duration::from_secs(45);

#[derive(Clone, Debug)]
pub struct ScriptEntry {
    pub script: crate::model::pine::script::LocalScript,
    pub source_hash: String,
    pub schema: Option<InputSchema>,
    pub sources: Vec<PineSource>,
    pub error: Option<Diagnostic>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RunKey {
    market: String,
    profile: ProfileId,
}

#[derive(Clone, Debug, PartialEq)]
struct RunSignature {
    source_hash: String,
    inputs: HashMap<String, StoredInput>,
    timeframe: Timeframe,
    theme: degenview_pine::compiler::program::ChartTheme,
}

struct MarketData {
    instrument: InstrumentId,
    candles: Vec<Kline>,
    fold: LiveFold,
    pending: Option<FetchJob>,
    last_fetch: Option<Instant>,
    last_update_ms: Option<i64>,
    last_live_at: Option<Instant>,
    last_live_open: Option<i64>,
    last_settled: Option<bool>,
    revision: u64,
    error: Option<degenview_market::error::ProviderError>,
    stale: bool,
}

struct FetchJob {
    pending: Pending<Result<crate::service::LiveCandles, degenview_market::error::ProviderError>>,
    revision_at_start: u64,
}

impl MarketData {
    fn new(instrument: InstrumentId) -> Self {
        Self {
            instrument,
            candles: Vec::new(),
            fold: LiveFold::default(),
            pending: None,
            last_fetch: None,
            last_update_ms: None,
            last_live_at: None,
            last_live_open: None,
            last_settled: None,
            revision: 0,
            error: None,
            stale: true,
        }
    }

    fn latest_is_live(&self, now_ms: i64) -> bool {
        let Some(last) = self.candles.last() else {
            return false;
        };
        match self.instrument.source.settle_delay_ms() {
            Some(delay) => last.close_time.saturating_add(delay) > now_ms,
            None => true,
        }
    }
}

struct FeedGroup {
    listing: Listing,
    feed: LiveFeed,
}

#[derive(Clone, Debug)]
pub enum ScannerCell<'a> {
    Loading,
    ProviderError(&'a degenview_market::error::ProviderError),
    ScriptError(&'a Diagnostic),
    MissingScript,
    MissingSource,
    Plot {
        value: Option<f64>,
        time: Option<i64>,
        provisional: bool,
    },
    Marker {
        present: bool,
        text: Option<&'a str>,
        character: Option<&'a str>,
        time: Option<i64>,
    },
    Arrow {
        direction: Option<ArrowDirection>,
        time: Option<i64>,
    },
    Alert {
        event: Option<&'a AlertEvent>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArrowDirection {
    Up,
    Down,
}

struct RunResult {
    scanner: ScannerSnapshot,
    error: Option<Diagnostic>,
}

/// One saved scanner tab. Network and Pine work are only driven while this tab is visible.
pub struct ScannerHost {
    id: u64,
    config: ScannerConfig,
    scripts: Option<Vec<ScriptEntry>>,
    scripts_pending: Option<Pending<Result<Vec<ScriptEntry>, String>>>,
    scripts_error: Option<String>,
    markets: HashMap<String, MarketData>,
    feeds: Vec<FeedGroup>,
    workers: HashMap<RunKey, worker::ScannerWorker>,
    signatures: HashMap<RunKey, RunSignature>,
    dispatched: HashMap<RunKey, u64>,
    results: HashMap<RunKey, RunResult>,
    config_issues: Vec<ConfigIssue>,
    theme: degenview_pine::compiler::program::ChartTheme,
    visible: bool,
}

impl ScannerHost {
    pub fn new(id: u64, config: ScannerConfig) -> Self {
        Self {
            id,
            config,
            scripts: None,
            scripts_pending: None,
            scripts_error: None,
            markets: HashMap::new(),
            feeds: Vec::new(),
            workers: HashMap::new(),
            signatures: HashMap::new(),
            dispatched: HashMap::new(),
            results: HashMap::new(),
            config_issues: Vec::new(),
            theme: degenview_pine::compiler::program::ChartTheme::DARK,
            visible: false,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn title(&self) -> String {
        crate::i18n::tr!("Pine Scanner").to_owned()
    }

    pub fn icon(&self) -> Icon {
        Icon::TableTool
    }

    pub fn config(&self) -> &ScannerConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ScannerConfig {
        &mut self.config
    }

    pub fn config_issues(&self) -> &[ConfigIssue] {
        &self.config_issues
    }

    pub fn scripts(&self) -> Option<&[ScriptEntry]> {
        self.scripts.as_deref()
    }

    pub fn scripts_error(&self) -> Option<&str> {
        self.scripts_error.as_deref()
    }

    pub fn refresh_scripts(&mut self, ctx: &egui::Context) {
        if self
            .scripts_pending
            .as_ref()
            .is_some_and(Pending::is_pending)
        {
            return;
        }
        self.scripts = None;
        self.scripts_error = None;
        self.scripts_pending = Some(work_queue::start(Some(ctx.into()), load_scripts));
    }

    pub fn add_instrument(&mut self, instrument: InstrumentId) -> Result<(), ConfigIssue> {
        if instrument.source.is_prediction_market()
            || matches!(
                instrument.source,
                DataSource::CoinMarketCap | DataSource::Oanda
            )
        {
            return Err(ConfigIssue::UnsupportedInstrument);
        }
        let key = instrument.key();
        if self
            .config
            .instruments
            .iter()
            .any(|existing| existing.key() == key)
        {
            return Err(ConfigIssue::DuplicateInstrument(key));
        }
        self.config.instruments.push(instrument.clone());
        self.markets.insert(key, MarketData::new(instrument));
        Ok(())
    }

    pub fn remove_instrument(&mut self, instrument: &InstrumentId) {
        let key = instrument.key();
        self.config
            .instruments
            .retain(|candidate| candidate.key() != key);
        self.markets.remove(&key);
        self.remove_runs_for_market(&key);
        self.feeds.retain(|group| {
            self.config
                .instruments
                .iter()
                .any(|candidate| candidate.listing() == group.listing)
        });
    }

    pub fn add_profile(&mut self, script_id: &str, name: String) -> Option<ProfileId> {
        let (script_id, script_name, source_revision, source_hash) = self
            .scripts
            .as_ref()?
            .iter()
            .find(|entry| entry.script.id == script_id && entry.error.is_none())
            .map(|entry| {
                (
                    entry.script.id.clone(),
                    entry.script.name.clone(),
                    entry.script.latest_revision_id.clone(),
                    entry.source_hash.clone(),
                )
            })?;
        let id = ProfileId(self.allocate_id()?);
        self.config.profiles.push(InputProfile {
            id,
            script_id,
            script_name,
            source_revision,
            source_hash,
            name,
            inputs: HashMap::new(),
        });
        Some(id)
    }

    pub fn duplicate_profile(&mut self, id: ProfileId) -> Option<ProfileId> {
        let mut profile = self
            .config
            .profiles
            .iter()
            .find(|profile| profile.id == id)?
            .clone();
        profile.id = ProfileId(self.allocate_id()?);
        let id = profile.id;
        self.config.profiles.push(profile);
        Some(id)
    }

    pub fn remove_profile(&mut self, id: ProfileId) {
        self.config.remove_profile(id);
        self.remove_runs_for_profile(id);
    }

    pub fn add_column(&mut self, profile_id: ProfileId, source: &PineSource) -> Option<ColumnId> {
        let id = ColumnId(self.allocate_id()?);
        self.config.columns.push(Column {
            id,
            profile_id,
            source: crate::model::pine::scanner::SourceReference {
                kind: source.kind,
                site: source.site,
                fingerprint: source.fingerprint.clone(),
            },
            label: None,
        });
        Some(id)
    }

    pub fn remove_column(&mut self, id: ColumnId) {
        self.config.columns.retain(|column| column.id != id);
    }

    pub fn move_column(&mut self, id: ColumnId, direction: isize) {
        let Some(index) = self
            .config
            .columns
            .iter()
            .position(|column| column.id == id)
        else {
            return;
        };
        let target = index as isize + direction;
        if (0..self.config.columns.len() as isize).contains(&target) {
            self.config.columns.swap(index, target as usize);
        }
    }

    pub fn refresh(&mut self, ctx: &egui::Context) {
        self.refresh_scripts(ctx);
        for market in self.markets.values_mut() {
            market.last_fetch = None;
            market.error = None;
            market.stale = true;
        }
        self.start_fetches(ctx);
    }

    pub fn set_timeframe(&mut self, timeframe: Timeframe) {
        if self.config.timeframe == timeframe {
            return;
        }
        self.config.timeframe = timeframe;
        self.markets.clear();
        self.feeds.clear();
        self.workers.clear();
        self.signatures.clear();
        self.dispatched.clear();
        self.results.clear();
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        self.visible = true;
        let theme = if ctx.style_of(ctx.theme()).visuals.dark_mode {
            degenview_pine::compiler::program::ChartTheme::DARK
        } else {
            degenview_pine::compiler::program::ChartTheme::LIGHT
        };
        if self.theme != theme {
            self.theme = theme;
            self.workers.clear();
            self.signatures.clear();
            self.dispatched.clear();
            self.results.clear();
        }
        self.config_issues = self.config.issues();
        if self.scripts.is_none() && self.scripts_pending.is_none() {
            self.refresh_scripts(ctx);
        }
        self.receive_scripts();
        self.sync_markets();
        self.receive_fetches();
        self.update_feeds(ctx);
        self.receive_live();
        self.start_fetches(ctx);
        self.update_settlement();
        self.update_workers(ctx);
        self.receive_workers();
    }

    /// Releases socket demand and cancels replaceable work while the scanner is hidden.
    pub fn suspend(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        self.feeds.clear();
        self.workers.clear();
        self.signatures.clear();
        self.dispatched.clear();
        for market in self.markets.values_mut() {
            if market.pending.is_none() {
                market.last_fetch = None;
            }
            market.stale = true;
        }
    }

    pub fn data_mode(&self, instrument: &InstrumentId) -> &'static str {
        let key = instrument.key();
        let Some(market) = self.markets.get(&key) else {
            return "loading";
        };
        let live_fresh = market
            .last_live_at
            .is_some_and(|last| last.elapsed() <= Duration::from_secs(30));
        let fetch_fresh = market
            .last_update_ms
            .is_some_and(|updated| crate::clock::now_ms().saturating_sub(updated) < 60_000);
        let has_feed = self.feeds.iter().any(|group| {
            group.listing == instrument.listing()
                && group
                    .feed
                    .signature()
                    .0
                    .contains(&instrument.venue_symbol())
        });
        if market.stale || !(live_fresh || fetch_fresh) {
            "stale"
        } else if has_feed && live_fresh {
            "streaming"
        } else {
            "polling"
        }
    }

    pub fn last_update_ms(&self, instrument: &InstrumentId) -> Option<i64> {
        self.markets
            .get(&instrument.key())
            .and_then(|market| market.last_update_ms)
    }

    pub fn cell<'a>(
        &'a self,
        instrument: &InstrumentId,
        column: &Column,
        now_ms: i64,
    ) -> ScannerCell<'a> {
        let Some(profile) = self
            .config
            .profiles
            .iter()
            .find(|profile| profile.id == column.profile_id)
        else {
            return ScannerCell::MissingSource;
        };
        let Some(market) = self.markets.get(&instrument.key()) else {
            return ScannerCell::Loading;
        };
        if let Some(error) = &market.error {
            return ScannerCell::ProviderError(error);
        }
        let Some(scripts) = self.scripts.as_ref() else {
            return ScannerCell::Loading;
        };
        let Some(entry) = scripts
            .iter()
            .find(|entry| entry.script.id == profile.script_id)
        else {
            return ScannerCell::MissingScript;
        };
        if let Some(error) = &entry.error {
            return ScannerCell::ScriptError(error);
        }
        if entry.source_hash != profile.source_hash {
            return ScannerCell::MissingSource;
        }
        let Some(source) = entry.sources.iter().find(|source| {
            source.kind == column.source.kind
                && source.site == column.source.site
                && (column.source.fingerprint.is_empty()
                    || source.fingerprint == column.source.fingerprint)
        }) else {
            return ScannerCell::MissingSource;
        };
        let key = RunKey {
            market: instrument.key(),
            profile: profile.id,
        };
        let Some(result) = self.results.get(&key) else {
            return ScannerCell::Loading;
        };
        if let Some(error) = &result.error {
            return ScannerCell::ScriptError(error);
        }
        let live = market.latest_is_live(now_ms);
        let covered_bars = result.scanner.bar_count.min(market.candles.len());
        match source.kind {
            SourceKind::Plot => {
                let Some(plot) = result
                    .scanner
                    .plots
                    .iter()
                    .find(|plot| plot.id == source.site)
                else {
                    return ScannerCell::MissingSource;
                };
                let Some(index) = plot.values.len().checked_sub(1) else {
                    return ScannerCell::Loading;
                };
                ScannerCell::Plot {
                    value: plot.values[index],
                    time: market.candles.get(index).map(|bar| bar.open_time),
                    provisional: live && index + 1 == covered_bars,
                }
            }
            SourceKind::Marker => {
                let Some(marker) = result
                    .scanner
                    .markers
                    .iter()
                    .find(|marker| marker.id == source.site)
                else {
                    return ScannerCell::MissingSource;
                };
                let index = marker.values.len().checked_sub(1 + usize::from(live));
                let Some(index) = index else {
                    return ScannerCell::Loading;
                };
                ScannerCell::Marker {
                    present: marker.values[index],
                    text: marker.texts.get(index).and_then(Option::as_deref),
                    character: marker.character.as_deref(),
                    time: market.candles.get(index).map(|bar| bar.open_time),
                }
            }
            SourceKind::Arrow => {
                let Some(arrow) = result
                    .scanner
                    .arrows
                    .iter()
                    .find(|arrow| arrow.id == source.site)
                else {
                    return ScannerCell::MissingSource;
                };
                let index = arrow.values.len().checked_sub(1 + usize::from(live));
                let Some(index) = index else {
                    return ScannerCell::Loading;
                };
                ScannerCell::Arrow {
                    direction: arrow.values[index].and_then(|value| {
                        if value > 0.0 {
                            Some(ArrowDirection::Up)
                        } else if value < 0.0 {
                            Some(ArrowDirection::Down)
                        } else {
                            None
                        }
                    }),
                    time: market.candles.get(index).map(|bar| bar.open_time),
                }
            }
            SourceKind::Alert | SourceKind::AlertCondition => {
                let event = result
                    .scanner
                    .alerts
                    .as_ref()
                    .and_then(|alerts| alerts.latest(source.site));
                ScannerCell::Alert { event }
            }
        }
    }

    fn allocate_id(&mut self) -> Option<u64> {
        let id = self.config.next_id;
        self.config.next_id = id.checked_add(1)?;
        Some(id)
    }

    fn sync_markets(&mut self) {
        let wanted: HashMap<_, _> = self
            .config
            .instruments
            .iter()
            .map(|instrument| (instrument.key(), instrument.clone()))
            .collect();
        self.markets.retain(|key, _| wanted.contains_key(key));
        for (key, instrument) in wanted {
            self.markets
                .entry(key)
                .or_insert_with(|| MarketData::new(instrument));
        }
    }

    fn receive_scripts(&mut self) {
        let Some(pending) = &mut self.scripts_pending else {
            return;
        };
        if let Some(result) = pending
            .poll_or(|| Err(crate::i18n::tr!("The script library could not be loaded.").to_owned()))
        {
            self.scripts_pending = None;
            match result {
                Ok(scripts) => {
                    self.scripts = Some(scripts);
                    self.scripts_error = None;
                }
                Err(error) => {
                    self.scripts = Some(Vec::new());
                    self.scripts_error = Some(error);
                }
            }
        }
    }

    fn receive_fetches(&mut self) {
        let timeframe = self.config.timeframe;
        for market in self.markets.values_mut() {
            let Some(mut job) = market.pending.take() else {
                continue;
            };
            let Some(result) = job.pending.poll_or(|| {
                Err(degenview_market::error::ProviderError::new(
                    market.instrument.listing(),
                    degenview_market::error::ErrorKind::Interrupted,
                ))
            }) else {
                market.pending = Some(job);
                continue;
            };
            market.last_fetch = Some(Instant::now());
            match result {
                Ok(fetched) => {
                    let live_open = (market.revision > job.revision_at_start
                        && market
                            .last_live_at
                            .is_some_and(|last| last.elapsed() <= Duration::from_secs(30)))
                    .then_some(market.last_live_open)
                    .flatten();
                    let merged = market.fold.merge_fetched(
                        market.instrument.venue_symbol().grid(),
                        timeframe,
                        fetched.candles,
                        fetched.bars,
                        &market.candles,
                        live_open,
                        HISTORY_LIMIT as usize,
                    );
                    if merged != market.candles {
                        market.candles = merged;
                        market.revision = market.revision.saturating_add(1);
                    }
                    if live_open.is_none() {
                        market.last_live_open = None;
                    }
                    market.error = None;
                    market.stale = false;
                    market.last_update_ms = Some(crate::clock::now_ms());
                }
                Err(error) => {
                    market.error = Some(error);
                    market.stale = true;
                }
            }
        }
    }

    fn start_fetches(&mut self, ctx: &egui::Context) {
        for market in self.markets.values_mut() {
            if market.pending.is_some() {
                continue;
            }
            let due = market.last_fetch.is_none_or(|last| {
                let delay =
                    if market
                        .error
                        .as_ref()
                        .is_some_and(degenview_market::error::ProviderError::is_rate_limited)
                    {
                        ERROR_RETRY
                    } else if market.error.as_ref().is_some_and(
                        degenview_market::error::ProviderError::is_unsupported_interval,
                    ) {
                        return false;
                    } else if crate::service::is_paced(market.instrument.source) {
                        PACED_REFRESH
                    } else {
                        FAST_REFRESH
                    };
                last.elapsed() >= delay
            });
            if !due {
                continue;
            }
            let source = market.instrument.source;
            let symbol = market.instrument.venue_symbol();
            let timeframe = self.config.timeframe;
            market.pending = Some(FetchJob {
                pending: work_queue::start_for(source, Some(ctx.into()), move || {
                    crate::service::fetch_klines_live(&symbol, timeframe, HISTORY_LIMIT)
                }),
                revision_at_start: market.revision,
            });
        }
    }

    fn update_settlement(&mut self) {
        let now = crate::clock::now_ms();
        for market in self.markets.values_mut() {
            let settled = !market.latest_is_live(now);
            if market.last_settled.is_some_and(|last| last != settled) {
                market.revision = market.revision.saturating_add(1);
            }
            market.last_settled = Some(settled);
        }
    }

    fn update_feeds(&mut self, ctx: &egui::Context) {
        let mut wanted = Vec::new();
        for listing in crate::service::candle_stream_listings() {
            let symbols: Vec<_> = self
                .config
                .instruments
                .iter()
                .filter(|instrument| instrument.listing() == listing)
                .map(InstrumentId::venue_symbol)
                .collect();
            if symbols.is_empty() {
                continue;
            }
            if let Some(base) = listing.plan(self.config.timeframe).map(|plan| plan.base()) {
                wanted.push((listing, symbols, base));
            }
        }
        self.feeds.retain(|group| {
            wanted.iter().any(|(listing, symbols, base)| {
                *listing == group.listing && group.feed.signature() == &(symbols.clone(), *base)
            })
        });
        for (listing, symbols, base) in wanted {
            let already_open = self.feeds.iter().any(|group| {
                group.listing == listing && group.feed.signature() == &(symbols.clone(), base)
            });
            if already_open {
                continue;
            }
            let Some(stream) = crate::service::for_source(listing.source).candle_stream() else {
                continue;
            };
            if let Some(feed) = LiveFeed::connect(stream, listing, symbols, base, ctx.into()) {
                self.feeds.push(FeedGroup { listing, feed });
            }
        }
    }

    fn receive_live(&mut self) {
        let timeframe = self.config.timeframe;
        for group in &self.feeds {
            let base = group.feed.signature().1;
            for (symbol, kline) in group.feed.inbox.drain() {
                for market in self.markets.values_mut().filter(|market| {
                    market.instrument.source == group.listing.source
                        && market
                            .instrument
                            .canonical_symbol()
                            .eq_ignore_ascii_case(&symbol)
                }) {
                    let grid = market.instrument.venue_symbol().grid();
                    let live_open = if timeframe == base {
                        kline.open_time
                    } else {
                        grid.bucket_start_ms(timeframe, kline.open_time)
                    };
                    let changed = if timeframe == base {
                        apply_live(&mut market.candles, kline.clone())
                    } else {
                        market
                            .fold
                            .apply(grid, timeframe, base, &mut market.candles, kline.clone())
                            .is_some()
                    };
                    market.last_live_at = Some(Instant::now());
                    market.last_update_ms = Some(crate::clock::now_ms());
                    if changed {
                        market.last_live_open = Some(live_open);
                        market.revision = market.revision.saturating_add(1);
                        market.error = None;
                        market.stale = false;
                    }
                }
            }
        }
    }

    fn update_workers(&mut self, ctx: &egui::Context) {
        let Some(scripts) = self.scripts.as_ref() else {
            return;
        };
        let mut desired = Vec::new();
        for instrument in &self.config.instruments {
            let Some(market) = self.markets.get(&instrument.key()) else {
                continue;
            };
            if market.candles.is_empty() || market.stale {
                continue;
            }
            for profile in &self.config.profiles {
                let Some(entry) = scripts
                    .iter()
                    .find(|entry| entry.script.id == profile.script_id)
                else {
                    continue;
                };
                if entry.error.is_some() || profile.source_hash != entry.source_hash {
                    continue;
                }
                let key = RunKey {
                    market: instrument.key(),
                    profile: profile.id,
                };
                desired.push((
                    key,
                    instrument.clone(),
                    profile.clone(),
                    entry.clone(),
                    market.revision,
                ));
            }
        }
        let desired_keys: std::collections::HashSet<_> =
            desired.iter().map(|(key, ..)| key.clone()).collect();
        self.workers.retain(|key, _| desired_keys.contains(key));
        self.signatures.retain(|key, _| desired_keys.contains(key));
        self.dispatched.retain(|key, _| desired_keys.contains(key));
        self.results.retain(|key, _| desired_keys.contains(key));
        let mut bar_snapshots: HashMap<String, Arc<Vec<Kline>>> = HashMap::new();
        for (key, instrument, profile, entry, revision) in desired {
            let signature = RunSignature {
                source_hash: entry.source_hash.clone(),
                inputs: profile.inputs.clone(),
                timeframe: self.config.timeframe,
                theme: self.theme,
            };
            let changed = self
                .signatures
                .get(&key)
                .is_some_and(|existing| existing != &signature);
            if changed {
                self.workers.remove(&key);
                self.dispatched.remove(&key);
                self.results.remove(&key);
            }
            self.signatures.insert(key.clone(), signature);
            if !self.workers.contains_key(&key) {
                let inputs = profile
                    .inputs
                    .iter()
                    .map(|(id, input)| (id.clone(), InputValue::from(input.clone())))
                    .collect();
                let worker = worker::ScannerWorker::new(
                    entry.script.source.clone(),
                    inputs,
                    symbol_info(&instrument),
                    self.config.timeframe,
                    instrument.source,
                    self.theme,
                    ctx,
                );
                self.workers.insert(key.clone(), worker);
                self.dispatched.remove(&key);
            }
            if self.dispatched.get(&key) != Some(&revision)
                && let Some(worker) = self.workers.get(&key)
            {
                let market_key = instrument.key();
                let Some(market) = self.markets.get(&market_key) else {
                    continue;
                };
                let bars = bar_snapshots
                    .entry(market_key)
                    .or_insert_with(|| Arc::new(market.candles.clone()))
                    .clone();
                worker.request(worker::Request {
                    generation: revision,
                    bars,
                    now_ms: crate::clock::now_ms(),
                });
                self.dispatched.insert(key.clone(), revision);
            }
        }
    }

    fn receive_workers(&mut self) {
        for (key, worker) in &self.workers {
            let current = self
                .markets
                .values()
                .find(|market| market.instrument.key() == key.market)
                .map_or(0, |market| market.revision);
            for result in worker.finished() {
                if result.generation == current {
                    self.results.insert(
                        key.clone(),
                        RunResult {
                            scanner: result.scanner,
                            error: result.error,
                        },
                    );
                }
            }
        }
    }

    fn remove_runs_for_market(&mut self, key: &str) {
        self.workers.retain(|run, _| run.market != key);
        self.signatures.retain(|run, _| run.market != key);
        self.dispatched.retain(|run, _| run.market != key);
        self.results.retain(|run, _| run.market != key);
    }

    fn remove_runs_for_profile(&mut self, profile: ProfileId) {
        self.workers.retain(|run, _| run.profile != profile);
        self.signatures.retain(|run, _| run.profile != profile);
        self.dispatched.retain(|run, _| run.profile != profile);
        self.results.retain(|run, _| run.profile != profile);
    }
}

fn load_scripts() -> Result<Vec<ScriptEntry>, String> {
    let mut store = ScriptStore::default_location()
        .ok_or_else(|| crate::i18n::tr!("The script library could not be loaded.").to_owned())?;
    let scripts = store.all_scripts().map_err(|error| error.to_string())?;
    Ok(scripts
        .into_iter()
        .filter(|script| script.script_type != crate::model::pine::script::ScriptType::Library)
        .map(|script| {
            let source_hash = hash_source(&script.source);
            match compile_source_catalog(&script.source, Limits::default(), &LibraryRegistry) {
                Ok(catalog) => ScriptEntry {
                    script,
                    source_hash,
                    schema: Some(catalog.input_schema),
                    sources: catalog.sources,
                    error: None,
                },
                Err(error) => ScriptEntry {
                    script,
                    source_hash,
                    schema: None,
                    sources: Vec::new(),
                    error: Some(error),
                },
            }
        })
        .collect())
}

fn symbol_info(instrument: &InstrumentId) -> SymbolInfo {
    let source = instrument.source;
    let symbol = source.display_symbol(&instrument.symbol);
    let source_kind = if source == DataSource::Alpaca {
        "stock"
    } else {
        "crypto"
    };
    SymbolInfo {
        ticker: symbol.clone(),
        ticker_id: instrument.key(),
        currency: source.price_currency(&instrument.symbol),
        kind: source_kind.to_owned(),
        base_currency: source
            .quote_asset(&instrument.symbol)
            .map(|_| source.base_asset(&instrument.symbol)),
        grid: instrument.venue_symbol().grid(),
        ..SymbolInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::pine::script::{LocalScript, ScriptType};
    use degenview_pine::compiler::NoLibraries;

    fn script() -> ScriptEntry {
        let source = "//@version=6\nindicator(\"Scanner\")\nlength = input.int(14, \"Length\")\nplot(close, title = \"Close\")";
        let catalog =
            compile_source_catalog(source, Limits::default(), &NoLibraries).expect("catalog");
        ScriptEntry {
            script: LocalScript {
                id: "scanner-test-script".into(),
                name: "Scanner test".into(),
                script_type: ScriptType::Indicator,
                source: source.into(),
                latest_revision_id: Some("revision-1".into()),
                created_at_ms: 0,
                modified_at_ms: 0,
                is_favorite: false,
                compile_record: None,
            },
            source_hash: hash_source(source),
            schema: Some(catalog.input_schema),
            sources: catalog.sources,
            error: None,
        }
    }

    #[test]
    fn instrument_rows_use_the_market_canonical_key() {
        let mut host = ScannerHost::new(1, ScannerConfig::default());
        host.add_instrument(InstrumentId::new(DataSource::Binance, "BTCUSDT"))
            .expect("first market");
        assert!(matches!(
            host.add_instrument(InstrumentId::new(DataSource::Binance, "btcusdt")),
            Err(ConfigIssue::DuplicateInstrument(_))
        ));
        assert_eq!(host.config.instruments.len(), 1);
        host.remove_instrument(&InstrumentId::new(DataSource::Binance, "btcusdt"));
        assert!(host.config.instruments.is_empty());
    }

    #[test]
    fn scanner_symbol_uses_the_markets_session_grid() {
        use degenview_market_core::market::bucket::Grid;

        assert_eq!(
            symbol_info(&InstrumentId::new(DataSource::Alpaca, "AAPL")).grid,
            Grid::UsEquities
        );
        assert_eq!(
            symbol_info(&InstrumentId::new(DataSource::Binance, "BTCUSDT")).grid,
            Grid::Utc
        );
    }

    #[test]
    fn script_profiles_can_be_duplicated_and_removed_without_orphaning_columns() {
        let mut host = ScannerHost::new(1, ScannerConfig::default());
        let script = script();
        let source = script.sources[0].clone();
        host.scripts = Some(vec![script]);

        let first = host
            .add_profile("scanner-test-script", "Fast".into())
            .expect("first profile");
        let first_column = host.add_column(first, &source).expect("first column");
        let second = host.duplicate_profile(first).expect("duplicate profile");
        let second_column = host.add_column(second, &source).expect("second column");

        assert_ne!(first, second);
        assert_eq!(host.config.columns.len(), 2);
        assert_ne!(first_column, second_column);
        host.remove_profile(first);
        assert_eq!(host.config.profiles.len(), 1);
        assert_eq!(host.config.profiles[0].id, second);
        assert_eq!(host.config.columns.len(), 1);
        assert_eq!(host.config.columns[0].profile_id, second);
        assert!(host.config.issues().is_empty());
    }
}
