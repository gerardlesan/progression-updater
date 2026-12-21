use super::{
    Verdict, class_hits, hit_sample, injects_vanilla_comps, save_hook_methods, select, sorted,
    str_sample, unreadable_files,
};
use crate::model::ids::PackageId;
use crate::safety::save_scan::{HitCounts, SaveScanOutput};
use crate::safety::xml_inspect::DefRisk;
use crate::safety::{CandidateStatic, EvidenceTone, GridSighting, SafetyTier};
use std::collections::{HashMap, HashSet};

// ─── Layer 3: the save ───

/// References to one def, with what the def is.
pub(super) struct Hit<'a> {
    pub(super) name: &'a str,
    pub(super) counts: HitCounts,
    pub(super) is_race: bool,
}

/// Rates what the save holds of the mod. Returns whether the mod is in the
/// save's mod list at all.
pub(super) fn save_evidence(
    st: &CandidateStatic,
    save: &SaveScanOutput,
    grids: &HashMap<String, GridSighting>,
    me: &PackageId,
    v: &mut Verdict,
) -> Option<bool> {
    let save_name = &save.save_name;
    if !save.meta_mod_ids.contains(me) {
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
    unreadable_files(st, v);
}


/// Static signals that a checked save has already answered: shown, not rated.
fn static_notes(st: &CandidateStatic, v: &mut Verdict) {
    let save_hooks = save_hook_methods(st);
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

