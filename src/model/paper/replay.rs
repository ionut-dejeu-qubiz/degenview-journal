//! Identity and saved execution context for isolated replay paper runs.
//!
//! These values are separate from ordinary Paper accounts. A replay run snapshots its selected
//! simulated profiles so later profile edits cannot change the meaning of its ledger.

use serde::{Deserialize, Serialize};

use degenview_market_core::{DataSource, Timeframe};

use super::{PaperAccountSettings, PaperCurrency, PaperTradingSnapshot};

/// Stable identity of one replay ledger. It is not a Paper account id.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ReplayPaperRunId(pub u64);

/// Stable identity of a registered simulated broker profile. It is not a live broker id.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ReplayPaperProfileId(pub u64);

/// Strategy identity stored with each run. Manual trading uses the reserved `manual` key.
#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct ReplayStrategyIdentity {
    pub key: String,
    pub version: String,
}

impl ReplayStrategyIdentity {
    pub fn manual() -> Self {
        Self {
            key: "manual".to_owned(),
            version: "1".to_owned(),
        }
    }
}

/// Registered replay-only account assumptions. A run stores a copy of this configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ReplayPaperProfile {
    pub id: ReplayPaperProfileId,
    pub strategy: ReplayStrategyIdentity,
    pub name: String,
    pub version: u64,
    pub base_currency: PaperCurrency,
    pub starting_balance: f64,
    pub settings: PaperAccountSettings,
}

/// Versioned assumptions used to interpret candle-based fills.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplayPaperExecutionPolicy {
    /// Increment when deterministic fill semantics change.
    pub version: u32,
}

/// Immutable market and strategy context for a replay ledger.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ReplayPaperRunContext {
    pub id: ReplayPaperRunId,
    pub source: DataSource,
    pub symbol: String,
    pub timeframe: Timeframe,
    #[serde(default)]
    pub session: degenview_market_core::market::session::SessionMode,
    pub start_ms: i64,
    pub strategy: ReplayStrategyIdentity,
    pub policy: ReplayPaperExecutionPolicy,
    /// Challenge attempts keep their orders in the challenge's ordinary Paper account.
    #[serde(default)]
    pub challenge_attempt_id: Option<u64>,
    /// Each selected profile is copied into the run at creation time.
    pub profiles: Vec<ReplayPaperProfile>,
}

/// Durable progress checkpoint, distinct from the workspace's playback cursor.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplayPaperCheckpoint {
    /// Last source candle open time fully processed by every selected profile.
    pub processed_through_ms: Option<i64>,
}

/// Independent Paper ledger owned by one simulated broker profile in one run.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ReplayPaperLedger {
    pub profile_id: ReplayPaperProfileId,
    pub snapshot: PaperTradingSnapshot,
}

/// A durable replay run and all of its independent profile ledgers.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ReplayPaperRun {
    pub context: ReplayPaperRunContext,
    #[serde(default)]
    pub checkpoint: ReplayPaperCheckpoint,
    #[serde(default)]
    pub ledgers: Vec<ReplayPaperLedger>,
    /// Bars where an OHLC range touched both legs of a bracket and tick order is unknowable.
    #[serde(default)]
    pub ambiguous_bars: Vec<i64>,
}

/// Device-local registry and replay history. Ordinary Paper snapshots never contain these rows.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ReplayPaperState {
    #[serde(default = "one")]
    pub next_profile_id: u64,
    #[serde(default = "one")]
    pub next_run_id: u64,
    #[serde(default)]
    pub profiles: Vec<ReplayPaperProfile>,
    #[serde(default)]
    pub runs: Vec<ReplayPaperRun>,
    #[serde(default)]
    pub selected_run_id: Option<ReplayPaperRunId>,
}

fn one() -> u64 {
    1
}
