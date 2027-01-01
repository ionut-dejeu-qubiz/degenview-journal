//! Portable folders for saved indicators and the local Pine libraries they can import.

use super::preview_inputs::{InputsStore, Overrides};
use super::{
    Record, Result, SCRIPT_FILES, ScriptStore, ScriptStoreError, declared_type, decode_source,
    file_name_of, hash_source, new_id, script_name, stem,
};
use crate::clock::now_ms;
use crate::model::pine::script::{LocalScript, ScriptType, ScriptVersion};
use crate::store::SharedStore;
use degenview_market_core::lock::lock;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MANIFEST: &str = "degenview-indicators.json";
const VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PNG_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Manifest {
    version: u32,
    scripts: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    name: String,
    record: Record,
    revisions: Vec<ScriptVersion>,
    screenshot: bool,
    #[serde(default, skip_serializing_if = "Overrides::is_empty")]
    preview_inputs: Overrides,
}

struct Entry {
    details: Details,
    source: String,
    png: Option<Vec<u8>>,
    loose: bool,
}

pub(crate) struct Exported {
    pub folder: PathBuf,
    pub indicators: usize,
}

#[derive(Default)]
pub(crate) struct Imported {
    pub added: usize,
    pub existing: usize,
}

impl ScriptStore {
    /// Opens the same library independently for a background job.
    pub(crate) fn reopen(&self) -> Self {
        Self::new(self.scripts_dir.clone(), self.meta_root.clone())
    }

    pub(crate) fn export_indicators(
        &mut self,
        parent: &Path,
        store: &SharedStore,
        inputs: &InputsStore,
    ) -> Result<Option<Exported>> {
        let scripts = self.all_scripts()?;
        let indicators = scripts
            .iter()
            .filter(|script| script.script_type == ScriptType::Indicator)
            .count();
        if indicators == 0 {
            return Ok(None);
        }
        let token = new_id();
        let date = jiff::Timestamp::now().strftime("%Y-%m-%d_%H-%M-%S");
        let folder = parent.join(format!("DegenView Indicators {date}-{}", &token[..8]));
        let staging = parent.join(format!(".degenview-indicators-{token}"));
        fs::create_dir(&staging)?;
        let result = (|| {
            let mut input_overrides = inputs.snapshot()?;
            let scripts = scripts
                .into_iter()
                .filter(|script| script.script_type != ScriptType::Strategy)
                .enumerate();
            let mut budget = MAX_BUNDLE_BYTES;
            let mut count = 0;
            for (index, script) in scripts {
                let png = lock(store)
                    .script_chart_preview(&script.id)
                    .map_err(database_error)?;
                let number = index + 1;
                let revisions = self.revisions(&script.id)?;
                let mut record = Record::of(&script);
                if record
                    .latest_revision_id
                    .as_ref()
                    .is_some_and(|id| !revisions.iter().any(|revision| &revision.id == id))
                {
                    record.latest_revision_id = None;
                }
                let details = Details {
                    preview_inputs: input_overrides.remove(&script.id).unwrap_or_default(),
                    record,
                    revisions,
                    name: script.name,
                    screenshot: png.is_some(),
                };
                let metadata = serde_json::to_vec_pretty(&details).map_err(invalid)?;
                let source = script.source.as_bytes();
                for (extension, bytes) in [("json", metadata.as_slice()), ("pine", source)] {
                    spend(bytes.len() as u64, MAX_FILE_BYTES, &mut budget)?;
                    fs::write(staging.join(format!("{number}.{extension}")), bytes)?;
                }
                if let Some(png) = png {
                    spend(png.len() as u64, MAX_PNG_BYTES, &mut budget)?;
                    fs::write(staging.join(format!("{number}.png")), png)?;
                }
                count = number;
            }
            let manifest = serde_json::to_vec_pretty(&Manifest {
                version: VERSION,
                scripts: count,
            })
            .map_err(invalid)?;
            spend(manifest.len() as u64, MAX_FILE_BYTES, &mut budget)?;
            fs::write(staging.join(MANIFEST), manifest)?;
            fs::rename(&staging, &folder)?;
            Ok(Some(Exported { folder, indicators }))
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&staging);
        }
        result
    }

    pub(crate) fn import_indicators(
        &mut self,
        folder: &Path,
        store: &SharedStore,
        inputs: &mut InputsStore,
    ) -> Result<Imported> {
        let mut entries = read_folder(folder)?;
        // The resolver sees the libraries when readers first discover the imported indicators.
        entries.sort_by_key(|entry| entry.details.record.script_type != ScriptType::Library);
        let mut imported = Imported::default();
        let mut previews = Vec::new();
        let mut overrides = std::collections::HashMap::new();
        let result: Result<()> = (|| {
            let _files = lock(&SCRIPT_FILES);
            self.rescan_locked()?;
            let mut names = self.taken_names(None);
            for entry in entries {
                let Entry {
                    mut details,
                    source,
                    png,
                    loose,
                } = entry;
                let preview_inputs = std::mem::take(&mut details.preview_inputs);
                let (id, added) = self.install_indicator(details, source, loose, &mut names)?;
                if !preview_inputs.is_empty() {
                    overrides.insert(id.clone(), preview_inputs);
                }
                if added {
                    imported.added += 1;
                } else {
                    imported.existing += 1;
                }
                if let Some(png) = png {
                    previews.push((id, png));
                }
            }
            Ok(())
        })();
        // This takes the database mutex only after releasing the script files lock.
        for (id, png) in previews {
            lock(store)
                .save_script_chart_preview_if_missing(&id, &png)
                .map_err(database_error)?;
        }
        inputs.import_stored_missing(overrides)?;
        result?;
        if imported.added > 0 {
            self.rescan()?;
        }
        Ok(imported)
    }

    fn install_indicator(
        &mut self,
        details: Details,
        source: String,
        loose: bool,
        names: &mut std::collections::HashSet<String>,
    ) -> Result<(String, bool)> {
        let Details {
            name,
            mut record,
            revisions,
            ..
        } = details;
        let base = script_name::portable(&name)?;
        let same_source = |script: &&LocalScript| {
            script.script_type == record.script_type && script.source == source
        };
        if let Some(existing) = self.metadata.get(&record.id).filter(same_source) {
            return Ok((existing.id.clone(), false));
        }
        if loose
            && let Some(existing) = self
                .metadata
                .values()
                .filter(same_source)
                .find(|script| script_name::key(&script.name) == script_name::key(&base))
        {
            return Ok((existing.id.clone(), false));
        }
        if self.metadata.contains_key(&record.id) || self.dir(&record.id).exists() {
            // A retry can find the same conflict copy even if it was renamed after import.
            let digest = hash_source(&format!("indicator-import:{}:{source}", record.id));
            let copy_id = &digest[..32];
            if let Some(existing) = self.metadata.get(copy_id).filter(same_source) {
                return Ok((existing.id.clone(), false));
            }
            record.id = if self.dir(copy_id).exists() || self.metadata.contains_key(copy_id) {
                new_id()
            } else {
                copy_id.to_owned()
            };
        }
        // Compile in the destination's library context when the catalog reads the script.
        record.compile_record = None;
        let id = record.id.clone();
        let name = self.claim(&base, names.clone(), true)?;
        let result = (|| {
            self.write_record(&record)?;
            for mut revision in revisions {
                revision.script_id.clone_from(&id);
                self.write_revision(&revision)?;
            }
            self.write_claimed(&id, &name, &source)?;
            self.save_index()
        })();
        if let Err(error) = result {
            let _ = fs::remove_file(self.file_for_name(&name));
            let _ = fs::remove_dir_all(self.dir(&id));
            self.file_names.remove(&id);
            return Err(error);
        }
        names.insert(script_name::key(&name));
        self.metadata
            .insert(id.clone(), record.script(name, source));
        Ok((id, true))
    }
}

fn read_folder(folder: &Path) -> Result<Vec<Entry>> {
    let mut budget = MAX_BUNDLE_BYTES;
    let manifest = folder.join(MANIFEST);
    match fs::symlink_metadata(&manifest) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return read_loose_scripts(folder, &mut budget);
        }
        result => {
            result?;
        }
    }
    let header: Manifest = read_json_file(&manifest, &mut budget)?;
    if header.version != VERSION {
        return Err(invalid(format!("{MANIFEST}, version={}", header.version)));
    }
    (1..=header.scripts)
        .map(|number| {
            let details: Details =
                read_json_file(&folder.join(format!("{number}.json")), &mut budget)?;
            let source = read_text(&folder.join(format!("{number}.pine")), &mut budget)?;
            validate_details(&details, &source)?;
            let png = details
                .screenshot
                .then(|| read_png(&folder.join(format!("{number}.png")), &mut budget))
                .transpose()?;
            Ok(Entry {
                details,
                source,
                png,
                loose: false,
            })
        })
        .collect()
}

fn read_loose_scripts(folder: &Path, budget: &mut u64) -> Result<Vec<Entry>> {
    let mut files = fs::read_dir(folder)?.collect::<io::Result<Vec<_>>>()?;
    files.sort_by_key(fs::DirEntry::file_name);
    let mut entries = Vec::new();
    for file in files {
        let path = file.path();
        let Some(name) = file_name_of(&path) else {
            continue;
        };
        if name.starts_with('.')
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pine"))
            || !file.file_type()?.is_file()
        {
            continue;
        }
        let source = decode_source(read_file(&path, MAX_FILE_BYTES, budget)?);
        let script_type = declared_type(&source);
        if script_type == ScriptType::Strategy {
            continue;
        }
        let name = script_name::portable(&stem(&name)).map_err(ScriptStoreError::from)?;
        let png_path = path.with_extension("png");
        let png = match fs::symlink_metadata(&png_path) {
            Ok(_) => Some(read_png(&png_path, budget)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let now = now_ms();
        let id = hash_source(&format!("indicator-folder:{name}:{source}"))[..32].to_owned();
        entries.push(Entry {
            details: Details {
                name,
                record: Record {
                    id,
                    script_type,
                    latest_revision_id: None,
                    created_at_ms: now,
                    modified_at_ms: now,
                    is_favorite: false,
                    compile_record: None,
                },
                revisions: Vec::new(),
                screenshot: png.is_some(),
                preview_inputs: Overrides::new(),
            },
            source,
            png,
            loose: true,
        });
    }
    Ok(entries)
}

fn validate_details(details: &Details, source: &str) -> Result<()> {
    let record = &details.record;
    let valid_id = |id: &str| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit());
    let mut revisions = std::collections::HashSet::new();
    if !valid_id(&record.id)
        || record.script_type == ScriptType::Strategy
        || declared_type(source) == ScriptType::Strategy
        || details.revisions.iter().any(|revision| {
            revision.script_id != record.id
                || !valid_id(&revision.id)
                || !revisions.insert(&revision.id)
        })
        || record
            .latest_revision_id
            .as_ref()
            .is_some_and(|id| !revisions.contains(id))
    {
        return Err(invalid(&details.name));
    }
    script_name::portable(&details.name).map_err(ScriptStoreError::from)?;
    Ok(())
}

fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path, budget: &mut u64) -> Result<T> {
    serde_json::from_slice(&read_file(path, MAX_FILE_BYTES, budget)?)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn read_text(path: &Path, budget: &mut u64) -> Result<String> {
    String::from_utf8(read_file(path, MAX_FILE_BYTES, budget)?)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

fn read_png(path: &Path, budget: &mut u64) -> Result<Vec<u8>> {
    let png = read_file(path, MAX_PNG_BYTES, budget)?;
    let mut reader =
        image::ImageReader::with_format(io::Cursor::new(&png), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    Ok(png)
}

fn read_file(path: &Path, limit: u64, budget: &mut u64) -> Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(invalid(path.display()));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit.min(*budget) + 1)
        .read_to_end(&mut bytes)?;
    spend(bytes.len() as u64, limit, budget)?;
    Ok(bytes)
}

fn spend(length: u64, limit: u64, budget: &mut u64) -> Result<()> {
    if length > limit || length > *budget {
        return Err(ScriptStoreError::Io(
            crate::i18n::tr!("The indicator transfer exceeds the file size limit.").to_owned(),
        ));
    }
    *budget -= length;
    Ok(())
}

fn database_error(error: rusqlite::Error) -> ScriptStoreError {
    ScriptStoreError::Io(error.to_string())
}

fn invalid(detail: impl std::fmt::Display) -> ScriptStoreError {
    ScriptStoreError::Io(crate::i18n::tr!(
        "Invalid indicator export data ({detail}).",
        detail = detail
    ))
}

#[cfg(test)]
mod tests;
