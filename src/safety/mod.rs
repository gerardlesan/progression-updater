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

use crate::model::ids::{PackageId, PackageSet};
use crate::rimworld::local_mods::{LocalModIndex, read_about_description};
use crate::rimworld::mods_config::ModsConfig;
use author_intent::{AuthorRemovalNote, detect_author_removal_note};
use active::Leaving;
use dotnet::{DllInspection, inspect_dll};
use load_folders::resolve_active_load_folders_checked;
use save_scan::{SaveScanOutput, scan_save_file};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use xml_inspect::{DefRisk, XmlInspection, inspect_active_folders_in_root};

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
    pub package_id: PackageId,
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
    let mut duplicate_entries: Vec<(u64, String)> = Vec::new();
    let candidates: Vec<RemovalCandidate> = candidates
        .iter()
        .filter(|c| {
            let kept = local_index
                .by_workshop_id
                .get(&c.workshop_id)
                .and_then(|info| local_index.staying_copy(info, |w| leaving.contains(&w)));
            match kept {
                Some(kept) => {
                    duplicate_entries.push((c.workshop_id, kept.name.clone()));
                    false
                }
                None => true,
            }
        })
        .cloned()
        .collect();

    let target_ver = mods_config.major_minor();
    let pending: PackageSet = candidates
        .iter()
        .filter(|c| c.is_pending_removal)
        .map(|c| c.package_id.clone())
        .collect();
    let fingerprint = active_fingerprint(mods_config, local_index);
    let index = match index {
        Some(index) if index.fingerprint == fingerprint => index,
        _ => Arc::new(ActiveIndex::build(fingerprint, mods_config, local_index, target_ver.as_deref())),
    };

    if candidates.is_empty() {
        for (wid, kept_name) in duplicate_entries {
            reports.insert(wid, Arc::new(duplicate_report(&kept_name, None)));
        }
        let result = SafetyBatchResult {
            reports,
            available_saves,
            scanned_save: None,
        };
        return (result, index);
    }

    let active_pkgs: PackageSet = mods_config.active_mods.iter().cloned().collect();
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
    let save_scan_failed = match (chosen_save, &save_scan) {
        (Some(chosen), None) => Some(chosen.file_name.as_str()),
        _ => None,
    };
    let grids = save_scan
        .as_ref()
        .map(|save| grid_sightings(&statics, &index, save))
        .unwrap_or_default();

    let context = score::Context {
        declared_dependents: &declared_dependents,
        pending: &pending,
        index: &index,
        save: save_scan.as_ref(),
        save_scan_failed,
        grids: &grids,
    };
    for (wid, kept_name) in duplicate_entries {
        reports.insert(
            wid,
            Arc::new(duplicate_report(&kept_name, scanned_save.as_deref())),
        );
    }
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

/// Canonical (`_steam`-stripped) `packageId` -> active mods declaring it in
/// `modDependencies` (`(PackageId, display name)`).
fn declared_dependents(
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
) -> HashMap<String, Vec<(PackageId, String)>> {
    let mut out: HashMap<String, Vec<(PackageId, String)>> = HashMap::new();
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.get_by_package(pkg) {
            for dep in &info.dependencies {
                out.entry(dep.package_id.base_without_steam().to_string())
                    .or_default()
                    .push((info.package_id.clone(), info.name.clone()));
            }
        }
    }
    out
}

fn duplicate_report(
    kept_name: &str,
    scanned_save: Option<&str>,
) -> SafetyReport {
    SafetyReport {
        tier: SafetyTier::Safe,
        checked_save: scanned_save.map(str::to_string),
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

fn inspect_candidates_parallel(
    candidates: &[RemovalCandidate],
    target_version: Option<&str>,
    active_packages: &PackageSet,
    index: &ActiveIndex,
    pending: &PackageSet,
) -> Vec<CandidateStatic> {
    crate::util::parallel::parallel_map(candidates, 6, |c| {
        inspect_one_candidate(c, target_version, active_packages, index, pending)
    })
}

fn inspect_one_candidate(
    cand: &RemovalCandidate,
    target_version: Option<&str>,
    active_packages: &PackageSet,
    index: &ActiveIndex,
    pending: &PackageSet,
) -> CandidateStatic {
    let (folders, unreadable_lf) =
        resolve_active_load_folders_checked(&cand.folder_path, target_version, active_packages);
    let mut xml = inspect_active_folders_in_root(Some(&cand.folder_path), &folders, active_packages);
    if let Some(lf) = unreadable_lf
        && !xml.unreadable_xml.contains(&lf)
    {
        xml.unreadable_xml.insert(0, lf);
    }
    let dlls: Vec<DllInspection> = xml.dlls.iter().map(|d| inspect_dll(&d.value)).collect();
    let leaving = Leaving {
        pending,
        candidate: &cand.package_id,
    };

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
        if let Some(info) = local_index.get_by_package(pkg) {
            info.folder_path.hash(&mut hasher);
            info.disk_time_updated.hash(&mut hasher);
            info.disk_size.hash(&mut hasher);
        }
    }
    hasher.finish()
}

#[cfg(test)]
mod tests;
