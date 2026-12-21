//! Cross-domain integration tests exercising the public library crate API.

use progressionupdt::core::diff::compute_snapshot;
use progressionupdt::core::state_store::{HiddenStore, HistoryStore};
use progressionupdt::model::ids::{PackageId, WorkshopId};
use progressionupdt::platform::paths::AppDirs;
use progressionupdt::rimworld::local_mods::{LocalModIndex, LocalModInfo, ModDependency, ModSource};
use progressionupdt::rimworld::mods_config::ModsConfig;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

fn make_mod(pkg: &str, name: &str, source: ModSource, wid: Option<u64>, deps: &[&str]) -> LocalModInfo {
    LocalModInfo {
        package_id: PackageId::new(pkg),
        name: name.to_string(),
        author: "Author".to_string(),
        description: String::new(),
        supported_versions: vec!["1.5".to_string()],
        dependencies: deps
            .iter()
            .map(|d| ModDependency {
                package_id: PackageId::new(d),
                display_name: Some(d.to_string()),
                steam_workshop_url: None,
            })
            .collect(),
        load_after: Vec::new(),
        load_before: Vec::new(),
        source,
        workshop_id: wid,
        folder_path: PathBuf::from(format!("/tmp/mods/{pkg}")),
        preview_image_path: None,
        disk_size: None,
        disk_time_updated: None,
    }
}

#[test]
fn package_id_normalization_unifies_mods_config_local_index_and_diff() {
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<ModsConfigData>
  <version>1.5.4104</version>
  <activeMods>
    <li>Ludeon.RimWorld</li>
    <li>Author.AlphaMod</li>
    <li>Author.BetaMod</li>
  </activeMods>
</ModsConfigData>"#;
    let cfg = ModsConfig::parse_xml(xml).unwrap();
    assert!(cfg.contains("AUTHOR.ALPHAMOD"));

    // Two distinct mods that happen to share the same display name ("Shared Name"):
    // BetaMod depends on AlphaMod, so removing AlphaMod must warn about BetaMod even
    // though both have the identical display name.
    let mut index = LocalModIndex::default();
    let alpha = Arc::new(make_mod(
        "  AUTHOR.AlphaMod ",
        "Shared Name",
        ModSource::Workshop,
        Some(101),
        &[],
    ));
    let beta = Arc::new(make_mod(
        "author.betamod",
        "Shared Name",
        ModSource::Workshop,
        Some(202),
        &["AUTHOR.ALPHAMOD"],
    ));
    index.by_package_id.insert(alpha.package_id.clone(), Arc::clone(&alpha));
    index.by_workshop_id.insert(101, Arc::clone(&alpha));
    index.all_installed.push(alpha);
    index.by_package_id.insert(beta.package_id.clone(), Arc::clone(&beta));
    index.by_workshop_id.insert(202, Arc::clone(&beta));
    index.all_installed.push(beta);

    let upstream: HashSet<u64> = [202].into_iter().collect();
    let snap = compute_snapshot(
        &upstream,
        &upstream,
        0,
        &cfg,
        &index,
        &HiddenStore::default(),
        &HashMap::new(),
    );

    assert_eq!(snap.pending.len(), 1);
    assert_eq!(snap.pending[0].workshop_id, 101);
    assert!(
        snap.pending[0]
            .warnings
            .iter()
            .any(|w| w.contains("Required by active mod")),
        "same display name must not suppress reverse dependency warning: {:?}",
        snap.pending[0].warnings
    );
}

#[test]
fn upsert_and_remove_local_mod_keep_all_installed_and_disabled_list_in_sync() {
    let cfg = ModsConfig::parse_xml(
        r#"<ModsConfigData><version>1.5</version><activeMods><li>ludeon.rimworld</li></activeMods></ModsConfigData>"#,
    )
    .unwrap();
    let mut index = LocalModIndex::default();
    let helper = make_mod("progressionupdt.autoload", "Autoload", ModSource::Local, None, &[]);
    index.upsert_local(helper);

    let snap = compute_snapshot(
        &HashSet::new(),
        &HashSet::new(),
        0,
        &cfg,
        &index,
        &HiddenStore::default(),
        &HashMap::new(),
    );
    assert!(
        snap.disabled
            .iter()
            .any(|d| d.package_id == "progressionupdt.autoload"),
        "upserted disabled mod must appear in snapshot.disabled"
    );

    index.remove_by_package_id(&PackageId::new("PROGRESSIONUPDT.AUTOLOAD"));
    let snap_after = compute_snapshot(
        &HashSet::new(),
        &HashSet::new(),
        0,
        &cfg,
        &index,
        &HiddenStore::default(),
        &HashMap::new(),
    );
    assert!(snap_after.disabled.is_empty());
}

#[test]
fn corrupt_history_file_is_quarantined_and_io_errors_propagate() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = AppDirs::from_root(tmp.path());
    dirs.ensure_all().unwrap();
    let history_path = dirs.data_dir.join("history.json");
    std::fs::write(&history_path, "{ not valid json").unwrap();

    let loaded = HistoryStore::load(&dirs).unwrap();
    assert!(loaded.blocks.is_empty());
    assert!(!history_path.exists());

    let quarantined: Vec<_> = std::fs::read_dir(&dirs.data_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(
        std::fs::read_to_string(quarantined[0].path()).unwrap(),
        "{ not valid json"
    );

    // An actual I/O failure (e.g. a directory blocking the file path) must error
    // instead of silently pretending the store is empty.
    std::fs::create_dir(&history_path).unwrap();
    assert!(HistoryStore::load(&dirs).is_err());
}

#[test]
fn workshop_id_rejects_zero_in_json() {
    assert!(serde_json::from_str::<WorkshopId>("0").is_err());
    let wid: WorkshopId = serde_json::from_str("2009463077").unwrap();
    assert_eq!(wid.get(), 2009463077);
}
