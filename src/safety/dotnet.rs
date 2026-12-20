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
    /// Matched RimWorld base type or interface (e.g. `WorldComponent`, `ThingComp`).
    #[allow(dead_code)]
    pub matched_base: String,
}

#[derive(Debug, Clone, Default)]
pub struct DllInspection {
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
    let Ok(data) = fs::read(path) else {
        return DllInspection {
            unreadable: true,
            ..Default::default()
        };
    };
    inspect_dll_bytes(&data)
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
        let (kind, matched) =
            classify_type_def(row, &type_defs, &type_refs, &impl_map);
        kinds.push(kind);

        let full_name = scribe_class_name(&td.namespace, &td.name);
        if kind != TypeSafetyKind::ConfigOnly && is_top_level_named(td) {
            out.scribe_types.push(full_name.clone());
        }
        match kind {
            TypeSafetyKind::ConfigOnly => out.config_types += 1,
            TypeSafetyKind::OneTimeComponent => {
                out.one_time_components.push(ClassifiedType {
                    full_name,
                    matched_base: matched,
                });
            }
            TypeSafetyKind::EntitySaveable => {
                out.entity_saveables.push(ClassifiedType {
                    full_name,
                    matched_base: matched,
                });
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

fn format_full_name(ns: &str, name: &str) -> String {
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
                if let Some(tr) = type_refs.get((idx - 1) as usize) {
                    if let Some(hit) = classify_base_name(&tr.name) {
                        return hit;
                    }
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

// ─── Minimal ECMA-335 PE + Metadata Reader ───

struct Section {
    virtual_addr: u32,
    virtual_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

struct TypeRefRow {
    /// 1-based `AssemblyRef` row index if `ResolutionScope` points to `AssemblyRef` (tag 2).
    assembly_ref_idx: Option<usize>,
    name: String,
    namespace: String,
}

struct TypeDefRow {
    flags: u32,
    name: String,
    namespace: String,
    extends_coded: u32,
    method_list: u32,
}

struct MethodDefRow {
    rva: u32,
    name: String,
}

struct InterfaceImplRow {
    class_row: u32,
    interface_coded: u32,
}

struct MemberRefRow {
    class_name: String,
    name: String,
}

struct CliImage<'a> {
    data: &'a [u8],
    sections: Vec<Section>,
    strings_heap: &'a [u8],
    tables_data: &'a [u8],
    row_counts: [u32; 64],
    table_offsets: [usize; 64],
    table_row_sizes: [usize; 64],
    string_idx_size: usize,
    blob_idx_size: usize,
}

impl<'a> CliImage<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 0x40 || &data[0..2] != b"MZ" {
            return None;
        }
        let pe_off = read_u32(data, 0x3C)? as usize;
        if data.get(pe_off..pe_off + 4)? != b"PE\0\0" {
            return None;
        }
        let coff = pe_off + 4;
        let num_sections = read_u16(data, coff + 2)? as usize;
        let opt_size = read_u16(data, coff + 16)? as usize;
        let opt = coff + 20;
        let magic = read_u16(data, opt)?;
        let data_dirs_off = match magic {
            0x010B => opt + 96,  // PE32
            0x020B => opt + 112, // PE32+
            _ => return None,
        };
        // Data directory #14 is the CLR Runtime Header
        let cli_rva = read_u32(data, data_dirs_off + 14 * 8)?;
        if cli_rva == 0 {
            return None;
        }

        let sec_start = opt + opt_size;
        let mut sections = Vec::with_capacity(num_sections.min(64));
        for i in 0..num_sections.min(64) {
            let s = sec_start + i * 40;
            if s + 40 > data.len() {
                break;
            }
            sections.push(Section {
                virtual_size: read_u32(data, s + 8)?,
                virtual_addr: read_u32(data, s + 12)?,
                raw_size: read_u32(data, s + 16)?,
                raw_ptr: read_u32(data, s + 20)?,
            });
        }

        let cli_off = rva_to_offset(&sections, cli_rva)?;
        let meta_rva = read_u32(data, cli_off + 8)?;
        let meta_size = read_u32(data, cli_off + 12)? as usize;
        let meta_off = rva_to_offset(&sections, meta_rva)?;
        let meta = data.get(meta_off..meta_off.checked_add(meta_size)?)?;
        if read_u32(meta, 0)? != 0x424A_5342 {
            // "BSJB"
            return None;
        }
        let ver_len = read_u32(meta, 12)? as usize;
        let streams_hdr = 16usize.checked_add(ver_len)?;
        let num_streams = read_u16(meta, streams_hdr + 2)? as usize;

        let mut pos = streams_hdr + 4;
        let mut strings_heap: Option<&'a [u8]> = None;
        let mut tables_stream: Option<&'a [u8]> = None;
        for _ in 0..num_streams.min(32) {
            let s_off = read_u32(meta, pos)? as usize;
            let s_size = read_u32(meta, pos + 4)? as usize;
            pos += 8;
            let name_start = pos;
            while pos < meta.len() && meta[pos] != 0 {
                pos += 1;
            }
            let name = std::str::from_utf8(meta.get(name_start..pos)?).ok()?;
            // Advance past NUL and align to 4-byte boundary
            pos = (pos + 1 + 3) & !3;
            let slice = meta.get(s_off..s_off.checked_add(s_size)?)?;
            match name {
                "#Strings" => strings_heap = Some(slice),
                "#~" | "#-" => tables_stream = Some(slice),
                _ => {}
            }
        }

        let strings_heap = strings_heap?;
        let ts = tables_stream?;
        let heap_sizes = *ts.get(6)?;
        let string_idx_size = if (heap_sizes & 0x01) != 0 { 4 } else { 2 };
        let guid_idx_size = if (heap_sizes & 0x02) != 0 { 4 } else { 2 };
        let blob_idx_size = if (heap_sizes & 0x04) != 0 { 4 } else { 2 };
        let valid_mask = read_u64(ts, 8)?;

        let mut row_counts = [0u32; 64];
        let mut cursor = 24usize;
        for (tid, slot) in row_counts.iter_mut().enumerate() {
            if (valid_mask & (1u64 << tid)) != 0 {
                *slot = read_u32(ts, cursor)?;
                cursor += 4;
            }
        }

        let mut table_offsets = [0usize; 64];
        let mut table_row_sizes = [0usize; 64];
        for tid in 0..64 {
            let count = row_counts[tid] as usize;
            if count == 0 {
                continue;
            }
            let row_sz =
                compute_table_row_size(tid, &row_counts, string_idx_size, guid_idx_size, blob_idx_size)?;
            table_offsets[tid] = cursor;
            table_row_sizes[tid] = row_sz;
            cursor = cursor.checked_add(count.checked_mul(row_sz)?)?;
            if cursor > ts.len() {
                return None;
            }
        }

        Some(Self {
            data,
            sections,
            strings_heap,
            tables_data: ts,
            row_counts,
            table_offsets,
            table_row_sizes,
            string_idx_size,
            blob_idx_size,
        })
    }

    fn read_string(&self, idx: usize) -> String {
        if idx >= self.strings_heap.len() {
            return String::new();
        }
        let rest = &self.strings_heap[idx..];
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        String::from_utf8_lossy(&rest[..end]).into_owned()
    }

    fn read_idx(&self, slice: &[u8], off: &mut usize, sz: usize) -> u32 {
        let val = if sz == 4 {
            read_u32(slice, *off).unwrap_or(0)
        } else {
            read_u16(slice, *off).unwrap_or(0) as u32
        };
        *off += sz;
        val
    }

    fn table_slice(&self, tid: usize) -> Option<(&'a [u8], usize, usize)> {
        let count = self.row_counts[tid] as usize;
        let row_sz = self.table_row_sizes[tid];
        if count == 0 || row_sz == 0 {
            return None;
        }
        let start = self.table_offsets[tid];
        let end = start.checked_add(count.checked_mul(row_sz)?)?;
        Some((self.tables_data.get(start..end)?, count, row_sz))
    }

    fn read_assembly_name(&self) -> Option<String> {
        let (rows, count, row_sz) = self.table_slice(0x20)?;
        if count == 0 {
            return None;
        }
        let row = &rows[0..row_sz];
        // HashAlgId(4) + Version(8) + Flags(4) + PublicKey(blob) + Name(string) + Culture(string)
        let mut off = 16 + self.blob_idx_size;
        let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
        let name = self.read_string(name_idx);
        (!name.is_empty()).then_some(name)
    }

    fn read_assembly_refs(&self) -> Vec<String> {
        let Some((rows, count, row_sz)) = self.table_slice(0x23) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // Version(8) + Flags(4) + PublicKeyOrToken(blob) + Name(string) + Culture(string) + HashValue(blob)
            let mut off = 12 + self.blob_idx_size;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let name = self.read_string(name_idx);
            if !name.is_empty() {
                out.push(name);
            }
        }
        out
    }

    fn read_type_refs(&self) -> Vec<TypeRefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x01) else {
            return Vec::new();
        };
        let scope_sz = coded_size(&self.row_counts, &[0x00, 0x1A, 0x23, 0x01], 2);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let scope = self.read_idx(row, &mut off, scope_sz);
            // ResolutionScope tag 2 == AssemblyRef (table 0x23)
            let assembly_ref_idx = if (scope & 0x3) == 2 && (scope >> 2) > 0 {
                Some((scope >> 2) as usize)
            } else {
                None
            };
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let ns_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            out.push(TypeRefRow {
                assembly_ref_idx,
                name: self.read_string(name_idx),
                namespace: self.read_string(ns_idx),
            });
        }
        out
    }

    fn read_type_defs(&self) -> Vec<TypeDefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x02) else {
            return Vec::new();
        };
        let extends_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1B], 2);
        let field_sz = simple_size(&self.row_counts, 0x04);
        let method_sz = simple_size(&self.row_counts, 0x06);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // Flags(4) + TypeName(str) + TypeNamespace(str) + Extends(coded) + FieldList + MethodList
            let flags = read_u32(row, 0).unwrap_or(0);
            let mut off = 4;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let ns_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let extends_coded = self.read_idx(row, &mut off, extends_sz);
            off += field_sz;
            let method_list = self.read_idx(row, &mut off, method_sz);
            out.push(TypeDefRow {
                flags,
                name: self.read_string(name_idx),
                namespace: self.read_string(ns_idx),
                extends_coded,
                method_list,
            });
        }
        out
    }

    fn read_method_defs(&self) -> Vec<MethodDefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x06) else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            // RVA(4) + ImplFlags(2) + Flags(2) + Name(str) + Signature(blob) + ParamList
            let rva = read_u32(row, 0).unwrap_or(0);
            let mut off = 8;
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            out.push(MethodDefRow {
                rva,
                name: self.read_string(name_idx),
            });
        }
        out
    }

    fn read_interface_impls(&self) -> Vec<InterfaceImplRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x09) else {
            return Vec::new();
        };
        let class_sz = simple_size(&self.row_counts, 0x02);
        let iface_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1B], 2);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let class_row = self.read_idx(row, &mut off, class_sz);
            let interface_coded = self.read_idx(row, &mut off, iface_sz);
            out.push(InterfaceImplRow {
                class_row,
                interface_coded,
            });
        }
        out
    }

    fn read_member_refs(
        &self,
        type_refs: &[TypeRefRow],
        type_defs: &[TypeDefRow],
    ) -> Vec<MemberRefRow> {
        let Some((rows, count, row_sz)) = self.table_slice(0x0A) else {
            return Vec::new();
        };
        let parent_sz = coded_size(&self.row_counts, &[0x02, 0x01, 0x1A, 0x06, 0x1B], 3);
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let row = &rows[i * row_sz..(i + 1) * row_sz];
            let mut off = 0;
            let parent = self.read_idx(row, &mut off, parent_sz);
            let name_idx = self.read_idx(row, &mut off, self.string_idx_size) as usize;
            let tag = parent & 0x7;
            let idx = (parent >> 3) as usize;
            let class_name = match tag {
                0 if idx > 0 => type_defs
                    .get(idx - 1)
                    .map(|t| format_full_name(&t.namespace, &t.name))
                    .unwrap_or_default(),
                1 if idx > 0 => type_refs
                    .get(idx - 1)
                    .map(|t| format_full_name(&t.namespace, &t.name))
                    .unwrap_or_default(),
                _ => String::new(),
            };
            out.push(MemberRefRow {
                class_name,
                name: self.read_string(name_idx),
            });
        }
        out
    }

    /// Reads the raw CIL instruction byte slice for a method at `rva`.
    fn read_method_il(&self, rva: u32) -> Option<&'a [u8]> {
        let off = rva_to_offset(&self.sections, rva)?;
        let first = *self.data.get(off)?;
        match first & 0x03 {
            // Tiny format: upper 6 bits = code size, 1-byte header
            0x02 => {
                let code_size = (first >> 2) as usize;
                self.data.get(off + 1..off + 1 + code_size)
            }
            // Fat format: 12-byte header (Size in dwords in upper 4 bits of byte 1)
            0x03 => {
                let flags_and_size = read_u16(self.data, off)?;
                let hdr_bytes = ((flags_and_size >> 12) as usize) * 4;
                if hdr_bytes < 12 {
                    return None;
                }
                let code_size = read_u32(self.data, off + 4)? as usize;
                let start = off.checked_add(hdr_bytes)?;
                self.data.get(start..start.checked_add(code_size)?)
            }
            _ => None,
        }
    }
}

/// Decodes CIL instruction boundaries accurately and checks if any `call` (0x28)
/// or `callvirt` (0x6F) targets a `MemberRef` (table 0x0A) in `target_refs`.
fn il_calls_any_member_ref(il: &[u8], target_refs: &HashSet<u32>) -> bool {
    let mut pc = 0usize;
    while pc < il.len() {
        let op = il[pc];
        pc += 1;
        if op == 0xFE {
            let Some(&op2) = il.get(pc) else { break };
            pc += 1;
            let imm = two_byte_opcode_imm_size(op2);
            pc = pc.saturating_add(imm);
            continue;
        }
        if op == 0x45 {
            // switch: u32 count followed by `count` i32 jump targets
            let Some(count) = read_u32(il, pc) else { break };
            pc = pc
                .saturating_add(4)
                .saturating_add((count as usize).saturating_mul(4));
            continue;
        }
        if op == 0x28 || op == 0x6F {
            // call / callvirt: 4-byte metadata token
            let Some(token) = read_u32(il, pc) else { break };
            pc += 4;
            if (token >> 24) == 0x0A && target_refs.contains(&(token & 0x00FF_FFFF)) {
                return true;
            }
            continue;
        }
        let imm = single_byte_opcode_imm_size(op);
        pc = pc.saturating_add(imm);
    }
    false
}

/// Operand byte size for single-byte CIL opcodes (ECMA-335 §III.3-4).
fn single_byte_opcode_imm_size(op: u8) -> usize {
    match op {
        // 1-byte immediate (ShortInlineI / ShortInlineVar / ShortInlineBrTarget)
        0x0E..=0x13 | 0x1F | 0x2B..=0x37 | 0xDE => 1,
        // 4-byte immediate (InlineI / ShortInlineR / InlineBrTarget / InlineToken / InlineString / InlineSig)
        0x20
        | 0x22
        | 0x27..=0x29
        | 0x38..=0x44
        | 0x6F..=0x75
        | 0x79
        | 0x7B..=0x81
        | 0x8C..=0x8D
        | 0x8F
        | 0xA3..=0xA5
        | 0xC2
        | 0xC6
        | 0xD0
        | 0xDD => 4,
        // 8-byte immediate (InlineI8 / InlineR)
        0x21 | 0x23 => 8,
        // Everything else has 0-byte operand
        _ => 0,
    }
}

/// Operand byte size for `0xFE <op2>` two-byte CIL opcodes.
fn two_byte_opcode_imm_size(op2: u8) -> usize {
    match op2 {
        0x06 | 0x07 | 0x15 | 0x16 | 0x1C => 4, // ldftn, ldvirtftn, initobj, constrained., sizeof
        0x09..=0x0E => 2,                      // ldarg, ldarga, starg, ldloc, ldloca, stloc
        0x12 => 1,                             // unaligned.
        _ => 0,
    }
}

fn simple_size(counts: &[u32; 64], tid: usize) -> usize {
    if counts[tid] < 0x10000 { 2 } else { 4 }
}

fn coded_size(counts: &[u32; 64], tables: &[usize], tag_bits: u32) -> usize {
    let max_rows = tables.iter().map(|&t| counts[t]).max().unwrap_or(0);
    let threshold = 1u32 << (16 - tag_bits);
    if max_rows < threshold { 2 } else { 4 }
}

fn compute_table_row_size(
    tid: usize,
    c: &[u32; 64],
    s: usize,
    g: usize,
    b: usize,
) -> Option<usize> {
    let t = |id: usize| simple_size(c, id);
    let type_def_or_ref = coded_size(c, &[0x02, 0x01, 0x1B], 2);
    let has_constant = coded_size(c, &[0x04, 0x08, 0x17], 2);
    let has_custom_attr = coded_size(
        c,
        &[
            0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x0E, 0x17, 0x14, 0x11, 0x1A, 0x1B,
            0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
        ],
        5,
    );
    let has_field_marshal = coded_size(c, &[0x04, 0x08], 1);
    let has_decl_security = coded_size(c, &[0x02, 0x06, 0x20], 2);
    let member_ref_parent = coded_size(c, &[0x02, 0x01, 0x1A, 0x06, 0x1B], 3);
    let has_semantics = coded_size(c, &[0x14, 0x17], 1);
    let method_def_or_ref = coded_size(c, &[0x06, 0x0A], 1);
    let member_forwarded = coded_size(c, &[0x04, 0x06], 1);
    let implementation = coded_size(c, &[0x26, 0x23, 0x27], 2);
    let custom_attr_type = coded_size(c, &[0x06, 0x0A], 3);
    let resolution_scope = coded_size(c, &[0x00, 0x1A, 0x23, 0x01], 2);
    let type_or_method_def = coded_size(c, &[0x02, 0x06], 1);

    let sz = match tid {
        0x00 => 2 + s + g + g + g,                              // Module
        0x01 => resolution_scope + s + s,                       // TypeRef
        0x02 => 4 + s + s + type_def_or_ref + t(0x04) + t(0x06),// TypeDef
        0x03 => t(0x04),                                        // FieldPtr
        0x04 => 2 + s + b,                                      // Field
        0x05 => t(0x06),                                        // MethodPtr
        0x06 => 4 + 2 + 2 + s + b + t(0x08),                    // MethodDef
        0x07 => t(0x08),                                        // ParamPtr
        0x08 => 2 + 2 + s,                                      // Param
        0x09 => t(0x02) + type_def_or_ref,                      // InterfaceImpl
        0x0A => member_ref_parent + s + b,                      // MemberRef
        0x0B => 2 + has_constant + b,                           // Constant
        0x0C => has_custom_attr + custom_attr_type + b,         // CustomAttribute
        0x0D => has_field_marshal + b,                          // FieldMarshal
        0x0E => 2 + has_decl_security + b,                      // DeclSecurity
        0x0F => 2 + 4 + t(0x02),                                // ClassLayout
        0x10 => 4 + t(0x04),                                    // FieldLayout
        0x11 => b,                                              // StandAloneSig
        0x12 => t(0x02) + t(0x14),                              // EventMap
        0x13 => t(0x14),                                        // EventPtr
        0x14 => 2 + s + type_def_or_ref,                        // Event
        0x15 => t(0x02) + t(0x17),                              // PropertyMap
        0x16 => t(0x17),                                        // PropertyPtr
        0x17 => 2 + s + b,                                      // Property
        0x18 => 2 + t(0x06) + has_semantics,                    // MethodSemantics
        0x19 => t(0x02) + method_def_or_ref + method_def_or_ref,// MethodImpl
        0x1A => s,                                              // ModuleRef
        0x1B => b,                                              // TypeSpec
        0x1C => 2 + member_forwarded + s + t(0x1A),             // ImplMap
        0x1D => 4 + t(0x04),                                    // FieldRVA
        0x1E => 4 + 4,                                          // ENCLog
        0x1F => 4,                                              // ENCMap
        0x20 => 4 + 8 + 4 + b + s + s,                          // Assembly
        0x21 => 4,                                              // AssemblyProcessor
        0x22 => 4 + 4 + 4,                                      // AssemblyOS
        0x23 => 8 + 4 + b + s + s + b,                          // AssemblyRef
        0x24 => 4 + t(0x23),                                    // AssemblyRefProcessor
        0x25 => 4 + 4 + 4 + t(0x23),                            // AssemblyRefOS
        0x26 => 4 + s + b,                                      // File
        0x27 => 4 + 4 + s + s + implementation,                 // ExportedType
        0x28 => 4 + 4 + s + implementation,                     // ManifestResource
        0x29 => t(0x02) + t(0x02),                              // NestedClass
        0x2A => 2 + 2 + type_or_method_def + s,                 // GenericParam
        0x2B => method_def_or_ref + b,                          // MethodSpec
        0x2C => t(0x2A) + type_def_or_ref,                      // GenericParamConstraint
        _ => return None,
    };
    Some(sz)
}

fn rva_to_offset(sections: &[Section], rva: u32) -> Option<usize> {
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        if rva >= s.virtual_addr && rva < s.virtual_addr.saturating_add(span) {
            let delta = rva - s.virtual_addr;
            if delta < s.raw_size {
                return Some((s.raw_ptr + delta) as usize);
            }
        }
    }
    None
}

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    let b: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

fn read_u64(data: &[u8], off: usize) -> Option<u64> {
    let b: [u8; 8] = data.get(off..off + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_pe_bytes_without_panicking() {
        let res = inspect_dll_bytes(b"not a dll at all");
        assert!(res.unreadable);
    }

    #[test]
    fn cil_scanner_detects_call_token_and_ignores_immediate_integers() {
        let mut targets = HashSet::new();
        targets.insert(0x0000_0042);

        // ldc.i4 0x0A000042 (opcode 0x20 + 4-byte immediate) -> must NOT trigger!
        // ret (0x2A)
        let safe_il = [0x20, 0x42, 0x00, 0x00, 0x0A, 0x2A];
        assert!(!il_calls_any_member_ref(&safe_il, &targets));

        // nop (0x00), call 0x0A000042 (0x28 + token), ret (0x2A) -> MUST trigger!
        let call_il = [0x00, 0x28, 0x42, 0x00, 0x00, 0x0A, 0x2A];
        assert!(il_calls_any_member_ref(&call_il, &targets));
    }

    /// Flips random bytes of real assemblies and requires the reader never to
    /// panic or hang on them.
    #[test]
    #[ignore = "mutates local DLLs: PU_DLLS=a.dll,b.dll cargo test --release mutated_real -- --ignored"]
    fn mutated_real_assemblies_never_panic() {
        let paths = std::env::var("PU_DLLS").unwrap();
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for path in paths.split(',') {
            let original = fs::read(path).unwrap();
            for round in 0..400 {
                let mut bytes = original.clone();
                for _ in 0..(1 + round % 16) {
                    let at = (next() % bytes.len() as u64) as usize;
                    bytes[at] = next() as u8;
                }
                if round % 50 == 0 {
                    bytes.truncate((next() % bytes.len() as u64) as usize);
                }
                let _ = inspect_dll_bytes(&bytes);
                let tmp = std::env::temp_dir().join(format!("pu-fuzz-{}.dll", std::process::id()));
                fs::write(&tmp, &bytes).unwrap();
                let _ = read_assembly_header(&tmp);
                let _ = fs::remove_file(&tmp);
            }
        }
    }

}
