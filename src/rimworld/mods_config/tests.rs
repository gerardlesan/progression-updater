use super::*;
use crate::rimworld::local_mods::{LocalModIndex, LocalModInfo, ModSource};
use std::collections::HashSet;
use std::path::PathBuf;
use tempfile::tempdir;

const SAMPLE_XML: &str = "\u{feff}<?xml version='1.0' encoding='utf-8'?>
<ModsConfigData>
  <version>1.6.4400 rev1</version>
  <activeMods>
    <li>brrainz.harmony</li>
    <li>ludeon.rimworld</li>
    <li>ludeon.rimworld.biotech</li>
    <li>vanillaexpanded.backgrounds</li>
    <li>taranchuk.performanceoptimizer</li>
  </activeMods>
  <knownExpansions>
    <li>ludeon.rimworld.biotech</li>
  </knownExpansions>
</ModsConfigData>
";

#[test]
fn parses_bom_and_roundtrips() {
    let cfg = ModsConfig::parse_xml(SAMPLE_XML).unwrap();
    assert_eq!(cfg.version, "1.6.4400 rev1");
    assert_eq!(cfg.active_mods.len(), 5);
    assert_eq!(cfg.known_expansions, vec!["ludeon.rimworld.biotech"]);

    let re = ModsConfig::parse_xml(&cfg.to_xml()).unwrap();
    assert_eq!(cfg, re);
}

#[test]
fn parse_xml_deduplicates_steam_twins_preserving_first_occurrence() {
    let xml = "<ModsConfigData><version>1.6.4400</version><activeMods>\
        <li>ludeon.rimworld</li>\
        <li>Author.Lib_Steam</li>\
        <li>author.lib</li>\
        <li>other.mod</li>\
        <li>OTHER.MOD_STEAM</li>\
    </activeMods></ModsConfigData>";
    let cfg = ModsConfig::parse_xml(xml).unwrap();
    assert_eq!(
        cfg.active_mods,
        vec![
            PackageId::new("ludeon.rimworld"),
            PackageId::new("author.lib_steam"),
            PackageId::new("other.mod"),
        ]
    );
}

#[test]
fn context_insertion_honors_reverse_constraints_load_last_and_alphabetical_tier() {
    let mut cfg = ModsConfig {
        version: "1.7.5021 rev1365".into(),
        active_mods: vec![
            "brrainz.harmony".into(),
            "ludeon.rimworld".into(),
            "ludeon.rimworld.biotech".into(),
            "alpha.animals".into(),
            "zebra.hats".into(),
            "ferny.betterarchitect".into(),
            "taranchuk.performanceoptimizer".into(),
            "vr.missilegirl".into(),
        ],
        known_expansions: vec![],
    };

    let mut ctx = LoadOrderContext::default();
    ctx.load_bottom = [
        PackageId::new("taranchuk.performanceoptimizer"),
        PackageId::new("vr.missilegirl"),
    ]
    .into_iter()
    .collect();
    ctx.core_dlcs = vec![
        PackageId::new("ludeon.rimworld"),
        PackageId::new("ludeon.rimworld.biotech"),
    ];
    ctx.register_hints(&ModOrderHints {
        package_id: "brrainz.harmony".into(),
        name: Some("Harmony".into()),
        load_after: vec![],
        load_before: vec!["ludeon.rimworld".into()],
    });
    ctx.register_hints(&ModOrderHints {
        package_id: "alpha.animals".into(),
        name: Some("Alpha Animals".into()),
        load_after: vec!["ludeon.rimworld".into()],
        load_before: vec![],
    });
    ctx.register_hints(&ModOrderHints {
        package_id: "zebra.hats".into(),
        name: Some("Zebra Hats".into()),
        load_after: vec!["ludeon.rimworld".into()],
        load_before: vec![],
    });
    ctx.register_hints(&ModOrderHints {
        package_id: "ferny.betterarchitect".into(),
        name: Some("Better Architect Menu".into()),
        load_after: vec!["ludeon.rimworld".into(), "ferny.progressionverticality".into()],
        load_before: vec![],
    });

    assert!(cfg.insert_with_context(
        &ModOrderHints {
            package_id: "mod.middle".into(),
            name: Some("Middle Mod".into()),
            load_after: vec![],
            load_before: vec![],
        },
        &mut ctx
    ));
    let pos_alpha = cfg.active_mods.iter().position(|x| x == "alpha.animals").unwrap();
    let pos_mid = cfg.active_mods.iter().position(|x| x == "mod.middle").unwrap();
    let pos_zebra = cfg.active_mods.iter().position(|x| x == "zebra.hats").unwrap();
    assert!(pos_alpha < pos_mid && pos_mid < pos_zebra);

    assert!(cfg.insert_with_context(
        &ModOrderHints {
            package_id: "ferny.progressionverticality".into(),
            name: Some("Progression: Verticality".into()),
            load_after: vec!["ludeon.rimworld".into()],
            load_before: vec![],
        },
        &mut ctx
    ));
    let pos_vert = cfg
        .active_mods
        .iter()
        .position(|x| x == "ferny.progressionverticality")
        .unwrap();
    let pos_arch = cfg
        .active_mods
        .iter()
        .position(|x| x == "ferny.betterarchitect")
        .unwrap();
    let pos_perf = cfg
        .active_mods
        .iter()
        .position(|x| x == "taranchuk.performanceoptimizer")
        .unwrap();
    assert!(pos_vert < pos_arch && pos_arch < pos_perf);

    assert!(cfg.insert_with_context(
        &ModOrderHints {
            package_id: "batch.child".into(),
            name: Some("Aardvark Patch".into()),
            load_after: vec!["batch.parent".into()],
            load_before: vec![],
        },
        &mut ctx
    ));
    assert!(cfg.insert_with_context(
        &ModOrderHints {
            package_id: "batch.parent".into(),
            name: Some("Zeta Library".into()),
            load_after: vec![],
            load_before: vec![],
        },
        &mut ctx
    ));
    let pos_parent = cfg.active_mods.iter().position(|x| x == "batch.parent").unwrap();
    let pos_child = cfg.active_mods.iter().position(|x| x == "batch.child").unwrap();
    assert!(pos_parent < pos_child);
    assert_eq!(cfg.active_mods.last().unwrap(), "vr.missilegirl");
}

#[test]
fn steam_variant_prevents_duplicates_honors_anchors_and_avoids_load_last_false_conflict() {
    let mut cfg = ModsConfig {
        version: "1.6.4400".into(),
        active_mods: vec![
            "ludeon.rimworld".into(),
            "author.lib_steam".into(),
            "foo.bottom_steam".into(),
        ],
        known_expansions: vec![],
    };
    let mut ctx = LoadOrderContext::default();
    ctx.load_bottom = [PackageId::new("foo.bottom_steam")].into_iter().collect();
    ctx.core_dlcs = vec![PackageId::new("ludeon.rimworld")];

    // Twin of already-active `author.lib_steam` must NOT be inserted again.
    assert!(cfg.contains("author.lib"));
    assert!(cfg.contains("author.lib_steam"));
    assert!(cfg
        .plan_insertion(
            &ModOrderHints {
                package_id: "author.lib".into(),
                ..ModOrderHints::default()
            },
            &ctx,
        )
        .is_none());

    // Mod declaring `loadAfter: [foo.bottom]` (without `_steam`) when `foo.bottom_steam`
    // is in `load_bottom` must land after `foo.bottom_steam` with zero false conflict.
    let plan = cfg
        .plan_insertion(
            &ModOrderHints {
                package_id: "author.after_bottom".into(),
                name: Some("After Bottom".into()),
                load_after: vec!["foo.bottom".into()],
                load_before: vec![],
            },
            &ctx,
        )
        .unwrap();
    assert!(plan.conflicts.is_empty(), "got unexpected conflicts: {:?}", plan.conflicts);
    assert_eq!(plan.insert_index, 3);
    assert_eq!(plan.after_neighbor.as_deref(), Some("foo.bottom_steam"));

    // Mod declaring `loadAfter: [author.lib]` honors `author.lib_steam`'s position.
    let dep_plan = cfg
        .plan_insertion(
            &ModOrderHints {
                package_id: "author.consumer".into(),
                name: Some("Consumer".into()),
                load_after: vec!["author.lib".into()],
                load_before: vec![],
            },
            &ctx,
        )
        .unwrap();
    assert!(dep_plan.conflicts.is_empty());
    assert_eq!(dep_plan.insert_index, 2);
    assert!(cfg.insert_with_context(
        &ModOrderHints {
            package_id: "author.consumer".into(),
            name: Some("Consumer".into()),
            load_after: vec!["author.lib".into()],
            load_before: vec![],
        },
        &mut ctx,
    ));
    let pos_lib = cfg.active_mods.iter().position(|x| x == "author.lib_steam").unwrap();
    let pos_cons = cfg.active_mods.iter().position(|x| x == "author.consumer").unwrap();
    assert!(pos_lib < pos_cons);
}

#[test]
fn plan_insertion_reports_lo_gt_hi_conflicts_without_mutating() {
    let cfg = ModsConfig {
        version: "1.6.4400".into(),
        active_mods: vec![
            "ludeon.rimworld".into(),
            "mod.early".into(),
            "mod.late".into(),
        ],
        known_expansions: vec![],
    };
    let mut ctx = LoadOrderContext::default();
    ctx.core_dlcs = vec![PackageId::new("ludeon.rimworld")];
    let before = cfg.active_mods.clone();
    let plan = cfg
        .plan_insertion(
            &ModOrderHints {
                package_id: "mod.contradict".into(),
                name: Some("Contradict".into()),
                load_after: vec!["mod.late".into()],
                load_before: vec!["mod.early".into()],
            },
            &ctx,
        )
        .unwrap();
    assert_eq!(cfg.active_mods, before, "plan_insertion must never mutate");
    assert_eq!(plan.insert_index, 3);
    assert_eq!(plan.conflicts.len(), 1);
    assert_eq!(plan.conflicts[0].against.as_str(), "mod.early");
    assert_eq!(plan.conflicts[0].kind, ConflictKind::MustLoadBefore);
}

#[test]
fn load_order_context_build_ignores_disabled_mod_hints() {
    let cfg = ModsConfig {
        version: "1.6.4400".into(),
        active_mods: vec!["ludeon.rimworld".into(), "mod.active".into()],
        known_expansions: vec![],
    };
    let mut local_index = LocalModIndex::default();
    // Disabled mod claims `loadAfter: [mod.target]` and `loadBefore: [ludeon.rimworld]`.
    // If disabled hints leaked into `LoadOrderContext::build`, inserting `mod.target`
    // would be forced before `ludeon.rimworld`!
    local_index.by_package_id.insert(
        "mod.disabled".into(),
        std::sync::Arc::new(LocalModInfo {
            package_id: "mod.disabled".into(),
            name: "Disabled Mod".into(),
            author: String::new(),
            description: String::new(),
            supported_versions: vec![],
            folder_path: PathBuf::from("/tmp/disabled"),
            source: ModSource::Local,
            workshop_id: None,
            dependencies: vec![],
            load_after: vec!["mod.target".into()],
            load_before: vec!["ludeon.rimworld".into()],
            preview_image_path: None,
            disk_size: None,
            disk_time_updated: None,
        }),
    );
    let ctx = LoadOrderContext::build(&cfg, &local_index);
    let plan = cfg
        .plan_insertion(
            &ModOrderHints {
                package_id: "mod.target".into(),
                name: Some("Target".into()),
                load_after: vec![],
                load_before: vec![],
            },
            &ctx,
        )
        .unwrap();
    assert!(
        plan.insert_index >= 1,
        "disabled mod hints must not pull regular mod ahead of Core"
    );
}

#[test]
fn protects_core_and_creates_rotating_backups_in_subfolder() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("ModsConfig.xml");
    let backups_dir = tmp.path().join("backups");
    fs::write(&path, SAMPLE_XML).unwrap();

    let mut cfg = ModsConfig::load(&path).unwrap();
    assert!(cfg.remove_package("ludeon.rimworld").is_err());
    assert!(cfg.remove_package("ludeon.rimworld.biotech").is_err());
    assert!(cfg.remove_package("vanillaexpanded.backgrounds").unwrap());

    for _ in 0..4 {
        let backup = cfg.save_with_backup(&path, &backups_dir).unwrap().unwrap();
        assert!(backup.starts_with(&backups_dir));
        assert!(backup.exists());
    }

    let bak_count = fs::read_dir(&backups_dir).unwrap().count();
    assert_eq!(bak_count, 2);
    let root_baks = fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".bak-"))
        .count();
    assert_eq!(root_baks, 0);

    let reloaded = ModsConfig::load(&path).unwrap();
    assert!(!reloaded.contains("vanillaexpanded.backgrounds"));
    assert!(reloaded.contains("ludeon.rimworld"));
}

#[test]
fn property_mutations_preserve_core_uniqueness_and_steam_twin_exclusivity() {
    let mut seed: u64 = 0xa076_1d64_78bd_642f;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed
    };
    let pool = [
        "ludeon.rimworld",
        "ludeon.rimworld.biotech",
        "brrainz.harmony",
        "mod.alpha",
        "mod.alpha_steam",
        "mod.beta",
        "mod.beta_steam",
        "mod.gamma",
        "mod.delta",
    ];
    let mut cfg = ModsConfig {
        version: "1.6.4400".into(),
        active_mods: vec!["ludeon.rimworld".into(), "ludeon.rimworld.biotech".into()],
        known_expansions: vec!["ludeon.rimworld.biotech".into()],
    };
    let mut ctx = LoadOrderContext::build(&cfg, &LocalModIndex::default());
    for _ in 0..350 {
        let pkg = pool[(next() as usize) % pool.len()];
        if next() % 2 == 0 {
            let after = pool[(next() as usize) % pool.len()];
            let hints = ModOrderHints {
                package_id: pkg.into(),
                name: Some(pkg.into()),
                load_after: vec![after.into()],
                load_before: vec![],
            };
            let planned = cfg.plan_insertion(&hints, &ctx);
            let inserted = cfg.insert_with_context(&hints, &mut ctx);
            assert_eq!(planned.is_some(), inserted);
            if let Some(p) = planned {
                assert_eq!(cfg.active_mods[p.insert_index], p.package_id);
            }
        } else {
            let _ = cfg.remove_package(pkg);
        }
        assert!(cfg.contains("ludeon.rimworld"));
        assert!(cfg.contains("ludeon.rimworld.biotech"));
        let canonical: HashSet<&str> = cfg
            .active_mods
            .iter()
            .map(PackageId::base_without_steam)
            .collect();
        assert_eq!(
            canonical.len(),
            cfg.active_mods.len(),
            "active_mods must never hold both foo and foo_steam simultaneously"
        );
    }
}

#[test]
fn fuzz_xml_comments_inside_tags_do_not_split_ids() {
    let mut seed: u64 = 0x9988_7766_5544_3322;
    let mut next = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        seed
    };
    let split = |s: &str, n: u64| -> String {
        let idx = 1 + (n as usize % (s.len() - 1));
        format!("{}<!-- split -->{}", &s[..idx], &s[idx..])
    };
    for _ in 0..80 {
        let xml = format!(
            "<ModsConfigData><version>{}</version><activeMods><li>{}</li><li>{}</li></activeMods><knownExpansions><li>{}</li></knownExpansions></ModsConfigData>",
            split("1.6.4400 rev1", next()),
            split("Ludeon.RimWorld", next()),
            split("Author.MyMod_Steam", next()),
            split("Ludeon.RimWorld.Biotech", next()),
        );
        let cfg = ModsConfig::parse_xml(&xml).unwrap();
        assert_eq!(cfg.version, "1.6.4400 rev1");
        assert_eq!(
            cfg.active_mods,
            vec![
                PackageId::new("ludeon.rimworld"),
                PackageId::new("author.mymod_steam"),
            ]
        );
        assert_eq!(cfg.known_expansions, vec!["ludeon.rimworld.biotech"]);
    }
}
