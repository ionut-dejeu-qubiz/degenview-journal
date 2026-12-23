//! Atomic Paper submission for a previously accepted suggestion.

use super::{PaperHost, PaperHostError, check_integrity, new_fills};
use crate::host::trade_suggestion::{CommitPermit, CommitPurpose, MonitorError};
use crate::model::paper::PaperOrderRequest;
use crate::model::paper::engine::PaperTradingEngine;
use crate::model::trade_suggestion::{PaperLink, SignalKey};
use crate::store::trade_suggestion::{DecisionEvidence, PaperCommit};

#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkedSubmissionError {
    #[error(transparent)]
    Paper(#[from] PaperHostError),
    #[error(transparent)]
    Monitor(#[from] MonitorError),
}

impl PaperHost {
    /// Run on a worker while holding the Paper host. The permit acquires the workspace only after
    /// SQLite has its write lock and fails immediately if the UI is using it.
    pub(crate) fn submit_suggestion(
        &mut self,
        request: PaperOrderRequest,
        key: &SignalKey,
        proof: &DecisionEvidence,
        permit: &dyn CommitPermit,
        clock: &dyn Fn() -> i64,
    ) -> Result<PaperCommit, LinkedSubmissionError> {
        self.submit_suggestion_with_clock(request, key, proof, permit, clock)
    }

    fn submit_suggestion_with_clock(
        &mut self,
        request: PaperOrderRequest,
        key: &SignalKey,
        proof: &DecisionEvidence,
        permit: &dyn CommitPermit,
        clock: impl Fn() -> i64,
    ) -> Result<PaperCommit, LinkedSubmissionError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone().into());
        }
        // A retry returns the committed link even if quotes or the account have since changed.
        {
            let store = self
                .store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?;
            if let Some(existing) = store
                .suggestion(key)
                .map_err(MonitorError::from)?
                .and_then(|entry| entry.paper_link)
            {
                return Ok(PaperCommit::AlreadyLinked(existing));
            }
        }
        let account = request.account_id;
        if self.engine.snapshot().selected_account_id != Some(account) {
            return Ok(PaperCommit::InvalidOrder);
        }
        let claim = self.elsewhere.contains_key(&account);
        let mut candidate = PaperTradingEngine::new(self.engine.snapshot().clone());
        if claim {
            candidate.retire_unbookable(account);
        }
        let mut request = Some(request);
        let store = self
            .store
            .lock()
            .map_err(|_| PaperHostError::StoreUnavailable)?;
        let mut outcome = None;
        let mut paper_error = None;
        let mut transaction = |acquire: &mut dyn FnMut() -> Result<(), MonitorError>| {
            store.in_transaction(|| {
                acquire()?;
                // Quote and order validation happen after any queue/database wait.
                let Some(request) = request.take() else {
                    return Err(MonitorError::WorkerStopped);
                };
                let id = match candidate.submit(request) {
                    Ok(id) => id,
                    Err(error) => {
                        paper_error = Some(PaperHostError::Engine(error));
                        return Ok(());
                    }
                };
                if let Err(error) = check_integrity(candidate.snapshot()) {
                    paper_error = Some(error);
                    return Ok(());
                }
                let link = PaperLink {
                    account_id: account,
                    parent_order_id: id,
                };
                let result = store.commit_suggestion_paper(
                    key,
                    proof,
                    clock(),
                    candidate.snapshot(),
                    link,
                )?;
                if claim && matches!(result, PaperCommit::Linked(_)) {
                    store.set_paper_owner(&account.to_string(), None)?;
                }
                outcome = Some(result);
                Ok(())
            })
        };
        permit.with_permit(CommitPurpose::Acceptance, &mut transaction)?;
        drop(transaction);
        drop(store);
        if let Some(error) = paper_error {
            return Err(error.into());
        }
        let result = outcome.ok_or(MonitorError::WorkerStopped)?;
        if matches!(result, PaperCommit::Linked(_)) {
            if claim {
                self.elsewhere.remove(&account);
            }
            self.unheard_fills += new_fills(self.engine.snapshot(), candidate.snapshot());
            self.engine = candidate;
            self.revision = self.revision.wrapping_add(1);
            self.last_error = None;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
