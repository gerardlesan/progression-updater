//! Resolves the exact subfolders RimWorld loads for a mod given the active
//! game version (`major.minor`) and active `packageId` set, honoring
//! `LoadFolders.xml` (`IfModActive`, `IfModActiveAll`, `IfModNotActive`) and
//! RimWorld's default fallback layout (`Common/`, `<version>/`, root).

use crate::model::ids::PackageSet;
pub(crate) use crate::util::fs::find_child_ci;
use crate::util::version::{parse_version_key, pick_version_bucket};
use crate::util::xml::{strip_bom, unwind_tag_stack};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A load condition met while any of these packages is active. Only members
/// active when it was resolved are kept, so whether content would still load
/// once some mods are gone is [`gates_hold`].
pub type Gate = Arc<[String]>;

/// A content folder RimWorld loads, and the conditions it loads under.
#[derive(Debug, Clone)]
pub struct LoadFolder {
    pub path: PathBuf,
    pub gates: Vec<Gate>,
}

/// Whether content under `gates` still loads once the packages for which
/// `gone` is true are removed.
pub fn gates_hold(gates: &[Gate], gone: impl Fn(&str) -> bool) -> bool {
    gates.iter().all(|gate| gate.iter().any(|p| !gone(p)))
}

/// The active spelling of `pkg` (lowercased), honouring RimWorld's `_steam`
/// suffix matching, or `None` when it is not active.
pub(crate) fn active_spelling(pkg: &str, active_packages: &PackageSet) -> Option<String> {
    active_packages.active_spelling(pkg).map(str::to_string)
}

/// The gate for "any of `pkgs` active", or `None` when none is.
pub(crate) fn any_of_gate(pkgs: &[String], active_packages: &PackageSet) -> Option<Gate> {
    let active: Vec<String> = pkgs
        .iter()
        .filter_map(|p| active_spelling(p, active_packages))
        .collect();
    (!active.is_empty()).then(|| Gate::from(active))
}

#[derive(Debug, Clone)]
struct FolderRule {
    rel_path: String,
    if_mod_active: Vec<String>,
    if_mod_active_all: Vec<String>,
    if_mod_not_active: Vec<String>,
}

/// Returns the ordered list of existing content directories RimWorld loads for
/// `mod_dir` under `target_version` (e.g. `Some("1.6")`) and `active_packages`,
/// plus the filename of `LoadFolders.xml` if it existed on disk but could not
/// be read or parsed.
pub fn resolve_active_load_folders_checked(
    mod_dir: &Path,
    target_version: Option<&str>,
    active_packages: &PackageSet,
) -> (Vec<LoadFolder>, Option<String>) {
    let mut unreadable_lf = None;
    if let Some(lf_path) = find_child_ci(mod_dir, "loadfolders.xml")
        && lf_path.is_file()
    {
        let lf_name = || {
            lf_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "LoadFolders.xml".to_string())
        };
        match fs::read_to_string(&lf_path) {
            Ok(raw) => {
                let (resolved, had_error) =
                    parse_load_folders_xml(&raw, mod_dir, target_version, active_packages);
                if had_error {
                    unreadable_lf = Some(lf_name());
                }
                if !resolved.is_empty() {
                    return (resolved, unreadable_lf);
                }
            }
            Err(_) => {
                unreadable_lf = Some(lf_name());
            }
        }
    }
    let fallback = default_load_folders(mod_dir, target_version)
        .into_iter()
        .map(|path| LoadFolder {
            path,
            gates: Vec::new(),
        })
        .collect();
    (fallback, unreadable_lf)
}

/// Returns the ordered list of existing content directories RimWorld loads for
/// `mod_dir` under `target_version` (e.g. `Some("1.6")`) and `active_packages`.
pub fn resolve_active_load_folders(
    mod_dir: &Path,
    target_version: Option<&str>,
    active_packages: &PackageSet,
) -> Vec<LoadFolder> {
    resolve_active_load_folders_checked(mod_dir, target_version, active_packages).0
}

fn parse_load_folders_xml(
    raw: &str,
    mod_dir: &Path,
    target_version: Option<&str>,
    active_packages: &PackageSet,
) -> (Vec<LoadFolder>, bool) {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut stack: Vec<String> = Vec::new();
    let mut buckets: BTreeMap<String, Vec<FolderRule>> = BTreeMap::new();
    let mut default_bucket: Vec<FolderRule> = Vec::new();
    let mut current_rule: Option<(String, FolderRule)> = None;
    let mut had_error = false;
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" && stack.len() == 2 && stack[0] == "loadfolders" {
                    let version_tag = stack[1].clone();
                    let rule = extract_rule_attrs(&e);
                    current_rule = Some((version_tag, rule));
                }
                stack.push(tag);
            }
            Ok(Event::Empty(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" && stack.len() == 2 && stack[0] == "loadfolders" {
                    let version_tag = stack[1].clone();
                    let mut rule = extract_rule_attrs(&e);
                    rule.rel_path = "/".to_string();
                    push_rule(&mut buckets, &mut default_bucket, version_tag, rule);
                }
            }
            Ok(Event::Text(e)) => {
                if let Some((_, ref mut rule)) = current_rule {
                    let text = match e.unescape() {
                        Ok(t) => t.into_owned(),
                        Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                    };
                    rule.rel_path.push_str(text.trim());
                }
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li"
                    && let Some((ver, rule)) = current_rule.take()
                {
                    push_rule(&mut buckets, &mut default_bucket, ver, rule);
                }
                unwind_tag_stack(&mut stack, &tag);
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                had_error = true;
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    let selected: Option<&Vec<FolderRule>> = pick_version_bucket(&buckets, target_version)
        .or_else(|| (!default_bucket.is_empty()).then_some(&default_bucket));

    let Some(rules) = selected else {
        return (Vec::new(), had_error);
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for rule in rules {
        if !rule_matches(rule, active_packages) {
            continue;
        }
        let target = resolve_rel_path(mod_dir, &rule.rel_path);
        if target.is_dir() && seen.insert(target.clone()) {
            out.push(LoadFolder {
                path: target,
                gates: rule_gates(rule, active_packages),
            });
        }
    }
    (out, had_error)
}

/// The positive conditions of a matched rule (`IfModNotActive` was already
/// decided against the active set).
fn rule_gates(rule: &FolderRule, active_packages: &PackageSet) -> Vec<Gate> {
    let any = (!rule.if_mod_active.is_empty())
        .then(|| any_of_gate(&rule.if_mod_active, active_packages))
        .flatten();
    let all = rule
        .if_mod_active_all
        .iter()
        .filter_map(|p| any_of_gate(std::slice::from_ref(p), active_packages));
    any.into_iter().chain(all).collect()
}

fn push_rule(
    buckets: &mut BTreeMap<String, Vec<FolderRule>>,
    default_bucket: &mut Vec<FolderRule>,
    version_tag: String,
    rule: FolderRule,
) {
    if version_tag == "default" {
        default_bucket.push(rule);
    } else if parse_version_key(&version_tag) != (0, 0) {
        buckets.entry(version_tag).or_default().push(rule);
    }
}

fn extract_rule_attrs(e: &quick_xml::events::BytesStart<'_>) -> FolderRule {
    let mut rule = FolderRule {
        rel_path: String::new(),
        if_mod_active: Vec::new(),
        if_mod_active_all: Vec::new(),
        if_mod_not_active: Vec::new(),
    };
    for attr in e.attributes().flatten() {
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let val = attr
            .unescape_value()
            .map(|v| v.into_owned())
            .unwrap_or_else(|_| String::from_utf8_lossy(&attr.value).into_owned());
        let pkgs: Vec<String> = val
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        match key.as_str() {
            "ifmodactive" => rule.if_mod_active.extend(pkgs),
            "ifmodactiveall" => rule.if_mod_active_all.extend(pkgs),
            "ifmodnotactive" | "ifmodnotactiveall" => rule.if_mod_not_active.extend(pkgs),
            _ => {}
        }
    }
    rule
}

fn rule_matches(rule: &FolderRule, active_packages: &PackageSet) -> bool {
    if !rule.if_mod_active.is_empty()
        && !rule
            .if_mod_active
            .iter()
            .any(|p| active_packages.contains_str(p))
    {
        return false;
    }
    if !rule.if_mod_active_all.is_empty()
        && !rule
            .if_mod_active_all
            .iter()
            .all(|p| active_packages.contains_str(p))
    {
        return false;
    }
    if !rule.if_mod_not_active.is_empty()
        && rule
            .if_mod_not_active
            .iter()
            .any(|p| active_packages.contains_str(p))
    {
        return false;
    }
    true
}

fn resolve_rel_path(mod_dir: &Path, raw: &str) -> PathBuf {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_matches('/');
    if stripped.is_empty() || stripped == "." {
        return mod_dir.to_path_buf();
    }
    let mut cur = mod_dir.to_path_buf();
    for seg in stripped.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if seg == ".." {
            continue;
        }
        let direct = cur.join(seg);
        if direct.exists() {
            cur = direct;
        } else if let Some(ci) = find_child_ci(&cur, &seg.to_ascii_lowercase()) {
            cur = ci;
        } else {
            cur = direct;
        }
    }
    cur
}

fn default_load_folders(mod_dir: &Path, target_version: Option<&str>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Common/ (if present)
    if let Some(common) = find_child_ci(mod_dir, "common")
        && common.is_dir()
        && seen.insert(common.clone())
    {
        out.push(common);
    }

    // 2. Matching numeric version subfolder (e.g. `1.6/`) or highest <= target
    let mut version_dirs: Vec<((u32, u32), PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(mod_dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str() {
                let key = parse_version_key(name);
                if key != (0, 0) {
                    version_dirs.push((key, path));
                }
            }
        }
    }
    version_dirs.sort_by_key(|(k, _)| *k);

    let chosen_ver = if let Some(target) = target_version {
        let tk = parse_version_key(target);
        version_dirs
            .iter()
            .rev()
            .find(|(k, _)| *k <= tk)
            .map(|(_, p)| p.clone())
            .or_else(|| version_dirs.last().map(|(_, p)| p.clone()))
    } else {
        version_dirs.last().map(|(_, p)| p.clone())
    };

    if let Some(ver_dir) = chosen_ver
        && seen.insert(ver_dir.clone())
    {
        out.push(ver_dir);
    }

    // 3. Mod root itself (legacy / flat mods put Defs/Assemblies/Patches directly at root)
    if mod_dir.is_dir() && seen.insert(mod_dir.to_path_buf()) {
        out.push(mod_dir.to_path_buf());
    }

    out
}



#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolves_load_folders_xml_with_conditions() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Common")).unwrap();
        fs::create_dir_all(root.join("1.5")).unwrap();
        fs::create_dir_all(root.join("1.6")).unwrap();
        fs::create_dir_all(root.join("Compat/Biotech")).unwrap();
        fs::create_dir_all(root.join("Compat/Anomaly")).unwrap();
        fs::write(
            root.join("LoadFolders.xml"),
            r#"<loadFolders>
                <v1.5>
                    <li>1.5</li>
                </v1.5>
                <v1.6>
                    <li>/</li>
                    <li>Common</li>
                    <li>1.6</li>
                    <li IfModActive="Ludeon.RimWorld.Biotech">Compat/Biotech</li>
                    <li IfModActive="Ludeon.RimWorld.Anomaly">Compat/Anomaly</li>
                </v1.6>
            </loadFolders>"#,
        )
        .unwrap();

        let active: PackageSet = ["ludeon.rimworld", "ludeon.rimworld.biotech"]
            .into_iter()
            .map(crate::model::ids::PackageId::new)
            .collect();

        let resolved = resolve_active_load_folders(root, Some("1.6"), &active);
        let folders: Vec<PathBuf> = resolved.iter().map(|f| f.path.clone()).collect();
        assert!(folders.contains(&root.to_path_buf()));
        assert!(folders.contains(&root.join("Common")));
        assert!(folders.contains(&root.join("1.6")));
        assert!(folders.contains(&root.join("Compat/Biotech")));
        assert!(!folders.contains(&root.join("1.5")));
        assert!(!folders.contains(&root.join("Compat/Anomaly")));

        // The compat folder loads only while Biotech does; the rest always.
        let compat = resolved.iter().find(|f| f.path == root.join("Compat/Biotech")).unwrap();
        assert!(!gates_hold(&compat.gates, |p| p == "ludeon.rimworld.biotech"));
        assert!(gates_hold(&compat.gates, |p| p == "some.other.mod"));
        let common = resolved.iter().find(|f| f.path == root.join("Common")).unwrap();
        assert!(gates_hold(&common.gates, |p| p == "ludeon.rimworld.biotech"));
    }

    #[test]
    fn default_layout_picks_matching_version_and_skips_older_ones() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Common")).unwrap();
        fs::create_dir_all(root.join("1.4")).unwrap();
        fs::create_dir_all(root.join("1.6")).unwrap();

        let folders: Vec<PathBuf> =
            resolve_active_load_folders(root, Some("1.6"), &PackageSet::new())
                .into_iter()
                .map(|f| f.path)
                .collect();
        assert!(folders.contains(&root.join("Common")));
        assert!(folders.contains(&root.join("1.6")));
        assert!(folders.contains(&root.to_path_buf()));
        assert!(!folders.contains(&root.join("1.4")));
    }

    #[test]
    fn non_utf8_load_folders_xml_reports_unreadable_and_falls_back() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Common")).unwrap();
        fs::write(root.join("LoadFolders.xml"), [0xff, 0xfe, b'<', b'x']).unwrap();

        let (folders, unreadable) =
            resolve_active_load_folders_checked(root, Some("1.6"), &PackageSet::new());
        assert_eq!(unreadable.as_deref(), Some("LoadFolders.xml"));
        assert!(folders.iter().any(|f| f.path == root.join("Common")));
    }
}
