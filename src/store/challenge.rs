//! Local challenge attempt snapshots. Challenge evaluation state stays on this device until a
//! cross-device ownership and monitoring policy is defined.

use crate::model::challenge::ChallengeAttempt;
use crate::store::Store;

const KEY: &str = "challenge.attempts";
const LAST_DELETED_ID: &str = "challenge.lastDeletedAttemptID";

impl Store {
    pub fn last_deleted_challenge_id(&self) -> rusqlite::Result<u64> {
        Ok(self.setting_strict(LAST_DELETED_ID)?.unwrap_or(0))
    }

    pub fn reserve_challenge_ids_through(&self, id: u64) -> rusqlite::Result<()> {
        self.set_setting(LAST_DELETED_ID, &id.max(self.last_deleted_challenge_id()?))
    }
    pub fn challenge_attempts(&self) -> rusqlite::Result<Vec<ChallengeAttempt>> {
        Ok(self.setting_strict(KEY)?.unwrap_or_default())
    }

    pub fn save_challenge_attempts(&self, attempts: &[ChallengeAttempt]) -> rusqlite::Result<()> {
        self.set_setting(KEY, &attempts)
    }
}
