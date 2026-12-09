//! Persistent, latest-wins Pine execution for one instrument and input profile.

use super::super::KlineSecurityDataProvider;
use crate::pine::compiler::program::{ChartTheme, InputValue, SymbolInfo};
use crate::pine::runtime::execution::ExecutionController;
use crate::pine::runtime::scanner::ScannerSnapshot;
use crate::pine::syntax::token::{Diagnostic, Limits};
use crate::store::scripts::registry::LibraryRegistry;
use degenview_market_core::{DataSource, Kline, Timeframe, lock::lock};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, Sender},
};

pub(super) struct Request {
    pub generation: u64,
    pub bars: Arc<Vec<Kline>>,
    pub now_ms: i64,
}

pub(super) struct WorkerResult {
    pub generation: u64,
    pub scanner: ScannerSnapshot,
    pub error: Option<Diagnostic>,
}

struct Config {
    source: String,
    inputs: HashMap<String, InputValue>,
    symbol: SymbolInfo,
    timeframe: Timeframe,
    venue: DataSource,
    theme: ChartTheme,
}

enum Engine {
    Uninitialized(Config),
    Ready(Box<ExecutionController>),
    Failed(Diagnostic),
}

struct State {
    engine: Option<Engine>,
    pending: Option<Request>,
    running: bool,
    cancelled: bool,
}

/// One controller is reused as candles tick. At most one request runs and newer snapshots replace
/// pending same-bar work rather than accumulating a queue of stale executions.
pub(super) struct ScannerWorker {
    state: Arc<Mutex<State>>,
    results: Receiver<WorkerResult>,
    sender: Sender<WorkerResult>,
    repaint: eframe::egui::Context,
    cancellation: Arc<AtomicBool>,
    config: Mutex<Option<Config>>,
}

impl ScannerWorker {
    pub(super) fn new(
        source: String,
        inputs: HashMap<String, InputValue>,
        symbol: SymbolInfo,
        timeframe: Timeframe,
        venue: DataSource,
        theme: ChartTheme,
        repaint: &eframe::egui::Context,
    ) -> Self {
        let (sender, results) = mpsc::channel();
        let cancellation = Arc::new(AtomicBool::new(false));
        Self {
            state: Arc::new(Mutex::new(State {
                engine: None,
                pending: None,
                running: false,
                cancelled: false,
            })),
            results,
            sender,
            repaint: repaint.clone(),
            cancellation,
            config: Mutex::new(Some(Config {
                source,
                inputs,
                symbol,
                timeframe,
                venue,
                theme,
            })),
        }
    }

    pub(super) fn request(&self, request: Request) {
        let start = {
            let mut state = lock(&self.state);
            if state.cancelled {
                return;
            }
            state.pending = Some(request);
            if state.running {
                false
            } else {
                state.running = true;
                true
            }
        };
        if !start {
            return;
        }

        let state = Arc::clone(&self.state);
        let sender = self.sender.clone();
        let repaint = self.repaint.clone();
        let cancellation = Arc::clone(&self.cancellation);
        let config = lock(&self.config).take();
        crate::service::work_queue::submit(move || {
            let mut engine = config.map(Engine::Uninitialized);
            loop {
                let (request, current_engine) = {
                    let mut state = lock(&state);
                    if state.cancelled {
                        state.running = false;
                        return;
                    }
                    let Some(request) = state.pending.take() else {
                        state.running = false;
                        return;
                    };
                    let Some(engine) = engine.take().or_else(|| state.engine.take()) else {
                        state.running = false;
                        return;
                    };
                    (request, engine)
                };

                let (engine, result) = match current_engine {
                    Engine::Uninitialized(config) => {
                        match ExecutionController::new(
                            &config.source,
                            config.inputs,
                            config.symbol,
                            None,
                            Limits::default(),
                            &LibraryRegistry,
                            Some(Box::new(KlineSecurityDataProvider)),
                            Some(Arc::clone(&cancellation)),
                        ) {
                            Ok(controller) => {
                                let mut controller = controller
                                    .with_theme(config.theme)
                                    .with_scanner_outputs()
                                    .with_timeframe_seconds(
                                        config.timeframe.nominal_ms() as f64 / 1_000.0,
                                    )
                                    .with_settle_delay(config.venue.settle_delay_ms());
                                let result = run(&mut controller, &request);
                                (Engine::Ready(Box::new(controller)), result)
                            }
                            Err(error) => (
                                Engine::Failed(error.clone()),
                                failed(request.generation, error),
                            ),
                        }
                    }
                    Engine::Ready(mut controller) => {
                        let result = run(&mut controller, &request);
                        (Engine::Ready(controller), result)
                    }
                    Engine::Failed(error) => (
                        Engine::Failed(error.clone()),
                        failed(request.generation, error),
                    ),
                };

                {
                    let mut state = lock(&state);
                    if state.cancelled {
                        state.running = false;
                        return;
                    }
                    state.engine = Some(engine);
                }
                if sender.send(result).is_err() {
                    return;
                }
                repaint.request_repaint();
            }
        });
    }

    pub(super) fn finished(&self) -> impl Iterator<Item = WorkerResult> + '_ {
        self.results.try_iter()
    }
}

fn run(controller: &mut ExecutionController, request: &Request) -> WorkerResult {
    let update = controller.update(&request.bars, None, request.now_ms);
    WorkerResult {
        generation: request.generation,
        scanner: controller.scanner_snapshot(),
        error: update.error,
    }
}

fn failed(generation: u64, error: Diagnostic) -> WorkerResult {
    WorkerResult {
        generation,
        scanner: ScannerSnapshot {
            bar_count: 0,
            plots: Vec::new(),
            markers: Vec::new(),
            arrows: Vec::new(),
            alerts: None,
        },
        error: Some(error),
    }
}

impl Drop for ScannerWorker {
    fn drop(&mut self) {
        self.cancellation.store(true, Ordering::Release);
        let mut state = lock(&self.state);
        state.cancelled = true;
        state.pending = None;
    }
}
