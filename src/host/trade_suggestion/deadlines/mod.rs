//! Wall-clock expiry for the device-wide suggestion ledger, independent of chart updates.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::service::notify::Notify;
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use degenview_market_core::lock::lock;

const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const BATCH_SIZE: u32 = 128;

#[derive(Debug, thiserror::Error)]
pub enum DeadlineError {
    #[error(transparent)]
    Store(#[from] rusqlite::Error),
    #[error("the suggestion deadline worker stopped without an answer")]
    WorkerStopped,
}

struct Swept {
    next_deadline_ms: Option<i64>,
}

pub struct DeadlineHost {
    pending: Option<Pending<Result<Swept, DeadlineError>>>,
    next_scan: Option<Instant>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// Kept for the suggestions panel; failures are retried and are never treated as empty data.
    pub last_error: Option<DeadlineError>,
}

impl Default for DeadlineHost {
    fn default() -> Self {
        Self {
            pending: None,
            next_scan: None,
            clock: Arc::new(crate::clock::now_ms),
            last_error: None,
        }
    }
}

impl DeadlineHost {
    /// Polls only a worker handle on the app thread; SQLite reads and writes stay on the worker.
    pub fn tick(
        &mut self,
        store: SharedStore,
        now: Instant,
        notify: Option<Notify>,
    ) -> Option<Duration> {
        if let Some(pending) = &mut self.pending {
            let Some(answer) = pending.poll_or(|| Err(DeadlineError::WorkerStopped)) else {
                return None;
            };
            self.pending = None;
            match answer {
                Ok(result) => {
                    self.last_error = None;
                    let delay = result.next_deadline_ms.map_or(SCAN_INTERVAL, |deadline| {
                        Duration::from_millis(deadline.saturating_sub((self.clock)()).max(0) as u64)
                            .min(SCAN_INTERVAL)
                    });
                    self.next_scan = Some(now + delay);
                }
                Err(error) => {
                    self.last_error = Some(error);
                    self.next_scan = Some(now + SCAN_INTERVAL);
                }
            }
        }
        if let Some(next) = self.next_scan.filter(|next| now < *next) {
            return Some(next.duration_since(now));
        }
        let clock = Arc::clone(&self.clock);
        self.pending = Some(work_queue::start(notify, move || {
            let store = lock(&store);
            // A queued job may wait on the store for longer than a suggestion's remaining TTL.
            let now_ms = clock();
            if store
                .next_suggestion_deadline()?
                .is_some_and(|deadline| deadline <= now_ms)
            {
                store.expire_due_suggestions(now_ms, BATCH_SIZE)?;
            }
            Ok(Swept {
                next_deadline_ms: store.next_suggestion_deadline()?,
            })
        }));
        None
    }
}

#[cfg(test)]
mod tests;
