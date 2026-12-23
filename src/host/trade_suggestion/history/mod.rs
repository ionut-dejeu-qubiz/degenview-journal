//! Background, change-cached reads for the suggestions panel.

use std::time::{Duration, Instant};

use crate::service::notify::Notify;
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use crate::store::frame_cache::ChangeStamp;
use crate::store::trade_suggestion::{HistoryPage, HistoryQuery};
use degenview_market_core::lock::lock;

const REFRESH_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub(crate) enum HistoryError {
    #[error(transparent)]
    Store(#[from] rusqlite::Error),
    #[error("the database change stamp is unavailable")]
    StampUnavailable,
    #[error("the history worker stopped without an answer")]
    WorkerStopped,
}

struct Loaded {
    query: HistoryQuery,
    stamp: ChangeStamp,
    page: Option<HistoryPage>,
}

#[derive(Default)]
pub(crate) struct HistoryHost {
    query: Option<HistoryQuery>,
    cached: Option<(HistoryQuery, ChangeStamp, HistoryPage)>,
    pending: Option<(HistoryQuery, Pending<Result<Loaded, HistoryError>>)>,
    next_refresh: Option<Instant>,
    error: Option<HistoryError>,
}

impl HistoryHost {
    /// Only polls a worker and schedules refreshes; never locks SQLite on the calling thread.
    pub(crate) fn tick(
        &mut self,
        store: SharedStore,
        query: HistoryQuery,
        now: Instant,
        notify: Option<Notify>,
    ) {
        if self.query.as_ref() != Some(&query) {
            self.query = Some(query.clone());
            self.next_refresh = None;
            self.error = None;
        }
        if let Some((pending_query, pending)) = &mut self.pending {
            let Some(answer) = pending.poll_or(|| Err(HistoryError::WorkerStopped)) else {
                return;
            };
            let current = pending_query == &query;
            self.pending = None;
            if !current {
                self.next_refresh = None;
            } else {
                match answer {
                    Ok(loaded) if loaded.query == query => {
                        if let Some(page) = loaded.page {
                            self.cached = Some((loaded.query, loaded.stamp, page));
                        }
                        self.error = None;
                        self.next_refresh = Some(now + REFRESH_INTERVAL);
                    }
                    Ok(_) => self.next_refresh = None,
                    Err(error) => {
                        self.error = Some(error);
                        self.next_refresh = Some(now + REFRESH_INTERVAL);
                    }
                }
            }
        }
        if self.next_refresh.is_some_and(|next| now < next) {
            return;
        }
        let stamp = self
            .cached
            .as_ref()
            .filter(|(cached, _, _)| cached == &query)
            .map(|(_, stamp, _)| *stamp);
        let pending_query = query.clone();
        self.pending = Some((
            pending_query,
            work_queue::start(notify, move || {
                let store = lock(&store);
                let current = store.change_stamp().ok_or(HistoryError::StampUnavailable)?;
                let page = if stamp == Some(current) {
                    None
                } else {
                    Some(store.query_suggestions(&query)?)
                };
                Ok(Loaded {
                    query,
                    stamp: current,
                    page,
                })
            }),
        ));
    }

    pub(crate) fn page(&self) -> Option<&HistoryPage> {
        self.cached
            .as_ref()
            .filter(|(query, _, _)| Some(query) == self.query.as_ref())
            .map(|(_, _, page)| page)
    }

    pub(crate) fn error(&self) -> Option<&HistoryError> {
        self.error.as_ref()
    }

    pub(crate) fn loading(&self) -> bool {
        self.page().is_none() && self.pending.is_some()
    }
}

#[cfg(test)]
mod tests;
