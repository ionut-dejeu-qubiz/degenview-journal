use super::{PaperHost, PaperHostError, PaperTradingEngine, PaperTradingError, check_integrity};
use std::collections::BTreeSet;

enum Target {
    Account(u64),
    HistoricalAttempt(u64),
}

impl PaperHost {
    /// Only call after the user has confirmed the full account and challenge deletion.
    pub(crate) fn delete_confirmed_account(&mut self, id: u64) -> Result<Vec<u64>, PaperHostError> {
        self.delete_confirmed(Target::Account(id))
    }

    pub(crate) fn delete_confirmed_historical_attempt(
        &mut self,
        id: u64,
    ) -> Result<(), PaperHostError> {
        self.delete_confirmed(Target::HistoricalAttempt(id))
            .map(drop)
    }

    fn delete_confirmed(&mut self, target: Target) -> Result<Vec<u64>, PaperHostError> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        let mut candidate = PaperTradingEngine::new(self.snapshot().clone());
        let stored = {
            let store = self
                .store
                .lock()
                .map_err(|_| PaperHostError::StoreUnavailable)?;
            store.in_transaction(|| {
                let mut attempts = store.challenge_attempts()?;
                let mut accounts = BTreeSet::new();
                if let Target::Account(id) = target {
                    candidate
                        .delete_account(id)
                        .map_err(PaperHostError::Engine)?;
                    accounts.insert(id);
                }
                let mut removed = Vec::new();
                attempts.retain(|attempt| {
                    let matches = match target {
                        Target::Account(id) => {
                            attempt.paper_account_id == id
                                || attempt.paper_account_ids.contains(&id)
                        }
                        Target::HistoricalAttempt(id) => {
                            attempt.id == id
                                && attempt.status
                                    != crate::model::challenge::ChallengeStatus::Active
                        }
                    };
                    if !matches {
                        return true;
                    }
                    removed.push(attempt.id);
                    accounts.insert(attempt.paper_account_id);
                    accounts.extend(&attempt.paper_account_ids);
                    false
                });
                if matches!(target, Target::HistoricalAttempt(_)) && removed.is_empty() {
                    return Err(PaperHostError::ChallengeAccountLocked);
                }
                for &account in &accounts {
                    if !matches!(target, Target::Account(id) if id == account) {
                        match candidate.delete_account(account) {
                            Ok(()) | Err(PaperTradingError::AccountNotFound) => {}
                            Err(error) => return Err(PaperHostError::Engine(error)),
                        }
                    }
                    store.delete_paper_suggestion_history(account)?;
                    store.set_paper_owner(&account.to_string(), None)?;
                }
                check_integrity(candidate.snapshot())?;
                store.save_paper_trading(candidate.snapshot())?;
                let replay = if removed.is_empty() {
                    None
                } else {
                    store.reserve_challenge_ids_through(
                        removed.iter().copied().max().unwrap_or(0),
                    )?;
                    store.save_challenge_attempts(&attempts)?;
                    super::replay::delete_challenge_runs(&store, &removed)?
                };
                Ok((accounts, removed, replay))
            })
        };
        let (accounts, attempts, replay) = stored?;
        self.elsewhere
            .retain(|account, _| !accounts.contains(account));
        if self
            .replay_control
            .as_ref()
            .is_some_and(|control| accounts.contains(&control.account))
            && let Some(control) = self.replay_control.take()
        {
            candidate.remove_quote(&control.instrument);
        }
        if let Some(state) = replay
            && let Some(host) = &mut self.replay_paper
        {
            host.adopt_cascade(state);
        }
        self.engine = candidate;
        self.revision = self.revision.wrapping_add(1);
        self.last_error = None;
        Ok(attempts)
    }
}

impl From<rusqlite::Error> for PaperHostError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Persistence(error.to_string())
    }
}
