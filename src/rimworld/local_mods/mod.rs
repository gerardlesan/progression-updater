mod about_xml;
mod load_last;
#[cfg(test)]
mod tests;

pub use about_xml::{
    find_preview_image, parse_about_xml_for_version, parse_mod_folder,
    parse_mod_folder_for_version, read_about_description,
};
pub use load_last::load_last_packages;

use crate::model::acf::parse_installed_items;
use crate::model::ids::{PackageId, WorkshopId};
use crate::platform::paths::ResolvedPaths;
use crate::rimworld::mods_config::ModOrderHints;
use crate::util::fs::{dir_size_bytes, read_dir_sorted};
use crate::util::parallel::parallel_map;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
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
    pub load_after: Vec<PackageId>,
    pub load_before: Vec<PackageId>,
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
        dedup_preserve_pkg(&mut load_after);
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
    pub by_package_id: HashMap<PackageId, Arc<LocalModInfo>>,
    pub all_installed: Vec<Arc<LocalModInfo>>,
}

impl LocalModIndex {
    pub fn scan(paths: &ResolvedPaths) -> Self {
        Self::scan_for_version(paths, None)
    }

    pub fn scan_for_version(paths: &ResolvedPaths, target_version: Option<&str>) -> Self {
        let mut index = Self::default();
        let acf_meta = paths
            .appworkshop_acf_path()
            .and_then(|p| fs::read_to_string(p).ok())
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

    /// Looks up a mod by exact `package_id`, falling back to its `_steam` variant twin.
    pub fn get_by_package(&self, pkg: &PackageId) -> Option<&Arc<LocalModInfo>> {
        self.by_package_id
            .get(pkg)
            .or_else(|| self.by_package_id.get(&pkg.steam_twin()))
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
                && other.package_id.matches_steam_variant(&info.package_id)
                && other.workshop_id != info.workshop_id
                && other.workshop_id.is_none_or(|w| !leaving(w))
        })
    }
}

pub(super) fn has_ancestor(stack: &[String], tag: &str) -> bool {
    stack.iter().any(|t| t == tag)
}

pub(super) fn dedup_preserve<T: Eq + std::hash::Hash + Clone>(v: &mut Vec<T>) {
    let mut seen = HashSet::new();
    v.retain(|s| seen.insert(s.clone()));
}

fn dedup_preserve_pkg(v: &mut Vec<PackageId>) {
    dedup_preserve(v);
}
