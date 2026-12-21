use super::*;
use super::xml_inspect::inspect_active_folders;
use crate::rimworld::local_mods::LocalModInfo;
use crate::rimworld::local_mods::{ModDependency, ModSource};
use std::fs;
use tempfile::tempdir;

fn make_mod(dir: &Path, pkg: &str, name: &str, wid: u64, deps: &[&str]) -> LocalModInfo {
    fs::create_dir_all(dir.join("About")).unwrap();
    LocalModInfo {
        package_id: crate::model::ids::PackageId::new(pkg),
        name: name.to_string(),
        author: "Author".into(),
        description: String::new(),
        supported_versions: vec!["1.6".into()],
        dependencies: deps
            .iter()
            .map(|d| ModDependency {
                package_id: crate::model::ids::PackageId::new(d),
                display_name: Some((*d).to_string()),
                steam_workshop_url: None,
            })
            .collect(),
        load_after: vec![],
        load_before: vec![],
        source: ModSource::Workshop,
        workshop_id: Some(wid),
        folder_path: dir.to_path_buf(),
        preview_image_path: None,
        disk_size: None,
        disk_time_updated: None,
    }
}

/// Throwaway mods (folders of files, all active) and one save.
struct Fixture {
    tmp: tempfile::TempDir,
    index: LocalModIndex,
    active: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("Saves")).unwrap();
        Fixture { tmp, index: LocalModIndex::default(), active: Vec::new() }
    }

    /// Adds an active mod whose folder holds `files` (relative path, content).
    fn add(&mut self, pkg: &str, wid: u64, deps: &[&str], files: &[(&str, &str)]) {
        let dir = self.tmp.path().join("mods").join(pkg);
        for (rel, content) in files {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        self.index.insert(make_mod(&dir, pkg, pkg, wid, deps));
        self.active.push(pkg.to_string());
    }

    /// Writes the save: `<modIds>` lists every active mod, `<game>` holds `game`.
    fn save(&self, game: &str) {
        let ids: String = self.active.iter().map(|p| format!("<li>{p}</li>")).collect();
        let rws = format!("<savegame><meta><modIds>{ids}</modIds></meta><game>{game}</game></savegame>");
        fs::write(self.tmp.path().join("Saves/Test.rws"), rws).unwrap();
    }

    /// Rates removing the mod `wid` alone, as a pending removal.
    fn rate(&self, wid: u64) -> Arc<SafetyReport> {
        let info = &self.index.by_workshop_id[&wid];
        let cand = RemovalCandidate {
            workshop_id: wid,
            package_id: info.package_id.clone(),
            folder_path: info.folder_path.clone(),
            is_pending_removal: true,
            workshop_description: None,
        };
        let mods_config = ModsConfig {
            version: "1.6.0".into(),
            active_mods: self.active.iter().map(crate::model::ids::PackageId::new).collect(),
            known_expansions: vec![],
        };
        let saves = self.tmp.path().join("Saves");
        let (batch, _) = analyze_removals(&[cand], &mods_config, &self.index, &saves, &SaveSelection::AutoLatest, None);
        Arc::clone(&batch.reports[&wid])
    }
}

fn defs(body: &str) -> String {
    format!("<Defs>{body}</Defs>")
}

#[test]
fn settings_and_records_are_not_entities() {
    let mut fx = Fixture::new();
    fx.add("test.dogs", 1, &[], &[("Defs/d.xml", &defs("<ThingDef><defName>Doghouse</defName></ThingDef>"))]);
    fx.save(
        "<components><li Class=\"VanillaTradingExpanded.TradingManager\"><priceModifiers><keys><li>Doghouse</li></keys></priceModifiers></li></components>
         <foodRestrictionDatabase><foodRestrictions><li><filter><allowedDefs><li>Doghouse</li></allowedDefs></filter></li></foodRestrictions></foodRestrictionDatabase>",
    );
    let report = fx.rate(1);
    assert_eq!(report.tier, SafetyTier::LikelySafe, "{report:#?}");
}

#[test]
fn things_on_a_map_are_unsafe_and_off_map_items_risky() {
    let mut fx = Fixture::new();
    let hat = defs("<ThingDef ParentName=\"ApparelBase\"><defName>Hat</defName></ThingDef>");
    fx.add("test.hats", 1, &[], &[("Defs/d.xml", &hat)]);
    fx.save("<world><worldPawns><pawnsMothballed><li><apparel><wornApparel><innerList><li><def>Hat</def></li></innerList></wornApparel></apparel></li></pawnsMothballed></worldPawns></world>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Risky);
    fx.save("<maps><li><things><thing><def>Hat</def></thing></things></li></maps>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn caravan_colonists_are_in_the_world() {
    let mut fx = Fixture::new();
    let hat = defs("<ThingDef ParentName=\"ApparelBase\"><defName>Hat</defName></ThingDef>");
    fx.add("test.hats", 1, &[], &[("Defs/d.xml", &hat)]);
    fx.save("<world><worldPawns><pawnsAlive><li><apparel><wornApparel><innerList><li><def>Hat</def></li></innerList></wornApparel></apparel></li></pawnsAlive></worldPawns></world>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn a_lost_comp_entry_degrades_a_staying_def_but_a_lost_thing_class_breaks_it() {
    // Without a real DLL to provide the classes, check the XML side alone.
    let xml = |inner: &str| defs(&format!("<ThingDef><defName>Lamp</defName>{inner}</ThingDef>"));
    let res = |inner: &str| {
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("Defs")).unwrap();
        fs::write(tmp.path().join("Defs/d.xml"), xml(inner)).unwrap();
        let folder = load_folders::LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() };
        inspect_active_folders(&[folder], &PackageSet::new())
    };
    let field = res("<thingClass>Lib.Building_Lamp</thingClass>");
    assert_eq!(field.class_fields.len(), 1);
    let entry = res("<comps><li><compClass>Lib.CompGlow</compClass></li></comps>");
    assert!(entry.class_fields.is_empty());
    assert_eq!(entry.class_items.len(), 1);
}

#[test]
fn short_hashes_resolve_ties_in_def_name_order_and_skip_zero() {
    // Two names with the same natural hash: the first in order keeps it.
    let natural = save_scan::short_hash;
    let mut names: Vec<String> = Vec::new();
    let mut by_hash: HashMap<u16, String> = HashMap::new();
    for i in 0..200_000u32 {
        let name = format!("Def{i}");
        if let Some(prev) = by_hash.insert(natural(&name), name.clone()) {
            names = vec![prev, name];
            break;
        }
    }
    assert_eq!(names.len(), 2, "found a natural-hash tie");
    let set: HashSet<String> = names.iter().cloned().collect();
    let hashes = ShortHashes::assign(&set);
    let mut sorted = names.clone();
    sorted.sort();
    let h = natural(&sorted[0]);
    assert_eq!(hashes.assigned[&sorted[0]], h);
    assert_eq!(hashes.assigned[&sorted[1]], h.wrapping_add(1).max(1));
    // A tie is ambiguous once either hash is in use, absent otherwise.
    let used = HashMap::from([(h, 5usize)]);
    assert_eq!(hashes.sighting(&sorted[1], &used), Some(GridSighting::Ambiguous));
    assert_eq!(hashes.sighting(&sorted[0], &HashMap::new()), None);
    // An untied def is certain.
    let lone = ShortHashes::assign(&HashSet::from(["Soil".to_string()]));
    let soil = HashMap::from([(natural("Soil"), 7usize)]);
    assert_eq!(lone.sighting("Soil", &soil), Some(GridSighting::Cells(7)));
}

#[test]
fn world_pawns_of_a_removed_race_are_unsafe() {
    let mut fx = Fixture::new();
    let race = defs("<ThingDef ParentName=\"AnimalThingBase\"><defName>Hamster</defName><race/></ThingDef>");
    fx.add("test.hamster", 1, &[], &[("Defs/d.xml", &race)]);
    fx.save("<world><worldPawns><pawnsMothballed><li><def>Hamster</def></li></pawnsMothballed></worldPawns></world>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn pawns_losing_a_trait_is_risky_not_unsafe() {
    let mut fx = Fixture::new();
    fx.add("test.traits", 1, &[], &[("Defs/d.xml", &defs("<TraitDef><defName>Brave</defName></TraitDef>"))]);
    fx.save("<maps><li><things><thing><story><traits><allTraits><li><def>Brave</def></li></allTraits></traits></story></thing></things></li></maps>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Risky);
}

#[test]
fn defs_a_staying_mod_also_provides_stay_loaded() {
    let mut fx = Fixture::new();
    let steel = defs("<ThingDef><defName>SteelBar</defName></ThingDef>");
    fx.add("test.overrider", 1, &[], &[("Defs/d.xml", &steel)]);
    fx.add("test.original", 2, &[], &[("Defs/d.xml", &steel)]);
    fx.save("<maps><li><things><thing><def>SteelBar</def></thing></things></li></maps>");
    let report = fx.rate(1);
    assert_eq!(report.tier, SafetyTier::Safe, "{report:#?}");
}

#[test]
fn undeclared_xml_parents_are_dependencies_unless_gated_on_the_removed_mod() {
    let mut fx = Fixture::new();
    let base = defs("<ThingDef Name=\"LampBase\" Abstract=\"True\"><category>Building</category></ThingDef>");
    fx.add("test.lamps", 1, &[], &[("Defs/d.xml", &base)]);
    // A compat def that only loads with the lamp mod is no dependency.
    let gated = defs("<ThingDef ParentName=\"LampBase\" MayRequire=\"test.lamps\"><defName>CompatLamp</defName></ThingDef>");
    fx.add("test.compat", 2, &[], &[("Defs/d.xml", &gated)]);
    fx.save("");
    assert_ne!(fx.rate(1).tier, SafetyTier::Unsafe);
    // The same def without the gate breaks once the parent is gone.
    let hard = defs("<ThingDef ParentName=\"LampBase\"><defName>MenuLamp</defName></ThingDef>");
    fx.add("test.menu", 3, &[], &[("Defs/d.xml", &hard)]);
    let report = fx.rate(1);
    assert_eq!(report.tier, SafetyTier::Unsafe, "{report:#?}");
    assert!(report.evidence.iter().any(|e| e.text.contains("test.menu")));
}

#[test]
fn floors_found_in_the_map_grid_are_unsafe() {
    use base64::Engine as _;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write as _;
    let mut fx = Fixture::new();
    let floor = defs("<TerrainDef><defName>FancyFloor</defName></TerrainDef>");
    fx.add("test.floors", 1, &[], &[("Defs/d.xml", &floor)]);
    let grid = |hashes: &[u16]| {
        let raw: Vec<u8> = hashes.iter().flat_map(|h| h.to_le_bytes()).collect();
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw).unwrap();
        base64::engine::general_purpose::STANDARD.encode(enc.finish().unwrap())
    };
    let soil = save_scan::short_hash("Soil");
    let fancy = save_scan::short_hash("FancyFloor");
    fx.save(&format!("<maps><li><terrainGrid><topGridDeflate>{}</topGridDeflate></terrainGrid></li></maps>", grid(&[soil, soil])));
    assert_ne!(fx.rate(1).tier, SafetyTier::Unsafe);
    fx.save(&format!("<maps><li><terrainGrid><topGridDeflate>{}</topGridDeflate></terrainGrid></li></maps>", grid(&[soil, fancy])));
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn rock_in_the_compressed_thing_map_counts_only_for_compressible_defs() {
    use base64::Engine as _;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write as _;
    let mut fx = Fixture::new();
    let base = defs("<ThingDef Name=\"RockBase\" Abstract=\"True\"><saveCompressible>true</saveCompressible></ThingDef>");
    fx.add("test.core", 1, &[], &[("Defs/d.xml", &base)]);
    let ore = defs(
        "<ThingDef ParentName=\"RockBase\"><defName>MineableMythril</defName></ThingDef>
         <ThingDef><defName>MythrilLamp</defName></ThingDef>",
    );
    fx.add("test.ore", 2, &[], &[("Defs/d.xml", &ore)]);
    let map = |names: &[&str]| {
        let raw: Vec<u8> = names.iter().flat_map(|n| save_scan::short_hash(n).to_le_bytes()).collect();
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw).unwrap();
        let text = base64::engine::general_purpose::STANDARD.encode(enc.finish().unwrap());
        format!("<maps><li><compressedThingMapDeflate>{text}</compressedThingMapDeflate></li></maps>")
    };
    // The lamp is never compressed, so its hash in the map is not its own.
    fx.save(&map(&["MythrilLamp"]));
    assert_ne!(fx.rate(2).tier, SafetyTier::Unsafe);
    fx.save(&map(&["MineableMythril"]));
    assert_eq!(fx.rate(2).tier, SafetyTier::Unsafe);
}

#[test]
fn ideoligion_icons_are_structural() {
    let mut fx = Fixture::new();
    fx.add("test.icons", 1, &[], &[("Defs/d.xml", &defs("<IdeoIconDef><defName>Icon_Star</defName></IdeoIconDef>"))]);
    fx.save("<world><ideoManager><ideos><li><iconDef>Icon_Star</iconDef></li></ideos></ideoManager></world>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn alien_race_def_subclasses_count_as_things() {
    let mut fx = Fixture::new();
    let race = defs("<AlienRace.ThingDef_AlienRace><defName>Elf</defName><race/></AlienRace.ThingDef_AlienRace>");
    fx.add("test.elves", 1, &[], &[("Defs/d.xml", &race)]);
    fx.save("<maps><li><things><thing><def>Elf</def></thing></things></li></maps>");
    assert_eq!(fx.rate(1).tier, SafetyTier::Unsafe);
}

#[test]
fn scores_assets_unused_content_used_content_and_dependents() {
    let tmp = tempdir().unwrap();
    let mods_root = tmp.path().join("mods");
    let saves_dir = tmp.path().join("Saves");
    fs::create_dir_all(&saves_dir).unwrap();

    // 1. Texture-only mod -> Safe
    let tex_dir = mods_root.join("tex");
    fs::create_dir_all(tex_dir.join("Textures")).unwrap();
    let tex_mod = make_mod(&tex_dir, "test.retexture", "Retexture", 1, &[]);

    // 2. Content mod NOT used in save -> Likely Safe
    let unused_dir = mods_root.join("unused");
    fs::create_dir_all(unused_dir.join("Defs")).unwrap();
    fs::write(
        unused_dir.join("Defs/guns.xml"),
        "<Defs><ThingDef><defName>UnusedPlasmaRifle</defName></ThingDef></Defs>",
    )
    .unwrap();
    let unused_mod = make_mod(&unused_dir, "test.unused", "Unused Guns", 2, &[]);

    // 3. Content mod USED in save -> Unsafe
    let used_dir = mods_root.join("used");
    fs::create_dir_all(used_dir.join("Defs")).unwrap();
    fs::write(
        used_dir.join("Defs/skunk.xml"),
        "<Defs><ThingDef ParentName=\"AnimalThingBase\"><defName>Skunk</defName><race/></ThingDef></Defs>",
    )
    .unwrap();
    let used_mod = make_mod(&used_dir, "test.skunk", "Skunks", 3, &[]);

    // 4. Mod required by a staying active mod -> Unsafe
    let lib_dir = mods_root.join("lib");
    fs::create_dir_all(lib_dir.join("Textures")).unwrap();
    let lib_mod = make_mod(&lib_dir, "test.lib", "Core Lib", 4, &[]);

    let staying_dir = mods_root.join("staying");
    let staying_mod = make_mod(&staying_dir, "test.staying", "Staying Mod", 5, &["test.lib"]);

    // Write a mock .rws save containing all 4 candidates, with Meat_Skunk inside <game>
    fs::write(
        saves_dir.join("Colony.rws"),
        r#"<savegame>
            <meta><modIds>
                <li>test.retexture</li>
                <li>test.unused</li>
                <li>test.skunk</li>
                <li>test.lib</li>
                <li>test.staying</li>
            </modIds></meta>
            <game>
                <things><thing><def>Meat_Skunk</def></thing></things>
            </game>
        </savegame>"#,
    )
    .unwrap();

    let mods_config = ModsConfig {
        version: "1.6.0".into(),
        active_mods: vec![
            "test.retexture".into(),
            "test.unused".into(),
            "test.skunk".into(),
            "test.lib".into(),
            "test.staying".into(),
        ],
        known_expansions: vec![],
    };
    let mut index = LocalModIndex::default();
    for m in [tex_mod, unused_mod, used_mod, lib_mod, staying_mod] {
        index.insert(m);
    }

    let candidates: Vec<RemovalCandidate> = [1u64, 2, 3, 4]
        .into_iter()
        .map(|wid| {
            let l = index.by_workshop_id.get(&wid).unwrap();
            RemovalCandidate {
                workshop_id: wid,
                package_id: l.package_id.clone(),
                folder_path: l.folder_path.clone(),
                is_pending_removal: true,
                workshop_description: None,
            }
        })
        .collect();

    let (batch, _) = analyze_removals(
        &candidates,
        &mods_config,
        &index,
        &saves_dir,
        &SaveSelection::AutoLatest,
        None,
    );

    assert_eq!(batch.scanned_save.as_deref(), Some("Colony.rws"));
    assert_eq!(batch.reports[&1].tier, SafetyTier::Safe);
    assert_eq!(batch.reports[&2].tier, SafetyTier::LikelySafe);
    assert_eq!(batch.reports[&3].tier, SafetyTier::Unsafe);
    assert_eq!(batch.reports[&4].tier, SafetyTier::Unsafe);

    // Static-only mode treats persistent Defs without a save check as Risky.
    let (static_batch, _) = analyze_removals(
        &candidates,
        &mods_config,
        &index,
        &saves_dir,
        &SaveSelection::StaticOnly,
        None,
    );
    assert_eq!(static_batch.scanned_save, None);
    assert_eq!(static_batch.reports[&1].tier, SafetyTier::Safe);
    assert_eq!(static_batch.reports[&2].tier, SafetyTier::Risky);
    assert_eq!(static_batch.reports[&4].tier, SafetyTier::Unsafe);
}

#[test]
fn not_in_save_and_author_warning_floor_work_as_expected() {
    let tmp = tempdir().unwrap();
    let mods_root = tmp.path().join("mods");
    let saves_dir = tmp.path().join("Saves");
    fs::create_dir_all(&saves_dir).unwrap();

    let mod_a_dir = mods_root.join("a");
    fs::create_dir_all(mod_a_dir.join("Textures")).unwrap();
    let mod_a = make_mod(&mod_a_dir, "test.author_warn", "Warned Mod", 10, &[]);

    let mod_b_dir = mods_root.join("b");
    fs::create_dir_all(mod_b_dir.join("Defs")).unwrap();
    fs::write(
        mod_b_dir.join("Defs/x.xml"),
        "<Defs><ThingDef><defName>HeavyItem</defName></ThingDef></Defs>",
    )
    .unwrap();
    let mod_b = make_mod(&mod_b_dir, "test.not_in_save", "Not In Save", 11, &[]);

    // Save includes test.author_warn, but NOT test.not_in_save.
    fs::write(
        saves_dir.join("Save.rws"),
        "<savegame><meta><modIds><li>test.author_warn</li></modIds></meta><game></game></savegame>",
    )
    .unwrap();

    let mods_config = ModsConfig {
        version: "1.6.0".into(),
        active_mods: vec!["test.author_warn".into(), "test.not_in_save".into()],
        known_expansions: vec![],
    };
    let mut index = LocalModIndex::default();
    index.insert(mod_a);
    index.insert(mod_b);

    let candidates = vec![
        RemovalCandidate {
            workshop_id: 10,
            package_id: "test.author_warn".into(),
            folder_path: mod_a_dir,
            is_pending_removal: true,
            workshop_description: Some("Safe to add, NOT safe to remove mid-save.".into()),
        },
        RemovalCandidate {
            workshop_id: 11,
            package_id: "test.not_in_save".into(),
            folder_path: mod_b_dir,
            is_pending_removal: true,
            workshop_description: Some("NOT safe to remove.".into()),
        },
    ];

    let (batch, _) = analyze_removals(
        &candidates,
        &mods_config,
        &index,
        &saves_dir,
        &SaveSelection::AutoLatest,
        None,
    );
    // Mod 10 is in the save and has explicit author warning -> Risky floor.
    assert_eq!(batch.reports[&10].tier, SafetyTier::Risky);
    // Mod 11 is NOT in the save at all -> Safe for this save!
    assert_eq!(batch.reports[&11].tier, SafetyTier::Safe);
}

/// Rates every active mod as if it alone were removed (`is_pending_removal:
/// false`, so every other mod counts as staying) and writes one block per
/// mod to `PU_AUDIT_OUT`, for auditing ratings by hand.
#[test]
#[ignore = "Manual audit: PU_AUDIT_OUT=<file> cargo test --release audit_all_active -- --ignored"]
fn audit_all_active_mods() {
    use std::fmt::Write as _;
    let cfg = crate::platform::paths::Config::default();
    let paths = cfg.resolve_paths();
    let mods_cfg = ModsConfig::load(&paths.mods_config_path).unwrap();
    let target_ver = mods_cfg.major_minor();
    let index = LocalModIndex::scan_for_version(&paths, target_ver.as_deref());
    let candidates: Vec<RemovalCandidate> = mods_cfg
        .active_mods
        .iter()
        .filter_map(|p| index.by_package_id.get(p))
        .filter(|l| l.workshop_id.is_some())
        .map(|l| RemovalCandidate {
            workshop_id: l.workshop_id.unwrap(),
            package_id: l.package_id.clone(),
            folder_path: l.folder_path.clone(),
            is_pending_removal: false,
            workshop_description: None,
        })
        .collect();
    let t0 = std::time::Instant::now();
    let (batch, _) = analyze_removals(
        &candidates,
        &mods_cfg,
        &index,
        &paths.saves_dir,
        &SaveSelection::AutoLatest,
        None,
    );
    let mut out = String::new();
    let _ = writeln!(out, "# {} mods vs {:?} in {:.1?}", candidates.len(), batch.scanned_save, t0.elapsed());
    for c in &candidates {
        let rep = &batch.reports[&c.workshop_id];
        let _ = writeln!(out, "== {} | {} | {} | {}", rep.tier.label(), c.workshop_id, index.by_workshop_id[&c.workshop_id].name, rep.why);
        for ev in &rep.evidence {
            let _ = writeln!(out, "    [{:?}] {}", ev.tone, ev.text);
        }
    }
    fs::write(std::env::var("PU_AUDIT_OUT").unwrap(), out).unwrap();
}
