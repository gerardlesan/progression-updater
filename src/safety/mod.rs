//! 4-Layer Removal Safety Evidence Engine for RimWorld mods.
//!
//! Evaluates removal candidates (Delta pending removals + still-active Hidden
//! removals) using:
//! 1. Reverse dependency graph (`About.xml` `modDependencies` + `.NET` `AssemblyRef`s
//!    from staying active mods' DLLs).
//! 2. Active-version static inspection (`LoadFolders.xml`, concrete XML `Defs/`,
//!    XML `Patches/`, pure-Rust ECMA-335 `.NET` metadata & CIL `Scribe_*` scan).
//! 3. Fast single-pass `.rws` save-file cross-referencing (enabled by default
//!    against the newest save in `../Saves/*.rws`, with user save picker / static mode).
//! 4. Author intent parsing (`About.xml` / Steam Workshop description safety floor).

pub mod author_intent;
pub mod dotnet;
pub mod load_folders;
pub mod save_scan;
pub mod xml_inspect;

pub use save_scan::{SaveFileInfo, discover_saves};

use crate::local_mods::{LocalModIndex, LocalModInfo, read_about_description};
use crate::mods_config::ModsConfig;
use crate::state_store::WorkshopItemMeta;
use author_intent::{AuthorRemovalNote, detect_author_removal_note};
use dotnet::{DllInspection, inspect_dll, read_assembly_header};
use load_folders::resolve_active_load_folders;
use save_scan::{SaveScanOutput, scan_save_file};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use xml_inspect::{DefRisk, XmlInspection, collect_active_dlls, inspect_active_folders};

/// Four-tier removal safety rating, ordered safest (0) to unsafest (3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SafetyTier {
    /// 1/4 dots — green. Clean removal (or at most a harmless one-time load warning).
    Safe = 0,
    /// 2/4 dots — yellowish green. Unused content in the active save or minor vanilla patches.
    LikelySafe = 1,
    /// 3/4 dots — light orange. Unverified persistent state, Harmony Scribe hooks, or author warning.
    Risky = 2,
    /// 4/4 dots — metallic red. Active save entity references or staying mod dependencies.
    Unsafe = 3,
}

impl SafetyTier {
    pub fn label(self) -> &'static str {
        match self {
            SafetyTier::Safe => "Safe",
            SafetyTier::LikelySafe => "Likely Safe",
            SafetyTier::Risky => "Risky",
            SafetyTier::Unsafe => "Unsafe",
        }
    }

    /// Number of filled dots (1..=4) in the grid/preview indicator.
    pub fn filled_dots(self) -> usize {
        match self {
            SafetyTier::Safe => 1,
            SafetyTier::LikelySafe => 2,
            SafetyTier::Risky => 3,
            SafetyTier::Unsafe => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceTone {
    Good,
    Note,
    Warn,
    Danger,
}

#[derive(Debug, Clone)]
pub struct EvidenceItem {
    pub tone: EvidenceTone,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct SafetyReport {
    #[allow(dead_code)]
    pub workshop_id: u64,
    pub tier: SafetyTier,
    /// Save filename checked (e.g. `"Starlance.rws"`), or `None` in static-only mode.
    pub checked_save: Option<String>,
    /// Direct explanation of the exact deciding reason(s) this tier was assigned.
    pub why: String,
    /// Concise 1-line summary for `--check` and compact display.
    pub summary: String,
    /// Structured evidence items rendered in the hover tooltip and Preview pane.
    pub evidence: Vec<EvidenceItem>,
}

/// Which save file (if any) to cross-reference during analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveSelection {
    /// Auto-pick the most recently modified `.rws` in `saves_dir` (default).
    AutoLatest,
    /// Cross-reference one specific `.rws` file by file name.
    Specific(String),
    /// Static analysis only (for planning a new colony / ignoring existing saves).
    StaticOnly,
}

impl SaveSelection {
    pub fn from_config_value(raw: Option<&str>) -> Self {
        match raw {
            None => Self::AutoLatest,
            Some("") => Self::StaticOnly,
            Some(name) => Self::Specific(name.to_string()),
        }
    }

    pub fn to_config_value(&self) -> Option<String> {
        match self {
            Self::AutoLatest => None,
            Self::StaticOnly => Some(String::new()),
            Self::Specific(name) => Some(name.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SafetyBatchResult {
    pub reports: HashMap<u64, Arc<SafetyReport>>,
    pub available_saves: Vec<SaveFileInfo>,
    /// File name of the save actually scanned, or `None` if static-only / no saves exist.
    pub scanned_save: Option<String>,
}

/// Cached `.NET` assembly dependency graph across all staying active mods, so
/// switching saves does not re-read 1,000+ DLL headers.
#[derive(Debug, Clone, Default)]
pub struct StayingAssemblyCache {
    /// Fingerprint of `(active_mods, candidate_wids)` this cache was built for.
    pub fingerprint: u64,
    /// Lowercased assembly names provided by staying active mods (used to ignore vendored duplicates).
    pub staying_provided: HashSet<String>,
    /// Lowercased assembly name -> staying mod names inheriting types/interfaces from it (boot crash if missing).
    pub staying_hard_refs: HashMap<String, Vec<String>>,
    /// Lowercased assembly name -> staying mod names referencing it only inside method bodies (optional compat).
    pub staying_soft_refs: HashMap<String, Vec<String>>,
}

/// Inputs for a single removal candidate to be analyzed.
#[derive(Debug, Clone)]
pub struct RemovalCandidate {
    pub workshop_id: u64,
    pub package_id: String,
    pub mod_name: String,
    pub folder_path: PathBuf,
    /// True if this mod is a Delta pending removal (vs a Hidden removal the user plans to keep).
    pub is_pending_removal: bool,
    pub workshop_description: Option<String>,
}

struct CandidateStatic {
    cand: RemovalCandidate,
    xml: XmlInspection,
    dlls: Vec<DllInspection>,
    author_note: Option<AuthorRemovalNote>,
    /// All concrete defNames + implicit defNames worth searching in `.rws` (`risk != NeverSaved`).
    searchable_defs: HashMap<String, DefRisk>,
    /// One-time component class names (`MapComponent` / `GameComponent` / `WorldComponent`).
    onetime_classes: HashSet<String>,
    /// Entity-level saveable class names (`ThingComp`, `HediffComp`, `Thing`, `IExposable`, ...).
    entity_classes: HashSet<String>,
    /// Lowercased assembly names defined by this candidate's DLLs.
    defined_assemblies: Vec<(String, String)>, // (lower, original)
}

/// Runs the full 4-layer safety analysis for `candidates`.
pub fn analyze_removals(
    candidates: &[RemovalCandidate],
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    saves_dir: &Path,
    save_selection: &SaveSelection,
    asm_cache: Option<&StayingAssemblyCache>,
) -> (SafetyBatchResult, StayingAssemblyCache) {
    let available_saves = discover_saves(saves_dir);
    let chosen_save: Option<&SaveFileInfo> = match save_selection {
        SaveSelection::StaticOnly => None,
        SaveSelection::AutoLatest => available_saves.first(),
        SaveSelection::Specific(name) => available_saves
            .iter()
            .find(|s| s.file_name == *name)
            .or_else(|| available_saves.first()),
    };

    // A copy whose package ID another staying copy also provides leaves that ID
    // active, so its content stays loaded: rate it Safe without inspecting it.
    let leaving: HashSet<u64> = candidates
        .iter()
        .filter(|c| c.is_pending_removal)
        .map(|c| c.workshop_id)
        .collect();
    let mut duplicate_reports: HashMap<u64, Arc<SafetyReport>> = HashMap::new();
    let candidates: Vec<RemovalCandidate> = candidates
        .iter()
        .filter(|c| {
            let kept = local_index
                .by_workshop_id
                .get(&c.workshop_id)
                .and_then(|info| local_index.staying_copy(info, |w| leaving.contains(&w)));
            match kept {
                Some(kept) => {
                    let report = duplicate_report(c.workshop_id, &kept.name, chosen_save);
                    duplicate_reports.insert(c.workshop_id, Arc::new(report));
                    false
                }
                None => true,
            }
        })
        .cloned()
        .collect();
    let candidates = candidates.as_slice();

    if candidates.is_empty() {
        return (
            SafetyBatchResult {
                reports: duplicate_reports,
                available_saves: available_saves.clone(),
                scanned_save: chosen_save.map(|s| s.file_name.clone()),
            },
            asm_cache.cloned().unwrap_or_default(),
        );
    }

    let target_ver = mods_config.major_minor();
    let active_pkg_set: HashSet<String> = mods_config
        .active_mods
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let pending_removal_pkgs: HashSet<String> = candidates
        .iter()
        .filter(|c| c.is_pending_removal)
        .map(|c| c.package_id.to_ascii_lowercase())
        .collect();

    // Layer 1a: Reverse dependency map from About.xml (`modDependencies`) among active mods.
    let mut about_rev_deps: HashMap<String, Vec<(String, String)>> = HashMap::new(); // dep_pkg -> [(dependent_pkg, dependent_name)]
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.by_package_id.get(pkg) {
            for dep in &info.dependencies {
                about_rev_deps
                    .entry(dep.package_id.to_ascii_lowercase())
                    .or_default()
                    .push((info.package_id.to_ascii_lowercase(), info.name.clone()));
            }
        }
    }

    // Layer 1b: Build or reuse `.NET` AssemblyRef graph across staying active mods.
    let fingerprint = compute_staying_fingerprint(mods_config, &pending_removal_pkgs);
    let next_asm_cache = match asm_cache {
        Some(c) if c.fingerprint == fingerprint => c.clone(),
        _ => build_staying_assembly_cache(
            fingerprint,
            mods_config,
            local_index,
            &pending_removal_pkgs,
            target_ver.as_deref(),
            &active_pkg_set,
        ),
    };

    // Layer 2 & 4: Static inspection of all removal candidates (parallel across cores).
    let static_results: Vec<CandidateStatic> = inspect_candidates_parallel(
        candidates,
        target_ver.as_deref(),
        &active_pkg_set,
    );

    // Layer 3: Single-pass save scan across all candidates combined.
    let mut wanted_defs: HashSet<String> = HashSet::new();
    let mut wanted_classes: HashSet<String> = HashSet::new();
    for st in &static_results {
        for def_name in st.searchable_defs.keys() {
            wanted_defs.insert(def_name.clone());
        }
        for cls in &st.onetime_classes {
            wanted_classes.insert(cls.clone());
        }
        for cls in &st.entity_classes {
            wanted_classes.insert(cls.clone());
        }
    }

    let save_scan: Option<SaveScanOutput> = chosen_save
        .and_then(|s| scan_save_file(&s.path, &wanted_defs, &wanted_classes));
    let scanned_save = save_scan.as_ref().map(|s| s.save_name.clone());

    // Combine all 4 layers into one SafetyReport per candidate.
    let mut reports = duplicate_reports;
    for st in &static_results {
        let report = score_candidate(
            st,
            &about_rev_deps,
            &pending_removal_pkgs,
            &next_asm_cache,
            save_scan.as_ref(),
        );
        reports.insert(st.cand.workshop_id, Arc::new(report));
    }

    (
        SafetyBatchResult {
            reports,
            available_saves,
            scanned_save,
        },
        next_asm_cache,
    )
}

fn duplicate_report(
    workshop_id: u64,
    kept_name: &str,
    chosen_save: Option<&SaveFileInfo>,
) -> SafetyReport {
    SafetyReport {
        workshop_id,
        tier: SafetyTier::Safe,
        checked_save: chosen_save.map(|s| s.file_name.clone()),
        why: format!("Duplicate of {kept_name}: the same package ID stays enabled through it."),
        summary: format!("Safe: duplicate of {kept_name}"),
        evidence: vec![EvidenceItem {
            tone: EvidenceTone::Good,
            text: format!(
                "{kept_name} shares this package ID and stays installed, so removing this copy keeps it enabled in ModsConfig.xml."
            ),
        }],
    }
}

/// Helper to build `RemovalCandidate`s from the current snapshot:
/// - All Pending Removals in Delta
/// - All Hidden Removals that are still active in `ModsConfig.xml`
pub fn collect_removal_candidates(
    snapshot: &crate::diff::DiffSnapshot,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> Vec<RemovalCandidate> {
    let active_set: HashSet<&str> = mods_config.active_mods.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    let mut seen_wids = HashSet::new();

    for p in &snapshot.pending {
        if p.kind != crate::state_store::ChangeKind::Remove {
            continue;
        }
        if !seen_wids.insert(p.workshop_id) {
            continue;
        }
        if let Some(local) = local_index.by_workshop_id.get(&p.workshop_id) {
            out.push(candidate_from_local(local, true, metadata));
        }
    }

    for h in &snapshot.hidden {
        if h.kind != crate::state_store::ChangeKind::Remove {
            continue;
        }
        let Some(local) = local_index.by_workshop_id.get(&h.workshop_id) else {
            continue;
        };
        // Per user preference: in Hidden, only score removal candidates still active in ModsConfig.xml.
        if !active_set.contains(local.package_id.as_str()) {
            continue;
        }
        if !seen_wids.insert(h.workshop_id) {
            continue;
        }
        out.push(candidate_from_local(local, false, metadata));
    }

    out
}

fn candidate_from_local(
    local: &LocalModInfo,
    is_pending_removal: bool,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> RemovalCandidate {
    let wid = local.workshop_id.unwrap_or(0);
    let workshop_description = metadata
        .get(&wid)
        .map(|m| m.description.clone())
        .filter(|d| !d.trim().is_empty());
    RemovalCandidate {
        workshop_id: wid,
        package_id: local.package_id.clone(),
        mod_name: local.name.clone(),
        folder_path: local.folder_path.clone(),
        is_pending_removal,
        workshop_description,
    }
}

fn inspect_candidates_parallel(
    candidates: &[RemovalCandidate],
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
) -> Vec<CandidateStatic> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 6)
        .min(candidates.len().max(1));
    if workers <= 1 || candidates.len() <= 2 {
        return candidates
            .iter()
            .map(|c| inspect_one_candidate(c, target_version, active_packages))
            .collect();
    }
    let chunk_size = candidates.len().div_ceil(workers);
    let mut results = Vec::with_capacity(candidates.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in candidates.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                chunk
                    .iter()
                    .map(|c| inspect_one_candidate(c, target_version, active_packages))
                    .collect::<Vec<_>>()
            }));
        }
        for h in handles {
            if let Ok(part) = h.join() {
                results.extend(part);
            }
        }
    });
    results
}

fn inspect_one_candidate(
    cand: &RemovalCandidate,
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
) -> CandidateStatic {
    let folders = resolve_active_load_folders(&cand.folder_path, target_version, active_packages);
    let xml = inspect_active_folders(&folders);
    let dlls: Vec<DllInspection> = xml.dll_paths.iter().map(|p| inspect_dll(p)).collect();

    let about_desc = read_about_description(&cand.folder_path);
    let author_note = detect_author_removal_note(
        cand.workshop_description.as_deref(),
        (!about_desc.trim().is_empty()).then_some(about_desc.as_str()),
    );

    let mut searchable_defs: HashMap<String, DefRisk> = HashMap::new();
    for d in &xml.defs {
        if d.risk != DefRisk::NeverSaved && d.def_name.len() >= 3 {
            searchable_defs
                .entry(d.def_name.clone())
                .and_modify(|r| {
                    if d.risk > *r {
                        *r = d.risk;
                    }
                })
                .or_insert(d.risk);
        }
    }
    for (name, risk) in &xml.implicit_def_names {
        if name.len() >= 3 {
            searchable_defs
                .entry(name.clone())
                .and_modify(|r| {
                    if *risk > *r {
                        *r = *risk;
                    }
                })
                .or_insert(*risk);
        }
    }

    let mut onetime_classes = HashSet::new();
    let mut entity_classes = HashSet::new();
    let mut defined_assemblies = Vec::new();
    let mut seen_asm = HashSet::new();
    for dll in &dlls {
        if let Some(asm) = &dll.assembly_name {
            let lower = asm.to_ascii_lowercase();
            if seen_asm.insert(lower.clone()) {
                defined_assemblies.push((lower, asm.clone()));
            }
        }
        for c in &dll.one_time_components {
            onetime_classes.insert(c.full_name.clone());
        }
        for c in &dll.entity_saveables {
            entity_classes.insert(c.full_name.clone());
        }
    }

    CandidateStatic {
        cand: cand.clone(),
        xml,
        dlls,
        author_note,
        searchable_defs,
        onetime_classes,
        entity_classes,
        defined_assemblies,
    }
}

fn build_staying_assembly_cache(
    fingerprint: u64,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    pending_removal_pkgs: &HashSet<String>,
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
) -> StayingAssemblyCache {
    // Collect active staying mods (everything in ModsConfig except pending Delta removals).
    let staying_mods: Vec<&LocalModInfo> = mods_config
        .active_mods
        .iter()
        .filter(|pkg| !pending_removal_pkgs.contains(&pkg.to_ascii_lowercase()))
        .filter_map(|pkg| local_index.by_package_id.get(pkg).map(Arc::as_ref))
        .collect();

    if staying_mods.is_empty() {
        return StayingAssemblyCache {
            fingerprint,
            ..Default::default()
        };
    }

    // Evaluate staying mods' LoadFolders.xml WITHOUT pending_removal_pkgs so conditional
    // `IfModActive="RemovedMod"` compat folders are not falsely treated as hard dependencies.
    let staying_active_pkgs: HashSet<String> = active_packages
        .iter()
        .filter(|p| !pending_removal_pkgs.contains(*p))
        .cloned()
        .collect();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8)
        .min(staying_mods.len().max(1));
    let chunk_size = staying_mods.len().div_ceil(workers);

    let mut staying_provided: HashSet<String> = HashSet::new();
    let mut staying_hard_refs: HashMap<String, Vec<String>> = HashMap::new();
    let mut staying_soft_refs: HashMap<String, Vec<String>> = HashMap::new();

    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        let staying_pkgs_ref = &staying_active_pkgs;
        for chunk in staying_mods.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut local_provided = Vec::new();
                let mut local_hard: Vec<(String, String)> = Vec::new();
                let mut local_soft: Vec<(String, String)> = Vec::new();
                for info in chunk {
                    let folders = resolve_active_load_folders(
                        &info.folder_path,
                        target_version,
                        staying_pkgs_ref,
                    );
                    let dlls = collect_active_dlls(&folders);
                    if dlls.is_empty() {
                        continue;
                    }
                    let mut own_defined: HashSet<String> = HashSet::new();
                    let mut mod_hard: HashSet<String> = HashSet::new();
                    let mut mod_soft: HashSet<String> = HashSet::new();
                    for dll in dlls {
                        if let Some(hdr) = read_assembly_header(&dll) {
                            if let Some(def) = hdr.defined_name {
                                let lower = def.to_ascii_lowercase();
                                own_defined.insert(lower.clone());
                                local_provided.push(lower);
                            }
                            for r in hdr.hard_referenced_names {
                                let lower = r.to_ascii_lowercase();
                                if !is_system_or_runtime_assembly(&lower) {
                                    mod_hard.insert(lower);
                                }
                            }
                            for r in hdr.soft_referenced_names {
                                let lower = r.to_ascii_lowercase();
                                if !is_system_or_runtime_assembly(&lower) {
                                    mod_soft.insert(lower);
                                }
                            }
                        }
                    }
                    for r in &mod_hard {
                        if !own_defined.contains(r) {
                            local_hard.push((r.clone(), info.name.clone()));
                        }
                    }
                    for r in &mod_soft {
                        if !own_defined.contains(r) && !mod_hard.contains(r) {
                            local_soft.push((r.clone(), info.name.clone()));
                        }
                    }
                }
                (local_provided, local_hard, local_soft)
            }));
        }
        for h in handles {
            if let Ok((prov, hard, soft)) = h.join() {
                for p in prov {
                    staying_provided.insert(p);
                }
                for (r, mod_name) in hard {
                    staying_hard_refs.entry(r).or_default().push(mod_name);
                }
                for (r, mod_name) in soft {
                    staying_soft_refs.entry(r).or_default().push(mod_name);
                }
            }
        }
    });

    for list in staying_hard_refs.values_mut() {
        list.sort();
        list.dedup();
    }
    for list in staying_soft_refs.values_mut() {
        list.sort();
        list.dedup();
    }

    StayingAssemblyCache {
        fingerprint,
        staying_provided,
        staying_hard_refs,
        staying_soft_refs,
    }
}

fn is_system_or_runtime_assembly(lower: &str) -> bool {
    matches!(
        lower,
        "mscorlib"
            | "netstandard"
            | "system"
            | "assembly-csharp"
            | "assembly-csharp-firstpass"
            | "unityengine"
            | "unity.textmeshpro"
            | "microsoft.csharp"
    ) || lower.starts_with("system.")
        || lower.starts_with("unityengine.")
        || lower.starts_with("unity.")
        || lower.starts_with("mono.")
        || lower.starts_with("microsoft.")
}

fn compute_staying_fingerprint(
    mods_config: &ModsConfig,
    pending_removal_pkgs: &HashSet<String>,
) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    mods_config.version.hash(&mut hasher);
    mods_config.active_mods.len().hash(&mut hasher);
    for pkg in &mods_config.active_mods {
        let lower = pkg.to_ascii_lowercase();
        if !pending_removal_pkgs.contains(&lower) {
            lower.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn score_candidate(
    st: &CandidateStatic,
    about_rev_deps: &HashMap<String, Vec<(String, String)>>,
    pending_removal_pkgs: &HashSet<String>,
    asm_cache: &StayingAssemblyCache,
    save_scan: Option<&SaveScanOutput>,
) -> SafetyReport {
    let pkg_lower = st.cand.package_id.to_ascii_lowercase();
    let mut evidence: Vec<EvidenceItem> = Vec::new();
    let mut tier = SafetyTier::Safe;
    // Tracks the exact deciding reason(s) that pushed `tier` to its final level.
    let mut tier_reasons: Vec<String> = Vec::new();

    let mut raise = |next: SafetyTier, reason: String| {
        if next > tier {
            tier = next;
            tier_reasons.clear();
            tier_reasons.push(reason);
        } else if next == tier && next != SafetyTier::Safe && !tier_reasons.contains(&reason) {
            tier_reasons.push(reason);
        }
    };

    // ─── Layer 1: Staying Dependents (About.xml + .NET AssemblyRef) ───
    let mut staying_about_deps: Vec<String> = Vec::new();
    let mut also_removing_deps: Vec<String> = Vec::new();
    if let Some(list) = about_rev_deps.get(&pkg_lower) {
        for (dep_pkg, dep_name) in list {
            if dep_pkg == &pkg_lower {
                continue;
            }
            if pending_removal_pkgs.contains(dep_pkg) {
                also_removing_deps.push(dep_name.clone());
            } else {
                staying_about_deps.push(dep_name.clone());
            }
        }
    }
    staying_about_deps.sort();
    staying_about_deps.dedup();
    also_removing_deps.sort();
    also_removing_deps.dedup();

    if !staying_about_deps.is_empty() {
        raise(
            SafetyTier::Unsafe,
            "required by staying active mod(s)".into(),
        );
        evidence.push(EvidenceItem {
            tone: EvidenceTone::Danger,
            text: format!(
                "Required by staying active mod(s): {}",
                format_name_sample(&staying_about_deps, 3)
            ),
        });
    }

    // Check undocumented `.NET` AssemblyRef dependencies from staying active mods:
    // - Hard refs (TypeDef.Extends / InterfaceImpl) cause boot-time ReflectionTypeLoadException -> Unsafe.
    // - Soft refs (method-body only) are typically guarded optional compat patches -> informational Note.
    let mut hard_code_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut soft_code_deps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (asm_lower, asm_orig) in &st.defined_assemblies {
        if is_system_or_runtime_assembly(asm_lower) {
            continue;
        }
        if st.cand.is_pending_removal && asm_cache.staying_provided.contains(asm_lower) {
            continue;
        }
        if let Some(ref_mods) = asm_cache.staying_hard_refs.get(asm_lower) {
            let filtered: Vec<String> = ref_mods
                .iter()
                .filter(|m| {
                    *m != &st.cand.mod_name && !staying_about_deps.iter().any(|a| a == *m)
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                hard_code_deps.insert(asm_orig.clone(), filtered);
            }
        }
        if let Some(ref_mods) = asm_cache.staying_soft_refs.get(asm_lower) {
            let filtered: Vec<String> = ref_mods
                .iter()
                .filter(|m| {
                    *m != &st.cand.mod_name && !staying_about_deps.iter().any(|a| a == *m)
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                soft_code_deps.insert(asm_orig.clone(), filtered);
            }
        }
    }
    if !hard_code_deps.is_empty() {
        raise(
            SafetyTier::Unsafe,
            "staying mod DLL(s) inherit types from this mod".into(),
        );
        for (asm, mods) in hard_code_deps.iter().take(2) {
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Danger,
                text: format!(
                    "Undocumented DLL dependency: {} inherits types from {asm}.dll",
                    format_name_sample(mods, 3)
                ),
            });
        }
    }
    if !soft_code_deps.is_empty() {
        for (asm, mods) in soft_code_deps.iter().take(2) {
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Note,
                text: format!(
                    "Soft DLL compat reference: {} references {asm}.dll",
                    format_name_sample(mods, 3)
                ),
            });
        }
    }

    if !also_removing_deps.is_empty() {
        raise(
            SafetyTier::LikelySafe,
            "dependent mod(s) are also pending removal and should be removed together".into(),
        );
        evidence.push(EvidenceItem {
            tone: EvidenceTone::Note,
            text: format!(
                "Dependent mod(s) also pending removal (remove together): {}",
                format_name_sample(&also_removing_deps, 3)
            ),
        });
    }

    // ─── Layer 2: Static Def / Patch / DLL Summary ───
    let structural_defs: Vec<_> = st
        .xml
        .defs
        .iter()
        .filter(|d| d.risk == DefRisk::Structural)
        .collect();
    let persistent_defs: Vec<_> = st
        .xml
        .defs
        .iter()
        .filter(|d| d.risk == DefRisk::Persistent)
        .collect();
    let transient_defs: Vec<_> = st
        .xml
        .defs
        .iter()
        .filter(|d| d.risk == DefRisk::Transient)
        .collect();
    let onetime_comps: Vec<&str> = st
        .dlls
        .iter()
        .flat_map(|d| d.one_time_components.iter().map(|c| c.full_name.as_str()))
        .collect();
    let entity_saveables: Vec<&str> = st
        .dlls
        .iter()
        .flat_map(|d| d.entity_saveables.iter().map(|c| c.full_name.as_str()))
        .collect();
    let sneaky_scribe: Vec<&str> = st
        .dlls
        .iter()
        .flat_map(|d| d.sneaky_scribe_methods.iter().map(String::as_str))
        .collect();
    let injects_vanilla_comps =
        st.xml.vanilla_comp_patch_ops > 0 || st.dlls.iter().any(|d| d.injects_vanilla_comps);
    let custom_structural_patches = st.xml.custom_structural_patch_ops > 0;
    let unreadable_dlls = st.dlls.iter().filter(|d| d.unreadable).count();

    // ─── Layer 3: Save-File Cross-Reference ───
    let checked_save = save_scan.map(|s| s.save_name.clone());
    let in_save = save_scan.map(|s| save_contains_package(&s.meta_mod_ids, &pkg_lower));

    if let Some(save) = save_scan {
        if in_save == Some(false) {
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Good,
                text: format!("Not present in {} (0 save impact)", save.save_name),
            });
        } else {
            // Collect exact hits in `<game>` for this mod.
            let mut structural_hits: Vec<(String, usize)> = Vec::new();
            let mut persistent_hits: Vec<(String, usize)> = Vec::new();
            let mut transient_hits: Vec<(String, usize)> = Vec::new();
            let mut bookkeeping_hits: Vec<(String, usize)> = Vec::new();
            let mut entity_class_hits: Vec<(String, usize)> = Vec::new();
            let mut onetime_class_hits: Vec<(String, usize)> = Vec::new();

            for (def_name, risk) in &st.searchable_defs {
                if let Some(&cnt) = save.def_hits.get(def_name)
                    && cnt > 0
                {
                    match risk {
                        DefRisk::Structural => structural_hits.push((def_name.clone(), cnt)),
                        DefRisk::Persistent => {
                            // Other mods' component tables (trade prices and the
                            // like) name defs without anything existing in the world.
                            let in_components =
                                save.component_def_hits.get(def_name).copied().unwrap_or(0);
                            if cnt > in_components {
                                persistent_hits.push((def_name.clone(), cnt - in_components));
                            } else {
                                bookkeeping_hits.push((def_name.clone(), cnt));
                            }
                        }
                        DefRisk::Transient => transient_hits.push((def_name.clone(), cnt)),
                        DefRisk::NeverSaved => {}
                    }
                }
            }
            for cls in &st.entity_classes {
                if let Some(&cnt) = save.class_hits.get(cls)
                    && cnt > 0
                {
                    entity_class_hits.push((cls.clone(), cnt));
                }
            }
            for cls in &st.onetime_classes {
                if let Some(&cnt) = save.class_hits.get(cls)
                    && cnt > 0
                {
                    onetime_class_hits.push((cls.clone(), cnt));
                }
            }

            structural_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            persistent_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            transient_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            bookkeeping_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            entity_class_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            onetime_class_hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            if !structural_hits.is_empty() {
                raise(
                    SafetyTier::Unsafe,
                    format!("structural Def references exist in {}", save.save_name),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Danger,
                    text: format!(
                        "Structural references in {}: {}",
                        save.save_name,
                        format_hit_sample(&structural_hits, 4)
                    ),
                });
            }
            if !persistent_hits.is_empty() {
                raise(
                    SafetyTier::Unsafe,
                    format!("active entities from this mod exist in {}", save.save_name),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Danger,
                    text: format!(
                        "Active entities in {}: {}",
                        save.save_name,
                        format_hit_sample(&persistent_hits, 4)
                    ),
                });
            }
            if !entity_class_hits.is_empty() {
                raise(
                    SafetyTier::Unsafe,
                    format!("saved C# entity classes exist in {}", save.save_name),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Danger,
                    text: format!(
                        "Saved C# entity classes in {}: {}",
                        save.save_name,
                        format_hit_sample(&entity_class_hits, 3)
                    ),
                });
            }

            // One-time load warnings (MapComponent/GameComponent/WorldComponent + Transient Defs)
            // are treated as Safe per user preference, while still reported transparently.
            if !onetime_class_hits.is_empty() {
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: format!(
                        "One-time load warning in {} (auto-cleaned on re-save): {}",
                        save.save_name,
                        format_hit_sample(&onetime_class_hits, 3)
                    ),
                });
            }
            if !bookkeeping_hits.is_empty() {
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: format!(
                        "Only named in other mods' records in {} (e.g. trade price tables; one load error, then dropped): {}",
                        save.save_name,
                        format_hit_sample(&bookkeeping_hits, 3)
                    ),
                });
            }
            if !transient_hits.is_empty() {
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: format!(
                        "Transient references in {} (auto-cleaned on re-save): {}",
                        save.save_name,
                        format_hit_sample(&transient_hits, 3)
                    ),
                });
            }

            // Evaluate unhit static signals when the mod IS present in the save.
            if !sneaky_scribe.is_empty() {
                raise(
                    SafetyTier::Risky,
                    "custom Harmony Scribe_* save hooks can write opaque save fields".into(),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Warn,
                    text: format!(
                        "Custom Harmony Scribe_* save hook(s): {}",
                        format_str_sample(&sneaky_scribe, 2)
                    ),
                });
            }
            if !structural_defs.is_empty() && structural_hits.is_empty() {
                raise(
                    SafetyTier::Risky,
                    "defines structural world/anatomy/ideology Defs that may hold indirect references".into(),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Warn,
                    text: format!(
                        "Defines {} structural Def(s) ({}); 0 direct hits in {}, indirect world refs possible",
                        structural_defs.len(),
                        format_def_types(&structural_defs),
                        save.save_name
                    ),
                });
            }
            if custom_structural_patches {
                raise(
                    SafetyTier::Risky,
                    "XML patches inject custom components or structural fields into existing Defs".into(),
                );
                for note in &st.xml.structural_patch_notes {
                    evidence.push(EvidenceItem {
                        tone: EvidenceTone::Warn,
                        text: note.clone(),
                    });
                }
            }
            if (!persistent_defs.is_empty() || !entity_saveables.is_empty())
                && persistent_hits.is_empty()
                && entity_class_hits.is_empty()
            {
                raise(
                    SafetyTier::LikelySafe,
                    format!(
                        "defines saveable content/classes, though none of it exists in the world of {}",
                        save.save_name
                    ),
                );
                let mut parts = Vec::new();
                if !persistent_defs.is_empty() {
                    parts.push(format!(
                        "{} persistent Def(s) ({})",
                        persistent_defs.len(),
                        format_def_types(&persistent_defs)
                    ));
                }
                if !entity_saveables.is_empty() {
                    parts.push(format!(
                        "{} entity class(es) ({})",
                        entity_saveables.len(),
                        format_str_sample(&entity_saveables, 2)
                    ));
                }
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: format!(
                        "Defines {}, but none of it exists in the world of {}",
                        parts.join(" and "),
                        save.save_name
                    ),
                });
            }
            if injects_vanilla_comps {
                raise(
                    SafetyTier::LikelySafe,
                    "injects vanilla RimWorld component(s) onto existing Defs (no custom save classes)".into(),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: "Injects vanilla RimWorld component(s) onto existing Defs; no custom saveable classes".into(),
                });
            }
            if unreadable_dlls > 0 {
                raise(
                    SafetyTier::Risky,
                    "contains an assembly that could not be parsed statically".into(),
                );
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Warn,
                    text: format!(
                        "{unreadable_dlls} assembly file(s) could not be parsed statically"
                    ),
                });
            }
        }
    } else {
        // ─── Static-Only Mode (no save selected or no saves found) ───
        if !structural_defs.is_empty() {
            if !entity_saveables.is_empty() || !persistent_defs.is_empty() {
                raise(
                    SafetyTier::Unsafe,
                    "defines structural world/anatomy/ideology Defs alongside saveable content (static-only)".into(),
                );
            } else {
                raise(
                    SafetyTier::Risky,
                    "defines structural world/anatomy/ideology Defs (no save checked)".into(),
                );
            }
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Danger,
                text: format!(
                    "Defines {} structural Def(s): {}",
                    structural_defs.len(),
                    format_def_types(&structural_defs)
                ),
            });
        }
        if !sneaky_scribe.is_empty() {
            raise(
                SafetyTier::Risky,
                "custom Harmony Scribe_* save hooks can write opaque save fields".into(),
            );
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Warn,
                text: format!(
                    "Custom Harmony Scribe_* save hook(s): {}",
                    format_str_sample(&sneaky_scribe, 2)
                ),
            });
        }
        if !entity_saveables.is_empty() {
            raise(
                SafetyTier::Risky,
                "defines saveable C# entity classes (no save checked to verify usage)".into(),
            );
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Warn,
                text: format!(
                    "Defines {} saveable entity class(es): {}",
                    entity_saveables.len(),
                    format_str_sample(&entity_saveables, 3)
                ),
            });
        }
        if !persistent_defs.is_empty() {
            raise(
                SafetyTier::Risky,
                "defines persistent content Defs (no save checked to verify usage)".into(),
            );
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Warn,
                text: format!(
                    "Defines {} persistent Def(s): {}",
                    persistent_defs.len(),
                    format_def_types(&persistent_defs)
                ),
            });
        }
        if custom_structural_patches {
            raise(
                SafetyTier::Risky,
                "XML patches inject custom components or structural fields into existing Defs".into(),
            );
            for note in &st.xml.structural_patch_notes {
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Warn,
                    text: note.clone(),
                });
            }
        }
        if injects_vanilla_comps {
            raise(
                SafetyTier::LikelySafe,
                "injects vanilla RimWorld component(s) onto existing Defs".into(),
            );
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Note,
                text: "Injects vanilla RimWorld component(s) onto existing Defs".into(),
            });
        }
        if !onetime_comps.is_empty() {
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Note,
                text: format!(
                    "Defines {} global/map component(s) (one-time load error, auto-cleaned on re-save)",
                    onetime_comps.len()
                ),
            });
        }
        if !transient_defs.is_empty() && persistent_defs.is_empty() && structural_defs.is_empty() {
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Note,
                text: format!(
                    "Defines {} transient Def(s) ({})",
                    transient_defs.len(),
                    format_def_types(&transient_defs)
                ),
            });
        }
        if unreadable_dlls > 0 {
            raise(
                SafetyTier::Risky,
                "contains an assembly that could not be parsed statically".into(),
            );
            evidence.push(EvidenceItem {
                tone: EvidenceTone::Warn,
                text: format!(
                    "{unreadable_dlls} assembly file(s) could not be parsed statically"
                ),
            });
        }
    }

    // ─── Layer 4: Author Intent Safety Floor & Corroboration ───
    let affects_selected_save = in_save != Some(false);
    if let Some(note) = &st.author_note {
        match note {
            AuthorRemovalNote::ExplicitlyUnsafe { quote } => {
                if affects_selected_save {
                    raise(
                        SafetyTier::Risky,
                        "mod author explicitly warns against mid-save removal".into(),
                    );
                }
                evidence.push(EvidenceItem {
                    tone: if affects_selected_save {
                        EvidenceTone::Warn
                    } else {
                        EvidenceTone::Note
                    },
                    text: format!("Author note: \"{quote}\""),
                });
            }
            AuthorRemovalNote::Caution { quote } => {
                if affects_selected_save {
                    raise(
                        SafetyTier::LikelySafe,
                        "mod author notes removal caveats".into(),
                    );
                }
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Note,
                    text: format!("Author note: \"{quote}\""),
                });
            }
            AuthorRemovalNote::ExplicitlySafe { quote } => {
                evidence.push(EvidenceItem {
                    tone: EvidenceTone::Good,
                    text: format!("Author states safe to remove: \"{quote}\""),
                });
            }
        }
    }

    // Add positive clean-bill-of-health evidence when nothing risky was found.
    if evidence.is_empty() || (tier == SafetyTier::Safe && !evidence.iter().any(|e| e.tone == EvidenceTone::Good)) {
        if !st.xml.has_any_code_or_xml() && st.xml.has_assets {
            evidence.insert(
                0,
                EvidenceItem {
                    tone: EvidenceTone::Good,
                    text: "Assets only (textures/audio/languages) · 0 DLLs · 0 Defs · 0 Patches".into(),
                },
            );
        } else if st.dlls.is_empty()
            && persistent_defs.is_empty()
            && structural_defs.is_empty()
            && !injects_vanilla_comps
            && !custom_structural_patches
        {
            evidence.insert(
                0,
                EvidenceItem {
                    tone: EvidenceTone::Good,
                    text: format!(
                        "No DLLs or persistent Defs ({} cosmetic/scalar XML patch{})",
                        st.xml.scalar_patch_ops,
                        if st.xml.scalar_patch_ops == 1 { "" } else { "es" }
                    ),
                },
            );
        } else if entity_saveables.is_empty()
            && sneaky_scribe.is_empty()
            && persistent_defs.is_empty()
            && structural_defs.is_empty()
            && !injects_vanilla_comps
            && !custom_structural_patches
        {
            let config_only = st.dlls.iter().map(|d| d.config_types).sum::<usize>();
            let detail = if config_only > 0 {
                "Runtime/Harmony code + ModSettings config only (no save-breaking classes)"
            } else {
                "Runtime/Harmony code only (no save-breaking classes or persistent Defs)"
            };
            evidence.insert(
                0,
                EvidenceItem {
                    tone: EvidenceTone::Good,
                    text: detail.into(),
                },
            );
        }
    }

    let why = if tier == SafetyTier::Safe {
        if in_save == Some(false) {
            format!(
                "Safe because this mod is not present in {} and has no staying dependents.",
                checked_save.as_deref().unwrap_or("the selected save")
            )
        } else if !onetime_comps.is_empty() || !transient_defs.is_empty() {
            "Safe — no save-breaking entities or staying dependents (at most a one-time load warning auto-cleaned on re-save).".into()
        } else {
            "Safe — no save-bound classes, persistent Defs, or staying dependents found.".into()
        }
    } else {
        format!("Rated {} because {}.", tier.label(), tier_reasons.join("; "))
    };

    let summary = evidence
        .first()
        .map(|e| e.text.clone())
        .unwrap_or_else(|| why.clone());

    SafetyReport {
        workshop_id: st.cand.workshop_id,
        tier,
        checked_save,
        why,
        summary,
        evidence,
    }
}

fn save_contains_package(meta_mod_ids: &HashSet<String>, pkg_lower: &str) -> bool {
    if meta_mod_ids.contains(pkg_lower) {
        return true;
    }
    if let Some(base) = pkg_lower.strip_suffix("_steam") {
        if meta_mod_ids.contains(base) {
            return true;
        }
    } else if meta_mod_ids.contains(&format!("{pkg_lower}_steam")) {
        return true;
    }
    false
}

fn format_name_sample(names: &[String], max: usize) -> String {
    let shown: Vec<&str> = names.iter().take(max).map(String::as_str).collect();
    if names.len() > max {
        format!("{} +{} more", shown.join(", "), names.len() - max)
    } else {
        shown.join(", ")
    }
}

fn format_str_sample(names: &[&str], max: usize) -> String {
    let shown: Vec<&str> = names.iter().take(max).copied().collect();
    if names.len() > max {
        format!("{} +{} more", shown.join(", "), names.len() - max)
    } else {
        shown.join(", ")
    }
}

fn format_hit_sample(hits: &[(String, usize)], max: usize) -> String {
    let shown: Vec<String> = hits
        .iter()
        .take(max)
        .map(|(n, c)| format!("{n} ({c}×)"))
        .collect();
    if hits.len() > max {
        format!("{} +{} more", shown.join(", "), hits.len() - max)
    } else {
        shown.join(", ")
    }
}

fn format_def_types(defs: &[&xml_inspect::FoundDef]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for d in defs {
        let short = d.def_type.rsplit('.').next().unwrap_or(&d.def_type);
        *counts.entry(short).or_insert(0) += 1;
    }
    let mut items: Vec<(&str, usize)> = counts.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    items
        .into_iter()
        .take(3)
        .map(|(t, n)| if n > 1 { format!("{t} ×{n}") } else { t.to_string() })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_mods::{ModDependency, ModSource};
    use std::fs;
    use tempfile::tempdir;

    fn make_mod(dir: &Path, pkg: &str, name: &str, wid: u64, deps: &[&str]) -> LocalModInfo {
        fs::create_dir_all(dir.join("About")).unwrap();
        LocalModInfo {
            package_id: pkg.to_string(),
            name: name.to_string(),
            author: "Author".into(),
            description: String::new(),
            supported_versions: vec!["1.6".into()],
            dependencies: deps
                .iter()
                .map(|d| ModDependency {
                    package_id: (*d).to_string(),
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
                    mod_name: l.name.clone(),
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
                mod_name: "Warned Mod".into(),
                folder_path: mod_a_dir,
                is_pending_removal: true,
                workshop_description: Some("Safe to add, NOT safe to remove mid-save.".into()),
            },
            RemovalCandidate {
                workshop_id: 11,
                package_id: "test.not_in_save".into(),
                mod_name: "Not In Save".into(),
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

    #[test]
    #[ignore = "Manual diagnostic against local RimWorld installation and saves"]
    fn diagnostic_on_local_rimworld_sample_mods() {
        let cfg = crate::config::Config::default();
        let paths = cfg.resolve_paths();
        let mods_cfg = ModsConfig::load(&paths.mods_config_path).unwrap();
        let target_ver = mods_cfg.major_minor();
        let index = LocalModIndex::scan_for_version(&paths, target_ver.as_deref());
        let sample_wids: &[u64] = &[
            761421485,  // Allow Tool
            2920418046, // Alpha Animals Retexture
            2413156320, // Apparel Tainted Only When Corpse Rots
            3798550391, // Better Vomit - Continued
            2164584341, // Bodyparts Rot
            3788718474, // Colony Epitaph
            3611982780, // Configurable Dynamic Weapon Cooldown
            3798549519, // Skunks - Continued
            3798550797, // StarFix - Continued
            3015087560, // Vehicle Framework - All Vehicles Renamable
            2009463077, // Harmony (test AssemblyRef!)
        ];
        let candidates: Vec<RemovalCandidate> = sample_wids
            .iter()
            .filter_map(|wid| index.by_workshop_id.get(wid))
            .map(|l| RemovalCandidate {
                workshop_id: l.workshop_id.unwrap(),
                package_id: l.package_id.clone(),
                mod_name: l.name.clone(),
                folder_path: l.folder_path.clone(),
                is_pending_removal: true,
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
        let elapsed = t0.elapsed();
        println!(
            "Analyzed {} mods against {:?} in {:.2?}:",
            candidates.len(),
            batch.scanned_save,
            elapsed
        );
        for c in &candidates {
            let rep = &batch.reports[&c.workshop_id];
            println!("  {:44} => {:11} | {}", c.mod_name, rep.tier.label(), rep.summary);
            for ev in &rep.evidence {
                println!("      [{:?}] {}", ev.tone, ev.text);
            }
        }
    }
}
