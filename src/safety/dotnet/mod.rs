//! Pure-Rust, zero-dependency, bounds-checked ECMA-335 PE/CLI metadata and
//! CIL bytecode scanner for RimWorld `.dll` assemblies.
//!
//! Extracts:
//! - Defined assembly name (`Assembly` table) and referenced assemblies (`AssemblyRef`)
//!   for undocumented inter-mod code dependency detection (Layer 1).
//! - Every `TypeDef`'s inheritance chain (`TypeDef` + `TypeRef`) and `InterfaceImpl`s,
//!   cleanly distinguishing `ModSettings` (config-only, never written to `.rws` saves),
//!   one-time `MapComponent`/`GameComponent`/`WorldComponent`s, and entity-level
//!   saveable types (`ThingComp`, `HediffComp`, `WorldObject`, `Gene`, `IExposable`, …).
//! - Exact CIL instruction decoding for `call` / `callvirt` tokens to detect sneaky
//!   Harmony `Verse.Scribe_*` hooks in non-`ModSettings` methods without false positives.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

mod pe_cli;
use pe_cli::{CliImage, TypeDefRow, TypeRefRow, il_calls_any_member_ref};

#[derive(Debug, Clone, Default)]
pub struct AssemblyHeaderInfo {
    /// Assembly name defined by this DLL (usually 1).
    pub defined_name: Option<String>,
    /// External assembly names referenced by `TypeDef.Extends` or `InterfaceImpl`
    /// (missing these causes `ReflectionTypeLoadException` during RimWorld boot).
    pub hard_referenced_names: Vec<String>,
    /// External assembly names referenced only in method bodies / optional compat code.
    pub soft_referenced_names: Vec<String>,
    /// Top-level types this DLL defines, spelled as saves spell them.
    pub defined_types: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeSafetyKind {
    /// `Mod`, `ModSettings` — writes only to `Config/Mod_*.xml`, never to `.rws`.
    ConfigOnly,
    /// `MapComponent`, `GameComponent`, `WorldComponent` — triggers a one-time
    /// `"Could not find class"` error on load that RimWorld drops on re-save.
    OneTimeComponent,
    /// Embedded in pawns, items, maps, worlds, quests, genes, precepts, or
    /// custom `IExposable` objects.
    EntitySaveable,
    /// Runtime/UI/Harmony/StatPart/JobDriver/Designator/PatchOperation — no save state.
    RuntimeOnly,
}

#[derive(Debug, Clone)]
pub struct ClassifiedType {
    /// Full RimWorld Scribe class name (`Namespace.Type` or `Type` when global).
    pub full_name: String,
}

#[derive(Debug, Clone, Default)]
pub struct DllInspection {
    /// File name of the inspected `.dll` (e.g. `"MyMod.dll"`), when read from disk.
    pub file_name: Option<String>,
    pub assembly_name: Option<String>,
    pub referenced_assemblies: Vec<String>,
    /// `MapComponent` / `GameComponent` / `WorldComponent` subclasses.
    pub one_time_components: Vec<ClassifiedType>,
    /// Entity-level saveable types (`ThingComp`, `HediffComp`, `Thing`, `Gene`, `IExposable`, …).
    pub entity_saveables: Vec<ClassifiedType>,
    /// `ModSettings` / `Mod` classes (tracked for transparency).
    pub config_types: usize,
    /// Non-`ModSettings`, non-component methods calling `Verse.Scribe_*` (e.g. Harmony hooks).
    pub sneaky_scribe_methods: Vec<String>,
    /// True if the assembly injects vanilla `CompProperties_*` via C# startup code
    /// (e.g. adding `CompProperties_Rottable` to vanilla `ThingDef`s).
    pub injects_vanilla_comps: bool,
    /// True if parsing failed (e.g. native DLL, corrupted, or obfuscated).
    pub unreadable: bool,
    /// Every top-level, non-compiler-generated, non-config type, named the way
    /// RimWorld writes it into a save's `Class="..."` attribute
    /// (`scribe_class_name`). A save naming one of them holds an object that
    /// cannot load once the assembly is gone, whatever its base type.
    pub scribe_types: Vec<String>,
}

/// Namespaces RimWorld drops when it writes a type into a save
/// (`GenTypes.IgnoredNamespaceNames`).
const IGNORED_SCRIBE_NAMESPACES: &[&str] = &[
    "RimWorld",
    "Verse",
    "Verse.AI",
    "Verse.Sound",
    "Verse.Grammar",
    "RimWorld.Planet",
    "RimWorld.BaseGen",
    "RimWorld.QuestGen",
    "RimWorld.SketchGen",
    "Verse.AI.Group",
];

/// The name RimWorld writes for a type in `Class="..."`: the bare name for the
/// ignored namespaces, `Namespace.Name` otherwise.
pub fn scribe_class_name(ns: &str, name: &str) -> String {
    if ns.is_empty() || IGNORED_SCRIBE_NAMESPACES.contains(&ns) {
        name.to_string()
    } else {
        format!("{ns}.{name}")
    }
}

/// Fast path for staying active mods: reads `Assembly`, `AssemblyRef`, `TypeRef`,
/// `TypeDef.Extends`, and `InterfaceImpl` without scanning CIL bytecode, cleanly
/// separating hard boot-crashing type inheritance dependencies from soft runtime
/// compat references (like `if (ModLister.HasActiveMod(...))`).
pub fn read_assembly_header(path: &Path) -> Option<AssemblyHeaderInfo> {
    let data = fs::read(path).ok()?;
    let cli = CliImage::parse(&data)?;
    let asm_refs = cli.read_assembly_refs();
    let type_defs = cli.read_type_defs();
    let defined_types: Vec<String> = type_defs
        .iter()
        .filter(|td| is_top_level_named(td))
        .map(|td| scribe_class_name(&td.namespace, &td.name))
        .collect();
    if asm_refs.is_empty() {
        return Some(AssemblyHeaderInfo {
            defined_name: cli.read_assembly_name(),
            hard_referenced_names: Vec::new(),
            soft_referenced_names: Vec::new(),
            defined_types,
        });
    }
    let type_refs = cli.read_type_refs();
    let iface_impls = cli.read_interface_impls();

    let mut hard_indices: HashSet<usize> = HashSet::new();
    let mut record_coded = |coded: u32| {
        // TypeDefOrRef tag 1 == TypeRef
        if (coded & 0x3) == 1 {
            let tr_idx = (coded >> 2) as usize;
            if tr_idx > 0
                && let Some(tr) = type_refs.get(tr_idx - 1)
                && let Some(ar_idx) = tr.assembly_ref_idx
            {
                hard_indices.insert(ar_idx);
            }
        }
    };
    for td in &type_defs {
        if td.extends_coded != 0 {
            record_coded(td.extends_coded);
        }
    }
    for ii in &iface_impls {
        if ii.interface_coded != 0 {
            record_coded(ii.interface_coded);
        }
    }

    let mut hard_referenced_names = Vec::new();
    let mut soft_referenced_names = Vec::new();
    for (idx, name) in asm_refs.into_iter().enumerate() {
        if hard_indices.contains(&(idx + 1)) {
            hard_referenced_names.push(name);
        } else {
            soft_referenced_names.push(name);
        }
    }

    Some(AssemblyHeaderInfo {
        defined_name: cli.read_assembly_name(),
        hard_referenced_names,
        soft_referenced_names,
        defined_types,
    })
}

/// Full Layer 2 static analysis of a candidate mod's `.dll` file.
pub fn inspect_dll(path: &Path) -> DllInspection {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let Ok(data) = fs::read(path) else {
        return DllInspection {
            file_name,
            unreadable: true,
            ..Default::default()
        };
    };
    let mut out = inspect_dll_bytes(&data);
    out.file_name = file_name;
    out
}

pub fn inspect_dll_bytes(data: &[u8]) -> DllInspection {
    let mut out = DllInspection::default();
    let Some(cli) = CliImage::parse(data) else {
        out.unreadable = true;
        return out;
    };

    out.assembly_name = cli.read_assembly_name();
    out.referenced_assemblies = cli.read_assembly_refs();

    let type_refs = cli.read_type_refs();
    let type_defs = cli.read_type_defs();
    let iface_impls = cli.read_interface_impls();
    let member_refs = cli.read_member_refs(&type_refs, &type_defs);
    let method_defs = cli.read_method_defs();

    // Check if any TypeRef references a vanilla `CompProperties_*` (e.g. CompProperties_Rottable)
    let has_vanilla_comp_ref = type_refs.iter().any(|tr| {
        (tr.namespace == "RimWorld" || tr.namespace == "Verse")
            && tr.name.starts_with("CompProperties_")
    });

    // Map TypeDef 1-based row index -> list of implemented interface names
    let mut impl_map: HashMap<u32, Vec<String>> = HashMap::new();
    for ii in &iface_impls {
        if let Some(name) = resolve_typedef_or_ref(ii.interface_coded, &type_defs, &type_refs) {
            impl_map.entry(ii.class_row).or_default().push(name);
        }
    }

    // Classify every TypeDef (walking internal TypeDef inheritance chains up to 16 hops)
    let mut kinds: Vec<TypeSafetyKind> = Vec::with_capacity(type_defs.len());
    for (idx, td) in type_defs.iter().enumerate() {
        let row = (idx + 1) as u32;
        if td.name == "<Module>" || td.name.starts_with('<') {
            kinds.push(TypeSafetyKind::RuntimeOnly);
            continue;
        }
        let (kind, _) =
            classify_type_def(row, &type_defs, &type_refs, &impl_map);
        kinds.push(kind);

        let full_name = scribe_class_name(&td.namespace, &td.name);
        if kind != TypeSafetyKind::ConfigOnly && is_top_level_named(td) {
            out.scribe_types.push(full_name.clone());
        }
        match kind {
            TypeSafetyKind::ConfigOnly => out.config_types += 1,
            TypeSafetyKind::OneTimeComponent => {
                out.one_time_components.push(ClassifiedType { full_name });
            }
            TypeSafetyKind::EntitySaveable => {
                out.entity_saveables.push(ClassifiedType { full_name });
            }
            TypeSafetyKind::RuntimeOnly => {}
        }
    }

    // Identify MemberRef 1-based indices that call `Verse.Scribe_*`
    let scribe_member_refs: HashSet<u32> = member_refs
        .iter()
        .enumerate()
        .filter_map(|(i, mr)| {
            let cls = mr.class_name.as_str();
            let short = cls.rsplit('.').next().unwrap_or(cls);
            if matches!(
                short,
                "Scribe_Values"
                    | "Scribe_Deep"
                    | "Scribe_Collections"
                    | "Scribe_References"
                    | "Scribe_Defs"
                    | "Scribe_TargetInfo"
                    | "Scribe_BodyParts"
                    | "Scribe_Universal"
            ) {
                Some((i + 1) as u32)
            } else {
                None
            }
        })
        .collect();

    // Scan CIL bodies of RuntimeOnly methods for sneaky Scribe_* calls (e.g. Harmony patches)
    if !scribe_member_refs.is_empty() && !method_defs.is_empty() {
        let total_methods = method_defs.len() as u32;
        let mut seen_sneaky = HashSet::new();
        for (idx, td) in type_defs.iter().enumerate() {
            let kind = kinds[idx];
            // ModSettings.ExposeData writes to Config/Mod_*.xml, never to .rws!
            // OneTimeComponents and EntitySaveables are already classified by their type.
            if kind != TypeSafetyKind::RuntimeOnly {
                continue;
            }
            if td.name == "<Module>" {
                continue;
            }
            let start = td.method_list.saturating_sub(1);
            let end = type_defs
                .get(idx + 1)
                .map(|next| next.method_list.saturating_sub(1))
                .unwrap_or(total_methods)
                .min(total_methods);
            if start >= end {
                continue;
            }
            for m_idx in start..end {
                let md = &method_defs[m_idx as usize];
                if md.rva == 0 {
                    continue;
                }
                if let Some(il) = cli.read_method_il(md.rva)
                    && il_calls_any_member_ref(il, &scribe_member_refs)
                {
                    let label = format!("{}.{}", format_full_name(&td.namespace, &td.name), md.name);
                    if seen_sneaky.insert(label.clone()) {
                        out.sneaky_scribe_methods.push(label);
                    }
                }
            }
        }
    }

    if has_vanilla_comp_ref
        && out.entity_saveables.is_empty()
        && out.one_time_components.is_empty()
    {
        // Confirm it actually touches `ThingDef.comps` (like BodypartsRot adding CompProperties_Rottable)
        let touches_comps = member_refs
            .iter()
            .any(|mr| mr.name == "comps" || mr.name == "HasComp");
        if touches_comps {
            out.injects_vanilla_comps = true;
        }
    }

    out
}

/// A type a save could name: not compiler-generated (`<Module>`, closures)
/// and not nested. Nested types (visibility 2..=7) are written `Outer+Inner`,
/// which the flat `TypeDef` table cannot spell; they are rare in saves.
fn is_top_level_named(td: &TypeDefRow) -> bool {
    !td.name.starts_with('<') && td.flags & 0x7 < 2
}

pub(super) fn format_full_name(ns: &str, name: &str) -> String {
    if ns.is_empty() {
        name.to_string()
    } else {
        format!("{ns}.{name}")
    }
}

fn classify_type_def(
    start_row: u32,
    type_defs: &[TypeDefRow],
    type_refs: &[TypeRefRow],
    impl_map: &HashMap<u32, Vec<String>>,
) -> (TypeSafetyKind, String) {
    let mut cur_row = start_row;
    let mut implements_exposable = false;

    for _ in 0..16 {
        let Some(td) = type_defs.get((cur_row - 1) as usize) else {
            break;
        };
        if let Some(ifaces) = impl_map.get(&cur_row) {
            for iface in ifaces {
                let short = iface.rsplit('.').next().unwrap_or(iface);
                if short == "IExposable" {
                    implements_exposable = true;
                }
            }
        }
        let coded = td.extends_coded;
        if coded == 0 {
            break;
        }
        let tag = coded & 0x3;
        let idx = coded >> 2;
        if idx == 0 {
            break;
        }
        match tag {
            0 => {
                // Extends another TypeDef in this assembly: check its own name too, then keep walking
                if let Some(parent) = type_defs.get((idx - 1) as usize)
                    && let Some(hit) = classify_base_name(&parent.name)
                {
                    return hit;
                }
                if idx == cur_row {
                    break;
                }
                cur_row = idx;
            }
            1 => {
                // Extends an external TypeRef
                if let Some(tr) = type_refs.get((idx - 1) as usize)
                    && let Some(hit) = classify_base_name(&tr.name)
                {
                    return hit;
                }
                break;
            }
            _ => break,
        }
    }

    if implements_exposable {
        return (TypeSafetyKind::EntitySaveable, "IExposable".to_string());
    }
    (TypeSafetyKind::RuntimeOnly, String::new())
}

/// What a type is, judged by the RimWorld base type it derives from. Saved
/// object kinds are recognised by family, not exact name, because mods mostly
/// derive from vanilla subclasses (`Building_Casket`, `Hediff_High`,
/// `CompPowerTrader`, `Verb_LaunchProjectile`) rather than the roots.
fn classify_base_name(raw_name: &str) -> Option<(TypeSafetyKind, String)> {
    // Strip generic arity suffix like `` `1 ``
    let name = raw_name.split('`').next().unwrap_or(raw_name);
    let found = |kind| Some((kind, name.to_string()));
    // Def-side and helper types are never written into a save.
    if name.ends_with("Def")
        || name.contains("Def_")
        || name.starts_with("CompProperties")
        || name.ends_with("Properties")
        || name.ends_with("Extension")
        || name.ends_with("Worker")
        || name.ends_with("Utility")
    {
        return None;
    }
    match name {
        "Mod" | "ModSettings" | "ModBase" | "ModSettingsHolder" => {
            return found(TypeSafetyKind::ConfigOnly);
        }
        "MapComponent" | "GameComponent" | "WorldComponent" => {
            return found(TypeSafetyKind::OneTimeComponent);
        }
        _ => {}
    }
    // Objects saved in lists whose declared type RimWorld cannot fall back to
    // when the class is gone (abstract `Thing`, `WorldObject`, `Precept`, …):
    // the object is lost, not rebuilt. Hediffs, genes, abilities and needs do
    // fall back to their vanilla base and are left to the save evidence.
    // `Family_Variant` names derive from `Family`; `Pawn` is matched whole,
    // since `Pawn_*` are the pawn's trackers (`Pawn_Thinker`), not pawns.
    const UNREBUILDABLE_FAMILIES: &[&str] = &[
        "Thing", "ThingWithComps", "Building", "Plant", "Apparel", "Projectile", "Bullet",
        "Filth", "Corpse", "Skyfaller", "WorldObject", "MapParent", "Settlement", "Site",
        "Caravan", "Precept", "QuestPart", "LordJob", "Lord", "Zone", "Area", "Bill",
        "Faction",
    ];
    let family_root = name.split('_').next().unwrap_or(name);
    if name == "Pawn" || UNREBUILDABLE_FAMILIES.contains(&family_root) {
        return found(TypeSafetyKind::EntitySaveable);
    }
    None
}

fn resolve_typedef_or_ref(
    coded: u32,
    type_defs: &[TypeDefRow],
    type_refs: &[TypeRefRow],
) -> Option<String> {
    let tag = coded & 0x3;
    let idx = (coded >> 2) as usize;
    if idx == 0 {
        return None;
    }
    match tag {
        0 => type_defs
            .get(idx - 1)
            .map(|t| format_full_name(&t.namespace, &t.name)),
        1 => type_refs
            .get(idx - 1)
            .map(|t| format_full_name(&t.namespace, &t.name)),
        _ => None,
    }
}


#[cfg(test)]
mod tests;
