//! Removal Safety Evidence Engine for RimWorld mods.
//!
//! Rates what removing a mod from the current game would break, from four
//! kinds of evidence:
//! 1. **Dependents** — remaining mods that declare it (`About.xml`), inherit
//!    from its assemblies, or build their defs on its parents and classes
//!    ([`active::ActiveIndex`]).
//! 2. **Static content** — its active defs, patches and assemblies, used when
//!    no save is checked and to explain what a save hit means.
//! 3. **The save** — every reference to a def or C# type only this mod
//!    provides, weighed by where it sits ([`save_scan::Place`]).
//! 4. **Author intent** — removal notes in `About.xml` or on the Workshop.
//!
//! Only what no remaining mod still provides counts: a def or assembly that a
//! remaining mod (or Core) also ships stays loaded after the removal. Every
//! question is asked for one scenario: all pending removals plus the
//! candidate leave ([`active::Leaving`]).

pub mod active;
pub mod author_intent;
pub mod dotnet;
pub mod load_folders;
pub mod save_scan;
mod score;
pub mod xml_inspect;

pub use save_scan::{SaveFileInfo, discover_saves};
pub use active::ActiveIndex;

use crate::local_mods::{LocalModIndex, LocalModInfo, read_about_description};
use crate::mods_config::ModsConfig;
use crate::state_store::WorkshopItemMeta;
use author_intent::{AuthorRemovalNote, detect_author_removal_note};
use active::Leaving;
use dotnet::{DllInspection, inspect_dll};
use load_folders::resolve_active_load_folders;
use save_scan::{SaveScanOutput, scan_save_file};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use xml_inspect::{DefRisk, XmlInspection, inspect_active_folders};

/// Four-tier removal safety rating, ordered safest (0) to unsafest (3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SafetyTier {
    /// 1/4 dots — green. Clean removal (or at most a harmless one-time load warning).
    Safe = 0,
    /// 2/4 dots — yellowish green. Could leave things in a save, but this one holds none
    /// of them (at most settings and records name them).
    LikelySafe = 1,
    /// 3/4 dots — light orange. Pawns lose traits/hediffs/abilities, off-map world pawns lose
    /// items, staying defs lose entries, the save cannot settle it, or the author warns.
    Risky = 2,
    /// 4/4 dots — metallic red. Things in the world would be lost, or remaining mods need it.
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

/// Inputs for a single removal candidate to be analyzed.
#[derive(Debug, Clone)]
pub struct RemovalCandidate {
    pub workshop_id: u64,
    pub package_id: String,
    pub folder_path: PathBuf,
    /// True if this mod is a Delta pending removal (vs a Hidden removal the user plans to keep).
    pub is_pending_removal: bool,
    pub workshop_description: Option<String>,
}

/// A def a save can reference that only this candidate provides.
#[derive(Debug, Clone, Copy)]
struct SearchableDef {
    risk: DefRisk,
    /// A race or pawn kind: pawns of it cannot load without it.
    is_race: bool,
}

/// Everything known about one candidate before its save is checked.
struct CandidateStatic {
    cand: RemovalCandidate,
    xml: XmlInspection,
    dlls: Vec<DllInspection>,
    author_note: Option<AuthorRemovalNote>,
    /// Defs only this mod provides that a save can reference.
    searchable_defs: HashMap<String, SearchableDef>,
    /// Defs a remaining mod also provides, so they stay loaded.
    shared_defs: Vec<String>,
    /// Its game/map/world component types (one-time load warning when gone).
    onetime_classes: HashSet<String>,
    /// Its types for objects RimWorld cannot rebuild without them (things,
    /// world objects, precepts, …).
    entity_classes: HashSet<String>,
    /// Its other types a save could name, which load as their vanilla base.
    other_classes: HashSet<String>,
    /// Lowercased and original names of the assemblies it ships.
    defined_assemblies: Vec<(String, String)>,
}

/// Runs the full safety analysis for `candidates`. `index` is reused when it
/// was built from the same active mods and files, and the index used is
/// returned so the caller can keep it for the next run.
pub fn analyze_removals(
    candidates: &[RemovalCandidate],
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    saves_dir: &Path,
    save_selection: &SaveSelection,
    index: Option<Arc<ActiveIndex>>,
) -> (SafetyBatchResult, Arc<ActiveIndex>) {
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
    let mut reports: HashMap<u64, Arc<SafetyReport>> = HashMap::new();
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
                    reports.insert(c.workshop_id, Arc::new(report));
                    false
                }
                None => true,
            }
        })
        .cloned()
        .collect();

    let target_ver = mods_config.major_minor();
    let pending: HashSet<String> = candidates
        .iter()
        .filter(|c| c.is_pending_removal)
        .map(|c| c.package_id.to_ascii_lowercase())
        .collect();
    let fingerprint = active_fingerprint(mods_config, local_index);
    let index = match index {
        Some(index) if index.fingerprint == fingerprint => index,
        _ => Arc::new(ActiveIndex::build(fingerprint, mods_config, local_index, target_ver.as_deref())),
    };

    if candidates.is_empty() {
        let result = SafetyBatchResult {
            reports,
            available_saves: available_saves.clone(),
            scanned_save: chosen_save.map(|s| s.file_name.clone()),
        };
        return (result, index);
    }

    let active_pkgs: HashSet<String> = mods_config
        .active_mods
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let declared_dependents = declared_dependents(mods_config, local_index);
    let statics = inspect_candidates_parallel(&candidates, target_ver.as_deref(), &active_pkgs, &index, &pending);

    // One pass over the save for every candidate's defs and types.
    let mut wanted_defs: HashSet<String> = HashSet::new();
    let mut wanted_classes: HashSet<String> = HashSet::new();
    for st in &statics {
        wanted_defs.extend(st.searchable_defs.keys().cloned());
        wanted_classes.extend(st.onetime_classes.iter().cloned());
        wanted_classes.extend(st.entity_classes.iter().cloned());
        wanted_classes.extend(st.other_classes.iter().cloned());
    }
    let save_scan: Option<SaveScanOutput> =
        chosen_save.and_then(|s| scan_save_file(&s.path, &wanted_defs, &wanted_classes));
    let scanned_save = save_scan.as_ref().map(|s| s.save_name.clone());
    let grids = save_scan
        .as_ref()
        .map(|save| grid_sightings(&statics, &index, save))
        .unwrap_or_default();

    let context = score::Context {
        declared_dependents: &declared_dependents,
        pending: &pending,
        index: &index,
        save: save_scan.as_ref(),
        grids: &grids,
    };
    for st in &statics {
        reports.insert(st.cand.workshop_id, Arc::new(score::score_candidate(st, &context)));
    }

    let result = SafetyBatchResult {
        reports,
        available_saves,
        scanned_save,
    };
    (result, index)
}

/// What a save's grids show about one grid-stored def.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GridSighting {
    /// Its short hash fills this many cells.
    Cells(usize),
    /// Its hash depends on how RimWorld broke a tie with another def, and a
    /// hash it could hold is in use: the grid cannot say whose cells they are.
    Ambiguous,
}

/// Short hashes as RimWorld assigns them within one def family
/// (`ShortHashGiver`): defs in defName order each take their natural hash or,
/// when that is taken (or 0, which means "empty"), the next free one.
struct ShortHashes {
    assigned: HashMap<String, u16>,
    /// How many defs of the family share each natural hash.
    natural_count: HashMap<u16, usize>,
}

impl ShortHashes {
    fn assign(names: &HashSet<String>) -> Self {
        let mut sorted: Vec<&String> = names.iter().collect();
        // RimWorld sorts with .NET's culture-aware comparer; ordinal order can
        // differ only between tied names, which `sighting` treats as ambiguous.
        sorted.sort();
        let mut taken: HashSet<u16> = HashSet::new();
        let mut assigned = HashMap::new();
        let mut natural_count: HashMap<u16, usize> = HashMap::new();
        for name in sorted {
            let natural = save_scan::short_hash(name);
            *natural_count.entry(natural).or_insert(0) += 1;
            let mut hash = natural;
            while hash == 0 || taken.contains(&hash) {
                hash = hash.wrapping_add(1);
            }
            taken.insert(hash);
            assigned.insert(name.clone(), hash);
        }
        ShortHashes { assigned, natural_count }
    }

    /// What `cells` say about `name`: certain when it kept its own, unshared
    /// natural hash; otherwise ambiguous if any hash from its natural one to
    /// its assigned one is in use.
    fn sighting(&self, name: &str, cells: &HashMap<u16, usize>) -> Option<GridSighting> {
        let natural = save_scan::short_hash(name);
        let assigned = *self.assigned.get(name)?;
        let tied = self.natural_count.get(&natural).copied().unwrap_or(0) > 1;
        if assigned == natural && !tied {
            return cells.get(&natural).map(|&n| GridSighting::Cells(n));
        }
        let mut hash = natural;
        loop {
            if hash != 0 && cells.contains_key(&hash) {
                return Some(GridSighting::Ambiguous);
            }
            if hash == assigned {
                return None;
            }
            hash = hash.wrapping_add(1);
        }
    }
}

/// Grid evidence for every grid-stored def the candidates would take away,
/// against every def of its family loaded now: the set RimWorld hashed when
/// the save was written.
fn grid_sightings(statics: &[CandidateStatic], index: &ActiveIndex, save: &SaveScanOutput) -> HashMap<String, GridSighting> {
    let mut hashes: HashMap<&str, ShortHashes> = HashMap::new();
    let mut out = HashMap::new();
    for d in statics.iter().flat_map(|st| &st.xml.defs) {
        let compressed = (xml_inspect::def_family(&d.def_type) == "ThingDef" && index.save_compressible(d))
            .then_some(save_scan::Grid::CompressedThings);
        for grid in d.grids.iter().chain(compressed.as_ref()) {
            let Some(cells) = save.grid_cells.get(grid) else { continue };
            let family = grid.def_family();
            let hashes = hashes.entry(family).or_insert_with(|| {
                let empty = HashSet::new();
                ShortHashes::assign(index.grid_family_defs.get(family).unwrap_or(&empty))
            });
            let Some(sighting) = hashes.sighting(&d.def_name, cells) else { continue };
            // A def in several grids (rock and deep resource) adds up; any
            // ambiguity makes the whole sighting ambiguous.
            let merged = match (out.get(&d.def_name), sighting) {
                (Some(GridSighting::Cells(a)), GridSighting::Cells(b)) => GridSighting::Cells(a + b),
                (Some(GridSighting::Ambiguous), _) | (_, GridSighting::Ambiguous) => GridSighting::Ambiguous,
                (None, s) => s,
            };
            out.insert(d.def_name.clone(), merged);
        }
    }
    out
}

/// `packageId` -> active mods declaring it in `modDependencies` (lowercased
/// package, name).
fn declared_dependents(mods_config: &ModsConfig, local_index: &LocalModIndex) -> HashMap<String, Vec<(String, String)>> {
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.by_package_id.get(pkg) {
            for dep in &info.dependencies {
                out.entry(dep.package_id.to_ascii_lowercase())
                    .or_default()
                    .push((info.package_id.to_ascii_lowercase(), info.name.clone()));
            }
        }
    }
    out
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
        folder_path: local.folder_path.clone(),
        is_pending_removal,
        workshop_description,
    }
}

fn inspect_candidates_parallel(
    candidates: &[RemovalCandidate],
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
    index: &ActiveIndex,
    pending: &HashSet<String>,
) -> Vec<CandidateStatic> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 6);
    let chunk_size = candidates.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        let handles: Vec<_> = candidates
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|c| inspect_one_candidate(c, target_version, active_packages, index, pending))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
    })
}

fn inspect_one_candidate(
    cand: &RemovalCandidate,
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
    index: &ActiveIndex,
    pending: &HashSet<String>,
) -> CandidateStatic {
    let folders = resolve_active_load_folders(&cand.folder_path, target_version, active_packages);
    let xml = inspect_active_folders(&folders, active_packages);
    let dlls: Vec<DllInspection> = xml.dlls.iter().map(|d| inspect_dll(&d.value)).collect();
    let me = cand.package_id.to_ascii_lowercase();
    let leaving = Leaving { pending, candidate: &me };

    let about_desc = read_about_description(&cand.folder_path);
    let author_note = detect_author_removal_note(
        cand.workshop_description.as_deref(),
        (!about_desc.trim().is_empty()).then_some(about_desc.as_str()),
    );

    // Defs the removal would take away, keeping each name's worst risk.
    let mut searchable_defs: HashMap<String, SearchableDef> = HashMap::new();
    let mut shared_defs: HashSet<String> = HashSet::new();
    let explicit = xml.defs.iter().map(|d| (xml_inspect::def_family(&d.def_type), &d.def_name, d.risk, d.is_race));
    let implicit = xml.implicit_defs.iter().map(|d| ("ThingDef", &d.def_name, d.risk, false));
    for (family, name, risk, is_race) in explicit.chain(implicit) {
        // Very short names match unrelated text too often to be evidence.
        if risk == DefRisk::NeverSaved || name.len() < 3 {
            continue;
        }
        if ActiveIndex::still_provided(&index.defs, &xml_inspect::def_key(family, name), &leaving) {
            shared_defs.insert(name.clone());
            continue;
        }
        let entry = searchable_defs.entry(name.clone()).or_insert(SearchableDef { risk, is_race });
        entry.risk = entry.risk.max(risk);
        entry.is_race |= is_race;
    }

    let mut onetime_classes = HashSet::new();
    let mut entity_classes = HashSet::new();
    let mut other_classes = HashSet::new();
    let mut defined_assemblies = Vec::new();
    let mut seen_asm = HashSet::new();
    for dll in &dlls {
        if let Some(asm) = &dll.assembly_name {
            let lower = asm.to_ascii_lowercase();
            if seen_asm.insert(lower.clone()) {
                defined_assemblies.push((lower, asm.clone()));
            }
        }
        let exclusive = |t: &&String| !ActiveIndex::still_provided(&index.types, t, &leaving);
        onetime_classes.extend(dll.one_time_components.iter().map(|c| &c.full_name).filter(exclusive).cloned());
        entity_classes.extend(dll.entity_saveables.iter().map(|c| &c.full_name).filter(exclusive).cloned());
        other_classes.extend(dll.scribe_types.iter().filter(exclusive).cloned());
    }
    other_classes.retain(|t| !onetime_classes.contains(t) && !entity_classes.contains(t));

    let mut shared_defs: Vec<String> = shared_defs.into_iter().collect();
    shared_defs.sort();
    CandidateStatic {
        cand: cand.clone(),
        xml,
        dlls,
        author_note,
        searchable_defs,
        shared_defs,
        onetime_classes,
        entity_classes,
        other_classes,
        defined_assemblies,
    }
}

/// Identifies the active mods and their files: the index is rebuilt when a
/// mod is enabled, disabled or updated on disk.
fn active_fingerprint(mods_config: &ModsConfig, local_index: &LocalModIndex) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    mods_config.version.hash(&mut hasher);
    for pkg in &mods_config.active_mods {
        pkg.to_ascii_lowercase().hash(&mut hasher);
        if let Some(info) = local_index.by_package_id.get(pkg) {
            info.folder_path.hash(&mut hasher);
            info.disk_time_updated.hash(&mut hasher);
            info.disk_size.hash(&mut hasher);
        }
    }
    hasher.finish()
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
                active_mods: self.active.clone(),
                known_expansions: vec![],
            };
            let saves = self.tmp.path().join("Saves");
            let (batch, _) = analyze_removals(&[cand], &mods_config, &self.index, &saves, &SaveSelection::AutoLatest, None);
            batch.reports[&wid].clone()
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
            inspect_active_folders(&[folder], &HashSet::new())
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
        let cfg = crate::config::Config::default();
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

}
