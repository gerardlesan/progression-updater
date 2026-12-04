//! Resolves the exact subfolders RimWorld loads for a mod given the active
//! game version (`major.minor`) and active `packageId` set, honoring
//! `LoadFolders.xml` (`IfModActive`, `IfModActiveAll`, `IfModNotActive`) and
//! RimWorld's default fallback layout (`Common/`, `<version>/`, root).

use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
struct FolderRule {
    rel_path: String,
    if_mod_active: Vec<String>,
    if_mod_active_all: Vec<String>,
    if_mod_not_active: Vec<String>,
}

/// Returns the ordered list of existing content directories RimWorld loads for
/// `mod_dir` under `target_version` (e.g. `Some("1.6")`) and `active_packages`
/// (lowercased package IDs).
pub fn resolve_active_load_folders(
    mod_dir: &Path,
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
) -> Vec<PathBuf> {
    if let Some(lf_path) = find_child_ci(mod_dir, "loadfolders.xml")
        && lf_path.is_file()
        && let Ok(raw) = fs::read_to_string(&lf_path)
    {
        let resolved =
            parse_load_folders_xml(&raw, mod_dir, target_version, active_packages);
        if !resolved.is_empty() {
            return resolved;
        }
    }
    default_load_folders(mod_dir, target_version)
}

fn parse_load_folders_xml(
    raw: &str,
    mod_dir: &Path,
    target_version: Option<&str>,
    active_packages: &HashSet<String>,
) -> Vec<PathBuf> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut stack: Vec<String> = Vec::new();
    let mut buckets: BTreeMap<String, Vec<FolderRule>> = BTreeMap::new();
    let mut default_bucket: Vec<FolderRule> = Vec::new();
    let mut current_rule: Option<(String, FolderRule)> = None;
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
                if let Some(pos) = stack.iter().rposition(|t| t == &tag) {
                    stack.truncate(pos);
                } else {
                    stack.pop();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let selected: Option<&Vec<FolderRule>> = pick_version_bucket(&buckets, target_version)
        .or_else(|| (!default_bucket.is_empty()).then_some(&default_bucket));

    let Some(rules) = selected else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for rule in rules {
        if !rule_matches(rule, active_packages) {
            continue;
        }
        let target = resolve_rel_path(mod_dir, &rule.rel_path);
        if target.is_dir() && seen.insert(target.clone()) {
            out.push(target);
        }
    }
    out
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

fn rule_matches(rule: &FolderRule, active_packages: &HashSet<String>) -> bool {
    if !rule.if_mod_active.is_empty()
        && !rule
            .if_mod_active
            .iter()
            .any(|p| pkg_is_active(p, active_packages))
    {
        return false;
    }
    if !rule.if_mod_active_all.is_empty()
        && !rule
            .if_mod_active_all
            .iter()
            .all(|p| pkg_is_active(p, active_packages))
    {
        return false;
    }
    if !rule.if_mod_not_active.is_empty()
        && rule
            .if_mod_not_active
            .iter()
            .any(|p| pkg_is_active(p, active_packages))
    {
        return false;
    }
    true
}

fn pkg_is_active(pkg: &str, active_packages: &HashSet<String>) -> bool {
    if active_packages.contains(pkg) {
        return true;
    }
    // RimWorld allows `_steam` suffix matching in LoadFolders conditions.
    if let Some(base) = pkg.strip_suffix("_steam") {
        if active_packages.contains(base) {
            return true;
        }
    } else if active_packages.contains(&format!("{pkg}_steam")) {
        return true;
    }
    false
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

pub(crate) fn find_child_ci(dir: &Path, target_lower: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && name.eq_ignore_ascii_case(target_lower)
        {
            return Some(entry.path());
        }
    }
    None
}

fn parse_version_key(tag: &str) -> (u32, u32) {
    let stripped = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = stripped.split('.');
    let major = match parts.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(v) => v,
        None => return (0, 0),
    };
    let minor = match parts.next().and_then(|s| s.parse::<u32>().ok()) {
        Some(v) => v,
        None => return (0, 0),
    };
    (major, minor)
}

fn pick_version_bucket<'a, T>(
    buckets: &'a BTreeMap<String, Vec<T>>,
    target_version: Option<&str>,
) -> Option<&'a Vec<T>> {
    if buckets.is_empty() {
        return None;
    }
    if let Some(target) = target_version {
        let tk = parse_version_key(target);
        if let Some((_, list)) = buckets.iter().find(|(k, _)| parse_version_key(k) == tk) {
            return Some(list);
        }
        if let Some((_, list)) = buckets
            .iter()
            .filter(|(k, _)| parse_version_key(k) <= tk)
            .max_by_key(|(k, _)| parse_version_key(k))
        {
            return Some(list);
        }
    }
    buckets
        .iter()
        .max_by_key(|(k, _)| parse_version_key(k))
        .map(|(_, list)| list)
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

        let active: HashSet<String> = ["ludeon.rimworld", "ludeon.rimworld.biotech"]
            .into_iter()
            .map(String::from)
            .collect();

        let folders = resolve_active_load_folders(root, Some("1.6"), &active);
        assert!(folders.contains(&root.to_path_buf()));
        assert!(folders.contains(&root.join("Common")));
        assert!(folders.contains(&root.join("1.6")));
        assert!(folders.contains(&root.join("Compat/Biotech")));
        assert!(!folders.contains(&root.join("1.5")));
        assert!(!folders.contains(&root.join("Compat/Anomaly")));
    }

    #[test]
    fn default_layout_picks_matching_version_and_skips_older_ones() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("Common")).unwrap();
        fs::create_dir_all(root.join("1.4")).unwrap();
        fs::create_dir_all(root.join("1.6")).unwrap();

        let folders = resolve_active_load_folders(root, Some("1.6"), &HashSet::new());
        assert!(folders.contains(&root.join("Common")));
        assert!(folders.contains(&root.join("1.6")));
        assert!(folders.contains(&root.to_path_buf()));
        assert!(!folders.contains(&root.join("1.4")));
    }
}
