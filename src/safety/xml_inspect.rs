//! Layer 2 (XML): Inspects a mod's active `Defs/` and `Patches/` folders.
//!
//! - Classifies concrete XML Defs (skipping `Abstract="True"`) into risk tiers,
//!   honoring `<isSaveable>false</isSaveable>` and `<category>Mote</category>`.
//! - Derives RimWorld's auto-generated implicit `ThingDef` names (`Meat_*`,
//!   `Leather_*`, `Corpse_*`, `Blueprint_*`, `Frame_*`) so Layer 3 save scanning
//!   finds colony items produced from modded animals and buildings.
//! - Classifies XML `Patches/` into harmless cosmetic/scalar patches vs
//!   structural injections (`<comps>`, `<thingClass>`, `<genes>`, etc.).

use super::load_folders::find_child_ci;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DefRisk {
    /// Never written to `.rws` saves (UI, sounds, keybindings, motes, designators, stats).
    NeverSaved,
    /// May appear in saves transiently, auto-cleaned by RimWorld with a one-time warning
    /// (jobs, thoughts, work types, research, recipes, hair, styles).
    Transient,
    /// Persistent colony entities (items, buildings, pawns, animals, hediffs, traits, backstories).
    Persistent,
    /// World, map, ideology, xenotype, or anatomy structures (factions, biomes, terrains, bodies, genes, memes).
    Structural,
}

#[derive(Debug, Clone)]
pub struct FoundDef {
    pub def_type: String,
    pub def_name: String,
    pub risk: DefRisk,
}

#[derive(Debug, Clone, Default)]
pub struct XmlInspection {
    pub defs: Vec<FoundDef>,
    /// Auto-generated RimWorld `defName`s (`Meat_*`, `Leather_*`, `Corpse_*`, `Blueprint_*`, `Frame_*`)
    /// paired with their base `ThingDef` risk.
    pub implicit_def_names: Vec<(String, DefRisk)>,
    pub scalar_patch_ops: usize,
    pub vanilla_comp_patch_ops: usize,
    pub custom_structural_patch_ops: usize,
    pub structural_patch_notes: Vec<String>,
    /// True if any asset folder (`Textures`, `Sounds`, `Languages`, `Shaders`) exists.
    pub has_assets: bool,
    /// Active `.dll` paths discovered under `Assemblies/`.
    pub dll_paths: Vec<PathBuf>,
}

impl XmlInspection {
    pub fn has_any_code_or_xml(&self) -> bool {
        !self.dll_paths.is_empty()
            || !self.defs.is_empty()
            || self.scalar_patch_ops > 0
            || self.vanilla_comp_patch_ops > 0
            || self.custom_structural_patch_ops > 0
    }
}

/// Scans all active load folders of a mod for `Assemblies/`, `Defs/`, `Patches/`,
/// and asset directories.
pub fn inspect_active_folders(folders: &[PathBuf]) -> XmlInspection {
    let mut out = XmlInspection::default();
    let mut seen_defs: HashSet<(String, String)> = HashSet::new();
    let mut seen_implicit: HashSet<String> = HashSet::new();
    let mut seen_dlls: HashSet<PathBuf> = HashSet::new();

    for folder in folders {
        for asset_dir in ["textures", "sounds", "languages", "shaders"] {
            if let Some(p) = find_child_ci(folder, asset_dir)
                && p.is_dir()
            {
                out.has_assets = true;
            }
        }

        if let Some(asm_dir) = find_child_ci(folder, "assemblies")
            && asm_dir.is_dir()
        {
            collect_files_by_ext(&asm_dir, "dll", &mut |p| {
                if seen_dlls.insert(p.clone()) {
                    out.dll_paths.push(p);
                }
            });
        }

        if let Some(defs_dir) = find_child_ci(folder, "defs")
            && defs_dir.is_dir()
        {
            collect_files_by_ext(&defs_dir, "xml", &mut |p| {
                if let Ok(raw) = fs::read_to_string(&p) {
                    parse_defs_xml(&raw, &mut out, &mut seen_defs, &mut seen_implicit);
                }
            });
        }

        if let Some(patches_dir) = find_child_ci(folder, "patches")
            && patches_dir.is_dir()
        {
            collect_files_by_ext(&patches_dir, "xml", &mut |p| {
                if let Ok(raw) = fs::read_to_string(&p) {
                    parse_patches_xml(&raw, &mut out);
                }
            });
        }
    }

    out.dll_paths.sort();
    out
}

/// Collects active `.dll` paths from a mod's active load folders (used by Layer 1
/// to scan `AssemblyRef`s across staying mods quickly without touching XML).
pub fn collect_active_dlls(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut dlls = Vec::new();
    let mut seen = HashSet::new();
    for folder in folders {
        if let Some(asm_dir) = find_child_ci(folder, "assemblies")
            && asm_dir.is_dir()
        {
            collect_files_by_ext(&asm_dir, "dll", &mut |p| {
                if seen.insert(p.clone()) {
                    dlls.push(p);
                }
            });
        }
    }
    dlls
}

fn collect_files_by_ext(dir: &Path, ext_lower: &str, on_file: &mut impl FnMut(PathBuf)) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case(ext_lower))
            {
                on_file(path);
            }
        }
    }
}

struct ActiveDefBuilder {
    def_type: String,
    parent_name: String,
    is_abstract: bool,
    def_name: String,
    category: String,
    thing_class: String,
    is_saveable: Option<bool>,
    has_race: bool,
    has_designation_category: bool,
}

fn parse_defs_xml(
    raw: &str,
    out: &mut XmlInspection,
    seen_defs: &mut HashSet<(String, String)>,
    seen_implicit: &mut HashSet<String>,
) {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut depth = 0usize;
    let mut in_defs_root = false;
    let mut cur: Option<ActiveDefBuilder> = None;
    let mut cur_field: Option<String> = None;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                depth += 1;
                if depth == 1 {
                    in_defs_root = tag.eq_ignore_ascii_case("defs");
                } else if depth == 2 && in_defs_root {
                    let mut is_abstract = false;
                    let mut parent_name = String::new();
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref());
                        let v = String::from_utf8_lossy(&attr.value);
                        if k.eq_ignore_ascii_case("abstract") && v.eq_ignore_ascii_case("true") {
                            is_abstract = true;
                        } else if k.eq_ignore_ascii_case("parentname") {
                            parent_name = v.into_owned();
                        }
                    }
                    cur = Some(ActiveDefBuilder {
                        def_type: tag,
                        parent_name,
                        is_abstract,
                        def_name: String::new(),
                        category: String::new(),
                        thing_class: String::new(),
                        is_saveable: None,
                        has_race: false,
                        has_designation_category: false,
                    });
                } else if depth == 3
                    && let Some(ref mut b) = cur
                {
                    let lower = tag.to_ascii_lowercase();
                    if lower == "race" {
                        b.has_race = true;
                    } else if lower == "designationcategory" {
                        b.has_designation_category = true;
                    }
                    cur_field = Some(lower);
                }
            }
            Ok(Event::Empty(e)) => {
                if depth == 2
                    && let Some(ref mut b) = cur
                {
                    let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                    if tag == "race" {
                        b.has_race = true;
                    } else if tag == "designationcategory" {
                        b.has_designation_category = true;
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if depth == 3
                    && let Some(ref mut b) = cur
                    && let Some(field) = cur_field.as_deref()
                {
                    let text = match e.unescape() {
                        Ok(t) => t.into_owned(),
                        Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                    };
                    let trimmed = text.trim();
                    match field {
                        "defname" if b.def_name.is_empty() => b.def_name = trimmed.to_string(),
                        "category" if b.category.is_empty() => b.category = trimmed.to_string(),
                        "thingclass" if b.thing_class.is_empty() => {
                            b.thing_class = trimmed.to_string()
                        }
                        "issaveable" => {
                            if trimmed.eq_ignore_ascii_case("false") {
                                b.is_saveable = Some(false);
                            } else if trimmed.eq_ignore_ascii_case("true") {
                                b.is_saveable = Some(true);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(_)) => {
                if depth == 3 {
                    cur_field = None;
                } else if depth == 2
                    && let Some(b) = cur.take()
                {
                    finalize_def(b, out, seen_defs, seen_implicit);
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn finalize_def(
    b: ActiveDefBuilder,
    out: &mut XmlInspection,
    seen_defs: &mut HashSet<(String, String)>,
    seen_implicit: &mut HashSet<String>,
) {
    if b.is_abstract || b.def_name.is_empty() {
        return;
    }
    let risk = classify_def(&b);
    if seen_defs.insert((b.def_type.clone(), b.def_name.clone())) {
        // Generate RimWorld's implicit auto-derived ThingDefs for animals/pawns and buildings.
        if b.def_type.eq_ignore_ascii_case("ThingDef") && risk >= DefRisk::Persistent {
            let parent_lower = b.parent_name.to_ascii_lowercase();
            let is_animal_or_pawn = b.has_race
                || parent_lower.contains("animal")
                || parent_lower.contains("pawn")
                || parent_lower.contains("insect")
                || parent_lower.contains("mech");
            if is_animal_or_pawn {
                for prefix in ["Meat_", "Leather_", "Corpse_"] {
                    let derived = format!("{prefix}{}", b.def_name);
                    if seen_implicit.insert(derived.clone()) {
                        out.implicit_def_names.push((derived, DefRisk::Persistent));
                    }
                }
            }
            let is_building = b.has_designation_category
                || b.category.eq_ignore_ascii_case("Building")
                || parent_lower.contains("building");
            if is_building {
                for prefix in ["Blueprint_", "Frame_", "Blueprint_Install_"] {
                    let derived = format!("{prefix}{}", b.def_name);
                    if seen_implicit.insert(derived.clone()) {
                        out.implicit_def_names.push((derived, DefRisk::Persistent));
                    }
                }
            }
        }
        out.defs.push(FoundDef {
            def_type: b.def_type,
            def_name: b.def_name,
            risk,
        });
    }
}

fn classify_def(b: &ActiveDefBuilder) -> DefRisk {
    let short = b.def_type.rsplit('.').next().unwrap_or(&b.def_type);
    if short.eq_ignore_ascii_case("ThingDef") {
        // Motes and explicit `<isSaveable>false</isSaveable>` ThingDefs are never written to `.rws`.
        if b.is_saveable == Some(false) {
            return DefRisk::NeverSaved;
        }
        let cat_lower = b.category.to_ascii_lowercase();
        let parent_lower = b.parent_name.to_ascii_lowercase();
        let class_lower = b.thing_class.to_ascii_lowercase();
        if cat_lower == "mote"
            || parent_lower.contains("motebase")
            || class_lower.contains("mote")
        {
            return DefRisk::NeverSaved;
        }
        return DefRisk::Persistent;
    }

    match short {
        // World / map / anatomy / ideology / gene structure
        "FactionDef"
        | "TerrainDef"
        | "BiomeDef"
        | "TileMutatorDef"
        | "WorldObjectDef"
        | "BodyDef"
        | "BodyPartDef"
        | "BodyPartGroupDef"
        | "GeneDef"
        | "XenotypeDef"
        | "MemeDef"
        | "PreceptDef"
        | "RitualPatternDef"
        | "StorytellerDef"
        | "CultureDef"
        | "PlanetLayerDef"
        | "MapGeneratorDef"
        | "WorldGenStepDef" => DefRisk::Structural,

        // Persistent colony / pawn / world entities
        "PawnKindDef"
        | "HediffDef"
        | "TraitDef"
        | "BackstoryDef"
        | "AbilityDef"
        | "QuestScriptDef"
        | "SitePartDef"
        | "VehicleDef"
        | "TransportShipDef"
        | "ScenarioDef"
        | "ScenPartDef" => DefRisk::Persistent,

        // Transient / RimWorld auto-cleans missing refs with a one-time warning
        "JobDef"
        | "ThoughtDef"
        | "DesignationDef"
        | "WorkTypeDef"
        | "ResearchProjectDef"
        | "ResearchTabDef"
        | "RecipeDef"
        | "HairDef"
        | "BeardDef"
        | "TattooDef"
        | "ThingStyleDef"
        | "StyleCategoryDef"
        | "WeatherDef"
        | "GameConditionDef"
        | "MentalStateDef"
        | "MentalBreakDef"
        | "InspirationDef"
        | "NeedDef"
        | "TaleDef" => DefRisk::Transient,

        // Never written to `.rws` saves (UI, audio, input, rules, designators, stats)
        "SoundDef"
        | "SongDef"
        | "KeyBindingDef"
        | "KeyBindingCategoryDef"
        | "MainButtonDef"
        | "DesignationCategoryDef"
        | "PawnColumnDef"
        | "PawnTableDef"
        | "StatDef"
        | "StatCategoryDef"
        | "WorkGiverDef"
        | "ThinkTreeDef"
        | "RulePackDef"
        | "FleckDef"
        | "EffecterDef"
        | "IncidentDef"
        | "TraderKindDef"
        | "TipSetDef"
        | "ConceptDef"
        | "InstructionDef"
        | "ColorDef"
        | "ShaderTypeDef"
        | "SubcameraDef"
        | "ScatterableDef"
        | "SpecialThingFilterDef"
        | "ThingCategoryDef"
        | "StuffCategoryDef"
        | "WeaponClassDef"
        | "JoyGiverDef"
        | "JoyKindDef"
        | "DutyDef"
        | "SkillDef"
        | "RecordDef"
        | "HistoryAutoRecorderDef"
        | "HistoryAutoRecorderGroupDef"
        | "PawnRelationDef"
        | "DamageDef"
        | "ImpactSoundTypeDef"
        | "ToolCapacityDef"
        | "ManeuverDef"
        | "RoomRoleDef"
        | "RoomStatDef"
        | "RoofDef"
        | "BillRepeatModeDef"
        | "BillStoreModeDef"
        | "TimeAssignmentDef"
        | "TrainableDef"
        | "InteractionDef"
        | "LogEntryDef"
        | "LetterDef"
        | "AnimationDef"
        | "UpdateFeatureDef"
        | "ReverseDesignatorDef"
        | "ThingDesignatorDef"
        | "GeneCategoryDef"
        | "StyleItemCategoryDef"
        | "GenStepDef" => DefRisk::NeverSaved,

        // Mod-defined custom Def types: UI/Designator/Setting/Audio helpers are NeverSaved;
        // others default to Transient (and Layer 3 still checks their defNames in the save).
        other => {
            let lower = other.to_ascii_lowercase();
            if lower.contains("designator")
                || lower.contains("setting")
                || lower.contains("feature")
                || lower.contains("sound")
                || lower.contains("audio")
                || lower.contains("icon")
                || lower.contains("texture")
                || lower.contains("color")
                || lower.contains("tip")
                || lower.contains("tooltip")
                || lower.contains("button")
                || lower.contains("tab")
                || lower.contains("column")
                || lower.contains("keybinding")
                || lower.contains("animation")
                || lower.contains("patch")
            {
                DefRisk::NeverSaved
            } else {
                DefRisk::Transient
            }
        }
    }
}

fn parse_patches_xml(raw: &str, out: &mut XmlInspection) {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut stack: Vec<String> = Vec::new();
    let mut in_xpath = false;
    let mut in_comp_class = false;
    let mut current_xpath = String::new();
    let mut comp_classes: Vec<String> = Vec::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "xpath" {
                    in_xpath = true;
                    current_xpath.clear();
                } else if tag == "compclass" {
                    in_comp_class = true;
                } else if tag == "li" {
                    // Check `Class="..."` on `<li>` inside `<value>` for injected CompProperties
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref());
                        if k.eq_ignore_ascii_case("class") {
                            let v = String::from_utf8_lossy(&attr.value).into_owned();
                            if v.contains("CompProperties") {
                                comp_classes.push(v);
                            }
                        }
                    }
                }
                stack.push(tag);
            }
            Ok(Event::Text(e)) => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                if in_xpath {
                    current_xpath.push_str(text.trim());
                } else if in_comp_class {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        comp_classes.push(trimmed.to_string());
                    }
                }
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "xpath" {
                    in_xpath = false;
                    classify_patch_xpath(&current_xpath, &comp_classes, out);
                    comp_classes.clear();
                } else if tag == "compclass" {
                    in_comp_class = false;
                } else if tag == "li" && !comp_classes.is_empty() && !current_xpath.is_empty() {
                    // Handle compClass appearing after xpath inside the same Operation
                    let has_custom = comp_classes.iter().any(|c| is_custom_comp_class(c));
                    if has_custom {
                        out.custom_structural_patch_ops += 1;
                        if out.structural_patch_notes.len() < 4 {
                            out.structural_patch_notes
                                .push(format!("Patch injects custom comp ({})", comp_classes[0]));
                        }
                    } else {
                        out.vanilla_comp_patch_ops += 1;
                    }
                    comp_classes.clear();
                }
                if let Some(pos) = stack.iter().rposition(|t| t == &tag) {
                    stack.truncate(pos);
                } else {
                    stack.pop();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn classify_patch_xpath(xpath: &str, comp_classes: &[String], out: &mut XmlInspection) {
    let lower = xpath.to_ascii_lowercase();
    if lower.is_empty() {
        return;
    }
    if lower.contains("/comps") || lower.ends_with("comps") {
        if comp_classes.iter().any(|c| is_custom_comp_class(c)) {
            out.custom_structural_patch_ops += 1;
            if out.structural_patch_notes.len() < 4 {
                out.structural_patch_notes
                    .push(format!("Patch modifies comps ({})", short_xpath(xpath)));
            }
        } else {
            out.vanilla_comp_patch_ops += 1;
        }
        return;
    }
    if lower.contains("/thingclass")
        || lower.contains("/hediffclass")
        || lower.contains("/worldobjectclass")
        || lower.contains("/genes")
        || lower.contains("/hediffgivers")
    {
        out.custom_structural_patch_ops += 1;
        if out.structural_patch_notes.len() < 4 {
            out.structural_patch_notes
                .push(format!("Structural XML patch ({})", short_xpath(xpath)));
        }
        return;
    }
    out.scalar_patch_ops += 1;
}

fn is_custom_comp_class(cls: &str) -> bool {
    if !cls.contains('.') {
        return false;
    }
    !cls.starts_with("RimWorld.") && !cls.starts_with("Verse.")
}

fn short_xpath(xpath: &str) -> String {
    let trimmed = xpath.trim();
    if trimmed.chars().count() <= 48 {
        trimmed.to_string()
    } else {
        let tail: String = trimmed
            .chars()
            .rev()
            .take(45)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("…{tail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn skips_abstract_and_mote_defs_and_derives_animal_products() {
        let tmp = tempdir().unwrap();
        let defs_dir = tmp.path().join("Defs");
        fs::create_dir_all(&defs_dir).unwrap();
        fs::write(
            defs_dir.join("test.xml"),
            r#"<Defs>
                <ThingDef Name="BaseModAnimal" Abstract="True">
                    <defName>ShouldBeSkipped</defName>
                </ThingDef>
                <ThingDef>
                    <defName>MoteGlint</defName>
                    <category>Mote</category>
                    <isSaveable>false</isSaveable>
                </ThingDef>
                <ThingDef ParentName="AnimalThingBase">
                    <defName>Skunk</defName>
                    <race><herdAnimal>false</herdAnimal></race>
                </ThingDef>
                <FactionDef>
                    <defName>SkunkTribe</defName>
                </FactionDef>
            </Defs>"#,
        )
        .unwrap();

        let res = inspect_active_folders(&[tmp.path().to_path_buf()]);
        assert!(!res.defs.iter().any(|d| d.def_name == "ShouldBeSkipped"));
        let mote = res.defs.iter().find(|d| d.def_name == "MoteGlint").unwrap();
        assert_eq!(mote.risk, DefRisk::NeverSaved);
        let skunk = res.defs.iter().find(|d| d.def_name == "Skunk").unwrap();
        assert_eq!(skunk.risk, DefRisk::Persistent);
        let faction = res.defs.iter().find(|d| d.def_name == "SkunkTribe").unwrap();
        assert_eq!(faction.risk, DefRisk::Structural);
        assert!(res.implicit_def_names.iter().any(|(n, _)| n == "Meat_Skunk"));
        assert!(res.implicit_def_names.iter().any(|(n, _)| n == "Leather_Skunk"));
        assert!(res.implicit_def_names.iter().any(|(n, _)| n == "Corpse_Skunk"));
    }

    #[test]
    fn classifies_scalar_vs_structural_patches() {
        let tmp = tempdir().unwrap();
        let patches_dir = tmp.path().join("Patches");
        fs::create_dir_all(&patches_dir).unwrap();
        fs::write(
            patches_dir.join("patch.xml"),
            r#"<Patch>
                <Operation Class="PatchOperationReplace">
                    <xpath>Defs/Vehicles.VehicleDef/properties/nameable</xpath>
                    <value><nameable>true</nameable></value>
                </Operation>
            </Patch>"#,
        )
        .unwrap();

        let res = inspect_active_folders(&[tmp.path().to_path_buf()]);
        assert_eq!(res.scalar_patch_ops, 1);
        assert_eq!(res.custom_structural_patch_ops, 0);
    }
}
