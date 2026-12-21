use super::*;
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
            package_id: pkg.to_string(),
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
    declared: &'a HashMap<String, Vec<(String, String)>>,
    pending: &'a HashSet<String>,
    index: &'a ActiveIndex,
    grids: &'a HashMap<String, GridSighting>,
) -> Context<'a> {
    Context {
        declared_dependents: declared,
        pending,
        index,
        save: None,
        grids,
    }
}

#[test]
fn unreadable_dll_produces_identical_risky_verdict_in_static_and_save_modes() {
    let declared = HashMap::new();
    let pending = HashSet::from(["author.broken".to_string()]);
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate(
        "author.broken",
        vec![DllInspection {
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
            .any(|e| e.text.contains("1 assembly file(s)"))
    );

    let mut save = SaveScanOutput::default();
    save.meta_mod_ids.insert("author.broken_steam".to_string());
    let mut save_ctx = empty_ctx(&declared, &pending, &index, &grids);
    save_ctx.save = Some(&save);

    let save_rep = score_candidate(&st, &save_ctx);
    assert_eq!(save_rep.tier, SafetyTier::Risky);
    assert!(
        save_rep
            .evidence
            .iter()
            .any(|e| e.text.contains("1 assembly file(s)"))
    );
}

#[test]
fn mod_absent_from_save_short_circuits_static_unsettled_warnings() {
    let declared = HashMap::new();
    let pending = HashSet::from(["author.neverloaded".to_string()]);
    let index = ActiveIndex::default();
    let grids = HashMap::new();
    let st = bare_candidate(
        "author.neverloaded",
        vec![DllInspection {
            unreadable: true,
            ..Default::default()
        }],
    );

    let mut save = SaveScanOutput::default();
    save.meta_mod_ids.insert("ludeon.rimworld".to_string());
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
