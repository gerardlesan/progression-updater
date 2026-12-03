use crate::config::ResolvedPaths;
use crate::mods_config::ModOrderHints;
use anyhow::Result;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModSource {
    Dlc,
    Local,
    Workshop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDependency {
    pub package_id: String,
    pub display_name: Option<String>,
    pub steam_workshop_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LocalModInfo {
    pub package_id: String,
    pub name: String,
    pub author: String,
    pub description: String,
    pub supported_versions: Vec<String>,
    pub dependencies: Vec<ModDependency>,
    pub load_after: Vec<String>,
    pub load_before: Vec<String>,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub preview_image_path: Option<PathBuf>,
}

impl LocalModInfo {
    pub fn order_hints(&self) -> ModOrderHints {
        ModOrderHints {
            package_id: self.package_id.clone(),
            load_after: self.load_after.clone(),
            load_before: self.load_before.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LocalModIndex {
    pub by_workshop_id: HashMap<u64, LocalModInfo>,
    pub by_package_id: HashMap<String, LocalModInfo>,
    pub all_installed: Vec<LocalModInfo>,
}

impl LocalModIndex {
    pub fn scan(paths: &ResolvedPaths) -> Self {
        let mut index = Self::default();

        // 1. Official Data/ (Core + DLCs)
        if paths.rimworld_data_dir.is_dir() {
            for entry in read_dir_sorted(&paths.rimworld_data_dir) {
                if let Some(info) = parse_mod_folder(&entry, ModSource::Dlc, None) {
                    index.insert(info);
                }
            }
        }

        // 2. Local RimWorld/Mods/
        if paths.local_mods_dir.is_dir() {
            for entry in read_dir_sorted(&paths.local_mods_dir) {
                if let Some(info) = parse_mod_folder(&entry, ModSource::Local, None) {
                    index.insert(info);
                }
            }
        }

        // 3. Steam Workshop content/294100/<id>
        if paths.workshop_content_dir.is_dir() {
            for entry in read_dir_sorted(&paths.workshop_content_dir) {
                let Some(name) = entry.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Ok(wid) = name.parse::<u64>() else {
                    continue;
                };
                if let Some(info) = parse_mod_folder(&entry, ModSource::Workshop, Some(wid)) {
                    index.insert(info);
                }
            }
        }

        index
    }

    fn insert(&mut self, info: LocalModInfo) {
        if let Some(wid) = info.workshop_id {
            self.by_workshop_id.insert(wid, info.clone());
        }
        // Prefer DLC > Local > Workshop if duplicate packageIds exist, or keep first non-empty
        self.by_package_id
            .entry(info.package_id.clone())
            .or_insert_with(|| info.clone());
        self.all_installed.push(info);
    }
}

fn read_dir_sorted(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

pub fn find_about_xml(mod_dir: &Path) -> Option<PathBuf> {
    // Fast path for standard capitalization
    let fast = mod_dir.join("About").join("About.xml");
    if fast.is_file() {
        return Some(fast);
    }
    let about_dir = find_child_ci(mod_dir, "about")?;
    find_child_ci(&about_dir, "about.xml").filter(|p| p.is_file())
}

pub fn find_preview_image(mod_dir: &Path) -> Option<PathBuf> {
    let about_dir = find_child_ci(mod_dir, "about")?;
    for name in ["preview.png", "preview.jpg", "preview.jpeg", "preview.webp"] {
        if let Some(p) = find_child_ci(&about_dir, name)
            && p.is_file()
        {
            return Some(p);
        }
    }
    None
}

fn find_child_ci(dir: &Path, target_lower: &str) -> Option<PathBuf> {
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

pub fn parse_mod_folder(
    mod_dir: &Path,
    source: ModSource,
    workshop_id: Option<u64>,
) -> Option<LocalModInfo> {
    let about_path = find_about_xml(mod_dir)?;
    let raw = fs::read_to_string(&about_path).ok()?;
    let mut info = parse_about_xml(&raw, source, workshop_id, mod_dir).ok()?;
    info.preview_image_path = find_preview_image(mod_dir);
    Some(info)
}

pub fn parse_about_xml(
    raw: &str,
    source: ModSource,
    workshop_id: Option<u64>,
    folder_path: &Path,
) -> Result<LocalModInfo> {
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut path_stack: Vec<String> = Vec::new();
    let mut package_id = String::new();
    let mut name = String::new();
    let mut author = String::new();
    let mut description = String::new();
    let mut supported_versions = Vec::new();
    let mut load_after = Vec::new();
    let mut load_before = Vec::new();
    let mut dependencies: Vec<ModDependency> = Vec::new();

    let mut cur_dep_pkg = String::new();
    let mut cur_dep_name = String::new();
    let mut cur_dep_url = String::new();
    let mut in_dep_li = false;

    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" && is_inside_deps(&path_stack) {
                    in_dep_li = true;
                    cur_dep_pkg.clear();
                    cur_dep_name.clear();
                    cur_dep_url.clear();
                }
                path_stack.push(tag);
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" && in_dep_li {
                    in_dep_li = false;
                    let pkg = cur_dep_pkg.trim().to_ascii_lowercase();
                    if !pkg.is_empty() && !dependencies.iter().any(|d| d.package_id == pkg) {
                        dependencies.push(ModDependency {
                            package_id: pkg,
                            display_name: (!cur_dep_name.trim().is_empty())
                                .then(|| cur_dep_name.trim().to_string()),
                            steam_workshop_url: (!cur_dep_url.trim().is_empty())
                                .then(|| cur_dep_url.trim().to_string()),
                        });
                    }
                }
                if let Some(pos) = path_stack.iter().rposition(|t| t == &tag) {
                    path_stack.truncate(pos);
                } else {
                    path_stack.pop();
                }
            }
            Ok(Event::Text(e)) => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let depth = path_stack.len();
                if in_dep_li {
                    if let Some(last) = path_stack.last().map(String::as_str) {
                        match last {
                            "packageid" => cur_dep_pkg.push_str(trimmed),
                            "displayname" => cur_dep_name.push_str(trimmed),
                            "steamworkshopurl" => cur_dep_url.push_str(trimmed),
                            _ => {}
                        }
                    }
                    continue;
                }

                if depth == 2 && path_stack[0] == "modmetadata" {
                    match path_stack[1].as_str() {
                        "packageid" if package_id.is_empty() => {
                            package_id = trimmed.to_ascii_lowercase();
                        }
                        "name" if name.is_empty() => name = trimmed.to_string(),
                        "author" if author.is_empty() => author = trimmed.to_string(),
                        "description" if description.is_empty() => {
                            description = trimmed.to_string()
                        }
                        _ => {}
                    }
                } else if path_stack.last().map(String::as_str) == Some("li") {
                    if has_ancestor(&path_stack, "supportedversions") {
                        supported_versions.push(trimmed.to_string());
                    } else if has_ancestor(&path_stack, "loadafter")
                        || has_ancestor(&path_stack, "loadafterbyversion")
                    {
                        load_after.push(trimmed.to_ascii_lowercase());
                    } else if has_ancestor(&path_stack, "loadbefore")
                        || has_ancestor(&path_stack, "loadbeforebyversion")
                    {
                        load_before.push(trimmed.to_ascii_lowercase());
                    }
                }
            }
            Ok(Event::CData(e)) => {
                let text = String::from_utf8_lossy(e.as_ref()).into_owned();
                let trimmed = text.trim();
                if !trimmed.is_empty() && path_stack.len() == 2 && path_stack[0] == "modmetadata" {
                    if path_stack[1] == "description" && description.is_empty() {
                        description = trimmed.to_string();
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if package_id.is_empty() {
        // Fallback to folder name if malformed About.xml omits packageId
        package_id = folder_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_ascii_lowercase();
    }
    if name.is_empty() {
        name = package_id.clone();
    }

    dedup_preserve(&mut supported_versions);
    dedup_preserve(&mut load_after);
    dedup_preserve(&mut load_before);

    Ok(LocalModInfo {
        package_id,
        name,
        author,
        description,
        supported_versions,
        dependencies,
        load_after,
        load_before,
        source,
        workshop_id,
        preview_image_path: None,
    })
}

fn is_inside_deps(stack: &[String]) -> bool {
    stack.last().map(String::as_str) == Some("moddependencies")
        || (stack.len() >= 2 && stack[stack.len() - 2] == "moddependenciesbyversion")
}

fn has_ancestor(stack: &[String], tag: &str) -> bool {
    stack.iter().any(|t| t == tag)
}

fn dedup_preserve(v: &mut Vec<String>) {
    let mut seen = HashSet::new();
    v.retain(|s| seen.insert(s.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_about_xml_with_bom_and_versioned_lists() {
        let xml = "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>
<ModMetaData>
  <name>Allow Tool</name>
  <author>UnlimitedHugs</author>
  <packageId>UnlimitedHugs.AllowTool</packageId>
  <supportedVersions>
    <li>1.5</li>
    <li>1.6</li>
  </supportedVersions>
  <modDependencies>
    <li>
      <packageId>brrainz.harmony</packageId>
      <displayName>Harmony</displayName>
      <steamWorkshopUrl>https://steamcommunity.com/sharedfiles/filedetails/?id=2009463077</steamWorkshopUrl>
    </li>
  </modDependencies>
  <loadAfterByVersion>
    <v1.6>
      <li>Ludeon.RimWorld</li>
      <li>brrainz.harmony</li>
    </v1.6>
  </loadAfterByVersion>
  <loadBefore>
    <li>taranchuk.performanceoptimizer</li>
  </loadBefore>
  <description>A collection of useful tools.</description>
</ModMetaData>";

        let info = parse_about_xml(
            xml,
            ModSource::Workshop,
            Some(761421485),
            Path::new("/tmp/761421485"),
        )
        .unwrap();

        assert_eq!(info.package_id, "unlimitedhugs.allowtool");
        assert_eq!(info.name, "Allow Tool");
        assert_eq!(info.author, "UnlimitedHugs");
        assert_eq!(info.supported_versions, vec!["1.5", "1.6"]);
        assert_eq!(info.dependencies.len(), 1);
        assert_eq!(info.dependencies[0].package_id, "brrainz.harmony");
        assert_eq!(info.load_after, vec!["ludeon.rimworld", "brrainz.harmony"]);
        assert_eq!(info.load_before, vec!["taranchuk.performanceoptimizer"]);
    }

    #[test]
    fn finds_case_insensitive_about_xml() {
        let tmp = tempdir().unwrap();
        let mod_dir = tmp.path().join("12345");
        fs::create_dir_all(mod_dir.join("about")).unwrap();
        fs::write(
            mod_dir.join("about").join("about.xml"),
            "<ModMetaData><packageId>test.lower</packageId><name>Lower Mod</name></ModMetaData>",
        )
        .unwrap();

        let info = parse_mod_folder(&mod_dir, ModSource::Workshop, Some(12345)).unwrap();
        assert_eq!(info.package_id, "test.lower");
        assert_eq!(info.name, "Lower Mod");
    }
}
