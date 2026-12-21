use super::*;
use crate::model::ids::{PackageId, PackageSet};
use crate::safety::RemovalCandidate;
use crate::safety::active::ActiveIndex;
use crate::safety::dotnet::DllInspection;
use crate::safety::save_scan::SaveScanOutput;
use crate::safety::xml_inspect::XmlInspection;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

fn bare_candidate(pkg: &str, dlls: Vec<DllInspection>) -> CandidateStatic {
    CandidateStatic {
        cand: RemovalCandidate {
            workshop_id: 999,
            package_id: PackageId::new(pkg),
            folder_path: PathBuf::from("/tmp/fake-mod"),
            is_pending_removal: true,
            workshop_description: None,
        },
        xml: XmlInspection::default(),
        dlls,
        author_note: None,
        searchable_defs: HashMap::new(),
        shared_defs: Vec::new(),
        onetime_classes: HashSet::new(),
        entity_classes: HashSet::new(),
        other_classes: HashSet::new(),
        defined_assemblies: Vec::new(),
    }
}

fn empty_ctx<'a>(
    declared: &'a HashMap<String, Vec<(PackageId, String)>>,
    pending: &'a PackageSet,
    index: &'a ActiveIndex,
    grids: &'a HashMap<String, GridSighting>,
) -> Context<'a> {
    Context {
        declared_dependents: declared,
        pending,
        index,
        save: None,
        save_scan_failed: None,
        grids,
    }
}

#[test]
fn unreadable_dll_produces_identical_risky_verdict_with_filename_in_static_and_save_modes() {
    let declared = HashMap::new();
    let pending: PackageSet = [PackageId::new("author.broken")].into_iter().collect();
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate(
        "author.broken",
        vec![DllInspection {
            file_name: Some("BrokenNative.dll".to_string()),
            unreadable: true,
            ..Default::default()
        }],
    );

    let static_rep = score_candidate(&st, &empty_ctx(&declared, &pending, &index, &grids));
    assert_eq!(static_rep.tier, SafetyTier::Risky);
    assert!(
        static_rep
            .evidence
            .iter()
            .any(|e| e.text.contains("BrokenNative.dll"))
    );

    let mut save = SaveScanOutput::default();
    save.meta_mod_ids.insert(PackageId::new("author.broken_steam"));
    let mut save_ctx = empty_ctx(&declared, &pending, &index, &grids);
    save_ctx.save = Some(&save);

    let save_rep = score_candidate(&st, &save_ctx);
    assert_eq!(save_rep.tier, SafetyTier::Risky);
    assert!(
        save_rep
            .evidence
            .iter()
            .any(|e| e.text.contains("BrokenNative.dll"))
    );
}

#[test]
fn unreadable_xml_produces_identical_risky_verdict_in_static_and_save_modes() {
    let declared = HashMap::new();
    let pending: PackageSet = [PackageId::new("author.badxml")].into_iter().collect();
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let mut st = bare_candidate("author.badxml", Vec::new());
    st.xml.unreadable_xml = vec!["LoadFolders.xml".into(), "Defs/Broken.xml".into()];

    let static_rep = score_candidate(&st, &empty_ctx(&declared, &pending, &index, &grids));
    assert_eq!(static_rep.tier, SafetyTier::Risky);
    assert!(
        static_rep
            .evidence
            .iter()
            .any(|e| e.text.contains("LoadFolders.xml") && e.text.contains("Defs/Broken.xml"))
    );

    let mut save = SaveScanOutput::default();
    save.meta_mod_ids.insert(PackageId::new("author.badxml"));
    let mut save_ctx = empty_ctx(&declared, &pending, &index, &grids);
    save_ctx.save = Some(&save);

    let save_rep = score_candidate(&st, &save_ctx);
    assert_eq!(save_rep.tier, SafetyTier::Risky);
    assert!(
        save_rep
            .evidence
            .iter()
            .any(|e| e.text.contains("LoadFolders.xml") && e.text.contains("Defs/Broken.xml"))
    );
}

#[test]
fn declared_dependents_match_across_steam_suffix_variants() {
    let mut declared: HashMap<String, Vec<(PackageId, String)>> = HashMap::new();
    declared.insert(
        "author.lib".to_string(),
        vec![(PackageId::new("author.consumer"), "Consumer Mod".to_string())],
    );
    let pending: PackageSet = [PackageId::new("author.lib_steam")].into_iter().collect();
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate("author.lib_steam", Vec::new());

    let rep = score_candidate(&st, &empty_ctx(&declared, &pending, &index, &grids));
    assert_eq!(rep.tier, SafetyTier::Unsafe);
    assert!(
        rep.evidence
            .iter()
            .any(|e| e.text.contains("Consumer Mod"))
    );
}

#[test]
fn mod_absent_from_save_short_circuits_static_unsettled_warnings() {
    let declared = HashMap::new();
    let pending: PackageSet = [PackageId::new("author.neverloaded")].into_iter().collect();
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate(
        "author.neverloaded",
        vec![DllInspection {
            file_name: Some("Skipped.dll".to_string()),
            unreadable: true,
            ..Default::default()
        }],
    );

    let mut save = SaveScanOutput::default();
    save.meta_mod_ids.insert(PackageId::new("ludeon.rimworld"));
    let mut ctx = empty_ctx(&declared, &pending, &index, &grids);
    ctx.save = Some(&save);

    let rep = score_candidate(&st, &ctx);
    assert_eq!(rep.tier, SafetyTier::Safe);
    assert!(
        rep.evidence
            .iter()
            .any(|e| e.text.contains("Not present in"))
    );
}

#[test]
fn failed_save_scan_surfaces_explicit_fallback_warning() {
    let declared = HashMap::new();
    let pending: PackageSet = [PackageId::new("author.mod")].into_iter().collect();
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate("author.mod", Vec::new());

    let mut ctx = empty_ctx(&declared, &pending, &index, &grids);
    ctx.save_scan_failed = Some("CorruptColony.rws");

    let rep = score_candidate(&st, &ctx);
    assert!(
        rep.evidence.iter().any(|e| {
            e.tone == EvidenceTone::Warn && e.text.contains("CorruptColony.rws")
        }),
        "expected explicit warning disclosing save scan fallback, got: {:?}",
        rep.evidence
    );
}
