//! Answers `import user/Library/version` from the library scripts the script store last listed,
//! so the compiler can run anywhere (editor, preview, chart, MCP) without reading the files again. Port of
//! `PineLibraryRegistry.swift`.
//!
//! A path is matched on its library name alone: the user and version parts address a published
//! TradingView library, a local library has neither, so both are accepted and ignored. The name
//! is the script's file name, or failing that the title in its `library("…")` declaration.

use crate::model::pine::script::{LocalScript, ScriptType};
use degenview_pine::compiler::LibraryResolver;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock, RwLockReadGuard};

/// How many times the catalog has changed.
static REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Default, PartialEq)]
struct Catalog {
    by_name: HashMap<String, String>,
    by_title: HashMap<String, String>,
}

pub(crate) struct RevisionGuard {
    _catalog: RwLockReadGuard<'static, Catalog>,
}

pub(crate) enum RevisionError {
    Busy,
    Changed,
}

impl Catalog {
    // Both lookup maps matter: duplicate library titles resolve to the first published script.
    fn identity(&self) -> String {
        let by_name: BTreeMap<_, _> = self.by_name.iter().collect();
        let by_title: BTreeMap<_, _> = self.by_title.iter().collect();
        let encoded = serde_json::to_string(&(by_name, by_title))
            .expect("a catalog of strings serializes to JSON");
        crate::store::scripts::hash_source(&encoded)
    }
}

static CATALOG: OnceLock<RwLock<Catalog>> = OnceLock::new();

fn catalog() -> &'static RwLock<Catalog> {
    CATALOG.get_or_init(Default::default)
}

/// The process-wide registry the editor, preview and charts compile against.
#[derive(Clone, Copy, Default)]
pub struct LibraryRegistry;

impl LibraryRegistry {
    /// Replaces the catalog with the library scripts among `scripts`.
    pub fn publish(scripts: &[LocalScript]) {
        let mut next = Catalog::default();
        for script in scripts
            .iter()
            .filter(|s| s.script_type == ScriptType::Library)
        {
            next.by_name
                .insert(script.name.clone(), script.source.clone());
            if let Some(title) = title_of(&script.source) {
                next.by_title
                    .entry(title)
                    .or_insert_with(|| script.source.clone());
            }
        }
        if let Ok(mut guard) = catalog().write()
            && *guard != next
        {
            *guard = next;
            REVISION.fetch_add(1, Ordering::Release);
        }
    }

    /// Moves when a library appears, changes or goes: what was compiled against the catalog
    /// before may compile differently now.
    pub fn revision() -> u64 {
        REVISION.load(Ordering::Acquire)
    }

    /// A process-local change token and a stable identity of the catalog under the same lock.
    pub(crate) fn snapshot_identity() -> Option<(u64, String)> {
        let guard = catalog().read().ok()?;
        Some((Self::revision(), guard.identity()))
    }

    /// Locks the catalog without waiting, so its contents cannot change during a ledger commit.
    pub(crate) fn try_hold_revision(expected: u64) -> Result<RevisionGuard, RevisionError> {
        let guard = match catalog().try_read() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::WouldBlock) => return Err(RevisionError::Busy),
            Err(std::sync::TryLockError::Poisoned(_)) => return Err(RevisionError::Changed),
        };
        if Self::revision() != expected {
            return Err(RevisionError::Changed);
        }
        Ok(RevisionGuard { _catalog: guard })
    }
}

impl LibraryResolver for LibraryRegistry {
    fn source_for_library(&self, path: &str) -> Option<String> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.len() != 3 {
            return None;
        }
        let guard = catalog().read().ok()?;
        guard
            .by_name
            .get(parts[1])
            .or_else(|| guard.by_title.get(parts[1]))
            .cloned()
    }
}

/// The name a `library("Title")` declaration gives, which is what an import path uses.
pub fn title_of(source: &str) -> Option<String> {
    for line in source.lines() {
        let Some(rest) = line.trim_start_matches([' ', '\t']).strip_prefix("library") else {
            continue;
        };
        let Some(rest) = rest.trim_start_matches([' ', '\t']).strip_prefix('(') else {
            continue;
        };
        let rest = rest.trim_start_matches([' ', '\t']);
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        if end > 0 {
            return Some(inner[..end].to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_library_title() {
        assert_eq!(
            title_of("//@version=6\nlibrary(\"Math Utils\")\n").as_deref(),
            Some("Math Utils")
        );
        assert_eq!(title_of("library( 'x' )").as_deref(), Some("x"));
        assert_eq!(title_of("indicator(\"x\")"), None);
    }

    #[test]
    fn catalog_identity_depends_on_resolved_contents_not_hash_map_order() {
        let mut first = Catalog::default();
        first.by_name.insert("A".into(), "one".into());
        first.by_name.insert("B".into(), "two".into());
        first.by_title.insert("shared".into(), "one".into());
        let mut second = Catalog::default();
        second.by_name.insert("B".into(), "two".into());
        second.by_name.insert("A".into(), "one".into());
        second.by_title.insert("shared".into(), "one".into());
        assert_eq!(first.identity(), second.identity());
        second.by_title.insert("shared".into(), "two".into());
        assert_ne!(first.identity(), second.identity());
    }
}
