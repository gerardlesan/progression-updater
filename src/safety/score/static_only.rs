use super::{
    Verdict, def_types, defs_of, injects_vanilla_comps, save_hook_methods, str_sample,
    unreadable_files,
};
use crate::safety::xml_inspect::DefRisk;
use crate::safety::{CandidateStatic, EvidenceTone, SafetyTier};

// ─── Layer 2: no save to check ───

pub(super) fn static_only(st: &CandidateStatic, v: &mut Verdict) {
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
    let save_hooks = save_hook_methods(st);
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
    unreadable_files(st, v);
}

