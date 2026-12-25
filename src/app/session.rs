use super::DegenViewApp;
use super::tabs::{TabContent, TabState};
use crate::model::pine::scanner::ScannerConfig;
use crate::store::SharedStore;
use crate::workspace::PersistedWorkspace;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PersistedSpecialTabKind {
    Portfolio,
    Pine,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct PersistedSpecialTab {
    pub(super) id: u64,
    pub(super) kind: PersistedSpecialTabKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PersistedScannerTabKind {
    PineScanner,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PersistedScannerTab {
    pub(super) id: u64,
    pub(super) kind: PersistedScannerTabKind,
    pub(super) config: ScannerConfig,
}

/// Untagged keeps every existing chart-tab row byte-compatible. Special tabs have a required
/// `kind`, so they cannot be mistaken for the older `PersistedWorkspace` shape.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub(super) enum PersistedTab {
    Chart(Box<PersistedWorkspace>),
    Special(PersistedSpecialTab),
    Scanner(PersistedScannerTab),
    /// Last, so a row this version reads never lands here.
    Unknown(UnknownTab),
}

/// A row another (newer) DegenView version wrote that this one cannot read. Kept verbatim, so
/// that version still finds it, instead of failing every save.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct UnknownTab {
    pub(super) id: u64,
    #[serde(flatten)]
    pub(super) rest: serde_json::Map<String, serde_json::Value>,
}

impl PersistedTab {
    pub(super) fn id(&self) -> u64 {
        match self {
            Self::Chart(workspace) => workspace.id,
            Self::Special(tab) => tab.id,
            Self::Scanner(tab) => tab.id,
            Self::Unknown(tab) => tab.id,
        }
    }
}

/// The id the next new tab gets: above the saved counter and above every kept row, so a new tab
/// never shares a document id with a row this version cannot read.
pub(super) fn next_tab_id(saved_next_id: u64, kept: &[PersistedTab]) -> u64 {
    kept.iter()
        .map(|tab| tab.id().saturating_add(1))
        .fold(saved_next_id.max(2), u64::max)
}

impl crate::store::Document for PersistedTab {
    fn document_id(&self) -> String {
        self.id().to_string()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct PersistedSession {
    pub(super) next_id: u64,
    pub(super) tabs: Vec<PersistedTab>,
}

#[derive(Default)]
struct SaveFailure {
    message: Option<String>,
    dismissed: bool,
}

/// Why the session could not be saved last time, if it could not; the focused window shows it
/// until it is dismissed. A different failure shows again. Cheap to clone; each window callback
/// holds one.
#[derive(Clone, Default)]
pub(super) struct SessionSaveError(Arc<Mutex<SaveFailure>>);

impl SessionSaveError {
    /// The failure to show: none once dismissed.
    pub(super) fn visible_message(&self) -> Option<String> {
        let failure = self.0.lock().ok()?;
        failure.message.clone().filter(|_| !failure.dismissed)
    }

    pub(super) fn dismiss(&self) {
        if let Ok(mut failure) = self.0.lock() {
            failure.dismissed = true;
        }
    }

    fn set(&self, message: Option<String>) {
        if let Ok(mut failure) = self.0.lock() {
            if message != failure.message {
                failure.dismissed = false;
            }
            failure.message = message;
        }
    }
}

/// The saved session: when it was last written, what was written (so an unchanged one is not
/// written again), and why the last write failed.
pub(super) struct SessionState {
    error: SessionSaveError,
    last_saved_at: Instant,
    last_saved: Option<PersistedSession>,
    /// The rows found at launch that this version cannot read, written back after the open tabs.
    kept: Vec<PersistedTab>,
    /// A suggestion toggle needs its session persisted before monitoring may use it.
    save_requested: bool,
    generation: u64,
    last_save_failed: bool,
}

impl SessionState {
    pub(super) fn new(kept: Vec<PersistedTab>) -> Self {
        Self {
            error: SessionSaveError::default(),
            last_saved_at: Instant::now(),
            last_saved: None,
            kept,
            save_requested: false,
            generation: 0,
            last_save_failed: false,
        }
    }

    pub(super) fn error(&self) -> &SessionSaveError {
        &self.error
    }

    /// Ten seconds have passed since the last save.
    pub(super) fn is_due(&self) -> bool {
        self.save_requested || self.last_saved_at.elapsed() >= Duration::from_secs(10)
    }

    /// Request the normal session save on the next app tick, without waiting for the debounce.
    pub(super) fn request_save(&mut self) {
        if !self.last_save_failed || self.last_saved_at.elapsed() >= Duration::from_secs(10) {
            self.save_requested = true;
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    /// The exact enabled state and execution context must be in the last committed tab row.
    /// A caller must also check that the current state is enabled before starting a runner.
    pub(super) fn suggestion_state_saved(
        &self,
        current: &PersistedWorkspace,
        chart_id: u64,
        script_id: u64,
    ) -> bool {
        let Some(session) = self.last_saved.as_ref() else {
            return false;
        };
        let mut tabs = session.tabs.iter().filter_map(|tab| match tab {
            PersistedTab::Chart(workspace) if workspace.id == current.id => {
                Some(workspace.as_ref())
            }
            _ => None,
        });
        let Some(saved) = tabs.next() else {
            return false;
        };
        if tabs.next().is_some() {
            return false;
        }
        let Some((current_chart, current_script)) = suggestion_script(current, chart_id, script_id)
        else {
            return false;
        };
        let Some((saved_chart, saved_script)) = suggestion_script(saved, chart_id, script_id)
        else {
            return false;
        };
        if (current_script.suggestion_enabled && current_script.enabled_suggestion_id().is_none())
            || (saved_script.suggestion_enabled && saved_script.enabled_suggestion_id().is_none())
        {
            return false;
        }
        if let Some(id) = current_script.suggestion_instance_id.as_deref() {
            let in_current = current
                .charts
                .iter()
                .flat_map(|chart| &chart.pine_instances)
                .filter(|script| script.suggestion_instance_id.as_deref() == Some(id))
                .count();
            let in_saved = session
                .tabs
                .iter()
                .filter_map(|tab| match tab {
                    PersistedTab::Chart(workspace) => Some(workspace.as_ref()),
                    _ => None,
                })
                .flat_map(|workspace| &workspace.charts)
                .flat_map(|chart| &chart.pine_instances)
                .filter(|script| script.suggestion_instance_id.as_deref() == Some(id))
                .count();
            if in_current != 1 || in_saved != 1 {
                return false;
            }
        }
        current_script.suggestion_instance_id == saved_script.suggestion_instance_id
            && current_script.suggestion_enabled == saved_script.suggestion_enabled
            && current_script.suggestion_alerts_enabled == saved_script.suggestion_alerts_enabled
            && current_script.source == saved_script.source
            && current_script.inputs == saved_script.inputs
            && current_chart.source == saved_chart.source
            && current_chart.symbol == saved_chart.symbol
            && current_chart.session == saved_chart.session
            && current_chart.card == saved_chart.card
            && current_chart.appearance.style.chart_type == saved_chart.appearance.style.chart_type
            && current_chart.timeframe.unwrap_or(current.timeframe)
                == saved_chart.timeframe.unwrap_or(saved.timeframe)
    }

    /// Writes `session` unless it is the one written last, and remembers why that failed if it
    /// did. A session that could not be read from the tabs is such a failure too.
    fn save(&mut self, store: &SharedStore, session: Result<PersistedSession, String>) {
        let kept = &self.kept;
        let session = session.map(|mut session| {
            session.tabs.extend(kept.iter().cloned());
            session
        });
        let result = session.and_then(|session| {
            if self.last_saved.as_ref() == Some(&session) {
                return Ok(session);
            }
            store
                .lock()
                .map_err(|error| error.to_string())
                .and_then(|store| {
                    store
                        .in_transaction(|| {
                            store.replace_documents("tab", &session.tabs)?;
                            store.set_setting("session.next_id", &session.next_id)
                        })
                        .map_err(|error: rusqlite::Error| error.to_string())
                })?;
            Ok(session)
        });
        self.last_save_failed = result.is_err();
        self.error.set(result.as_ref().err().cloned());
        if let Ok(session) = result {
            if self.last_saved.as_ref() != Some(&session) {
                self.generation = self.generation.wrapping_add(1);
            }
            self.last_saved = Some(session);
        }
        self.last_saved_at = Instant::now();
        self.save_requested = false;
    }
}

fn suggestion_script(
    workspace: &PersistedWorkspace,
    chart_id: u64,
    script_id: u64,
) -> Option<(
    &crate::model::PersistedChart,
    &crate::model::pine::instance::PineInstance,
)> {
    let mut charts = workspace.charts.iter().filter(|chart| chart.id == chart_id);
    let chart = charts.next()?;
    if charts.next().is_some() {
        return None;
    }
    let mut scripts = chart
        .pine_instances
        .iter()
        .filter(|script| script.id == script_id);
    let script = scripts.next()?;
    if scripts.next().is_some() {
        return None;
    }
    Some((chart, script))
}

/// What the open tabs save as: each tab's content in window order, then strip order, so a restore
/// lays them out in the order they were in.
fn persisted_session(tabs: &TabState) -> Result<PersistedSession, String> {
    let tabs_in_order = tabs
        .in_window_order()
        .into_iter()
        .map(|tab| {
            let content = tab.content.lock().map_err(|error| error.to_string())?;
            Ok(match &*content {
                TabContent::Chart(workspace) => {
                    PersistedTab::Chart(Box::new(workspace.persisted()))
                }
                TabContent::Portfolio(portfolio) => PersistedTab::Special(PersistedSpecialTab {
                    id: portfolio.id(),
                    kind: PersistedSpecialTabKind::Portfolio,
                }),
                TabContent::Pine(pine) => PersistedTab::Special(PersistedSpecialTab {
                    id: pine.id(),
                    kind: PersistedSpecialTabKind::Pine,
                }),
                TabContent::Scanner(scanner) => PersistedTab::Scanner(PersistedScannerTab {
                    id: scanner.id(),
                    kind: PersistedScannerTabKind::PineScanner,
                    config: scanner.host.config().clone(),
                }),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(PersistedSession {
        next_id: tabs.next_id(),
        tabs: tabs_in_order,
    })
}

impl DegenViewApp {
    pub(super) fn save_session(&mut self) {
        self.session
            .save(&self.store, persisted_session(&self.tabs));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use serde_json::json;

    fn decode(row: serde_json::Value) -> PersistedTab {
        serde_json::from_value(row).expect("a tab row")
    }

    fn unknown(row: serde_json::Value) -> PersistedTab {
        let tab = decode(row);
        assert!(matches!(tab, PersistedTab::Unknown(_)), "{tab:?}");
        tab
    }

    fn portfolio(id: u64) -> PersistedTab {
        PersistedTab::Special(PersistedSpecialTab {
            id,
            kind: PersistedSpecialTabKind::Portfolio,
        })
    }

    fn suggestion_workspace() -> PersistedWorkspace {
        use crate::model::pine::instance::PineInstance;
        use degenview_market_core::DataSource;
        let PersistedTab::Chart(mut workspace) = decode(json!({
            "id": 2, "timeframe": "Hour", "watchlist_visible": true,
            "charts": [], "columns": [], "focused": null
        })) else {
            panic!("chart tab");
        };
        let mut script = PineInstance::new(4, None, "Example", "plot(close)");
        script.set_suggestions_enabled(true).unwrap();
        workspace.charts.push(crate::model::PersistedChart {
            id: 7,
            symbol: "BTCUSDT".into(),
            source: DataSource::Binance,
            timeframe: None,
            log_scale: false,
            scale_mode: None,
            scale_inverted: false,
            y_zoom: 1.0,
            indicators: Default::default(),
            appearance: Default::default(),
            drawings: Default::default(),
            pine_instances: vec![script],
            candle_count: 0,
            viewport: Default::default(),
            title: None,
            pm_series: Vec::new(),
            image_url: None,
            card: None,
            overlays: Default::default(),
            session: Default::default(),
            legend_collapsed: false,
        });
        *workspace
    }

    fn session_with(workspace: &PersistedWorkspace) -> PersistedSession {
        PersistedSession {
            next_id: 3,
            tabs: vec![PersistedTab::Chart(Box::new(workspace.clone()))],
        }
    }

    #[test]
    fn suggestion_confirmation_requires_a_committed_matching_execution_context() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let mut state = SessionState::new(Vec::new());
        let workspace = suggestion_workspace();
        assert!(!state.suggestion_state_saved(&workspace, 7, 4));
        state.request_save();
        assert!(state.is_due());
        state.save(&store, Ok(session_with(&workspace)));
        assert!(!state.is_due());
        assert!(state.suggestion_state_saved(&workspace, 7, 4));

        let mut changed = workspace.clone();
        changed.charts[0].appearance.bullish = Some([1, 2, 3]);
        assert!(state.suggestion_state_saved(&changed, 7, 4));
        changed.charts[0].pine_instances[0].source = "other".into();
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        changed.charts[0].pine_instances[0].set_input_values(&std::collections::HashMap::from([(
            "length".into(),
            degenview_pine::compiler::program::InputValue::Int(7),
        )]));
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        changed.timeframe = degenview_market_core::Timeframe::MINUTE_5;
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        changed.charts[0].symbol = "ETHUSDT".into();
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        changed.charts[0].appearance.style.chart_type = crate::model::ChartType::Bars;
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        let mut duplicate = changed.charts[0].pine_instances[0].clone();
        duplicate.id = 5;
        changed.charts[0].pine_instances.push(duplicate);
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        changed = workspace.clone();
        changed.charts[0].pine_instances[0]
            .set_suggestions_enabled(false)
            .unwrap();
        assert!(!state.suggestion_state_saved(&changed, 7, 4));
        state.save(&store, Ok(session_with(&changed)));
        assert!(state.suggestion_state_saved(&changed, 7, 4));
        assert!(!state.suggestion_state_saved(&workspace, 7, 4));
        let mut signed_zero = workspace.clone();
        signed_zero.charts[0].pine_instances[0].set_input_values(&std::collections::HashMap::from(
            [(
                "level".into(),
                degenview_pine::compiler::program::InputValue::Float(-0.0),
            )],
        ));
        state.save(&store, Ok(session_with(&signed_zero)));
        signed_zero.charts[0].pine_instances[0].set_input_values(&std::collections::HashMap::from(
            [(
                "level".into(),
                degenview_pine::compiler::program::InputValue::Float(0.0),
            )],
        ));
        assert!(!state.suggestion_state_saved(&signed_zero, 7, 4));
    }

    #[test]
    fn failed_session_save_cannot_confirm_or_partially_write_an_enabled_run() {
        let path = crate::store::other_writer::database("suggestion-session-atomic");
        let store = Arc::new(Mutex::new(Store::open(&path).unwrap()));
        let mut state = SessionState::new(Vec::new());
        let mut workspace = suggestion_workspace();
        workspace.charts[0].pine_instances[0]
            .set_suggestions_enabled(false)
            .unwrap();
        state.save(&store, Ok(session_with(&workspace)));
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("CREATE TRIGGER reject_session_counter BEFORE INSERT ON setting WHEN NEW.key = 'session.next_id' BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
        workspace.charts[0].pine_instances[0]
            .set_suggestions_enabled(true)
            .unwrap();
        state.request_save();
        state.save(&store, Ok(session_with(&workspace)));
        assert!(state.error().visible_message().is_some());
        assert!(!state.suggestion_state_saved(&workspace, 7, 4));
        let rows = degenview_market_core::lock::lock(&store)
            .documents_strict::<PersistedTab>("tab")
            .unwrap();
        let PersistedTab::Chart(saved) = &rows[0] else {
            panic!("chart tab");
        };
        assert!(
            saved.charts[0].pine_instances[0]
                .enabled_suggestion_id()
                .is_none()
        );
        other
            .execute_batch("DROP TRIGGER reject_session_counter")
            .unwrap();
        state.request_save();
        state.save(&store, Ok(session_with(&workspace)));
        assert!(state.suggestion_state_saved(&workspace, 7, 4));
    }

    #[test]
    fn a_row_from_a_newer_version_is_kept_verbatim() {
        for row in [
            json!({ "id": 4, "kind": "journal" }),
            json!({ "id": 5, "kind": "journal", "page": "stats", "filters": { "tags": ["a"] } }),
        ] {
            let tab = unknown(row.clone());
            assert_eq!(serde_json::to_value(&tab).unwrap(), row);
        }
    }

    #[test]
    fn rows_this_version_reads_are_never_unknown() {
        let chart = decode(json!({
            "id": 2, "timeframe": "Hour", "watchlist_visible": true,
            "charts": [], "columns": [], "focused": null
        }));
        assert!(matches!(chart, PersistedTab::Chart(_)));
        assert_eq!(
            decode(json!({ "id": 9, "kind": "portfolio" })),
            portfolio(9)
        );
        assert_eq!(
            decode(json!({ "id": 3, "kind": "pine" })),
            PersistedTab::Special(PersistedSpecialTab {
                id: 3,
                kind: PersistedSpecialTabKind::Pine,
            })
        );
    }

    #[test]
    fn scanner_tabs_round_trip_their_configuration() {
        let tab = PersistedTab::Scanner(PersistedScannerTab {
            id: 11,
            kind: PersistedScannerTabKind::PineScanner,
            config: ScannerConfig {
                timeframe: degenview_market_core::Timeframe::HOUR_1,
                next_id: 8,
                ..ScannerConfig::default()
            },
        });
        let encoded = serde_json::to_value(&tab).expect("scanner tab encodes");
        let decoded: PersistedTab = serde_json::from_value(encoded).expect("scanner tab decodes");
        assert_eq!(decoded, tab);
        assert_eq!(decoded.id(), 11);
    }

    #[test]
    fn a_new_tab_never_takes_a_kept_rows_id() {
        let kept = [unknown(json!({ "id": 4, "kind": "journal" }))];
        assert_eq!(next_tab_id(3, &kept), 5);
        assert_eq!(next_tab_id(9, &kept), 9);
        assert_eq!(next_tab_id(0, &[]), 2);
    }

    #[test]
    fn kept_rows_are_written_back_after_the_open_tabs() {
        let journal = json!({ "id": 4, "kind": "journal", "page": "stats" });
        let kept = vec![unknown(journal.clone())];
        let store: SharedStore = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .replace_documents("tab", &kept)
            .unwrap();

        let mut state = SessionState::new(kept);
        let session = PersistedSession {
            next_id: 6,
            tabs: vec![portfolio(2), portfolio(3)],
        };
        state.save(&store, Ok(session.clone()));
        assert_eq!(state.error().visible_message(), None);

        let rows = store
            .lock()
            .unwrap()
            .documents_strict::<serde_json::Value>("tab")
            .unwrap();
        assert_eq!(
            rows,
            vec![
                json!({ "id": 2, "kind": "portfolio" }),
                json!({ "id": 3, "kind": "portfolio" }),
                journal.clone(),
            ]
        );

        // An unchanged session is not written again, and still leaves the row in place.
        state.save(&store, Ok(session));
        assert_eq!(state.error().visible_message(), None);
        assert_eq!(
            store
                .lock()
                .unwrap()
                .documents_strict::<serde_json::Value>("tab")
                .unwrap()
                .last(),
            Some(&journal)
        );
    }

    #[test]
    fn a_save_error_shows_until_dismissed_and_again_when_it_changes() {
        let error = SessionSaveError::default();
        assert_eq!(error.visible_message(), None);

        error.set(Some("disk full".into()));
        assert_eq!(error.visible_message().as_deref(), Some("disk full"));

        error.dismiss();
        assert_eq!(error.visible_message(), None);
        // The retry fails the same way: still dismissed.
        error.set(Some("disk full".into()));
        assert_eq!(error.visible_message(), None);

        error.set(Some("locked".into()));
        assert_eq!(error.visible_message().as_deref(), Some("locked"));

        error.dismiss();
        error.set(None);
        assert_eq!(error.visible_message(), None);
        // Cleared means a later failure shows even if it matches the dismissed one.
        error.set(Some("locked".into()));
        assert_eq!(error.visible_message().as_deref(), Some("locked"));
    }
}
