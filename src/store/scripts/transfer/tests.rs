use super::*;
use crate::store::Store;
use std::sync::{Arc, Mutex};

fn library(root: &Path) -> ScriptStore {
    ScriptStore::new(root.join("Scripts"), root.join("Metadata"))
}

fn shared() -> SharedStore {
    Arc::new(Mutex::new(Store::open_in_memory().unwrap()))
}

fn png() -> Vec<u8> {
    let mut buffer = io::Cursor::new(Vec::new());
    image::RgbImage::from_pixel(1, 1, image::Rgb([20, 40, 60]))
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

#[test]
fn an_indicator_folder_round_trips_source_history_favorites_libraries_and_screenshots() {
    let root = std::env::temp_dir().join(format!("indicator-roundtrip-{}", new_id()));
    let mut origin = library(&root.join("origin"));
    let scripts = shared();
    let indicator = origin
        .create("Bands", ScriptType::Indicator, None, true)
        .unwrap();
    let first = origin.save(&indicator.id, &indicator.source).unwrap();
    let latest = origin
        .save(&indicator.id, &format!("{}plot(open)\n", first.source))
        .unwrap();
    origin.set_favorite(&indicator.id, true).unwrap();
    let library_script = origin
        .create("Math Library", ScriptType::Library, None, true)
        .unwrap();
    origin
        .create("Strategy", ScriptType::Strategy, None, true)
        .unwrap();
    origin
        .save_draft(&crate::model::pine::script::ScriptDraft {
            script_id: indicator.id.clone(),
            source: "unsaved draft".into(),
            modified_at_ms: 0,
            based_on_revision_id: latest.latest_revision_id.clone(),
        })
        .unwrap();
    let png = png();
    lock(&scripts)
        .save_script_chart_preview(&indicator.id, &png)
        .unwrap();
    let mut origin_inputs = InputsStore::open(Some(root.join("origin-inputs.json")));
    let values = [(
        "length".into(),
        degenview_pine::compiler::program::InputValue::Int(14),
    )]
    .into_iter()
    .collect();
    origin_inputs.set_inputs(&indicator.id, &values);

    let bundle = origin
        .export_indicators(&root, &scripts, &origin_inputs)
        .unwrap()
        .unwrap();
    assert_eq!(bundle.indicators, 1);
    let mut target = library(&root.join("target"));
    let mut already_open = target.reopen();
    assert!(already_open.all_scripts().unwrap().is_empty());
    let target_previews = shared();
    let input_file = root.join("target-inputs.json");
    let target_inputs_already_open = InputsStore::open(Some(input_file.clone()));
    let mut target_inputs = InputsStore::open(Some(input_file));
    let imported = target
        .import_indicators(&bundle.folder, &target_previews, &mut target_inputs)
        .unwrap();
    assert_eq!((imported.added, imported.existing), (2, 0));
    already_open
        .create("Local Strategy", ScriptType::Strategy, None, true)
        .unwrap();
    // A window that already had this store open sees the same ID, even without xattrs.
    let copied = already_open.script(&indicator.id).unwrap().unwrap();
    assert!(copied.is_favorite);
    assert_eq!(copied.created_at_ms, indicator.created_at_ms);
    assert_eq!(copied.source, latest.source);
    assert_eq!(copied.latest_revision_id, latest.latest_revision_id);
    assert_eq!(target_inputs_already_open.inputs(&indicator.id), values);
    assert!(target.draft(&indicator.id).unwrap().is_none());
    let revisions = |store: &mut ScriptStore| {
        let mut revisions = store.revisions(&indicator.id).unwrap();
        revisions.sort_by(|a, b| a.id.cmp(&b.id));
        revisions
    };
    assert_eq!(revisions(&mut target), revisions(&mut origin));
    assert_eq!(
        lock(&target_previews)
            .script_chart_preview(&indicator.id)
            .unwrap(),
        Some(png)
    );
    assert!(target.script(&library_script.id).unwrap().is_some());

    let repeated = target
        .import_indicators(&bundle.folder, &target_previews, &mut target_inputs)
        .unwrap();
    assert_eq!((repeated.added, repeated.existing), (0, 2));
    assert_eq!(already_open.all_scripts().unwrap().len(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_import_conflict_preserves_the_local_script_and_can_be_retried() {
    let root = std::env::temp_dir().join(format!("indicator-conflict-{}", new_id()));
    let mut origin = library(&root.join("origin"));
    let previews = shared();
    let script = origin
        .create("Bands", ScriptType::Indicator, None, true)
        .unwrap();
    let bundle = origin
        .export_indicators(&root, &previews, &InputsStore::open(None))
        .unwrap()
        .unwrap();
    let mut target = library(&root.join("target"));
    target
        .adopt(
            &script.id,
            "Bands",
            "indicator(\"Edited\")\nplot(open)\n",
            false,
        )
        .unwrap();
    let target_previews = shared();
    let mut target_inputs = InputsStore::open(None);
    assert_eq!(
        target
            .import_indicators(&bundle.folder, &target_previews, &mut target_inputs)
            .unwrap()
            .added,
        1
    );
    assert_eq!(
        target
            .import_indicators(&bundle.folder, &target_previews, &mut target_inputs)
            .unwrap()
            .existing,
        1
    );
    let scripts = target.all_scripts().unwrap();
    assert_eq!(scripts.len(), 2);
    assert!(
        scripts
            .iter()
            .any(|entry| entry.id == script.id && entry.source.contains("Edited"))
    );
    assert!(
        scripts
            .iter()
            .any(|entry| entry.name == "Bands 2" && entry.source == script.source)
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_missing_bundle_file_is_reported_before_any_scripts_are_imported() {
    let root = std::env::temp_dir().join(format!("indicator-invalid-{}", new_id()));
    let mut origin = library(&root.join("origin"));
    origin
        .create("Bands", ScriptType::Indicator, None, true)
        .unwrap();
    origin
        .create("Other", ScriptType::Indicator, None, true)
        .unwrap();
    let previews = shared();
    let bundle = origin
        .export_indicators(&root, &previews, &InputsStore::open(None))
        .unwrap()
        .unwrap();
    fs::remove_file(bundle.folder.join("2.pine")).unwrap();
    let mut target = library(&root.join("target"));
    assert!(
        target
            .import_indicators(&bundle.folder, &shared(), &mut InputsStore::open(None))
            .is_err()
    );
    assert!(target.all_scripts().unwrap().is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_plain_folder_imports_pine_indicators_and_matching_pngs() {
    let root = std::env::temp_dir().join(format!("indicator-loose-{}", new_id()));
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join("Bands.PINE"),
        "indicator(\"Bands\")\nplot(close)\n",
    )
    .unwrap();
    fs::write(root.join("Bands.png"), png()).unwrap();
    fs::write(root.join("Strategy.pine"), "strategy(\"Strategy\")\n").unwrap();
    let mut target = library(&root.join("target"));
    let previews = shared();
    assert_eq!(
        target
            .import_indicators(&root, &previews, &mut InputsStore::open(None))
            .unwrap()
            .added,
        1
    );
    let script = target.all_scripts().unwrap().pop().unwrap();
    assert_eq!(script.name, "Bands");
    assert_eq!(
        lock(&previews).script_chart_preview(&script.id).unwrap(),
        Some(png())
    );
    assert_eq!(
        target
            .import_indicators(&root, &previews, &mut InputsStore::open(None))
            .unwrap()
            .existing,
        1
    );
    fs::remove_dir_all(root).unwrap();
}
