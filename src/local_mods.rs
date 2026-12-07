use crate::config::ResolvedPaths;
use crate::mods_config::ModOrderHints;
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
    pub folder_path: PathBuf,
    pub preview_image_path: Option<PathBuf>,
    pub disk_size: Option<u64>,
    pub disk_time_updated: Option<i64>,
}

impl LocalModInfo {
    pub fn order_hints(&self) -> ModOrderHints {
        let mut load_after = Vec::with_capacity(self.dependencies.len() + self.load_after.len());
        for dep in &self.dependencies {
            load_after.push(dep.package_id.clone());
        }
        load_after.extend(self.load_after.iter().cloned());
        dedup_preserve(&mut load_after);
        ModOrderHints {
            package_id: self.package_id.clone(),
            name: Some(self.name.clone()),
            load_after,
            load_before: self.load_before.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LocalModIndex {
    pub by_workshop_id: HashMap<u64, Arc<LocalModInfo>>,
    pub by_package_id: HashMap<String, Arc<LocalModInfo>>,
    pub all_installed: Vec<Arc<LocalModInfo>>,
}

impl LocalModIndex {
    pub fn scan(paths: &ResolvedPaths) -> Self {
        Self::scan_for_version(paths, None)
    }

    pub fn scan_for_version(paths: &ResolvedPaths, target_version: Option<&str>) -> Self {
        let mut index = Self::default();
        let acf_meta = paths
            .workshop_content_dir
            .parent()
            .and_then(Path::parent)
            .map(|w| w.join(format!("appworkshop_{}.acf", crate::app_meta::RIMWORLD_APP_ID)))
            .map(|p| parse_appworkshop_acf(&p))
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
                    let wid = entry.file_name()?.to_str()?.parse::<u64>().ok()?;
                    Some((entry, wid))
                })
                .collect();

            if !entries.is_empty() {
                let workers = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
                    .clamp(1, 8)
                    .min(entries.len());
                let chunk_size = entries.len().div_ceil(workers);
                let mut parsed_chunks: Vec<Vec<LocalModInfo>> = Vec::with_capacity(workers);

                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(workers);
                    for chunk in entries.chunks(chunk_size) {
                        let acf_ref = &acf_meta;
                        handles.push(scope.spawn(move || {
                            let mut local_out = Vec::with_capacity(chunk.len());
                            for (entry, wid) in chunk {
                                if let Some(mut info) = parse_mod_folder_for_version(
                                    entry,
                                    ModSource::Workshop,
                                    Some(*wid),
                                    target_version,
                                ) {
                                    if let Some(acf) = acf_ref.get(wid) {
                                        if acf.size > 0 {
                                            info.disk_size = Some(acf.size);
                                        }
                                        if acf.time_updated > 0 {
                                            info.disk_time_updated = Some(acf.time_updated);
                                        }
                                    }
                                    // Descriptions are loaded lazily from Steam cache or About.xml
                                    // only for the single previewed mod, saving megabytes of RAM.
                                    info.description = String::new();
                                    local_out.push(info);
                                }
                            }
                            local_out
                        }));
                    }
                    for h in handles {
                        if let Ok(list) = h.join() {
                            parsed_chunks.push(list);
                        }
                    }
                });

                for list in parsed_chunks {
                    for info in list {
                        index.insert(info);
                    }
                }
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
                && other.workshop_id.is_none_or(|w| w != info.workshop_id.unwrap_or(0) && !leaving(w))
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

#[derive(Debug, Clone, Copy, Default)]
pub struct AcfItemInfo {
    pub size: u64,
    pub time_updated: i64,
}

/// Parses Steam's `appworkshop_<appid>.acf` (VDF format) for installed Workshop item
/// sizes and `timeupdated` timestamps, so even unlisted/deleted (`result == 9`) mods
/// display real Size and Last Updated values.
pub fn parse_appworkshop_acf(path: &Path) -> HashMap<u64, AcfItemInfo> {
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    parse_appworkshop_acf_str(&raw)
}

pub fn parse_appworkshop_acf_str(raw: &str) -> HashMap<u64, AcfItemInfo> {
    let mut map: HashMap<u64, AcfItemInfo> = HashMap::new();
    let mut section_stack: Vec<String> = Vec::new();
    let mut pending_key: Option<String> = None;

    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line == "{" {
            let key = pending_key.take().unwrap_or_default();
            section_stack.push(key);
            continue;
        }
        if line == "}" {
            section_stack.pop();
            pending_key = None;
            continue;
        }
        let tokens = parse_vdf_quoted_tokens(line);
        if tokens.len() == 1 {
            pending_key = Some(tokens[0].clone());
        } else if tokens.len() >= 2 {
            pending_key = None;
            // Inside WorkshopItemsInstalled -> <wid> or WorkshopItemDetails -> <wid>
            if section_stack.len() >= 3 {
                let parent = section_stack[section_stack.len() - 2].as_str();
                let wid_str = section_stack[section_stack.len() - 1].as_str();
                if matches!(parent, "WorkshopItemsInstalled" | "WorkshopItemDetails")
                    && let Ok(wid) = wid_str.parse::<u64>()
                {
                    let entry = map.entry(wid).or_default();
                    let k = tokens[0].as_str();
                    let v = tokens[1].as_str();
                    if k.eq_ignore_ascii_case("size")
                        && let Ok(sz) = v.parse::<u64>()
                        && sz > 0
                    {
                        entry.size = sz;
                    } else if (k.eq_ignore_ascii_case("timeupdated")
                        || k.eq_ignore_ascii_case("latest_timeupdated"))
                        && let Ok(ts) = v.parse::<i64>()
                        && ts > 0
                        && entry.time_updated == 0
                    {
                        entry.time_updated = ts;
                    }
                }
            }
        }
    }

    map
}

fn parse_vdf_quoted_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '"' {
            let mut tok = String::new();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    if let Some(esc) = chars.next() {
                        tok.push(esc);
                    }
                } else if ch == '"' {
                    break;
                } else {
                    tok.push(ch);
                }
            }
            out.push(tok);
        }
    }
    out
}

fn file_mtime_unix(path: &Path) -> Option<i64> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(dur.as_secs() as i64)
}

fn dir_size_bytes(dir: &Path) -> Option<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    (total > 0).then_some(total)
}

#[allow(dead_code)]
pub fn parse_about_xml(
    raw: &str,
    source: ModSource,
    workshop_id: Option<u64>,
    folder_path: &Path,
) -> Result<LocalModInfo> {
    parse_about_xml_for_version(raw, source, workshop_id, folder_path, None)
}

pub fn parse_about_xml_for_version(
    raw: &str,
    source: ModSource,
    workshop_id: Option<u64>,
    folder_path: &Path,
    target_version: Option<&str>,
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
    let mut versioned_load_after: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut versioned_load_before: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut dependencies: Vec<ModDependency> = Vec::new();
    let mut versioned_dependencies: BTreeMap<String, Vec<ModDependency>> = BTreeMap::new();

    let mut cur_dep_pkg = String::new();
    let mut cur_dep_name = String::new();
    let mut cur_dep_url = String::new();
    let mut in_dep_li = false;
    let mut cur_dep_version: Option<String> = None;

    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" {
                    if let Some(ver) = dep_container_version(&path_stack) {
                        in_dep_li = true;
                        cur_dep_version = ver;
                        cur_dep_pkg.clear();
                        cur_dep_name.clear();
                        cur_dep_url.clear();
                    }
                }
                path_stack.push(tag);
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_ascii_lowercase();
                if tag == "li" && in_dep_li {
                    in_dep_li = false;
                    let pkg = cur_dep_pkg.trim().to_ascii_lowercase();
                    if !pkg.is_empty() {
                        let dep = ModDependency {
                            package_id: pkg,
                            display_name: (!cur_dep_name.trim().is_empty())
                                .then(|| cur_dep_name.trim().to_string()),
                            steam_workshop_url: (!cur_dep_url.trim().is_empty())
                                .then(|| cur_dep_url.trim().to_string()),
                        };
                        let target_list = match cur_dep_version.take() {
                            Some(ver) => versioned_dependencies.entry(ver).or_default(),
                            None => &mut dependencies,
                        };
                        if !target_list.iter().any(|d| d.package_id == dep.package_id) {
                            target_list.push(dep);
                        }
                    } else {
                        cur_dep_version = None;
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
                        || has_ancestor(&path_stack, "forceloadafter")
                    {
                        load_after.push(trimmed.to_ascii_lowercase());
                    } else if let Some(ver) =
                        version_child_of(&path_stack, "loadafterbyversion")
                            .or_else(|| version_child_of(&path_stack, "forceloadafterbyversion"))
                    {
                        versioned_load_after
                            .entry(ver)
                            .or_default()
                            .push(trimmed.to_ascii_lowercase());
                    } else if has_ancestor(&path_stack, "loadbefore")
                        || has_ancestor(&path_stack, "forceloadbefore")
                    {
                        load_before.push(trimmed.to_ascii_lowercase());
                    } else if let Some(ver) =
                        version_child_of(&path_stack, "loadbeforebyversion")
                            .or_else(|| version_child_of(&path_stack, "forceloadbeforebyversion"))
                    {
                        versioned_load_before
                            .entry(ver)
                            .or_default()
                            .push(trimmed.to_ascii_lowercase());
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

    if let Some(ver_deps) = pick_version_bucket(&versioned_dependencies, target_version) {
        for dep in ver_deps {
            if !dependencies.iter().any(|d| d.package_id == dep.package_id) {
                dependencies.push(dep.clone());
            }
        }
    }
    if let Some(ver_after) = pick_version_bucket(&versioned_load_after, target_version) {
        load_after.extend(ver_after.iter().cloned());
    }
    if let Some(ver_before) = pick_version_bucket(&versioned_load_before, target_version) {
        load_before.extend(ver_before.iter().cloned());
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
        folder_path: folder_path.to_path_buf(),
        preview_image_path: None,
        disk_size: None,
        disk_time_updated: None,
    })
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

fn parse_version_key(tag: &str) -> (u32, u32) {
    let stripped = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = stripped.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor)
}

/// Selects the `*ByVersion` entry matching `target_version` (e.g. `"1.7"` -> `"v1.7"`),
/// falling back to the highest available version block (matching RimWorld's fallback).
fn pick_version_bucket<'a, T>(
    buckets: &'a BTreeMap<String, Vec<T>>,
    target_version: Option<&str>,
) -> Option<&'a Vec<T>> {
    if buckets.is_empty() {
        return None;
    }
    if let Some(target) = target_version {
        let target_key = parse_version_key(target);
        if let Some((_, list)) = buckets
            .iter()
            .find(|(k, _)| parse_version_key(k) == target_key)
        {
            return Some(list);
        }
        // RimWorld falls back to the highest version <= target_version if available.
        if let Some((_, list)) = buckets
            .iter()
            .filter(|(k, _)| parse_version_key(k) <= target_key)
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

    if let Some(ltl) = local_index.by_package_id.get("ferny.loadthemlast") {
        if let Some(settings_path) = find_load_them_last_settings(&ltl.folder_path, target_version)
            && let Ok(raw) = fs::read_to_string(&settings_path)
        {
            for pkg in parse_load_last_xml(&raw) {
                bottom.insert(pkg);
            }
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
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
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
                if let Some(pos) = stack.iter().rposition(|t| t == &tag) {
                    stack.truncate(pos);
                } else {
                    stack.pop();
                }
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
        let parsed = parse_appworkshop_acf_str(acf);
        assert_eq!(parsed[&2920418046].size, 402654);
        assert_eq!(parsed[&2920418046].time_updated, 1674145427);
        assert_eq!(parsed[&3798550391].time_updated, 1740000000);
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
            steam_api_so_path: tmp.path().join("libsteam_api.so"),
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
