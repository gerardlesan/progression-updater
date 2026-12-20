//! Layer 2 (XML): Inspects a mod's active `Defs/` and `Patches/` folders.
//!
//! - Classifies concrete XML Defs (skipping `Abstract="True"`) into risk tiers,
//!   honoring `<isSaveable>false</isSaveable>` and `<category>Mote</category>`.
//! - Derives RimWorld's auto-generated implicit `ThingDef` names (`Meat_*`,
//!   `Leather_*`, `Corpse_*`, `Blueprint_*`, `Frame_*`) so Layer 3 save scanning
//!   finds colony items produced from modded animals and buildings.
//! - Classifies XML `Patches/` into harmless cosmetic/scalar patches vs
//!   structural injections (`<comps>`, `<thingClass>`, `<genes>`, etc.).

use super::load_folders::{Gate, LoadFolder, any_of_gate, find_child_ci};
use super::save_scan::Grid;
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
    /// Something a pawn has (hediffs, traits, genes, abilities, backstories): a missing
    /// one is dropped from the pawn with a load error, the pawn itself loads.
    Attribute,
    /// Things that exist: items, buildings, plants, pawns and their kinds, vehicles.
    Persistent,
    /// World, map, ideology, xenotype, or anatomy structures (factions, biomes, terrains, bodies, xenotypes, memes).
    Structural,
}

#[derive(Debug, Clone)]
pub struct FoundDef {
    pub def_type: String,
    pub def_name: String,
    pub risk: DefRisk,
    /// A pawn race (`ThingDef` with `<race>`) or a `PawnKindDef`: a pawn of it
    /// cannot load at all without it, wherever the pawn lives.
    pub is_race: bool,
    /// The compressed map/world grids instances of it live in, by its family
    /// (and `deepCommonality`): there they never appear in a save as text.
    /// Rock and ore (`saveCompressible`) depend on inheritance across mods
    /// and are worked out with the index.
    pub grids: Vec<Grid>,
    /// `ParentName`, empty when it has none.
    pub parent_name: String,
    /// Its own `<saveCompressible>`, if set.
    pub save_compressible: Option<bool>,
    pub gates: Vec<Gate>,
}

/// A def RimWorld derives from another (`Meat_*`, `Corpse_*`, `Blueprint_*`, …).
#[derive(Debug, Clone)]
pub struct ImplicitDef {
    pub def_name: String,
    pub risk: DefRisk,
    pub gates: Vec<Gate>,
}

/// A def other defs can inherit from (`Name="..."`).
#[derive(Debug, Clone)]
pub struct NamedDef {
    pub name: String,
    pub parent_name: String,
    pub save_compressible: Option<bool>,
}

/// A value found in a mod's content, with the conditions it loads under.
#[derive(Debug, Clone)]
pub struct Gated<T> {
    pub value: T,
    pub gates: Vec<Gate>,
}

#[derive(Debug, Clone, Default)]
pub struct XmlInspection {
    pub defs: Vec<FoundDef>,
    pub implicit_defs: Vec<ImplicitDef>,
    /// `Name="..."` of every loaded def element: parents other defs can inherit from.
    pub parent_names: Vec<Gated<String>>,
    /// `ParentName="..."` values this mod's loaded defs inherit from.
    pub parent_refs: Vec<Gated<String>>,
    /// Named defs (abstract or not) with what children inherit from them that
    /// the safety check needs: their own parent and `<saveCompressible>`.
    pub named_defs: Vec<NamedDef>,
    /// C# types this mod's defs are built from: a def's own element type or
    /// `Class`, and its direct `<thingClass>`, `<workerClass>`, … fields.
    /// Spelled as saves spell them (`scribe_class_name`).
    pub class_fields: Vec<Gated<String>>,
    /// C# types of entries nested inside defs (`<li Class="…">` comps, mod
    /// extensions, a comp's `<compClass>`): a missing one drops that entry,
    /// not the def.
    pub class_items: Vec<Gated<String>>,
    pub scalar_patch_ops: usize,
    pub vanilla_comp_patch_ops: usize,
    pub custom_structural_patch_ops: usize,
    pub structural_patch_notes: Vec<String>,
    /// Patch operations on `BodyDef`s. Saves locate body parts by index, so
    /// parts inserted into an existing body shift every later index.
    pub body_patch_ops: usize,
    /// True if any asset folder (`Textures`, `Sounds`, `Languages`, `Shaders`) exists.
    pub has_assets: bool,
    /// Active `.dll` files under `Assemblies/`.
    pub dlls: Vec<Gated<PathBuf>>,
}

impl XmlInspection {
    pub fn has_any_code_or_xml(&self) -> bool {
        !self.dlls.is_empty()
            || !self.defs.is_empty()
            || self.scalar_patch_ops > 0
            || self.vanilla_comp_patch_ops > 0
            || self.custom_structural_patch_ops > 0
    }
}

/// Scans all active load folders of a mod for `Assemblies/`, `Defs/`, `Patches/`,
/// and asset directories. `active_packages` (lowercased) decides which
/// `MayRequire`-gated defs and list entries RimWorld would load.
pub fn inspect_active_folders(folders: &[LoadFolder], active_packages: &HashSet<String>) -> XmlInspection {
    let mut out = XmlInspection::default();
    let mut seen_defs: HashSet<(String, String)> = HashSet::new();
    let mut seen_implicit: HashSet<String> = HashSet::new();
    let mut seen_dlls: HashSet<PathBuf> = HashSet::new();

    for folder in folders {
        let dir = &folder.path;
        for asset_dir in ["textures", "sounds", "languages", "shaders"] {
            if let Some(p) = find_child_ci(dir, asset_dir)
                && p.is_dir()
            {
                out.has_assets = true;
            }
        }

        if let Some(asm_dir) = find_child_ci(dir, "assemblies")
            && asm_dir.is_dir()
        {
            collect_files_by_ext(&asm_dir, "dll", &mut |p| {
                if seen_dlls.insert(p.clone()) {
                    out.dlls.push(Gated { value: p, gates: folder.gates.clone() });
                }
            });
        }

        if let Some(defs_dir) = find_child_ci(dir, "defs")
            && defs_dir.is_dir()
        {
            let mut file = DefsFile {
                active: active_packages,
                folder_gates: &folder.gates,
                out: &mut out,
                seen_defs: &mut seen_defs,
                seen_implicit: &mut seen_implicit,
            };
            collect_files_by_ext(&defs_dir, "xml", &mut |p| {
                if let Ok(raw) = fs::read_to_string(&p) {
                    file.parse(&raw);
                }
            });
        }

        if let Some(patches_dir) = find_child_ci(dir, "patches")
            && patches_dir.is_dir()
        {
            collect_files_by_ext(&patches_dir, "xml", &mut |p| {
                if let Ok(raw) = fs::read_to_string(&p) {
                    parse_patches_xml(&raw, active_packages, &mut out);
                }
            });
        }
    }

    out.dlls.sort_by(|a, b| a.value.cmp(&b.value));
    out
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
    /// Has `<deepCommonality>` or `<deepCountPerCell>`: a deep-drill resource.
    is_deep_resource: bool,
    save_compressible: Option<bool>,
    /// `Name="..."`, if other defs can inherit from it.
    name: Option<String>,
    gates: Vec<Gate>,
}

/// The conditions an element's `MayRequire` (every listed mod) and
/// `MayRequireAnyOf` (any listed mod) put on it, or `None` when RimWorld
/// would skip it.
fn may_require_gates(e: &quick_xml::events::BytesStart<'_>, active: &HashSet<String>) -> Option<Vec<Gate>> {
    let mut gates = Vec::new();
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let every = match key.as_str() {
            "mayrequire" => true,
            "mayrequireanyof" => false,
            _ => continue,
        };
        let listed: Vec<String> = String::from_utf8_lossy(&attr.value)
            .to_ascii_lowercase()
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if every {
            for p in &listed {
                gates.push(any_of_gate(std::slice::from_ref(p), active)?);
            }
        } else if !listed.is_empty() {
            gates.push(any_of_gate(&listed, active)?);
        }
    }
    Some(gates)
}

/// A C# type named in XML, spelled the way saves and assemblies spell it.
fn class_ref(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains(char::is_whitespace) {
        return None;
    }
    Some(match raw.rsplit_once('.') {
        Some((ns, name)) => super::dotnet::scribe_class_name(ns, name),
        None => raw.to_string(),
    })
}

/// Prefixes of the `ThingDef`s RimWorld derives: from pawns (first three)
/// and from buildings (the rest).
const IMPLICIT_PREFIXES: [&str; 6] = ["Meat_", "Leather_", "Corpse_", "Blueprint_", "Frame_", "Blueprint_Install_"];

/// Parses the `Defs/` files of one load folder into an [`XmlInspection`].
struct DefsFile<'a> {
    active: &'a HashSet<String>,
    folder_gates: &'a [Gate],
    out: &'a mut XmlInspection,
    seen_defs: &'a mut HashSet<(String, String)>,
    seen_implicit: &'a mut HashSet<String>,
}

impl DefsFile<'_> {
    fn parse(&mut self, raw: &str) {
        let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        let mut reader = Reader::from_str(content);
        reader.config_mut().trim_text(true);
        reader.config_mut().check_end_names = false;

        // Depth of the open element: root = 1, defs = 2, def fields = 3.
        let mut depth = 0usize;
        // While set, everything at or below this depth is skipped (`MayRequire` unmet).
        let mut skipped_from: Option<usize> = None;
        // `MayRequire` conditions of open elements, by depth.
        let mut gate_stack: Vec<(usize, Vec<Gate>)> = Vec::new();
        let mut in_defs_root = false;
        let mut cur: Option<ActiveDefBuilder> = None;
        // Lowercased name of the innermost open element inside a def.
        let mut cur_tag = String::new();
        let mut buf = Vec::new();

        loop {
            buf.clear();
            let event = reader.read_event_into(&mut buf);
            let (start, empty) = match &event {
                Ok(Event::Start(e)) => (Some(e.clone()), false),
                Ok(Event::Empty(e)) => (Some(e.clone()), true),
                _ => (None, false),
            };
            if let Some(e) = start {
                let elem_depth = depth + 1;
                if !empty {
                    depth += 1;
                }
                if skipped_from.is_some() {
                    continue;
                }
                let own_gates = if elem_depth >= 2 { may_require_gates(&e, self.active) } else { Some(Vec::new()) };
                let Some(own_gates) = own_gates else {
                    if !empty {
                        skipped_from = Some(elem_depth);
                    }
                    continue;
                };
                if !own_gates.is_empty() && !empty {
                    gate_stack.push((elem_depth, own_gates.clone()));
                }
                let gates: Vec<Gate> = self
                    .folder_gates
                    .iter()
                    .chain(gate_stack.iter().flat_map(|(_, g)| g))
                    .chain(if empty { own_gates.iter() } else { [].iter() })
                    .cloned()
                    .collect();
                let gated = |value: String| Gated { value, gates: gates.clone() };

                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let lower = tag.to_ascii_lowercase();
                if elem_depth == 1 {
                    in_defs_root = lower == "defs";
                    continue;
                }
                if !in_defs_root {
                    continue;
                }
                if elem_depth == 2 {
                    let mut b = ActiveDefBuilder {
                        def_type: tag,
                        parent_name: String::new(),
                        is_abstract: false,
                        def_name: String::new(),
                        category: String::new(),
                        thing_class: String::new(),
                        is_saveable: None,
                        has_race: false,
                        has_designation_category: false,
                        is_deep_resource: false,
                        save_compressible: None,
                        name: None,
                        gates: gates.clone(),
                    };
                    // A namespaced element type is a mod's `Def` subclass.
                    if b.def_type.contains('.') {
                        self.out.class_fields.extend(class_ref(&b.def_type).map(gated));
                    }
                    for attr in e.attributes().flatten() {
                        let k = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
                        let v = String::from_utf8_lossy(&attr.value).into_owned();
                        match k.as_str() {
                            "abstract" => b.is_abstract = v.eq_ignore_ascii_case("true"),
                            "parentname" => b.parent_name = v,
                            "name" => {
                                b.name = Some(v.clone());
                                self.out.parent_names.push(gated(v));
                            }
                            "class" => self.out.class_fields.extend(class_ref(&v).map(gated)),
                            _ => {}
                        }
                    }
                    if !b.parent_name.is_empty() {
                        self.out.parent_refs.push(gated(b.parent_name.clone()));
                    }
                    if empty {
                        self.finalize_def(b);
                    } else {
                        cur = Some(b);
                    }
                    continue;
                }
                let Some(b) = cur.as_mut() else {
                    continue;
                };
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref().eq_ignore_ascii_case(b"class") {
                        let value = String::from_utf8_lossy(&attr.value);
                        self.out.class_items.extend(class_ref(&value).map(gated));
                    }
                }
                if elem_depth == 3 {
                    match lower.as_str() {
                        "race" => b.has_race = true,
                        "designationcategory" => b.has_designation_category = true,
                        "deepcommonality" | "deepcountpercell" => b.is_deep_resource = true,
                        _ => {}
                    }
                }
                cur_tag = if empty { String::new() } else { lower };
                continue;
            }
            match event {
                Ok(Event::Text(e)) if skipped_from.is_none() => {
                    if let Some(b) = cur.as_mut() {
                        let text = match e.unescape() {
                            Ok(t) => t.into_owned(),
                            Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                        };
                        let text = text.trim();
                        if depth == 3 {
                            match cur_tag.as_str() {
                                "defname" if b.def_name.is_empty() => b.def_name = text.to_string(),
                                "category" if b.category.is_empty() => b.category = text.to_string(),
                                "thingclass" if b.thing_class.is_empty() => b.thing_class = text.to_string(),
                                "issaveable" if text.eq_ignore_ascii_case("false") => b.is_saveable = Some(false),
                                "issaveable" if text.eq_ignore_ascii_case("true") => b.is_saveable = Some(true),
                                "savecompressible" => b.save_compressible = Some(text.eq_ignore_ascii_case("true")),
                                _ => {}
                            }
                        }
                        // `<thingClass>`, `<workerClass>`, `<hediffClass>`, … build the
                        // def itself; deeper ones (a comp's `<compClass>`) an entry.
                        if cur_tag.ends_with("class") {
                            let gates: Vec<Gate> = self
                                .folder_gates
                                .iter()
                                .chain(gate_stack.iter().flat_map(|(_, g)| g))
                                .cloned()
                                .collect();
                            let found = class_ref(text).map(|value| Gated { value, gates });
                            if depth == 3 {
                                self.out.class_fields.extend(found);
                            } else {
                                self.out.class_items.extend(found);
                            }
                        }
                    }
                }
                Ok(Event::End(_)) => {
                    if skipped_from == Some(depth) {
                        skipped_from = None;
                    } else if skipped_from.is_none() && depth == 2 && let Some(b) = cur.take() {
                        self.finalize_def(b);
                    }
                    if gate_stack.last().is_some_and(|(d, _)| *d == depth) {
                        gate_stack.pop();
                    }
                    cur_tag.clear();
                    depth = depth.saturating_sub(1);
                }
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
        }
    }

    fn finalize_def(&mut self, b: ActiveDefBuilder) {
        if let Some(name) = &b.name {
            self.out.named_defs.push(NamedDef {
                name: name.clone(),
                parent_name: b.parent_name.clone(),
                save_compressible: b.save_compressible,
            });
        }
        if b.is_abstract || b.def_name.is_empty() {
            return;
        }
        let risk = classify_def(&b);
        if !self.seen_defs.insert((b.def_type.clone(), b.def_name.clone())) {
            // Seen in another folder or file: an ungated copy means it always loads.
            if b.gates.is_empty() {
                let copies = self.out.defs.iter_mut().filter(|d| d.def_type == b.def_type && d.def_name == b.def_name);
                let derived = self
                    .out
                    .implicit_defs
                    .iter_mut()
                    .filter(|d| IMPLICIT_PREFIXES.iter().any(|p| d.def_name.strip_prefix(p) == Some(b.def_name.as_str())));
                copies.for_each(|d| d.gates.clear());
                derived.for_each(|d| d.gates.clear());
            }
            return;
        }
        let family = def_family(&b.def_type);
        // RimWorld derives meat, leather and corpses from pawns, and blueprints
        // and frames from buildings.
        if family.eq_ignore_ascii_case("ThingDef") && risk >= DefRisk::Persistent {
            let parent_lower = b.parent_name.to_ascii_lowercase();
            let is_animal_or_pawn = b.has_race
                || ["animal", "pawn", "insect", "mech"].iter().any(|k| parent_lower.contains(k));
            let is_building = b.has_designation_category
                || b.category.eq_ignore_ascii_case("Building")
                || parent_lower.contains("building");
            let mut prefixes: Vec<&str> = Vec::new();
            if is_animal_or_pawn {
                prefixes.extend(&IMPLICIT_PREFIXES[..3]);
            }
            if is_building {
                prefixes.extend(&IMPLICIT_PREFIXES[3..]);
            }
            for prefix in prefixes {
                let derived = format!("{prefix}{}", b.def_name);
                if self.seen_implicit.insert(derived.clone()) {
                    self.out.implicit_defs.push(ImplicitDef {
                        def_name: derived,
                        risk: DefRisk::Persistent,
                        gates: b.gates.clone(),
                    });
                }
            }
        }
        let is_race = family.eq_ignore_ascii_case("PawnKindDef")
            || (family.eq_ignore_ascii_case("ThingDef") && b.has_race);
        let grids = match family {
            "TerrainDef" => vec![Grid::Terrain],
            "BiomeDef" => vec![Grid::Biome],
            "TileMutatorDef" => vec![Grid::TileMutator],
            "RoadDef" => vec![Grid::Road],
            "RiverDef" => vec![Grid::River],
            "RoofDef" => vec![Grid::Roof],
            "ThingDef" if b.is_deep_resource => vec![Grid::DeepResource],
            _ => Vec::new(),
        };
        self.out.defs.push(FoundDef {
            def_type: b.def_type,
            def_name: b.def_name,
            risk,
            is_race,
            grids,
            parent_name: b.parent_name,
            save_compressible: b.save_compressible,
            gates: b.gates,
        });
    }
}

/// How defs are keyed across mods: defs of different families may share a
/// name without overriding each other (an implant's `ThingDef` and `HediffDef`).
pub fn def_key(family: &str, def_name: &str) -> String {
    format!("{family}:{def_name}")
}

/// The vanilla def family a def element belongs to: the namespace dropped and
/// a subclass suffix cut (`AlienRace.ThingDef_AlienRace` -> `ThingDef`), since
/// mods name `Def` subclasses after their base.
pub fn def_family(def_type: &str) -> &str {
    let short = def_type.rsplit('.').next().unwrap_or(def_type);
    short.split('_').next().unwrap_or(short)
}

fn classify_def(b: &ActiveDefBuilder) -> DefRisk {
    let short = def_family(&b.def_type);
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
        | "XenotypeDef"
        | "MemeDef"
        | "PreceptDef"
        | "RitualPatternDef"
        | "StorytellerDef"
        | "CultureDef"
        | "PlanetLayerDef"
        | "MapGeneratorDef"
        | "WorldGenStepDef"
        | "RoadDef"
        | "RiverDef"
        // An ideoligion's icon and its precepts' weapon classes.
        | "IdeoIconDef"
        | "WeaponClassDef" => DefRisk::Structural,

        // Things a pawn has
        "HediffDef" | "TraitDef" | "BackstoryDef" | "AbilityDef" | "GeneDef" => DefRisk::Attribute,

        // Persistent colony / pawn / world entities
        "RoofDef"
        | "PawnKindDef"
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
        | "TaleDef"
        | "ColorDef"
        | "FeatureDef"
        | "IncidentDef"
        | "HistoryAutoRecorderDef"
        | "HistoryAutoRecorderGroupDef" => DefRisk::Transient,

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
        | "TraderKindDef"
        | "TipSetDef"
        | "ConceptDef"
        | "InstructionDef"
        | "ShaderTypeDef"
        | "SubcameraDef"
        | "ScatterableDef"
        | "SpecialThingFilterDef"
        | "ThingCategoryDef"
        | "StuffCategoryDef"
        | "JoyGiverDef"
        | "JoyKindDef"
        | "DutyDef"
        | "SkillDef"
        | "RecordDef"
        | "PawnRelationDef"
        | "DamageDef"
        | "ImpactSoundTypeDef"
        | "ToolCapacityDef"
        | "ManeuverDef"
        | "RoomRoleDef"
        | "RoomStatDef"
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

        // A mod's own def type: nothing says it never reaches a save, so it is
        // searched like any other and its hits are reported, never rated.
        _ => DefRisk::Transient,
    }
}

/// One open element of a patch file. An element with an `<xpath>` child is a
/// patch operation; it is classified when it closes, once its whole value has
/// been read (the value may hold `<li Class="CompProperties_…"/>` entries or
/// `<thingClass>` overrides).
#[derive(Default)]
struct PatchFrame {
    xpath: Option<String>,
    comp_classes: Vec<String>,
    custom_type_fields: Vec<String>,
    /// The value carries a `<parts>` list (new body parts).
    adds_parts: bool,
}

/// Whether an xpath addresses a body's `parts` list or an entry of it, where
/// adding or removing changes the index of every later part.
fn targets_part_list(xpath_lower: &str) -> bool {
    let mut steps = xpath_lower.trim().rsplit('/');
    match (steps.next(), steps.next()) {
        (Some("parts"), _) => true,
        (Some(last), Some("parts")) => last.starts_with("li"),
        _ => false,
    }
}

/// Classifies a patch file's operations (see [`PatchFrame`]). A staying mod's
/// patches are never read as dependencies: they are conditional on content
/// (`PatchOperationFindMod` by mod name, `PatchOperationConditional` by
/// xpath), and one aimed at a removed mod just stops applying.
fn parse_patches_xml(raw: &str, active: &HashSet<String>, out: &mut XmlInspection) {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut frames: Vec<PatchFrame> = Vec::new();
    // Lowercased names of the open elements, innermost last.
    let mut tags: Vec<String> = Vec::new();
    // While set, everything at or below this element depth is skipped (`MayRequire` unmet).
    let mut skipped_from: Option<usize> = None;
    let mut buf = Vec::new();

    // A comp a patch operation adds (`<li Class="CompProperties_…">`).
    let note_class = |e: &quick_xml::events::BytesStart<'_>, frame: Option<&mut PatchFrame>| {
        for attr in e.attributes().flatten() {
            if attr.key.as_ref().eq_ignore_ascii_case(b"class") {
                let v = String::from_utf8_lossy(&attr.value).into_owned();
                if v.contains("CompProperties")
                    && let Some(frame) = frame
                {
                    frame.comp_classes.push(v);
                    return;
                }
            }
        }
    };

    loop {
        buf.clear();
        let event = reader.read_event_into(&mut buf);
        let (start, empty) = match &event {
            Ok(Event::Start(e)) => (Some(e.clone()), false),
            Ok(Event::Empty(e)) => (Some(e.clone()), true),
            _ => (None, false),
        };
        if let Some(e) = start {
            let depth = tags.len() + 1;
            if skipped_from.is_none() && may_require_gates(&e, active).is_none() && !empty {
                skipped_from = Some(depth);
            }
            if skipped_from.is_none() {
                note_class(&e, frames.last_mut());
            }
            if empty {
                continue;
            }
            let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
            if tag == "parts"
                && skipped_from.is_none()
                && let Some(frame) = frames.last_mut()
            {
                frame.adds_parts = true;
            }
            tags.push(tag);
            frames.push(PatchFrame::default());
            continue;
        }
        match event {
            Ok(Event::Text(e)) if skipped_from.is_none() => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                let text = text.trim();
                let tag = tags.last().map(String::as_str).unwrap_or("");
                // The text's own element is the innermost frame; the operation
                // an `<xpath>` describes is the frame around it.
                let n = frames.len();
                if tag == "xpath" && n >= 2 {
                    frames[n - 2].xpath.get_or_insert_with(String::new).push_str(text);
                } else if tag.ends_with("class") && n >= 1 {
                    if tag == "compclass" {
                        frames[n - 1].comp_classes.push(text.to_string());
                    } else if is_custom_comp_class(text) {
                        frames[n - 1].custom_type_fields.push(format!("{tag} {text}"));
                    }
                }
            }
            Ok(Event::End(_)) => {
                let depth = tags.len();
                tags.pop();
                let frame = frames.pop();
                if skipped_from == Some(depth) {
                    skipped_from = None;
                    continue;
                }
                if skipped_from.is_some() {
                    continue;
                }
                if let Some(frame) = frame {
                    match frame.xpath {
                        Some(ref xpath) => classify_patch_operation(xpath, &frame, out),
                        // Not an operation: hand what it held to the enclosing one.
                        None => {
                            if let Some(parent) = frames.last_mut() {
                                parent.comp_classes.extend(frame.comp_classes);
                                parent.custom_type_fields.extend(frame.custom_type_fields);
                                parent.adds_parts |= frame.adds_parts;
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
}

fn classify_patch_operation(xpath: &str, frame: &PatchFrame, out: &mut XmlInspection) {
    let lower = xpath.to_ascii_lowercase();
    if lower.contains("bodydef") && (frame.adds_parts || targets_part_list(&lower)) {
        out.body_patch_ops += 1;
    }
    let structural_note = if let Some(custom) = frame.comp_classes.iter().find(|c| is_custom_comp_class(c)) {
        Some(format!("Patch injects custom comp ({custom})"))
    } else if !frame.comp_classes.is_empty() {
        out.vanilla_comp_patch_ops += 1;
        None
    } else if let Some(field) = frame.custom_type_fields.first() {
        Some(format!("Patch sets a custom type ({field})"))
    } else if ["/thingclass", "/hediffclass", "/worldobjectclass", "/genes", "/hediffgivers"]
        .iter()
        .any(|k| lower.contains(k))
    {
        Some(format!("Structural XML patch ({})", short_xpath(xpath)))
    } else {
        if !lower.is_empty() {
            out.scalar_patch_ops += 1;
        }
        None
    };
    if let Some(note) = structural_note {
        out.custom_structural_patch_ops += 1;
        if out.structural_patch_notes.len() < 4 {
            out.structural_patch_notes.push(note);
        }
    }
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

        let res = inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &HashSet::new());
        assert!(!res.defs.iter().any(|d| d.def_name == "ShouldBeSkipped"));
        let mote = res.defs.iter().find(|d| d.def_name == "MoteGlint").unwrap();
        assert_eq!(mote.risk, DefRisk::NeverSaved);
        let skunk = res.defs.iter().find(|d| d.def_name == "Skunk").unwrap();
        assert_eq!(skunk.risk, DefRisk::Persistent);
        let faction = res.defs.iter().find(|d| d.def_name == "SkunkTribe").unwrap();
        assert_eq!(faction.risk, DefRisk::Structural);
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Meat_Skunk"));
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Leather_Skunk"));
        assert!(res.implicit_defs.iter().any(|d| d.def_name == "Corpse_Skunk"));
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

        let res = inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &HashSet::new());
        assert_eq!(res.scalar_patch_ops, 1);
        assert_eq!(res.custom_structural_patch_ops, 0);
    }
    fn inspect_files(files: &[(&str, &str)], active: &[&str]) -> XmlInspection {
        let tmp = tempdir().unwrap();
        for (rel, content) in files {
            let path = tmp.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        let active: HashSet<String> = active.iter().map(|s| s.to_string()).collect();
        inspect_active_folders(&[LoadFolder { path: tmp.path().to_path_buf(), gates: Vec::new() }], &active)
    }

    #[test]
    fn honours_may_require_and_records_gates() {
        let res = inspect_files(
            &[(
                "Defs/d.xml",
                r#"<Defs>
                    <ThingDef MayRequire="absent.mod"><defName>Skipped</defName></ThingDef>
                    <ThingDef MayRequire="present.mod"><defName>Gated</defName>
                        <comps><li MayRequire="absent.mod" Class="Absent.CompProps"/></comps>
                    </ThingDef>
                    <ThingDef><defName>Plain</defName><thingClass>My.Building_Lamp</thingClass></ThingDef>
                </Defs>"#,
            )],
            &["present.mod"],
        );
        let names: Vec<&str> = res.defs.iter().map(|d| d.def_name.as_str()).collect();
        assert_eq!(names, ["Gated", "Plain"]);
        let gated = &res.defs[0];
        assert!(!super::super::load_folders::gates_hold(&gated.gates, |p| p == "present.mod"));
        assert!(res.defs[1].gates.is_empty());
        assert!(res.class_items.is_empty(), "the gated comp is not loaded");
        assert_eq!(res.class_fields.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(), ["My.Building_Lamp"]);
    }

    #[test]
    fn def_subclasses_belong_to_their_family() {
        assert_eq!(def_family("AlienRace.ThingDef_AlienRace"), "ThingDef");
        assert_eq!(def_family("HediffDef"), "HediffDef");
        assert_eq!(def_family("VEF.Things.ExpandableProjectileDef"), "ExpandableProjectileDef");
    }

    #[test]
    fn classifies_each_patch_operation_once_after_reading_its_value() {
        let res = inspect_files(
            &[(
                "Patches/p.xml",
                r#"<Patch>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/ThingDef[defName="Lamp"]/comps</xpath>
                        <value><li Class="MyMod.CompProperties_Glow"/></value>
                    </Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/ThingDef[defName="Lamp"]/comps</xpath>
                        <value><li Class="CompProperties_Flickable"/></value>
                    </Operation>
                    <Operation Class="PatchOperationSequence"><operations>
                        <li Class="PatchOperationReplace">
                            <xpath>Defs/ThingDef[defName="Lamp"]/label</xpath>
                            <value><label>lamp</label></value>
                        </li>
                    </operations></Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/BodyDef[defName="Human"]/corePart/parts</xpath>
                        <value><li><def>Tail</def></li></value>
                    </Operation>
                    <Operation Class="PatchOperationAdd">
                        <xpath>Defs/BodyDef[defName="Human"]/corePart/parts/li[def="Neck"]/groups</xpath>
                        <value><li>FullHead</li></value>
                    </Operation>
                </Patch>"#,
            )],
            &[],
        );
        assert_eq!(res.custom_structural_patch_ops, 1, "{:?}", res.structural_patch_notes);
        assert_eq!(res.vanilla_comp_patch_ops, 1);
        // The label replacement, plus the two body patches (scalar by content).
        assert_eq!(res.scalar_patch_ops, 3);
        // Only the patch adding a part shifts body part indices.
        assert_eq!(res.body_patch_ops, 1);
    }

    #[test]
    fn parsers_survive_random_xml() {
        let alphabet = b"<>/=\"' !?-[]ABDdefNameClassli\nDefsPatchxpathThingDefMayRequire";
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..3000 {
            let len = (next() % 200) as usize;
            let body: String = (0..len).map(|_| alphabet[(next() % alphabet.len() as u64) as usize] as char).collect();
            for raw in [format!("<Defs>{body}"), format!("<Patch><Operation>{body}"), body.clone()] {
                let mut out = XmlInspection::default();
                let mut seen_defs = HashSet::new();
                let mut seen_implicit = HashSet::new();
                DefsFile {
                    active: &HashSet::new(),
                    folder_gates: &[],
                    out: &mut out,
                    seen_defs: &mut seen_defs,
                    seen_implicit: &mut seen_implicit,
                }
                .parse(&raw);
                parse_patches_xml(&raw, &HashSet::new(), &mut out);
            }
        }
    }

}
