//! Local challenge attempt snapshots. Challenge evaluation state stays on this device until a
//! cross-device ownership and monitoring policy is defined.

use crate::model::challenge::ChallengeAttempt;
use crate::store::Store;

const KEY: &str = "challenge.attempts";

impl Store {
    pub fn challenge_attempts(&self) -> rusqlite::Result<Vec<ChallengeAttempt>> {
        Ok(self.setting_strict(KEY)?.unwrap_or_default())
    }

    pub fn save_challenge_attempts(&self, attempts: &[ChallengeAttempt]) -> rusqlite::Result<()> {
        self.set_setting(KEY, &attempts)
    }
}
