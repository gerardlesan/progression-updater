use crate::model::acf::parse_installed_items;
use crate::model::ids::{PackageId, WorkshopId};
use crate::platform::paths::ResolvedPaths;
use crate::rimworld::mods_config::ModOrderHints;
use crate::util::fs::{dir_size_bytes, find_about_xml, find_child_ci, read_dir_sorted};
use crate::util::parallel::parallel_map;
use crate::util::version::{parse_version_key, pick_version_bucket};
use crate::util::xml::{strip_bom, unwind_tag_stack};
use anyhow::Result;
use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModSource {
    Dlc,
    Local,
    Workshop,
    /// Listed in `ModsConfig.xml`, but no mod folder was found on disk.
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModDependency {
    pub package_id: PackageId,
    pub display_name: Option<String>,
    pub steam_workshop_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LocalModInfo {
    pub package_id: PackageId,
    pub name: String,
    pub author: String,
    pub description: String,
    pub supported_versions: Vec<String>,
    pub dependencies: Vec<ModDependency>,
    pub load_after: Vec<String>,
    pub load_before: Vec<String>,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub folder_path: PathBuf,
    pub preview_image_path: Option<PathBuf>,
    pub disk_size: Option<u64>,
    pub disk_time_updated: Option<i64>,
}

impl LocalModInfo {
    pub fn order_hints(&self) -> ModOrderHints {
        let mut load_after = Vec::with_capacity(self.dependencies.len() + self.load_after.len());
        for dep in &self.dependencies {
            load_after.push(dep.package_id.as_str().to_string());
        }
        load_after.extend(self.load_after.iter().cloned());
        dedup_preserve(&mut load_after);
        ModOrderHints {
            package_id: self.package_id.as_str().to_string(),
            name: Some(self.name.clone()),
            load_after,
            load_before: self.load_before.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LocalModIndex {
    pub by_workshop_id: HashMap<u64, Arc<LocalModInfo>>,
    pub by_package_id: HashMap<PackageId, Arc<LocalModInfo>>,
    pub all_installed: Vec<Arc<LocalModInfo>>,
}

impl LocalModIndex {
    pub fn scan(paths: &ResolvedPaths) -> Self {
        Self::scan_for_version(paths, None)
    }

    pub fn scan_for_version(paths: &ResolvedPaths, target_version: Option<&str>) -> Self {
        let mut index = Self::default();
        let acf_meta = fs::read_to_string(paths.appworkshop_acf_path())
            .ok()
            .map(|raw| parse_installed_items(&raw))
            .unwrap_or_default();

        // 1. Official Data/ (Core + DLCs)
        if paths.rimworld_data_dir.is_dir() {
            for entry in read_dir_sorted(&paths.rimworld_data_dir) {
                if let Some(mut info) =
                    parse_mod_folder_for_version(&entry, ModSource::Dlc, None, target_version)
                {
                    info.description = String::new();
                    index.insert(info);
                }
            }
        }

        // 2. Local RimWorld/Mods/
        if paths.local_mods_dir.is_dir() {
            for entry in read_dir_sorted(&paths.local_mods_dir) {
                if let Some(mut info) =
                    parse_mod_folder_for_version(&entry, ModSource::Local, None, target_version)
                {
                    info.disk_size = dir_size_bytes(&entry);
                    info.description = String::new();
                    index.insert(info);
                }
            }
        }

        // 3. Steam Workshop content/294100/<id> (parallelized across CPU cores for fast startup)
        if paths.workshop_content_dir.is_dir() {
            let entries: Vec<(PathBuf, u64)> = read_dir_sorted(&paths.workshop_content_dir)
                .into_iter()
                .filter_map(|entry| {
                    let wid = entry.file_name()?.to_str()?.parse::<WorkshopId>().ok()?.get();
                    Some((entry, wid))
                })
                .collect();

            let parsed = parallel_map(&entries, 8, |(entry, wid)| {
                let mut info = parse_mod_folder_for_version(
                    entry,
                    ModSource::Workshop,
                    Some(*wid),
                    target_version,
                )?;
                if let Some(acf) = acf_meta.get(wid) {
                    if acf.size > 0 {
                        info.disk_size = Some(acf.size);
                    }
                    // Only use installed `timeupdated` for on-disk freshness;
                    // `latest_time_updated` is Steam's remote version and must
                    // not mask an outdated copy on disk.
                    if acf.time_updated > 0 {
                        info.disk_time_updated = Some(acf.time_updated);
                    }
                }
                // Descriptions are loaded lazily from Steam cache or About.xml
                // only for the single previewed mod, saving megabytes of RAM.
                info.description = String::new();
                Some(info)
            });
            for info in parsed.into_iter().flatten() {
                index.insert(info);
            }
        }

        index
    }

    pub fn insert(&mut self, info: LocalModInfo) {
        let arc = Arc::new(info);
        if let Some(wid) = arc.workshop_id {
            self.by_workshop_id.insert(wid, Arc::clone(&arc));
        }
        // Prefer DLC > Local > Workshop if duplicate packageIds exist, or keep first non-empty
        self.by_package_id
            .entry(arc.package_id.clone())
            .or_insert_with(|| Arc::clone(&arc));
        self.all_installed.push(arc);
    }

    /// Replaces any existing local entry with the same `package_id` across all three maps.
    pub fn upsert_local(&mut self, info: LocalModInfo) {
        self.remove_by_package_id(&info.package_id);
        let arc = Arc::new(info);
        if let Some(wid) = arc.workshop_id {
            self.by_workshop_id.insert(wid, Arc::clone(&arc));
        }
        self.by_package_id.insert(arc.package_id.clone(), Arc::clone(&arc));
        self.all_installed.push(arc);
    }

    /// Removes every entry matching `package_id` from all index maps so `all_installed` stays in sync.
    pub fn remove_by_package_id(&mut self, package_id: &PackageId) {
        self.by_package_id.remove(package_id);
        self.all_installed.retain(|m| &m.package_id != package_id);
        self.by_workshop_id.retain(|_, m| &m.package_id != package_id);
    }

    /// Another installed copy of `info`'s package ID that stays installed, i.e. is
    /// not a Workshop item for which `leaving` returns true. While one exists,
    /// removing `info` must not take the package ID out of `ModsConfig.xml`:
    /// the entry belongs to that copy too.
    pub fn staying_copy(
        &self,
        info: &LocalModInfo,
        leaving: impl Fn(u64) -> bool,
    ) -> Option<&Arc<LocalModInfo>> {
        self.all_installed.iter().find(|other| {
            !std::ptr::eq(other.as_ref(), info)
                && other.package_id == info.package_id
                && other.workshop_id != info.workshop_id
                && other.workshop_id.is_none_or(|w| !leaving(w))
        })
    }
}

/// Reads only `<description>` from a mod's `About.xml` on demand when the
/// Steam Workshop cache doesn't have a description (e.g., local or unlisted mods).
pub fn read_about_description(mod_dir: &Path) -> String {
    let Some(about_path) = find_about_xml(mod_dir) else {
        return String::new();
    };
    let Ok(raw) = fs::read_to_string(&about_path) else {
        return String::new();
    };
    parse_about_xml_for_version(&raw, ModSource::Local, None, mod_dir, None)
        .map(|info| info.description)
        .unwrap_or_default()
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

pub fn parse_mod_folder(
    mod_dir: &Path,
    source: ModSource,
    workshop_id: Option<u64>,
) -> Option<LocalModInfo> {
    parse_mod_folder_for_version(mod_dir, source, workshop_id, None)
}

pub fn parse_mod_folder_for_version(
    mod_dir: &Path,
    source: ModSource,
    workshop_id: Option<u64>,
    target_version: Option<&str>,
) -> Option<LocalModInfo> {
    let about_path = find_about_xml(mod_dir)?;
    let raw = fs::read_to_string(&about_path).ok()?;
    let mut info =
        parse_about_xml_for_version(&raw, source, workshop_id, mod_dir, target_version).ok()?;
    info.preview_image_path = find_preview_image(mod_dir);
    info.disk_time_updated = file_mtime_unix(&about_path).or_else(|| file_mtime_unix(mod_dir));
    Some(info)
}

fn file_mtime_unix(path: &Path) -> Option<i64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs() as i64)
}

#[derive(Default)]
struct AboutXmlAcc {
    path_stack: Vec<String>,
    package_id: String,
    name: String,
    author: String,
    description: String,
    supported_versions: Vec<String>,
    load_after: Vec<String>,
    load_before: Vec<String>,
    versioned_load_after: BTreeMap<String, Vec<String>>,
    versioned_load_before: BTreeMap<String, Vec<String>>,
    dependencies: Vec<ModDependency>,
    versioned_dependencies: BTreeMap<String, Vec<ModDependency>>,
    cur_dep_pkg: String,
    cur_dep_name: String,
    cur_dep_url: String,
    in_dep_li: bool,
    cur_dep_version: Option<String>,
}

impl AboutXmlAcc {
    fn on_start(&mut self, tag: String) {
        if tag == "li"
            && let Some(ver) = dep_container_version(&self.path_stack)
        {
            self.in_dep_li = true;
            self.cur_dep_version = ver;
            self.cur_dep_pkg.clear();
            self.cur_dep_name.clear();
            self.cur_dep_url.clear();
        }
        self.path_stack.push(tag);
    }

    fn on_end(&mut self, tag: &str) {
        if tag == "li" && self.in_dep_li {
            self.in_dep_li = false;
            if let Some(pkg) = PackageId::try_new(&self.cur_dep_pkg) {
                let dep = ModDependency {
                    package_id: pkg,
                    display_name: (!self.cur_dep_name.trim().is_empty())
                        .then(|| self.cur_dep_name.trim().to_string()),
                    steam_workshop_url: (!self.cur_dep_url.trim().is_empty())
                        .then(|| self.cur_dep_url.trim().to_string()),
                };
                let target_list = match self.cur_dep_version.take() {
                    Some(ver) => self.versioned_dependencies.entry(ver).or_default(),
                    None => &mut self.dependencies,
                };
                if !target_list.iter().any(|d| d.package_id == dep.package_id) {
                    target_list.push(dep);
                }
            } else {
                self.cur_dep_version = None;
            }
        }
        unwind_tag_stack(&mut self.path_stack, tag);
    }

    fn on_text(&mut self, trimmed: &str) {
        if self.in_dep_li {
            if let Some(last) = self.path_stack.last().map(String::as_str) {
                match last {
                    "packageid" => self.cur_dep_pkg.push_str(trimmed),
                    "displayname" => self.cur_dep_name.push_str(trimmed),
                    "steamworkshopurl" => self.cur_dep_url.push_str(trimmed),
                    _ => {}
                }
            }
            return;
        }
        if self.path_stack.len() == 2 && self.path_stack[0] == "modmetadata" {
            match self.path_stack[1].as_str() {
                "packageid" if self.package_id.is_empty() => {
                    self.package_id = trimmed.to_ascii_lowercase();
                }
                "name" if self.name.is_empty() => self.name = trimmed.to_string(),
                "author" if self.author.is_empty() => self.author = trimmed.to_string(),
                "description" if self.description.is_empty() => {
                    self.description = trimmed.to_string();
                }
                _ => {}
            }
        } else if self.path_stack.last().map(String::as_str) == Some("li") {
            self.on_list_item(trimmed);
        }
    }

    fn on_list_item(&mut self, trimmed: &str) {
        if has_ancestor(&self.path_stack, "supportedversions") {
            self.supported_versions.push(trimmed.to_string());
        } else if has_ancestor(&self.path_stack, "loadafter")
            || has_ancestor(&self.path_stack, "forceloadafter")
        {
            self.load_after.push(trimmed.to_ascii_lowercase());
        } else if let Some(ver) = version_child_of(&self.path_stack, "loadafterbyversion")
            .or_else(|| version_child_of(&self.path_stack, "forceloadafterbyversion"))
        {
            self.versioned_load_after
                .entry(ver)
                .or_default()
                .push(trimmed.to_ascii_lowercase());
        } else if has_ancestor(&self.path_stack, "loadbefore")
            || has_ancestor(&self.path_stack, "forceloadbefore")
        {
            self.load_before.push(trimmed.to_ascii_lowercase());
        } else if let Some(ver) = version_child_of(&self.path_stack, "loadbeforebyversion")
            .or_else(|| version_child_of(&self.path_stack, "forceloadbeforebyversion"))
        {
            self.versioned_load_before
                .entry(ver)
                .or_default()
                .push(trimmed.to_ascii_lowercase());
        }
    }

    fn into_mod_info(
        mut self,
        source: ModSource,
        workshop_id: Option<u64>,
        folder_path: &Path,
        target_version: Option<&str>,
    ) -> LocalModInfo {
        if let Some(ver_deps) = pick_version_bucket(&self.versioned_dependencies, target_version) {
            for dep in ver_deps {
                if !self.dependencies.iter().any(|d| d.package_id == dep.package_id) {
                    self.dependencies.push(dep.clone());
                }
            }
        }
        if let Some(ver_after) = pick_version_bucket(&self.versioned_load_after, target_version) {
            self.load_after.extend(ver_after.iter().cloned());
        }
        if let Some(ver_before) = pick_version_bucket(&self.versioned_load_before, target_version) {
            self.load_before.extend(ver_before.iter().cloned());
        }
        if self.package_id.is_empty() {
            self.package_id = folder_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
        }
        if self.name.is_empty() {
            self.name = self.package_id.clone();
        }
        dedup_preserve(&mut self.supported_versions);
        dedup_preserve(&mut self.load_after);
        dedup_preserve(&mut self.load_before);
        LocalModInfo {
            package_id: PackageId::new(self.package_id),
            name: self.name,
            author: self.author,
            description: self.description,
            supported_versions: self.supported_versions,
            dependencies: self.dependencies,
            load_after: self.load_after,
            load_before: self.load_before,
            source,
            workshop_id,
            folder_path: folder_path.to_path_buf(),
            preview_image_path: None,
            disk_size: None,
            disk_time_updated: None,
        }
    }
}

pub fn parse_about_xml_for_version(
    raw: &str,
    source: ModSource,
    workshop_id: Option<u64>,
    folder_path: &Path,
    target_version: Option<&str>,
) -> Result<LocalModInfo> {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    reader.config_mut().check_end_names = false;

    let mut acc = AboutXmlAcc::default();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                acc.on_start(String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase());
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                acc.on_end(&tag);
            }
            Ok(Event::Text(e)) => {
                let text = match e.unescape() {
                    Ok(t) => t.into_owned(),
                    Err(_) => String::from_utf8_lossy(e.as_ref()).into_owned(),
                };
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    acc.on_text(trimmed);
                }
            }
            Ok(Event::CData(e)) => {
                let text = String::from_utf8_lossy(e.as_ref()).into_owned();
                let trimmed = text.trim();
                if !trimmed.is_empty()
                    && acc.path_stack.len() == 2
                    && acc.path_stack[0] == "modmetadata"
                    && acc.path_stack[1] == "description"
                    && acc.description.is_empty()
                {
                    acc.description = trimmed.to_string();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(acc.into_mod_info(source, workshop_id, folder_path, target_version))
}

/// Returns `Some(None)` inside `<modDependencies>`, `Some(Some("v1.7"))` inside
/// `<modDependenciesByVersion><v1.7>`, and `None` elsewhere.
fn dep_container_version(stack: &[String]) -> Option<Option<String>> {
    if stack.last().map(String::as_str) == Some("moddependencies") {
        return Some(None);
    }
    if stack.len() >= 2 && stack[stack.len() - 2] == "moddependenciesbyversion" {
        return Some(Some(stack[stack.len() - 1].clone()));
    }
    None
}

/// Given a stack ending in `li`, returns the version tag directly under `container`
/// (e.g. `["modmetadata", "loadafterbyversion", "v1.7", "li"]` -> `Some("v1.7")`).
fn version_child_of(stack: &[String], container: &str) -> Option<String> {
    let idx = stack.iter().position(|t| t == container)?;
    let ver = stack.get(idx + 1)?;
    if ver == "li" {
        None
    } else {
        Some(ver.clone())
    }
}

/// Reads `<loadLast>` package IDs from `ferny.loadthemlast`'s `Settings.xml` (if installed),
/// combined with well-known end-of-list performance finalizers so newly added mods never
/// get placed behind mods that must load last.
pub fn load_last_packages(
    local_index: &LocalModIndex,
    target_version: Option<&str>,
) -> HashSet<String> {
    let mut bottom: HashSet<String> = [
        "vr.missilegirl",
        "krkr.rocketman",
        "notooshabby.rocketman",
        "taranchuk.performanceoptimizer",
        "dubwise.dubsperformanceanalyzer.steam",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    if let Some(ltl) = local_index.by_package_id.get("ferny.loadthemlast")
        && let Some(settings_path) = find_load_them_last_settings(&ltl.folder_path, target_version)
        && let Ok(raw) = fs::read_to_string(&settings_path)
    {
        for pkg in parse_load_last_xml(&raw) {
            bottom.insert(pkg);
        }
    }

    bottom
}

fn find_load_them_last_settings(mod_dir: &Path, target_version: Option<&str>) -> Option<PathBuf> {
    if let Some(ver) = target_version {
        let exact = mod_dir.join(ver).join("Settings.xml");
        if exact.is_file() {
            return Some(exact);
        }
    }
    // Fall back to the highest numeric version subfolder (e.g. `1.6/Settings.xml` on RimWorld 1.7)
    let mut version_dirs: Vec<((u32, u32), PathBuf)> = read_dir_sorted(mod_dir)
        .into_iter()
        .filter_map(|dir| {
            let name = dir.file_name()?.to_str()?;
            let key = parse_version_key(name);
            if key == (0, 0) {
                return None;
            }
            let cand = dir.join("Settings.xml");
            cand.is_file().then_some((key, cand))
        })
        .collect();
    version_dirs.sort_by_key(|(k, _)| *k);
    if let Some(target) = target_version {
        let target_key = parse_version_key(target);
        if let Some((_, path)) = version_dirs
            .iter()
            .rev()
            .find(|(k, _)| *k <= target_key)
        {
            return Some(path.clone());
        }
    }
    if let Some((_, path)) = version_dirs.pop() {
        return Some(path);
    }
    let root = mod_dir.join("Settings.xml");
    root.is_file().then_some(root)
}

fn parse_load_last_xml(raw: &str) -> Vec<String> {
    let content = strip_bom(raw);
    let mut reader = Reader::from_str(content);
    reader.config_mut().trim_text(true);
    let mut stack: Vec<String> = Vec::new();
    let mut out = Vec::new();
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                stack.push(String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase());
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                unwind_tag_stack(&mut stack, &tag);
            }
            Ok(Event::Text(e)) => {
                if stack.last().map(String::as_str) == Some("li")
                    && has_ancestor(&stack, "loadlast")
                    && let Ok(text) = e.unescape()
                {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        out.push(trimmed.to_ascii_lowercase());
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    out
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

        let info = parse_about_xml_for_version(
            xml,
            ModSource::Workshop,
            Some(761421485),
            Path::new("/tmp/761421485"),
            None,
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

    #[test]
    fn parses_appworkshop_acf_size_and_timeupdated() {
        let acf = r#"
"AppWorkshop"
{
	"appid"		"294100"
	"WorkshopItemsInstalled"
	{
		"2920418046"
		{
			"size"		"402654"
			"timeupdated"		"1674145427"
			"manifest"		"899060495019657045"
		}
	}
	"WorkshopItemDetails"
	{
		"3798550391"
		{
			"timeupdated"		"1740000000"
		}
	}
}
"#;
        let parsed = parse_installed_items(acf);
        assert_eq!(parsed[&2920418046].size, 402654);
        assert_eq!(parsed[&2920418046].time_updated, 1674145427);
        assert_eq!(parsed[&2920418046].manifest, "899060495019657045");
    }

    #[test]
    fn parses_force_load_tags_and_selects_matching_version_bucket() {
        let xml = r#"<ModMetaData>
  <name>Versioned Mod</name>
  <packageId>Test.Versioned</packageId>
  <forceLoadAfter><li>force.after</li></forceLoadAfter>
  <forceLoadBefore><li>force.before</li></forceLoadBefore>
  <loadAfterByVersion>
    <v1.5><li>old.v15.only</li></v1.5>
    <v1.7><li>current.v17</li></v1.7>
  </loadAfterByVersion>
  <modDependenciesByVersion>
    <v1.5><li><packageId>old.dep</packageId></li></v1.5>
    <v1.7><li><packageId>new.dep</packageId><displayName>New Dep</displayName></li></v1.7>
  </modDependenciesByVersion>
</ModMetaData>"#;

        let info = parse_about_xml_for_version(
            xml,
            ModSource::Workshop,
            Some(123),
            Path::new("/tmp/123"),
            Some("1.7"),
        )
        .unwrap();

        assert!(info.load_after.contains(&"force.after".to_string()));
        assert!(info.load_after.contains(&"current.v17".to_string()));
        assert!(!info.load_after.contains(&"old.v15.only".to_string()));
        assert_eq!(info.load_before, vec!["force.before"]);
        assert_eq!(info.dependencies.len(), 1);
        assert_eq!(info.dependencies[0].package_id, "new.dep");
        // order_hints merges dependencies into load_after
        let hints = info.order_hints();
        assert!(hints.load_after.contains(&"new.dep".to_string()));
        assert!(hints.load_after.contains(&"current.v17".to_string()));
    }

    #[test]
    fn reads_load_them_last_settings_with_version_fallback() {
        let tmp = tempdir().unwrap();
        let ltl_dir = tmp.path().join("3714307386");
        fs::create_dir_all(ltl_dir.join("1.6")).unwrap();
        fs::write(
            ltl_dir.join("1.6").join("Settings.xml"),
            "<Settings><loadLast><li>sk.noambient</li><li>vr.missilegirl</li></loadLast></Settings>",
        )
        .unwrap();

        let mut index = LocalModIndex::default();
        index.insert(LocalModInfo {
            package_id: "ferny.loadthemlast".into(),
            name: "Load Them Last".into(),
            author: "ferny".into(),
            description: String::new(),
            supported_versions: vec!["1.6".into(), "1.7".into()],
            dependencies: vec![],
            load_after: vec![],
            load_before: vec!["ludeon.rimworld".into()],
            source: ModSource::Workshop,
            workshop_id: Some(3714307386),
            folder_path: ltl_dir,
            preview_image_path: None,
            disk_size: None,
            disk_time_updated: None,
        });

        // Running on RimWorld 1.7 falls back to 1.6/Settings.xml just like RimWorld does
        let bottom = load_last_packages(&index, Some("1.7"));
        assert!(bottom.contains("sk.noambient"));
        assert!(bottom.contains("vr.missilegirl"));
        assert!(bottom.contains("taranchuk.performanceoptimizer"));
    }

    #[test]
    fn scan_clears_descriptions_and_shares_arc_while_lazy_reader_fetches_text() {
        let tmp = tempdir().unwrap();
        let mods_dir = tmp.path().join("Mods");
        let mod_dir = mods_dir.join("CustomMod");
        fs::create_dir_all(mod_dir.join("About")).unwrap();
        fs::write(
            mod_dir.join("About").join("About.xml"),
            r#"<ModMetaData>
  <name>Custom Mod</name>
  <packageId>me.custom</packageId>
  <author>Me</author>
  <description>Long mod description kept off the heap during bulk scans.</description>
</ModMetaData>"#,
        )
        .unwrap();

        let paths = ResolvedPaths {
            mods_config_path: tmp.path().join("ModsConfig.xml"),
            saves_dir: tmp.path().join("Saves"),
            workshop_content_dir: tmp.path().join("workshop"),
            local_mods_dir: mods_dir,
            rimworld_data_dir: tmp.path().join("Data"),
            rimworld_dir: tmp.path().to_path_buf(),
            steam_api_lib_path: tmp.path().join("libsteam_api.so"),
            steam_bin: "steam".into(),
        };
        let index = LocalModIndex::scan_for_version(&paths, Some("1.7"));
        let info = index.by_package_id.get("me.custom").unwrap();
        assert!(
            info.description.is_empty(),
            "bulk scan should clear description to save RAM"
        );
        assert!(
            Arc::ptr_eq(info, &index.all_installed[0]),
            "maps should share a single Arc allocation per mod"
        );
        assert_eq!(
            read_about_description(&info.folder_path),
            "Long mod description kept off the heap during bulk scans."
        );
    }

    #[test]
    fn staying_copy_ignores_self_and_leaving_copies() {
        let make = |wid: Option<u64>, source: ModSource| LocalModInfo {
            package_id: "unlimitedhugs.hugslib".into(),
            name: format!("HugsLib {wid:?}"),
            author: String::new(),
            description: String::new(),
            supported_versions: vec![],
            dependencies: vec![],
            load_after: vec![],
            load_before: vec![],
            source,
            workshop_id: wid,
            folder_path: PathBuf::from("/tmp/mod"),
            preview_image_path: None,
            disk_size: None,
            disk_time_updated: None,
        };
        let mut index = LocalModIndex::default();
        index.insert(make(Some(1), ModSource::Workshop));
        index.insert(make(Some(2), ModSource::Workshop));
        let fork = Arc::clone(&index.by_workshop_id[&1]);

        assert_eq!(
            index.staying_copy(&fork, |_| false).and_then(|c| c.workshop_id),
            Some(2)
        );
        assert!(index.staying_copy(&fork, |w| w == 2).is_none());

        index.insert(make(None, ModSource::Local));
        assert_eq!(
            index.staying_copy(&fork, |w| w == 2).map(|c| c.source),
            Some(ModSource::Local)
        );
    }
}
