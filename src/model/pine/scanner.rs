//! Persisted configuration for a Pine Scanner tab. Runtime results and feed state are derived and
//! deliberately do not live here.

use super::instance::StoredInput;
use degenview_market_core::{InstrumentId, Timeframe};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ProfileId(pub u64);

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct ColumnId(pub u64);

/// Which Pine output family a scanner column reads.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Plot,
    Marker,
    Arrow,
    AlertCondition,
    Alert,
}

/// A source's call-site identity in one saved source revision.
///
/// `site` is the Pine compiler/runtime call-site key, not a row number in the output vector.
/// `fingerprint` is retained to support an unambiguous rebind after harmless source edits.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceReference {
    pub kind: SourceKind,
    pub site: usize,
    #[serde(default)]
    pub fingerprint: String,
}

/// One saved input configuration for a script. Several columns may share a profile and therefore
/// one execution per instrument.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InputProfile {
    pub id: ProfileId,
    pub script_id: String,
    pub script_name: String,
    #[serde(default)]
    pub source_revision: Option<String>,
    #[serde(default)]
    pub source_hash: String,
    pub name: String,
    #[serde(default)]
    pub inputs: std::collections::HashMap<String, StoredInput>,
}

/// A displayed value or signal selected from a script profile.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub id: ColumnId,
    pub profile_id: ProfileId,
    pub source: SourceReference,
    #[serde(default)]
    pub label: Option<String>,
}

/// User-owned scanner settings. Candle data, execution controllers, and calculated cells are
/// intentionally transient and must be rebuilt from this configuration.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ScannerConfig {
    pub instruments: Vec<InstrumentId>,
    pub timeframe: Timeframe,
    pub profiles: Vec<InputProfile>,
    /// Vector order is the visible column order.
    pub columns: Vec<Column>,
    pub next_id: u64,
}

impl Default for ScannerConfig {
    fn default() -> Self {
        Self {
            instruments: Vec::new(),
            timeframe: Timeframe::DAY_1,
            profiles: Vec::new(),
            columns: Vec::new(),
            next_id: 1,
        }
    }
}

impl ScannerConfig {
    /// Reports structurally invalid references without dropping or silently repairing user data.
    pub fn issues(&self) -> Vec<ConfigIssue> {
        let mut issues = Vec::new();
        let mut instruments = HashSet::new();
        for instrument in &self.instruments {
            let key = instrument.key();
            if !instruments.insert(key.clone()) {
                issues.push(ConfigIssue::DuplicateInstrument(key));
            }
        }

        let mut profile_ids = HashSet::new();
        for profile in &self.profiles {
            if !profile_ids.insert(profile.id) {
                issues.push(ConfigIssue::DuplicateProfile(profile.id));
            }
        }

        let mut column_ids = HashSet::new();
        for column in &self.columns {
            if !column_ids.insert(column.id) {
                issues.push(ConfigIssue::DuplicateColumn(column.id));
            }
            if !profile_ids.contains(&column.profile_id) {
                issues.push(ConfigIssue::MissingProfile {
                    column: column.id,
                    profile: column.profile_id,
                });
            }
        }
        issues
    }

    /// Removes a profile and its dependent columns as one configuration change.
    pub fn remove_profile(&mut self, id: ProfileId) -> usize {
        let before = self.columns.len();
        self.profiles.retain(|profile| profile.id != id);
        self.columns.retain(|column| column.profile_id != id);
        before - self.columns.len()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigIssue {
    DuplicateInstrument(String),
    UnsupportedInstrument,
    DuplicateProfile(ProfileId),
    DuplicateColumn(ColumnId),
    MissingProfile {
        column: ColumnId,
        profile: ProfileId,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use degenview_market_core::{DataSource, InstrumentId, Timeframe};
    use serde_json::json;

    fn profile(id: u64) -> InputProfile {
        InputProfile {
            id: ProfileId(id),
            script_id: "saved-script".into(),
            script_name: "Example".into(),
            source_revision: Some("revision".into()),
            source_hash: "source-hash".into(),
            name: "Default".into(),
            inputs: std::collections::HashMap::from([("length".into(), StoredInput::Int(14))]),
        }
    }

    fn column(id: u64, profile_id: u64) -> Column {
        Column {
            id: ColumnId(id),
            profile_id: ProfileId(profile_id),
            source: SourceReference {
                kind: SourceKind::Plot,
                site: 42,
                fingerprint: "plot(close)".into(),
            },
            label: None,
        }
    }

    #[test]
    fn scanner_configuration_round_trips_and_old_missing_fields_default() {
        let config = ScannerConfig {
            instruments: vec![InstrumentId::new(DataSource::Binance, "BTCUSDT")],
            timeframe: Timeframe::HOUR_1,
            profiles: vec![profile(1)],
            columns: vec![column(2, 1)],
            next_id: 3,
        };
        let json = serde_json::to_value(&config).expect("serialize config");
        assert_eq!(
            serde_json::from_value::<ScannerConfig>(json).expect("deserialize config"),
            config
        );

        let old: ScannerConfig = serde_json::from_value(json!({})).expect("legacy empty config");
        assert_eq!(old, ScannerConfig::default());
    }

    #[test]
    fn invalid_references_are_reported_without_mutating_the_configuration() {
        let config = ScannerConfig {
            instruments: vec![
                InstrumentId::new(DataSource::Binance, "BTCUSDT"),
                InstrumentId::new(DataSource::Binance, " btcusdt "),
            ],
            profiles: vec![profile(1), profile(1)],
            columns: vec![column(2, 8), column(2, 1)],
            ..ScannerConfig::default()
        };
        let issues = config.issues();
        assert!(issues.contains(&ConfigIssue::DuplicateInstrument(
            InstrumentId::new(DataSource::Binance, "BTCUSDT").key()
        )));
        assert!(issues.contains(&ConfigIssue::DuplicateProfile(ProfileId(1))));
        assert!(issues.contains(&ConfigIssue::DuplicateColumn(ColumnId(2))));
        assert!(issues.contains(&ConfigIssue::MissingProfile {
            column: ColumnId(2),
            profile: ProfileId(8),
        }));
        assert_eq!(config.columns.len(), 2);
    }

    #[test]
    fn removing_a_profile_removes_all_dependent_columns() {
        let mut config = ScannerConfig {
            profiles: vec![profile(1), profile(4)],
            columns: vec![column(2, 1), column(3, 4), column(5, 1)],
            ..ScannerConfig::default()
        };
        assert_eq!(config.remove_profile(ProfileId(1)), 2);
        assert_eq!(config.profiles, vec![profile(4)]);
        assert_eq!(config.columns, vec![column(3, 4)]);
        assert!(config.issues().is_empty());
    }
}
