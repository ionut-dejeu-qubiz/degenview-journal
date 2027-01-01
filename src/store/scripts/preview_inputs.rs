//! Per-script input overrides tried in the Pine Studio preview.

use super::atomic_write;
use crate::model::pine::instance::StoredInput;
use degenview_market_core::lock::lock;
use degenview_pine::inputs::values::InputValues;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(super) type Overrides = HashMap<String, StoredInput>;
type Entries = HashMap<String, Overrides>;

static INPUT_FILES: Mutex<()> = Mutex::new(());

pub(crate) struct InputsStore {
    path: Option<PathBuf>,
    entries: Entries,
}

impl InputsStore {
    pub(crate) fn open(path: Option<PathBuf>) -> Self {
        Self {
            path,
            entries: Entries::new(),
        }
    }

    fn read(path: &Path) -> io::Result<Entries> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Entries::new()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn snapshot(&self) -> io::Result<Entries> {
        self.path
            .as_deref()
            .map_or_else(|| Ok(self.entries.clone()), Self::read)
    }

    pub(crate) fn inputs(&self, script_id: &str) -> InputValues {
        self.snapshot()
            .unwrap_or_default()
            .remove(script_id)
            .into_iter()
            .flatten()
            .map(|(key, value)| (key, value.into()))
            .collect()
    }

    /// An empty map forgets the script, so defaults are what the next session starts from.
    pub(crate) fn set_inputs(&mut self, script_id: &str, inputs: &InputValues) {
        let _files = lock(&INPUT_FILES);
        let Ok(mut entries) = self.snapshot() else {
            return;
        };
        let stored = to_stored(inputs);
        if stored.is_empty() {
            if entries.remove(script_id).is_none() {
                return;
            }
        } else {
            if entries.get(script_id) == Some(&stored) {
                return;
            }
            entries.insert(script_id.to_owned(), stored);
        }
        let _ = self.save(entries);
    }

    pub(crate) fn import_missing(&mut self, imported: HashMap<String, InputValues>) -> usize {
        self.import_stored_missing(
            imported
                .into_iter()
                .map(|(id, inputs)| (id, to_stored(&inputs)))
                .collect(),
        )
        .unwrap_or_default()
    }

    /// Keep a script's locally chosen values when the imported copy is already present.
    pub(super) fn import_stored_missing(&mut self, imported: Entries) -> io::Result<usize> {
        if imported.is_empty() {
            return Ok(0);
        }
        let _files = lock(&INPUT_FILES);
        let mut entries = self.snapshot()?;
        let before = entries.len();
        for (id, values) in imported {
            if !values.is_empty() {
                entries.entry(id).or_insert(values);
            }
        }
        let added = entries.len() - before;
        if added > 0 {
            self.save(entries)?;
        }
        Ok(added)
    }

    fn save(&mut self, entries: Entries) -> io::Result<()> {
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            atomic_write(path, &serde_json::to_vec_pretty(&entries)?)?;
        } else {
            self.entries = entries;
        }
        Ok(())
    }
}

fn to_stored(inputs: &InputValues) -> Overrides {
    inputs
        .iter()
        .map(|(key, value)| (key.clone(), value.into()))
        .collect()
}
