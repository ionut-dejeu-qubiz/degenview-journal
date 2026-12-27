//! User-authored reflections are separate from the engine's audit journal.
use serde::{Deserialize, Serialize};

pub const MAX_DESCRIPTION_BYTES: usize = 32 * 1024;
pub const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_IMAGE_DIMENSION: u32 = 4096;
pub const MAX_IMAGE_PIXELS: u64 = 16_000_000;

/// A frozen image owned by an unsent ticket. The bytes are shared with the submission task.
#[derive(Clone)]
pub struct DraftImage {
    pub png: std::sync::Arc<[u8]>,
    pub captured_at: i64,
}

/// An order is retained as its own anchor until its trade lineage is known without guessing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub enum TradeJournalAnchor {
    Order(u64),
    ClosedTrade(u64),
}

impl TradeJournalAnchor {
    pub(crate) fn parts(self) -> (&'static str, u64) {
        match self {
            Self::Order(id) => ("order", id),
            Self::ClosedTrade(id) => ("trade", id),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PaperTradeJournal {
    pub account_id: u64,
    pub anchor: TradeJournalAnchor,
    pub schema_version: u32,
    pub description: Option<String>,
    /// Capture time in epoch milliseconds. The PNG is stored separately.
    pub image_captured_at: Option<i64>,
}

/// Keep, replace, or remove the current image independently of the description.
pub enum JournalImageChange<'a> {
    Keep,
    Replace { png: &'a [u8], captured_at: i64 },
    Remove,
}
