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

mod save;
mod static_only;
use save::{Hit, save_evidence};
use static_only::static_only;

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
pub(super) struct Verdict {
    tier: SafetyTier,
    reasons: Vec<String>,
    evidence: Vec<EvidenceItem>,
}

impl Verdict {
    pub(super) fn raise(&mut self, tier: SafetyTier, reason: impl Into<String>) {
        let reason = reason.into();
        if tier > self.tier {
            self.tier = tier;
            self.reasons = vec![reason];
        } else if tier == self.tier && tier != SafetyTier::Safe && !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    pub(super) fn add(&mut self, tone: EvidenceTone, text: impl Into<String>) {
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

fn finish(_st: &CandidateStatic, cx: &Context, in_save: Option<bool>, v: Verdict) -> SafetyReport {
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
        tier: v.tier,
        checked_save,
        why,
        summary,
        evidence: v.evidence,
    }
}

// ─── Helpers ───

pub(super) fn injects_vanilla_comps(st: &CandidateStatic) -> bool {
    st.xml.vanilla_comp_patch_ops > 0 || st.dlls.iter().any(|d| d.injects_vanilla_comps)
}

pub(super) fn defs_of(st: &CandidateStatic, risk: DefRisk) -> Vec<&FoundDef> {
    st.xml
        .defs
        .iter()
        .filter(|d| d.risk == risk && st.searchable_defs.contains_key(&d.def_name))
        .collect()
}

/// `Class="..."` hits on `classes`: live ones (world and off-map) or records.
pub(super) fn class_hits<'a>(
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
pub(super) fn select<'a>(hits: &'a [Hit], count: impl Fn(&HitCounts) -> usize) -> Vec<(&'a str, usize)> {
    sorted(
        hits.iter()
            .map(|h| (h.name, count(&h.counts)))
            .filter(|(_, n)| *n > 0)
            .collect(),
    )
}

pub(super) fn sorted(mut hits: Vec<(&str, usize)>) -> Vec<(&str, usize)> {
    hits.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    hits
}

/// Whether the save's `<modIds>` lists `pkg`, with or without `_steam`.
pub(super) fn save_lists_package(meta_mod_ids: &HashSet<String>, pkg: &str) -> bool {
    super::load_folders::pkg_is_active(pkg, meta_mod_ids)
}

pub(super) fn more(shown: Vec<String>, total: usize, max: usize) -> String {
    if total > max {
        format!("{} +{} more", shown.join(", "), total - max)
    } else {
        shown.join(", ")
    }
}

pub(super) fn sample(names: &[String], max: usize) -> String {
    more(names.iter().take(max).cloned().collect(), names.len(), max)
}

pub(super) fn sample_set(names: &BTreeSet<String>, max: usize) -> String {
    more(names.iter().take(max).cloned().collect(), names.len(), max)
}

pub(super) fn str_sample(names: &[&str], max: usize) -> String {
    more(
        names.iter().take(max).map(|s| s.to_string()).collect(),
        names.len(),
        max,
    )
}

pub(super) fn hit_sample(hits: &[(&str, usize)], max: usize) -> String {
    more(
        hits.iter()
            .take(max)
            .map(|(n, c)| format!("{n} ({c}×)"))
            .collect(),
        hits.len(),
        max,
    )
}

pub(super) fn def_types(defs: &[&FoundDef]) -> String {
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

pub(super) fn unreadable_dlls(st: &CandidateStatic, v: &mut Verdict) {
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

pub(super) fn save_hook_methods<'a>(st: &'a CandidateStatic) -> Vec<&'a str> {
    st.dlls
        .iter()
        .flat_map(|d| d.sneaky_scribe_methods.iter().map(String::as_str))
        .collect()
}
