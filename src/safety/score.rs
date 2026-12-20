//! Turns one candidate's evidence into a [`SafetyReport`].
//!
//! Each layer adds evidence lines and may raise the tier with a reason; the
//! report's `why` lists the reasons behind the final tier. With a save, the
//! save decides: static signals (patches, save hooks, saveable classes) only
//! raise the tier when there is no save to check them against. The exceptions
//! are what a save cannot show (`unsettled`): body-part indices, short-hash
//! ties, and assemblies too damaged to read.

use super::active::{ActiveIndex, Leaving};
use super::save_scan::{HitCounts, SaveScanOutput};
use super::xml_inspect::{DefRisk, FoundDef};
use super::{
    AuthorRemovalNote, CandidateStatic, EvidenceItem, EvidenceTone, GridSighting, SafetyReport,
    SafetyTier,
};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Shared inputs for scoring every candidate of one analysis.
pub(super) struct Context<'a> {
    /// `packageId` -> active mods declaring it in `modDependencies`.
    pub declared_dependents: &'a HashMap<String, Vec<(String, String)>>,
    /// Lowercased package IDs of every pending removal.
    pub pending: &'a HashSet<String>,
    pub index: &'a ActiveIndex,
    pub save: Option<&'a SaveScanOutput>,
    /// What the save's compressed grids show about grid-stored defs.
    pub grids: &'a HashMap<String, GridSighting>,
}

/// The tier, its deciding reasons, and the evidence shown to the user.
struct Verdict {
    tier: SafetyTier,
    reasons: Vec<String>,
    evidence: Vec<EvidenceItem>,
}

impl Verdict {
    fn raise(&mut self, tier: SafetyTier, reason: impl Into<String>) {
        let reason = reason.into();
        if tier > self.tier {
            self.tier = tier;
            self.reasons = vec![reason];
        } else if tier == self.tier && tier != SafetyTier::Safe && !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    fn add(&mut self, tone: EvidenceTone, text: impl Into<String>) {
        self.evidence.push(EvidenceItem {
            tone,
            text: text.into(),
        });
    }
}

pub(super) fn score_candidate(st: &CandidateStatic, cx: &Context) -> SafetyReport {
    let mut v = Verdict {
        tier: SafetyTier::Safe,
        reasons: Vec::new(),
        evidence: Vec::new(),
    };
    let me = st.cand.package_id.to_ascii_lowercase();

    dependents(st, cx, &me, &mut v);
    let in_save = match cx.save {
        Some(save) => save_evidence(st, save, cx.grids, &me, &mut v),
        None => {
            static_only(st, &mut v);
            None
        }
    };
    if !st.shared_defs.is_empty() {
        v.add(
            EvidenceTone::Good,
            format!(
                "{} def(s) also come from a staying mod and stay loaded: {}",
                st.shared_defs.len(),
                sample(&st.shared_defs, 3)
            ),
        );
    }
    author_note(st, in_save != Some(false), &mut v);
    clean_bill(st, &mut v);
    finish(st, cx, in_save, v)
}

// ─── Layer 1: what staying mods need from this one ───

fn dependents(st: &CandidateStatic, cx: &Context, me: &str, v: &mut Verdict) {
    let leaving = Leaving {
        pending: cx.pending,
        candidate: me,
    };
    // Declared in `About.xml`.
    let mut declared: BTreeSet<String> = BTreeSet::new();
    let mut also_leaving: BTreeSet<String> = BTreeSet::new();
    for (pkg, name) in cx.declared_dependents.get(me).into_iter().flatten() {
        if pkg == me {
            continue;
        }
        if cx.pending.contains(pkg) {
            also_leaving.insert(name.clone());
        } else {
            declared.insert(name.clone());
        }
    }
    if !declared.is_empty() {
        v.raise(SafetyTier::Unsafe, "required by staying active mod(s)");
        v.add(
            EvidenceTone::Danger,
            format!(
                "Required by staying active mod(s): {}",
                sample_set(&declared, 3)
            ),
        );
    }
    if !also_leaving.is_empty() {
        v.raise(
            SafetyTier::LikelySafe,
            "dependent mod(s) are also pending removal and should be removed together",
        );
        v.add(
            EvidenceTone::Note,
            format!(
                "Dependent mod(s) also pending removal (remove together): {}",
                sample_set(&also_leaving, 3)
            ),
        );
    }
    let undeclared = |users: BTreeSet<String>| -> BTreeSet<String> {
        users
            .into_iter()
            .filter(|u| !declared.contains(u))
            .collect()
    };

    // Code: staying assemblies built against this mod's assemblies.
    let mut hard: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut soft: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (lower, original) in &st.defined_assemblies {
        if ActiveIndex::still_provided(&cx.index.assemblies, lower, &leaving) {
            continue; // A staying mod ships the same assembly (Harmony, a shared library).
        }
        let users = |owners| {
            ActiveIndex::remaining(owners, lower, &leaving)
                .map(|m| m.name.clone())
                .collect()
        };
        let hard_users = undeclared(users(&cx.index.hard_assembly_refs));
        let soft_users = undeclared(users(&cx.index.soft_assembly_refs));
        if !hard_users.is_empty() {
            hard.insert(original.clone(), hard_users);
        }
        if !soft_users.is_empty() {
            soft.insert(original.clone(), soft_users);
        }
    }
    if !hard.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            "staying mod DLL(s) inherit types from this mod",
        );
    }
    for (asm, users) in hard.iter().take(2) {
        v.add(
            EvidenceTone::Danger,
            format!(
                "Undocumented DLL dependency: {} inherits types from {asm}.dll",
                sample_set(users, 3)
            ),
        );
    }
    for (asm, users) in soft.iter().take(2) {
        v.add(
            EvidenceTone::Note,
            format!(
                "Soft DLL compat reference: {} references {asm}.dll",
                sample_set(users, 3)
            ),
        );
    }

    // Data: staying defs built on this mod's parents and C# types.
    let mut breaks: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut degrades: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let parents: BTreeSet<&String> = st.xml.parent_names.iter().map(|p| &p.value).collect();
    for parent in parents {
        if ActiveIndex::still_provided(&cx.index.parents, parent, &leaving) {
            continue;
        }
        for user in ActiveIndex::remaining(&cx.index.parent_refs, parent, &leaving) {
            breaks
                .entry(user.name.clone())
                .or_default()
                .insert(format!("parent {parent}"));
        }
    }
    let types: BTreeSet<&String> = st.dlls.iter().flat_map(|d| d.scribe_types.iter()).collect();
    for ty in types {
        if ActiveIndex::still_provided(&cx.index.types, ty, &leaving) {
            continue;
        }
        for user in ActiveIndex::remaining(&cx.index.class_fields, ty, &leaving) {
            breaks
                .entry(user.name.clone())
                .or_default()
                .insert(format!("class {ty}"));
        }
        for user in ActiveIndex::remaining(&cx.index.class_items, ty, &leaving) {
            degrades
                .entry(user.name.clone())
                .or_default()
                .insert(format!("class {ty}"));
        }
    }
    breaks.retain(|user, _| !declared.contains(user));
    degrades.retain(|user, _| !declared.contains(user) && !breaks.contains_key(user));
    if !breaks.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            "staying mods' defs are built on this mod's defs or classes",
        );
        list_users(
            v,
            EvidenceTone::Danger,
            "Undeclared XML dependency",
            "uses",
            &breaks,
        );
    }
    if !degrades.is_empty() {
        v.raise(
            SafetyTier::Risky,
            "staying mods' defs list this mod's comps or extensions",
        );
        list_users(
            v,
            EvidenceTone::Warn,
            "Staying defs lose entries (startup errors)",
            "lists",
            &degrades,
        );
    }
}

/// One evidence line per staying mod (first two), then a count of the rest.
fn list_users(
    v: &mut Verdict,
    tone: EvidenceTone,
    label: &str,
    verb: &str,
    users: &BTreeMap<String, BTreeSet<String>>,
) {
    for (user, what) in users.iter().take(2) {
        v.add(
            tone,
            format!("{label}: {user} {verb} {}", sample_set(what, 2)),
        );
    }
    if users.len() > 2 {
        v.add(
            tone,
            format!("…and {} more staying mod(s)", users.len() - 2),
        );
    }
}

// ─── Layer 3: the save ───

/// References to one def, with what the def is.
struct Hit<'a> {
    name: &'a str,
    counts: HitCounts,
    is_race: bool,
}

/// Rates what the save holds of the mod. Returns whether the mod is in the
/// save's mod list at all.
fn save_evidence(
    st: &CandidateStatic,
    save: &SaveScanOutput,
    grids: &HashMap<String, GridSighting>,
    me: &str,
    v: &mut Verdict,
) -> Option<bool> {
    let save_name = &save.save_name;
    if !save_lists_package(&save.meta_mod_ids, me) {
        v.add(
            EvidenceTone::Good,
            format!("Not present in {save_name} (0 save impact)"),
        );
        return Some(false);
    }
    let (hits, ambiguous) = def_hits(st, save, grids);
    let found_defs = def_evidence(&hits, save_name, v);
    let found_classes = class_evidence(st, save, v);
    unsettled(st, &ambiguous, v);

    let saveable = st
        .searchable_defs
        .values()
        .any(|d| d.risk != DefRisk::Transient)
        || !st.entity_classes.is_empty();
    if saveable && !found_defs && !found_classes {
        v.raise(
            SafetyTier::LikelySafe,
            format!("defines saveable content/classes, though none of it exists in the world of {save_name}"),
        );
        v.add(
            EvidenceTone::Note,
            format!("Defines saveable content, but none of it exists in the world of {save_name}"),
        );
    }
    static_notes(st, v);
    Some(true)
}

/// The save's references to the defs only this mod provides, by def risk,
/// with grid cells (floors, biomes, roofs, …) counted as world references;
/// plus the grid-stored defs the grids cannot tell apart.
fn def_hits<'a>(
    st: &'a CandidateStatic,
    save: &SaveScanOutput,
    grids: &HashMap<String, GridSighting>,
) -> (HashMap<DefRisk, Vec<Hit<'a>>>, Vec<&'a str>) {
    let mut by_risk: HashMap<DefRisk, Vec<Hit>> = HashMap::new();
    let mut ambiguous = Vec::new();
    for (name, def) in &st.searchable_defs {
        let mut counts = save.def_hits.get(name).copied().unwrap_or_default();
        match grids.get(name) {
            Some(GridSighting::Cells(n)) => counts.world += n,
            Some(GridSighting::Ambiguous) => ambiguous.push(name.as_str()),
            None => {}
        }
        if counts != HitCounts::default() {
            by_risk.entry(def.risk).or_default().push(Hit {
                name,
                counts,
                is_race: def.is_race,
            });
        }
    }
    ambiguous.sort();
    (by_risk, ambiguous)
}

/// Rates def references by what the def is and where it sits. Returns
/// whether anything of the mod exists (in the world or on world pawns).
fn def_evidence(by_risk: &HashMap<DefRisk, Vec<Hit>>, save_name: &str, v: &mut Verdict) -> bool {
    let hits = |risk| by_risk.get(&risk).map(Vec::as_slice).unwrap_or(&[]);

    // Factions, ideoligions, xenotypes, bodies, biomes, floors: the world is built on them.
    let structural = hits(DefRisk::Structural);
    let structural_live = select(structural, |c| c.world + c.off_map);
    if !structural_live.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            format!("structural Def references exist in {save_name}"),
        );
        v.add(
            EvidenceTone::Danger,
            format!(
                "Structural references in {save_name}: {}",
                hit_sample(&structural_live, 4)
            ),
        );
    }

    // Things: lost from the map, or from the world pawns carrying them.
    let things = hits(DefRisk::Persistent);
    let in_world = select(things, |c| c.world);
    let off_map = select(things, |c| c.off_map);
    let off_map_races: Vec<&str> = things
        .iter()
        .filter(|h| h.is_race && h.counts.off_map > 0)
        .map(|h| h.name)
        .collect();
    if !in_world.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            format!("active entities from this mod exist in {save_name}"),
        );
        v.add(
            EvidenceTone::Danger,
            format!(
                "Active entities in {save_name}: {}",
                hit_sample(&in_world, 4)
            ),
        );
    }
    if !off_map_races.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            format!("off-map world pawns of this mod's races exist in {save_name}"),
        );
        v.add(
            EvidenceTone::Danger,
            format!(
                "World pawns of its races (they cannot load without it): {}",
                off_map_races.join(", ")
            ),
        );
    } else if in_world.is_empty() && !off_map.is_empty() {
        v.raise(
            SafetyTier::Risky,
            format!("only off-map world pawns or quests hold its things in {save_name}"),
        );
        v.add(
            EvidenceTone::Warn,
            format!(
                "Only on off-map world pawns or in quests (dropped with a load error): {}",
                hit_sample(&off_map, 3)
            ),
        );
    }

    // Traits, hediffs, genes, abilities: dropped from the pawn, which loads.
    let attributes = hits(DefRisk::Attribute);
    let on_pawns_here = select(attributes, |c| c.world);
    let on_world_pawns = select(attributes, |c| c.off_map);
    if !on_pawns_here.is_empty() {
        v.raise(
            SafetyTier::Risky,
            format!("pawns in {save_name} would lose its traits, hediffs or abilities"),
        );
        v.add(
            EvidenceTone::Warn,
            format!(
                "Pawns would lose these (dropped with a load error): {}",
                hit_sample(&on_pawns_here, 4)
            ),
        );
    } else if !on_world_pawns.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Only off-map world pawns have these (dropped with a load error): {}",
                hit_sample(&on_world_pawns, 3)
            ),
        );
    }

    let records: Vec<(&str, usize)> = structural
        .iter()
        .chain(things)
        .chain(attributes)
        .filter(|h| h.counts.world + h.counts.off_map == 0)
        .map(|h| (h.name, h.counts.records))
        .collect();
    if !records.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Only named in settings and records in {save_name} (policies, filters, other mods' tables; dropped with a load error): {}",
                hit_sample(&sorted(records), 3)
            ),
        );
    }
    let transient: Vec<(&str, usize)> = hits(DefRisk::Transient)
        .iter()
        .map(|h| (h.name, h.counts.world + h.counts.off_map + h.counts.records))
        .collect();
    if !transient.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Transient references in {save_name} (auto-cleaned on re-save): {}",
                hit_sample(&sorted(transient), 3)
            ),
        );
    }

    !structural_live.is_empty()
        || !in_world.is_empty()
        || !off_map.is_empty()
        || !on_pawns_here.is_empty()
}

/// Rates objects saved under the mod's C# types (`Class="..."`). Returns
/// whether any that RimWorld cannot rebuild exist outside settings and
/// components.
fn class_evidence(st: &CandidateStatic, save: &SaveScanOutput, v: &mut Verdict) -> bool {
    let save_name = &save.save_name;
    let entity_classes = class_hits(save, &st.entity_classes, true);
    if !entity_classes.is_empty() {
        v.raise(
            SafetyTier::Unsafe,
            format!("saved C# entity classes exist in {save_name}"),
        );
        v.add(
            EvidenceTone::Danger,
            format!(
                "Saved C# entity classes in {save_name}: {}",
                hit_sample(&entity_classes, 3)
            ),
        );
    }
    // Hediffs, abilities, needs, job drivers, verbs, …: RimWorld rebuilds
    // them as their vanilla base type or drops them, with a load error.
    let other_classes = class_hits(save, &st.other_classes, true);
    if !other_classes.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Saved as its C# classes in {save_name} (rebuilt as vanilla or dropped, with a load error): {}",
                hit_sample(&other_classes, 3)
            ),
        );
    }
    let mut component_classes = class_hits(save, &st.onetime_classes, false);
    component_classes.extend(class_hits(save, &st.onetime_classes, true));
    component_classes.extend(class_hits(save, &st.entity_classes, false));
    component_classes.extend(class_hits(save, &st.other_classes, false));
    if !component_classes.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "One-time load warning in {save_name} (auto-cleaned on re-save): {}",
                hit_sample(&component_classes, 3)
            ),
        );
    }
    !entity_classes.is_empty()
}

/// Effects of a removal that the save cannot confirm or rule out.
fn unsettled(st: &CandidateStatic, ambiguous: &[&str], v: &mut Verdict) {
    if !ambiguous.is_empty() {
        v.raise(SafetyTier::Risky, "a grid-stored def shares its short hash with another, so the save cannot tell them apart");
        v.add(
            EvidenceTone::Warn,
            format!(
                "Shares a short hash with another def, so the map/world grids cannot confirm it is unused: {}",
                str_sample(ambiguous, 3)
            ),
        );
    }
    if st.xml.body_patch_ops > 0 {
        v.raise(
            SafetyTier::Risky,
            "patches existing bodies, and saves locate body parts by index",
        );
        v.add(
            EvidenceTone::Warn,
            format!(
                "Adds or removes parts of existing bodies ({} patch operation(s)); saved injuries and implants find their body part by index, which shifts when the parts go",
                st.xml.body_patch_ops
            ),
        );
    }
    let unreadable = st.dlls.iter().filter(|d| d.unreadable).count();
    if unreadable > 0 {
        v.raise(
            SafetyTier::Risky,
            "contains an assembly that could not be parsed statically",
        );
        v.add(
            EvidenceTone::Warn,
            format!("{unreadable} assembly file(s) could not be parsed statically"),
        );
    }
}

/// Static signals that a checked save has already answered: shown, not rated.
fn static_notes(st: &CandidateStatic, v: &mut Verdict) {
    let save_hooks: Vec<&str> = st
        .dlls
        .iter()
        .flat_map(|d| d.sneaky_scribe_methods.iter().map(String::as_str))
        .collect();
    if !save_hooks.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Writes extra save fields from {} (left unread once removed; its saved objects were checked above): {}",
                if save_hooks.len() == 1 { "1 method" } else { "several methods" },
                str_sample(&save_hooks, 2)
            ),
        );
    }
    let mut seen = HashSet::new();
    for note in st
        .xml
        .structural_patch_notes
        .iter()
        .filter(|n| seen.insert(*n))
    {
        v.add(EvidenceTone::Note, note.clone());
    }
    if injects_vanilla_comps(st) {
        v.add(
            EvidenceTone::Note,
            "Injects vanilla RimWorld component(s) onto existing Defs",
        );
    }
}

// ─── Layer 2: no save to check ───

fn static_only(st: &CandidateStatic, v: &mut Verdict) {
    let structural = defs_of(st, DefRisk::Structural);
    let mut persistent = defs_of(st, DefRisk::Persistent);
    persistent.extend(defs_of(st, DefRisk::Attribute));
    let entity_classes: Vec<&str> = st.entity_classes.iter().map(String::as_str).collect();
    if !structural.is_empty() {
        if !entity_classes.is_empty() || !persistent.is_empty() {
            v.raise(
                SafetyTier::Unsafe,
                "defines structural world/anatomy/ideology Defs alongside saveable content (static-only)",
            );
        } else {
            v.raise(
                SafetyTier::Risky,
                "defines structural world/anatomy/ideology Defs (no save checked)",
            );
        }
        v.add(
            EvidenceTone::Danger,
            format!(
                "Defines {} structural Def(s): {}",
                structural.len(),
                def_types(&structural)
            ),
        );
    }
    let save_hooks: Vec<&str> = st
        .dlls
        .iter()
        .flat_map(|d| d.sneaky_scribe_methods.iter().map(String::as_str))
        .collect();
    if !save_hooks.is_empty() {
        v.raise(
            SafetyTier::Risky,
            "writes save data from code outside known saveable classes",
        );
        v.add(
            EvidenceTone::Warn,
            format!("Writes save data from: {}", str_sample(&save_hooks, 2)),
        );
    }
    if !entity_classes.is_empty() {
        v.raise(
            SafetyTier::Risky,
            "defines saveable C# entity classes (no save checked to verify usage)",
        );
        v.add(
            EvidenceTone::Warn,
            format!(
                "Defines {} saveable entity class(es): {}",
                entity_classes.len(),
                str_sample(&entity_classes, 3)
            ),
        );
    }
    if !persistent.is_empty() {
        v.raise(
            SafetyTier::Risky,
            "defines persistent content Defs (no save checked to verify usage)",
        );
        v.add(
            EvidenceTone::Warn,
            format!(
                "Defines {} persistent Def(s): {}",
                persistent.len(),
                def_types(&persistent)
            ),
        );
    }
    if st.xml.custom_structural_patch_ops > 0 {
        v.raise(
            SafetyTier::Risky,
            "XML patches inject custom components or structural fields into existing Defs",
        );
        for note in &st.xml.structural_patch_notes {
            v.add(EvidenceTone::Warn, note.clone());
        }
    }
    if injects_vanilla_comps(st) {
        v.raise(
            SafetyTier::LikelySafe,
            "injects vanilla RimWorld component(s) onto existing Defs",
        );
        v.add(
            EvidenceTone::Note,
            "Injects vanilla RimWorld component(s) onto existing Defs",
        );
    }
    if !st.onetime_classes.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Defines {} global/map component(s) (one-time load error, auto-cleaned on re-save)",
                st.onetime_classes.len()
            ),
        );
    }
    let transient = defs_of(st, DefRisk::Transient);
    if !transient.is_empty() && persistent.is_empty() && structural.is_empty() {
        v.add(
            EvidenceTone::Note,
            format!(
                "Defines {} transient Def(s) ({})",
                transient.len(),
                def_types(&transient)
            ),
        );
    }
    let unreadable = st.dlls.iter().filter(|d| d.unreadable).count();
    if unreadable > 0 {
        v.raise(
            SafetyTier::Risky,
            "contains an assembly that could not be parsed statically",
        );
        v.add(
            EvidenceTone::Warn,
            format!("{unreadable} assembly file(s) could not be parsed statically"),
        );
    }
}

// ─── Layer 4: the author's word ───

fn author_note(st: &CandidateStatic, affects_save: bool, v: &mut Verdict) {
    match &st.author_note {
        Some(AuthorRemovalNote::ExplicitlyUnsafe { quote }) => {
            if affects_save {
                v.raise(
                    SafetyTier::Risky,
                    "mod author explicitly warns against mid-save removal",
                );
            }
            let tone = if affects_save {
                EvidenceTone::Warn
            } else {
                EvidenceTone::Note
            };
            v.add(tone, format!("Author note: \"{quote}\""));
        }
        Some(AuthorRemovalNote::Caution { quote }) => {
            if affects_save {
                v.raise(SafetyTier::LikelySafe, "mod author notes removal caveats");
            }
            v.add(EvidenceTone::Note, format!("Author note: \"{quote}\""));
        }
        Some(AuthorRemovalNote::ExplicitlySafe { quote }) => {
            v.add(
                EvidenceTone::Good,
                format!("Author states safe to remove: \"{quote}\""),
            );
        }
        None => {}
    }
}

// ─── Report ───

/// A one-line clean bill of health when nothing raised the tier.
fn clean_bill(st: &CandidateStatic, v: &mut Verdict) {
    if v.tier != SafetyTier::Safe || v.evidence.iter().any(|e| e.tone == EvidenceTone::Good) {
        return;
    }
    let saveable_defs = st
        .searchable_defs
        .values()
        .any(|d| d.risk >= DefRisk::Attribute);
    let text = if !st.xml.has_any_code_or_xml() && st.xml.has_assets {
        "Assets only (textures/audio/languages) · 0 DLLs · 0 Defs · 0 Patches".to_string()
    } else if st.dlls.is_empty() && !saveable_defs {
        format!(
            "No DLLs or persistent Defs ({} cosmetic/scalar XML patch{})",
            st.xml.scalar_patch_ops,
            if st.xml.scalar_patch_ops == 1 {
                ""
            } else {
                "es"
            }
        )
    } else if st.dlls.iter().map(|d| d.config_types).sum::<usize>() > 0 {
        "Runtime/Harmony code + ModSettings config only (no save-breaking classes)".to_string()
    } else {
        "Runtime/Harmony code only (no save-breaking classes or persistent Defs)".to_string()
    };
    v.evidence.insert(
        0,
        EvidenceItem {
            tone: EvidenceTone::Good,
            text,
        },
    );
}

fn finish(st: &CandidateStatic, cx: &Context, in_save: Option<bool>, v: Verdict) -> SafetyReport {
    let checked_save = cx.save.map(|s| s.save_name.clone());
    let why = if v.tier == SafetyTier::Safe {
        if in_save == Some(false) {
            format!(
                "Safe because this mod is not present in {} and has no staying dependents.",
                checked_save.as_deref().unwrap_or("the selected save")
            )
        } else {
            "Safe — nothing in the save depends on it and no staying mod needs it (at most a one-time load warning).".into()
        }
    } else {
        format!("Rated {} because {}.", v.tier.label(), v.reasons.join("; "))
    };
    let summary = v
        .evidence
        .first()
        .map(|e| e.text.clone())
        .unwrap_or_else(|| why.clone());
    SafetyReport {
        workshop_id: st.cand.workshop_id,
        tier: v.tier,
        checked_save,
        why,
        summary,
        evidence: v.evidence,
    }
}

// ─── Helpers ───

fn injects_vanilla_comps(st: &CandidateStatic) -> bool {
    st.xml.vanilla_comp_patch_ops > 0 || st.dlls.iter().any(|d| d.injects_vanilla_comps)
}

fn defs_of(st: &CandidateStatic, risk: DefRisk) -> Vec<&FoundDef> {
    st.xml
        .defs
        .iter()
        .filter(|d| d.risk == risk && st.searchable_defs.contains_key(&d.def_name))
        .collect()
}

/// `Class="..."` hits on `classes`: live ones (world and off-map) or records.
fn class_hits<'a>(
    save: &SaveScanOutput,
    classes: &'a HashSet<String>,
    live: bool,
) -> Vec<(&'a str, usize)> {
    let hits = classes
        .iter()
        .filter_map(|c| save.class_hits.get(c).map(|h| (c.as_str(), *h)))
        .map(|(c, h)| (c, if live { h.world + h.off_map } else { h.records }))
        .filter(|(_, n)| *n > 0)
        .collect();
    sorted(hits)
}

/// Hits with a non-zero `count`, most first.
fn select<'a>(hits: &'a [Hit], count: impl Fn(&HitCounts) -> usize) -> Vec<(&'a str, usize)> {
    sorted(
        hits.iter()
            .map(|h| (h.name, count(&h.counts)))
            .filter(|(_, n)| *n > 0)
            .collect(),
    )
}

fn sorted(mut hits: Vec<(&str, usize)>) -> Vec<(&str, usize)> {
    hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    hits
}

/// Whether the save's `<modIds>` lists `pkg`, with or without `_steam`.
fn save_lists_package(meta_mod_ids: &HashSet<String>, pkg: &str) -> bool {
    let base = pkg.strip_suffix("_steam").unwrap_or(pkg);
    meta_mod_ids.contains(base) || meta_mod_ids.contains(&format!("{base}_steam"))
}

fn more(shown: Vec<String>, total: usize, max: usize) -> String {
    if total > max {
        format!("{} +{} more", shown.join(", "), total - max)
    } else {
        shown.join(", ")
    }
}

fn sample(names: &[String], max: usize) -> String {
    more(names.iter().take(max).cloned().collect(), names.len(), max)
}

fn sample_set(names: &BTreeSet<String>, max: usize) -> String {
    more(names.iter().take(max).cloned().collect(), names.len(), max)
}

fn str_sample(names: &[&str], max: usize) -> String {
    more(
        names.iter().take(max).map(|s| s.to_string()).collect(),
        names.len(),
        max,
    )
}

fn hit_sample(hits: &[(&str, usize)], max: usize) -> String {
    more(
        hits.iter()
            .take(max)
            .map(|(n, c)| format!("{n} ({c}×)"))
            .collect(),
        hits.len(),
        max,
    )
}

fn def_types(defs: &[&FoundDef]) -> String {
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
        .map(|(t, n)| {
            if n > 1 {
                format!("{t} ×{n}")
            } else {
                t.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}
