//! Cross-domain integration tests exercising the public library crate API.

use progressionupdt::core::diff::compute_snapshot;
use progressionupdt::core::state_store::{HiddenStore, HistoryStore};
use progressionupdt::core::sync::SyncOutcome;
use progressionupdt::model::ids::{PackageId, WorkshopId};
use progressionupdt::model::meta::WorkshopItemMeta;
use progressionupdt::platform::paths::AppDirs;
use progressionupdt::rimworld::local_mods::{LocalModIndex, LocalModInfo, ModDependency, ModSource};
use progressionupdt::rimworld::mods_config::ModsConfig;
use progressionupdt::steam::updates::UpdateOutcome;
use chrono::Utc;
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

#[test]
fn steam_suffix_variant_resolves_local_mod_and_reverse_deps() {
    let xml = r#"<ModsConfigData>
  <version>1.6.4400</version>
  <activeMods>
    <li>ludeon.rimworld</li>
    <li>Author.Lib_Steam</li>
    <li>author.consumer</li>
  </activeMods>
</ModsConfigData>"#;
    let cfg = ModsConfig::parse_xml(xml).unwrap();
    let mut index = LocalModIndex::default();
    index.insert(make_mod("author.lib", "Core Lib", ModSource::Workshop, Some(101), &[]));
    index.insert(make_mod(
        "author.consumer",
        "Consumer Mod",
        ModSource::Workshop,
        Some(202),
        &["author.lib"],
    ));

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

    let lib_active = snap
        .active
        .iter()
        .find(|a| a.package_id == "author.lib_steam")
        .expect("lib active row");
    assert_eq!(
        lib_active.source,
        ModSource::Workshop,
        "_steam variant in ModsConfig must resolve installed About.xml instead of ModSource::Missing"
    );
    assert_eq!(lib_active.workshop_id, Some(101));

    let lib_remove = snap
        .pending
        .iter()
        .find(|p| p.workshop_id == 101)
        .expect("lib pending removal");
    assert!(
        lib_remove
            .warnings
            .iter()
            .any(|w| w.contains("Consumer Mod")),
        "reverse deps must match across _steam suffix variants: {:?}",
        lib_remove.warnings
    );
}

#[test]
fn property_diff_keeps_disk_metadata_separate_from_remote_web_metadata() {
    let mut seed: u64 = 0x4242_1337_9999_0001;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let cfg = ModsConfig::parse_xml(
        "<ModsConfigData><version>1.6</version><activeMods><li>ludeon.rimworld</li><li>author.test</li></activeMods></ModsConfigData>",
    )
    .unwrap();
    for _ in 0..50 {
        let disk_size = 1024 + (next() % 1_000_000);
        let disk_ts = 1_600_000_000i64 + (next() % 100_000) as i64;
        let remote_size = disk_size + 50_000;
        let remote_ts = disk_ts + 86_400;

        let mut local = make_mod("author.test", "Test", ModSource::Workshop, Some(777), &[]);
        local.disk_size = Some(disk_size);
        local.disk_time_updated = Some(disk_ts);
        let mut index = LocalModIndex::default();
        index.insert(local);

        let mut meta_map = HashMap::new();
        meta_map.insert(
            777,
            Arc::new(WorkshopItemMeta {
                workshop_id: 777,
                title: "Test".into(),
                description: String::new(),
                creator_steam_id: None,
                creator_name: None,
                file_size: remote_size,
                time_created: 0,
                time_updated: remote_ts,
                subscriptions: 10,
                preview_url: None,
                tags: vec![],
                content_manifest: None,
                fetched_at: Utc::now(),
            }),
        );
        let upstream: HashSet<u64> = [777].into_iter().collect();
        let snap = compute_snapshot(
            &upstream,
            &upstream,
            0,
            &cfg,
            &index,
            &HiddenStore::default(),
            &meta_map,
        );
        let row = snap.active.iter().find(|a| a.package_id == "author.test").unwrap();
        assert_eq!(row.disk_size, Some(disk_size));
        assert_eq!(row.disk_time_updated, Some(disk_ts));
        assert_eq!(row.time_updated, Some(remote_ts));
    }
}

#[test]
fn sync_outcome_embeds_unified_update_outcome() {
    use progressionupdt::steam::ugc::UgcErrorKind;
    use progressionupdt::steam::updates::FailedUpdate;

    let mut outcome = SyncOutcome {
        mod_updates: UpdateOutcome {
            updated: vec![(1, "A".into()), (2, "B".into())],
            already_current: vec![(3, 1_700_000_000)],
            failed: vec![],
            web_ok: true,
            opened_steamworks: true,
        },
        ..SyncOutcome::default()
    };
    assert!(outcome.mod_updates.opened_steamworks);
    assert!(!outcome.mod_updates.has_steamworks_unavailable());
    assert_eq!(
        outcome.mod_updates.summary().as_deref(),
        Some("Updated 2 mods to the newest version")
    );
    assert_eq!(
        outcome.mod_updates.summary_clause().as_deref(),
        Some("and updated 2 mods")
    );

    outcome.mod_updates.failed.push(FailedUpdate {
        workshop_id: 4,
        title: "C".into(),
        kind: UgcErrorKind::SteamworksUnavailable,
        reason: "Steam not running".into(),
    });
    assert!(outcome.mod_updates.has_steamworks_unavailable());
    assert_eq!(
        outcome.mod_updates.summary_clause().as_deref(),
        Some("updated 2 (1 failed to update)")
    );
}

#[test]
fn property_plan_insertion_matches_apply_across_steam_twins() {
    use progressionupdt::rimworld::mods_config::{LoadOrderContext, ModOrderHints};

    let mut seed: u64 = 0xfeed_face_0123_4567;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let bases = ["mod.a", "mod.b", "mod.c", "mod.d", "mod.e", "mod.f"];
    let mut cfg = ModsConfig {
        version: "1.6.4400".into(),
        active_mods: vec!["ludeon.rimworld".into()],
        known_expansions: vec![],
    };
    let mut ctx = LoadOrderContext::build(&cfg, &LocalModIndex::default());
    for _ in 0..120 {
        let b = bases[(next() as usize) % bases.len()];
        let dep = bases[(next() as usize) % bases.len()];
        let pkg = if next() % 2 == 0 {
            format!("{b}_steam")
        } else {
            b.to_string()
        };
        let dep_pkg = if next() % 2 == 0 {
            format!("{dep}_steam")
        } else {
            dep.to_string()
        };
        let hints = ModOrderHints {
            package_id: PackageId::new(&pkg),
            name: Some(pkg.clone()),
            load_after: vec![PackageId::new(&dep_pkg)],
            load_before: vec![],
        };
        let snapshot_before = cfg.active_mods.clone();
        let plan = cfg.plan_insertion(&hints, &ctx);
        assert_eq!(cfg.active_mods, snapshot_before, "plan_insertion must be pure");
        let applied = cfg.insert_with_context(&hints, &mut ctx);
        assert_eq!(plan.is_some(), applied);
        if let Some(p) = plan {
            assert_eq!(cfg.active_mods[p.insert_index], p.package_id);
        }
    }
}
