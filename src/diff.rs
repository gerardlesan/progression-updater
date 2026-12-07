use crate::app_meta::{is_protected_package_id, workshop_url};
use crate::local_mods::{
    LocalModIndex, LocalModInfo, ModDependency, ModSource, read_about_description,
};
use crate::mods_config::ModsConfig;
use crate::safety::SafetyReport;
use crate::state_store::{ChangeKind, HiddenStore, WorkshopItemMeta};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Preview details built on demand for the currently hovered or pinned mod.
#[derive(Debug, Clone)]
pub struct ModPreviewData {
    pub key: String,
    pub title: String,
    pub workshop_id: Option<u64>,
    pub package_id: Option<String>,
    pub author: Option<String>,
    pub description: String,
    pub source_label: String,
    pub status_label: String,
    pub change_kind: Option<ChangeKind>,
    pub file_size: Option<u64>,
    pub time_updated: Option<i64>,
    pub subscriptions: Option<u64>,
    pub supported_versions: Vec<String>,
    pub tags: Vec<String>,
    pub dependencies: Vec<ModDependency>,
    pub warnings: Vec<String>,
    pub safety: Option<Arc<SafetyReport>>,
    pub preview_image_path: Option<PathBuf>,
    pub preview_url: Option<String>,
    pub workshop_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PendingChange {
    pub workshop_id: u64,
    pub package_id: Option<String>,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub kind: ChangeKind,
    pub file_size: Option<u64>,
    pub time_updated: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct HiddenDisplayItem {
    pub workshop_id: u64,
    pub package_id: Option<String>,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub kind: ChangeKind,
    pub still_in_delta: bool,
    /// True if this mod is still active in `ModsConfig.xml` (used to show removal safety only on active hidden removals).
    pub is_active: bool,
    pub time_updated: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct DisabledModItem {
    pub package_id: String,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub in_upstream_pack: bool,
    pub time_updated: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ActiveModItem {
    pub load_order_index: usize,
    pub package_id: String,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub can_disable: bool,
    pub in_upstream_pack: bool,
    pub time_updated: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DiffSnapshot {
    pub upstream_live_ids: HashSet<u64>,
    pub raw_upstream_ids: HashSet<u64>,
    pub dead_upstream_count: usize,
    pub pending: Vec<PendingChange>,
    pub hidden: Vec<HiddenDisplayItem>,
    pub disabled: Vec<DisabledModItem>,
    pub active: Vec<ActiveModItem>,
}

impl DiffSnapshot {
    pub fn pending_additions_count(&self) -> usize {
        self.pending
            .iter()
            .filter(|c| c.kind == ChangeKind::Add)
            .count()
    }

    pub fn pending_removals_count(&self) -> usize {
        self.pending
            .iter()
            .filter(|c| c.kind == ChangeKind::Remove)
            .count()
    }

    /// Patches freshly fetched Workshop metadata for one Workshop ID into the
    /// slim row fields in place so lazy fetches never rebuild the full snapshot.
    pub fn patch_metadata(&mut self, meta: &WorkshopItemMeta) -> bool {
        let mut changed = false;
        let fresh_title = (!meta.title.trim().is_empty()).then_some(meta.title.as_str());
        let fresh_author = meta
            .creator_name
            .as_deref()
            .filter(|a| !a.trim().is_empty());

        for item in &mut self.pending {
            if item.workshop_id == meta.workshop_id {
                if let Some(t) = fresh_title {
                    item.title = t.to_string();
                }
                if item.author.is_empty()
                    && let Some(a) = fresh_author
                {
                    item.author = a.to_string();
                }
                if meta.file_size > 0 {
                    item.file_size = Some(meta.file_size);
                }
                if meta.time_updated > 0 {
                    item.time_updated = Some(meta.time_updated);
                }
                changed = true;
            }
        }
        for item in &mut self.hidden {
            if item.workshop_id == meta.workshop_id {
                if let Some(t) = fresh_title {
                    item.title = t.to_string();
                }
                if item.author.is_empty()
                    && let Some(a) = fresh_author
                {
                    item.author = a.to_string();
                }
                if meta.time_updated > 0 {
                    item.time_updated = Some(meta.time_updated);
                }
                changed = true;
            }
        }
        for item in &mut self.disabled {
            if item.workshop_id == Some(meta.workshop_id) {
                if let Some(t) = fresh_title {
                    item.title = t.to_string();
                }
                if item.author.is_empty()
                    && let Some(a) = fresh_author
                {
                    item.author = a.to_string();
                }
                if meta.time_updated > 0 {
                    item.time_updated = Some(meta.time_updated);
                }
                changed = true;
            }
        }
        for item in &mut self.active {
            if item.workshop_id == Some(meta.workshop_id) {
                if let Some(t) = fresh_title {
                    item.title = t.to_string();
                }
                if item.author.is_empty()
                    && let Some(a) = fresh_author
                {
                    item.author = a.to_string();
                }
                if meta.time_updated > 0 {
                    item.time_updated = Some(meta.time_updated);
                }
                changed = true;
            }
        }
        changed
    }

    pub fn build_preview_for_pending(
        &self,
        item: &PendingChange,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .by_workshop_id
            .get(&item.workshop_id)
            .map(Arc::as_ref);
        let meta = metadata.get(&item.workshop_id).map(Arc::as_ref);
        let status = match item.kind {
            ChangeKind::Add => "Pending Addition",
            ChangeKind::Remove => "Pending Removal",
        };
        build_preview(
            local,
            meta,
            Some(item.workshop_id),
            item.package_id.clone(),
            "Workshop",
            status,
            Some(item.kind),
            item.warnings.clone(),
            thumbnails_dir,
        )
    }

    pub fn build_preview_for_hidden(
        &self,
        item: &HiddenDisplayItem,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .by_workshop_id
            .get(&item.workshop_id)
            .map(Arc::as_ref);
        let meta = metadata.get(&item.workshop_id).map(Arc::as_ref);
        let status = match item.kind {
            ChangeKind::Add => "Hidden Addition",
            ChangeKind::Remove => "Hidden Removal (Kept)",
        };
        build_preview(
            local,
            meta,
            Some(item.workshop_id),
            item.package_id.clone(),
            "Workshop",
            status,
            Some(item.kind),
            Vec::new(),
            thumbnails_dir,
        )
    }

    pub fn build_preview_for_disabled(
        &self,
        item: &DisabledModItem,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .by_package_id
            .get(&item.package_id)
            .map(Arc::as_ref);
        let meta = item
            .workshop_id
            .and_then(|wid| metadata.get(&wid))
            .map(Arc::as_ref);
        build_preview(
            local,
            meta,
            item.workshop_id,
            Some(item.package_id.clone()),
            source_label(item.source, false),
            "Disabled on disk",
            None,
            item.warnings.clone(),
            thumbnails_dir,
        )
    }

    pub fn build_preview_for_active(
        &self,
        item: &ActiveModItem,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .by_package_id
            .get(&item.package_id)
            .map(Arc::as_ref);
        let meta = item
            .workshop_id
            .and_then(|wid| metadata.get(&wid))
            .map(Arc::as_ref);
        let status = if item.source == ModSource::Missing {
            "Active (missing)"
        } else {
            "Active"
        };
        build_preview(
            local,
            meta,
            item.workshop_id,
            Some(item.package_id.clone()),
            source_label(item.source, true),
            status,
            None,
            item.warnings.clone(),
            thumbnails_dir,
        )
    }

    /// Resolves any preview key (`ws:<wid>` or `pkg:<pkg>`) across all four views on demand.
    pub fn build_preview_by_key(
        &self,
        key: &str,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> Option<ModPreviewData> {
        if let Some(p) = self.pending.iter().find(|i| i.preview_key == key) {
            return Some(self.build_preview_for_pending(p, local_index, metadata, thumbnails_dir));
        }
        if let Some(a) = self.active.iter().find(|i| i.preview_key == key) {
            return Some(self.build_preview_for_active(a, local_index, metadata, thumbnails_dir));
        }
        if let Some(d) = self.disabled.iter().find(|i| i.preview_key == key) {
            return Some(self.build_preview_for_disabled(d, local_index, metadata, thumbnails_dir));
        }
        if let Some(h) = self.hidden.iter().find(|i| i.preview_key == key) {
            return Some(self.build_preview_for_hidden(h, local_index, metadata, thumbnails_dir));
        }
        None
    }
}

pub fn make_preview_key(workshop_id: Option<u64>, package_id: Option<&str>, fallback: &str) -> String {
    workshop_id
        .map(|w| format!("ws:{w}"))
        .or_else(|| package_id.map(|p| format!("pkg:{p}")))
        .unwrap_or_else(|| fallback.to_string())
}

fn source_label(source: ModSource, active_view: bool) -> &'static str {
    match source {
        ModSource::Dlc if active_view => "Core / DLC",
        ModSource::Dlc => "DLC",
        ModSource::Local => "Local",
        ModSource::Workshop => "Workshop",
        ModSource::Missing => "Missing from disk",
    }
}

fn resolve_author(local: Option<&LocalModInfo>, meta: Option<&WorkshopItemMeta>) -> String {
    local
        .map(|l| l.author.as_str())
        .filter(|a| !a.trim().is_empty())
        .or_else(|| {
            meta.and_then(|m| m.creator_name.as_deref())
                .filter(|a| !a.trim().is_empty())
        })
        .unwrap_or_default()
        .to_string()
}

fn resolve_file_size(local: Option<&LocalModInfo>, meta: Option<&WorkshopItemMeta>) -> Option<u64> {
    meta.map(|m| m.file_size)
        .filter(|&s| s > 0)
        .or_else(|| local.and_then(|l| l.disk_size).filter(|&s| s > 0))
}

fn resolve_time_updated(
    local: Option<&LocalModInfo>,
    meta: Option<&WorkshopItemMeta>,
) -> Option<i64> {
    meta.map(|m| m.time_updated)
        .filter(|&t| t > 0)
        .or_else(|| local.and_then(|l| l.disk_time_updated).filter(|&t| t > 0))
}

#[allow(clippy::too_many_arguments)]
pub fn compute_snapshot(
    upstream_live_ids: &HashSet<u64>,
    raw_upstream_ids: &HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    hidden_store: &HiddenStore,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
    _thumbnails_dir: &Path,
) -> DiffSnapshot {
    let active_pkg_set: HashSet<&str> = mods_config.active_mods.iter().map(String::as_str).collect();

    // Reverse dependency map among currently active mods: dep_package_id -> list of active mod names depending on it
    let mut reverse_deps: HashMap<&str, Vec<&str>> = HashMap::new();
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.by_package_id.get(pkg) {
            for dep in &info.dependencies {
                reverse_deps
                    .entry(dep.package_id.as_str())
                    .or_default()
                    .push(info.name.as_str());
            }
        }
    }

    let mut pending_adds: Vec<PendingChange> = Vec::new();
    let mut pending_removes: Vec<PendingChange> = Vec::new();
    let mut hidden_in_delta: HashSet<u64> = HashSet::new();

    // 1. Additions: upstream live IDs NOT installed on disk at all.
    // Note: if an upstream mod IS on disk but inactive in ModsConfig.xml, it belongs to the Disabled dropdown,
    // NOT pending Additions.
    for &wid in upstream_live_ids {
        if local_index.by_workshop_id.contains_key(&wid) {
            continue;
        }
        if hidden_store.is_hidden(wid) {
            hidden_in_delta.insert(wid);
            continue;
        }
        let meta = metadata.get(&wid).map(Arc::as_ref);
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| format!("Workshop #{wid}"));
        let preview_key = make_preview_key(Some(wid), None, &title);
        pending_adds.push(PendingChange {
            workshop_id: wid,
            package_id: None,
            preview_key,
            title,
            author: resolve_author(None, meta),
            kind: ChangeKind::Add,
            file_size: resolve_file_size(None, meta),
            time_updated: resolve_time_updated(None, meta),
            warnings: Vec::new(),
        });
    }

    // 2. Removals: Workshop mods that are BOTH on disk AND active in ModsConfig.xml,
    // and NOT listed in the upstream collections (`raw_upstream_ids`).
    // Checking `raw_upstream_ids` (not just `upstream_live_ids`) keeps unlisted or
    // temporarily hidden collection items from being falsely flagged for removal when
    // Steam's anonymous Web API returns `result != 1` for them.
    for (wid, local_arc) in &local_index.by_workshop_id {
        let local_info = local_arc.as_ref();
        if !active_pkg_set.contains(local_info.package_id.as_str()) {
            // Inactive on-disk Workshop mod -> untouched by Removal diff (lives in Disabled dropdown)
            continue;
        }
        if raw_upstream_ids.contains(wid) || upstream_live_ids.contains(wid) {
            continue;
        }
        if hidden_store.is_hidden(*wid) {
            hidden_in_delta.insert(*wid);
            continue;
        }

        let mut warnings = Vec::new();
        // A second copy sharing a pack mod's package ID (a fork that took over the
        // original's ID): removing it unsubscribes only this copy, and the entry in
        // `ModsConfig.xml` stays for the pack's copy, so its dependents are unaffected.
        let pack_copy = local_index.staying_copy(local_info, |w| {
            !raw_upstream_ids.contains(&w) && !upstream_live_ids.contains(&w)
        });
        if let Some(kept) = pack_copy {
            let name = &kept.name;
            warnings.push(format!(
                "Duplicate of {name} (same package ID): removing this copy keeps {name} enabled"
            ));
        } else if let Some(dependents) = reverse_deps.get(local_info.package_id.as_str()) {
            let staying_dependents: Vec<&str> = dependents
                .iter()
                .copied()
                .filter(|dep_name| *dep_name != local_info.name.as_str())
                .collect();
            if !staying_dependents.is_empty() {
                let sample = staying_dependents
                    .iter()
                    .take(3)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = if staying_dependents.len() > 3 {
                    format!(" +{} more", staying_dependents.len() - 3)
                } else {
                    String::new()
                };
                warnings.push(format!("Required by active mod(s): {sample}{more}"));
            }
        }

        let meta = metadata.get(wid).map(Arc::as_ref);
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| local_info.name.clone());
        let preview_key = make_preview_key(Some(*wid), Some(&local_info.package_id), &title);

        pending_removes.push(PendingChange {
            workshop_id: *wid,
            package_id: Some(local_info.package_id.clone()),
            preview_key,
            title,
            author: resolve_author(Some(local_info), meta),
            kind: ChangeKind::Remove,
            file_size: resolve_file_size(Some(local_info), meta),
            time_updated: resolve_time_updated(Some(local_info), meta),
            warnings,
        });
    }

    // Sort: Additions first, then Removals; alphabetical (case-insensitive) within each group.
    pending_adds.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));
    pending_removes.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));
    let mut pending = Vec::with_capacity(pending_adds.len() + pending_removes.len());
    pending.extend(pending_adds);
    pending.extend(pending_removes);

    // 3. Hidden display list
    let mut hidden: Vec<HiddenDisplayItem> = hidden_store
        .entries
        .values()
        .map(|entry| {
            let local_info = local_index
                .by_workshop_id
                .get(&entry.workshop_id)
                .map(Arc::as_ref);
            let meta = metadata.get(&entry.workshop_id).map(Arc::as_ref);
            let title = meta
                .map(|m| m.title.clone())
                .filter(|t| !t.trim().is_empty())
                .or_else(|| local_info.map(|l| l.name.clone()))
                .unwrap_or_else(|| entry.title.clone());
            let still_in_delta = hidden_in_delta.contains(&entry.workshop_id);
            let pkg = local_info.map(|l| l.package_id.clone());
            let is_active = pkg
                .as_deref()
                .is_some_and(|p| active_pkg_set.contains(p));
            let preview_key = make_preview_key(Some(entry.workshop_id), pkg.as_deref(), &title);
            HiddenDisplayItem {
                workshop_id: entry.workshop_id,
                package_id: pkg,
                preview_key,
                title,
                author: resolve_author(local_info, meta),
                kind: entry.kind,
                still_in_delta,
                is_active,
                time_updated: resolve_time_updated(local_info, meta),
            }
        })
        .collect();
    hidden.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));

    // 4. Disabled mods: ALL installed mods on disk (Workshop + Local) NOT in ModsConfig.xml activeMods
    let mut seen_disabled_pkg: HashSet<&str> = HashSet::new();
    let mut disabled: Vec<DisabledModItem> = Vec::new();
    for info_arc in &local_index.all_installed {
        let info = info_arc.as_ref();
        if info.source == ModSource::Dlc {
            continue;
        }
        if active_pkg_set.contains(info.package_id.as_str()) {
            continue;
        }
        if !seen_disabled_pkg.insert(info.package_id.as_str()) {
            continue;
        }
        let meta = info
            .workshop_id
            .and_then(|wid| metadata.get(&wid))
            .map(Arc::as_ref);
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| info.name.clone());
        let in_upstream_pack = info
            .workshop_id
            .is_some_and(|wid| raw_upstream_ids.contains(&wid) || upstream_live_ids.contains(&wid));
        let mut warnings = Vec::new();
        for dep in &info.dependencies {
            if !active_pkg_set.contains(dep.package_id.as_str()) {
                let dep_label = dep.display_name.as_deref().unwrap_or(&dep.package_id);
                warnings.push(format!("Requires inactive dependency: {dep_label}"));
            }
        }
        let preview_key = make_preview_key(info.workshop_id, Some(&info.package_id), &title);
        disabled.push(DisabledModItem {
            package_id: info.package_id.clone(),
            preview_key,
            title,
            author: resolve_author(Some(info), meta),
            source: info.source,
            workshop_id: info.workshop_id,
            in_upstream_pack,
            time_updated: resolve_time_updated(Some(info), meta),
            warnings,
        });
    }
    disabled.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));

    // 5. Active mods: ALL entries from ModsConfig.xml (for the Entire List popup)
    let mut active: Vec<ActiveModItem> = Vec::with_capacity(mods_config.active_mods.len());
    for (idx, pkg) in mods_config.active_mods.iter().enumerate() {
        let local_info = local_index.by_package_id.get(pkg).map(Arc::as_ref);
        let workshop_id = local_info.and_then(|l| l.workshop_id);
        let meta = workshop_id
            .and_then(|wid| metadata.get(&wid))
            .map(Arc::as_ref);
        let source = local_info.map(|l| l.source).unwrap_or_else(|| {
            if is_protected_package_id(pkg) {
                ModSource::Dlc
            } else {
                ModSource::Missing
            }
        });
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| local_info.map(|l| l.name.clone()))
            .unwrap_or_else(|| pkg.clone());
        let author = resolve_author(local_info, meta);
        let can_disable = !is_protected_package_id(pkg);
        let in_upstream_pack = workshop_id
            .is_some_and(|wid| raw_upstream_ids.contains(&wid) || upstream_live_ids.contains(&wid));
        let mut warnings = Vec::new();
        if let Some(info) = local_info {
            for dep in &info.dependencies {
                if !active_pkg_set.contains(dep.package_id.as_str()) {
                    let dep_label = dep.display_name.as_deref().unwrap_or(&dep.package_id);
                    warnings.push(format!("Missing dependency: {dep_label}"));
                }
            }
        } else if source == ModSource::Missing {
            warnings.push(
                "Listed in ModsConfig.xml, but no mod folder was found on disk. RimWorld skips missing mods until downloaded or disabled."
                    .to_string(),
            );
        }
        let preview_key = make_preview_key(workshop_id, Some(pkg), &title);
        active.push(ActiveModItem {
            load_order_index: idx + 1,
            package_id: pkg.clone(),
            preview_key,
            title,
            author,
            source,
            workshop_id,
            can_disable,
            in_upstream_pack,
            time_updated: resolve_time_updated(local_info, meta),
            warnings,
        });
    }

    DiffSnapshot {
        upstream_live_ids: upstream_live_ids.clone(),
        raw_upstream_ids: raw_upstream_ids.clone(),
        dead_upstream_count,
        pending,
        hidden,
        disabled,
        active,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_preview(
    local: Option<&LocalModInfo>,
    meta: Option<&WorkshopItemMeta>,
    workshop_id: Option<u64>,
    package_id: Option<String>,
    source_label: &str,
    status_label: &str,
    change_kind: Option<ChangeKind>,
    warnings: Vec<String>,
    thumbnails_dir: &Path,
) -> ModPreviewData {
    let title = meta
        .map(|m| m.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| local.map(|l| l.name.clone()))
        .or_else(|| package_id.clone())
        .or_else(|| workshop_id.map(|w| format!("Workshop #{w}")))
        .unwrap_or_else(|| "Unknown Mod".to_string());

    let description = meta
        .map(|m| m.description.clone())
        .filter(|d| !d.trim().is_empty())
        .or_else(|| {
            local.map(|l| {
                if !l.description.trim().is_empty() {
                    l.description.clone()
                } else {
                    read_about_description(&l.folder_path)
                }
            })
        })
        .unwrap_or_default();

    let cached_thumb = workshop_id
        .map(|wid| thumbnails_dir.join(format!("{wid}.img")))
        .filter(|p| p.is_file());

    let preview_image_path =
        cached_thumb.or_else(|| local.and_then(|l| l.preview_image_path.clone()));

    let key = make_preview_key(workshop_id, package_id.as_deref(), &title);
    let author = resolve_author(local, meta);

    ModPreviewData {
        key,
        title,
        workshop_id,
        package_id,
        author: (!author.is_empty()).then_some(author),
        description,
        source_label: source_label.to_string(),
        status_label: status_label.to_string(),
        change_kind,
        file_size: resolve_file_size(local, meta),
        time_updated: resolve_time_updated(local, meta),
        subscriptions: meta.map(|m| m.subscriptions).filter(|&s| s > 0),
        supported_versions: local.map(|l| l.supported_versions.clone()).unwrap_or_default(),
        tags: meta.map(|m| m.tags.clone()).unwrap_or_default(),
        dependencies: local.map(|l| l.dependencies.clone()).unwrap_or_default(),
        warnings,
        safety: None,
        preview_image_path,
        preview_url: meta.and_then(|m| m.preview_url.clone()),
        workshop_url: workshop_id.map(workshop_url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_local(
        pkg: &str,
        name: &str,
        source: ModSource,
        wid: Option<u64>,
        deps: &[&str],
    ) -> LocalModInfo {
        LocalModInfo {
            package_id: pkg.to_string(),
            name: name.to_string(),
            author: "Author".to_string(),
            description: "Desc".to_string(),
            supported_versions: vec!["1.6".to_string()],
            dependencies: deps
                .iter()
                .map(|d| ModDependency {
                    package_id: d.to_string(),
                    display_name: Some(d.to_string()),
                    steam_workshop_url: None,
                })
                .collect(),
            load_after: vec![],
            load_before: vec![],
            source,
            workshop_id: wid,
            folder_path: PathBuf::from("/tmp/mod"),
            preview_image_path: None,
            disk_size: Some(4096),
            disk_time_updated: Some(1_700_000_000),
        }
    }

    #[test]
    fn duplicate_of_pack_mod_is_flagged_as_duplicate_not_dependency() {
        // The pack lists the original (818); a fork (384) took over its package ID.
        let upstream: HashSet<u64> = [818].into_iter().collect();
        let mods_config = ModsConfig {
            version: "1.6".into(),
            active_mods: vec!["unlimitedhugs.hugslib".into(), "pack.user".into()],
            known_expansions: vec![],
        };
        let mut index = LocalModIndex::default();
        for info in [
            make_local("unlimitedhugs.hugslib", "HugsLib", ModSource::Workshop, Some(384), &[]),
            make_local("unlimitedhugs.hugslib", "HugsLib", ModSource::Workshop, Some(818), &[]),
            make_local("pack.user", "User", ModSource::Workshop, Some(900), &["unlimitedhugs.hugslib"]),
        ] {
            index.insert(info);
        }
        let mut with_user = upstream.clone();
        with_user.insert(900);

        let snap = compute_snapshot(
            &with_user,
            &with_user,
            0,
            &mods_config,
            &index,
            &HiddenStore::default(),
            &HashMap::new(),
            Path::new("/tmp"),
        );

        assert_eq!(snap.pending.len(), 1);
        assert_eq!(snap.pending[0].workshop_id, 384);
        assert_eq!(snap.pending[0].kind, ChangeKind::Remove);
        assert_eq!(snap.pending[0].warnings.len(), 1);
        assert!(snap.pending[0].warnings[0].starts_with("Duplicate of HugsLib"));
    }

    #[test]
    fn computes_additions_removals_hidden_disabled_and_warnings() {
        let mut upstream = HashSet::new();
        upstream.insert(100); // active pack mod
        upstream.insert(200); // new pack addition
        upstream.insert(300); // disabled pack mod (on disk, NOT active) -> must NOT appear in Additions!
        upstream.insert(400); // hidden pack addition

        let mut raw_upstream = upstream.clone();
        raw_upstream.insert(555); // unlisted mod still in collection (result != 1, so absent from `upstream` live set)

        let mods_config = ModsConfig {
            version: "1.6".into(),
            active_mods: vec![
                "ludeon.rimworld".into(),
                "pack.kept".into(),
                "pack.unlisted".into(),
                "personal.allowtool".into(),
                "pack.removed".into(),
                "local.custom".into(),
                "orphan.missing".into(),
            ],
            known_expansions: vec![],
        };

        let mut index = LocalModIndex::default();
        for info in [
            make_local("ludeon.rimworld", "Core", ModSource::Dlc, None, &[]),
            make_local("pack.kept", "Pack Kept", ModSource::Workshop, Some(100), &["pack.removed"]),
            make_local("pack.unlisted", "Unlisted Pack Mod", ModSource::Workshop, Some(555), &[]),
            make_local("pack.disabled", "Pack Disabled", ModSource::Workshop, Some(300), &[]),
            make_local("personal.allowtool", "Allow Tool", ModSource::Workshop, Some(761), &[]),
            make_local("pack.removed", "Removed Mod", ModSource::Workshop, Some(999), &[]),
            make_local("inactive.hugslib", "HugsLib", ModSource::Workshop, Some(888), &[]),
            make_local("local.custom", "Local Custom", ModSource::Local, None, &[]),
        ] {
            index.insert(info);
        }

        let mut hidden = HiddenStore::default();
        hidden.hide(761, "Allow Tool".into(), ChangeKind::Remove);
        hidden.hide(400, "Hidden New".into(), ChangeKind::Add);

        let snap = compute_snapshot(
            &upstream,
            &raw_upstream,
            2,
            &mods_config,
            &index,
            &hidden,
            &HashMap::new(),
            Path::new("/tmp"),
        );

        assert_eq!(snap.pending.len(), 2);
        assert_eq!(snap.pending[0].workshop_id, 200);
        assert_eq!(snap.pending[0].kind, ChangeKind::Add);
        assert_eq!(snap.pending[1].workshop_id, 999);
        assert_eq!(snap.pending[1].kind, ChangeKind::Remove);
        assert!(!snap.pending[1].warnings.is_empty());

        let disabled_pkgs: HashSet<&str> =
            snap.disabled.iter().map(|d| d.package_id.as_str()).collect();
        assert!(disabled_pkgs.contains("pack.disabled"));
        assert!(disabled_pkgs.contains("inactive.hugslib"));
        assert_eq!(snap.disabled.len(), 2);

        assert_eq!(snap.hidden.len(), 2);

        assert_eq!(snap.active.len(), 7);
        assert!(!snap.active[0].can_disable);
        assert!(snap.active[1].can_disable);
        let unlisted = snap
            .active
            .iter()
            .find(|a| a.package_id == "pack.unlisted")
            .unwrap();
        assert!(unlisted.in_upstream_pack);
        let missing = snap
            .active
            .iter()
            .find(|a| a.package_id == "orphan.missing")
            .unwrap();
        assert_eq!(missing.source, ModSource::Missing);
        assert!(!missing.warnings.is_empty());

        // On-demand preview resolution works cleanly across views
        let pv = snap
            .build_preview_by_key(&missing.preview_key, &index, &HashMap::new(), Path::new("/tmp"))
            .unwrap();
        assert_eq!(pv.source_label, "Missing from disk");
        assert!(!pv.warnings.is_empty());
    }
}
