use crate::app_meta::{is_protected_package_id, workshop_url};
use crate::local_mods::{LocalModIndex, LocalModInfo, ModDependency, ModSource};
use crate::mods_config::ModsConfig;
use crate::state_store::{ChangeKind, HiddenStore, WorkshopItemMeta};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Unified preview/detail model shared by Main List, Entire List, Hidden, Disabled, and History.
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
    pub preview_image_path: Option<PathBuf>,
    pub preview_url: Option<String>,
    pub workshop_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PendingChange {
    pub workshop_id: u64,
    pub package_id: Option<String>,
    pub title: String,
    pub kind: ChangeKind,
    pub warnings: Vec<String>,
    pub preview: ModPreviewData,
}

#[derive(Debug, Clone)]
pub struct HiddenDisplayItem {
    pub workshop_id: u64,
    pub title: String,
    pub kind: ChangeKind,
    pub still_in_delta: bool,
    pub preview: ModPreviewData,
}

#[derive(Debug, Clone)]
pub struct DisabledModItem {
    pub package_id: String,
    pub title: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub in_upstream_pack: bool,
    pub preview: ModPreviewData,
}

#[derive(Debug, Clone)]
pub struct ActiveModItem {
    pub load_order_index: usize,
    pub package_id: String,
    pub title: String,
    pub author: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub can_disable: bool,
    pub in_upstream_pack: bool,
    pub preview: ModPreviewData,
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

    /// Patches the cached thumbnail path for a single Workshop ID in-place without
    /// rebuilding the entire 1,500+ mod snapshot.
    pub fn patch_thumbnail(&mut self, workshop_id: u64, path: &std::path::Path) -> bool {
        let mut changed = false;
        let p = Some(path.to_path_buf());
        for item in &mut self.pending {
            if item.workshop_id == workshop_id {
                item.preview.preview_image_path = p.clone();
                changed = true;
            }
        }
        for item in &mut self.hidden {
            if item.workshop_id == workshop_id {
                item.preview.preview_image_path = p.clone();
                changed = true;
            }
        }
        for item in &mut self.disabled {
            if item.workshop_id == Some(workshop_id) {
                item.preview.preview_image_path = p.clone();
                changed = true;
            }
        }
        for item in &mut self.active {
            if item.workshop_id == Some(workshop_id) {
                item.preview.preview_image_path = p.clone();
                changed = true;
            }
        }
        changed
    }

    /// Patches freshly fetched Workshop metadata for one Workshop ID in-place so
    /// lazy hover fetches and background refreshes never rebuild the full snapshot.
    pub fn patch_metadata(&mut self, meta: &WorkshopItemMeta) -> bool {
        let mut changed = false;
        let apply = |preview: &mut ModPreviewData| {
            if !meta.title.trim().is_empty() {
                preview.title = meta.title.clone();
            }
            if !meta.description.trim().is_empty() {
                preview.description = meta.description.clone();
            }
            if meta.file_size > 0 {
                preview.file_size = Some(meta.file_size);
            }
            if meta.time_updated > 0 {
                preview.time_updated = Some(meta.time_updated);
            }
            if meta.subscriptions > 0 {
                preview.subscriptions = Some(meta.subscriptions);
            }
            if !meta.tags.is_empty() {
                preview.tags = meta.tags.clone();
            }
            if preview.author.is_none()
                && let Some(name) = meta.creator_name.as_ref().filter(|a| !a.trim().is_empty())
            {
                preview.author = Some(name.clone());
            }
            if preview.preview_url.is_none() {
                preview.preview_url = meta.preview_url.clone();
            }
        };

        for item in &mut self.pending {
            if item.workshop_id == meta.workshop_id {
                if !meta.title.trim().is_empty() {
                    item.title = meta.title.clone();
                }
                apply(&mut item.preview);
                changed = true;
            }
        }
        for item in &mut self.hidden {
            if item.workshop_id == meta.workshop_id {
                if !meta.title.trim().is_empty() {
                    item.title = meta.title.clone();
                }
                apply(&mut item.preview);
                changed = true;
            }
        }
        for item in &mut self.disabled {
            if item.workshop_id == Some(meta.workshop_id) {
                if !meta.title.trim().is_empty() {
                    item.title = meta.title.clone();
                }
                apply(&mut item.preview);
                changed = true;
            }
        }
        for item in &mut self.active {
            if item.workshop_id == Some(meta.workshop_id) {
                if !meta.title.trim().is_empty() {
                    item.title = meta.title.clone();
                }
                apply(&mut item.preview);
                changed = true;
            }
        }
        changed
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compute_snapshot(
    upstream_live_ids: &HashSet<u64>,
    raw_upstream_ids: &HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    hidden_store: &HiddenStore,
    metadata: &HashMap<u64, WorkshopItemMeta>,
    thumbnails_dir: &std::path::Path,
) -> DiffSnapshot {
    let active_pkg_set: HashSet<String> = mods_config.active_mods.iter().cloned().collect();

    // Reverse dependency map among currently active mods: dep_package_id -> list of active mod names depending on it
    let mut reverse_deps: HashMap<String, Vec<String>> = HashMap::new();
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.by_package_id.get(pkg) {
            for dep in &info.dependencies {
                reverse_deps
                    .entry(dep.package_id.clone())
                    .or_default()
                    .push(info.name.clone());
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
        let meta = metadata.get(&wid);
        let title = meta
            .map(|m| m.title.clone())
            .unwrap_or_else(|| format!("Workshop #{wid}"));
        let preview = build_preview(
            None,
            meta,
            Some(wid),
            None,
            "Workshop",
            "Pending Addition",
            Some(ChangeKind::Add),
            Vec::new(),
            thumbnails_dir,
        );
        pending_adds.push(PendingChange {
            workshop_id: wid,
            package_id: None,
            title,
            kind: ChangeKind::Add,
            warnings: Vec::new(),
            preview,
        });
    }

    // 2. Removals: Workshop mods that are BOTH on disk AND active in ModsConfig.xml,
    // and NOT listed in the upstream collections (`raw_upstream_ids`).
    // Checking `raw_upstream_ids` (not just `upstream_live_ids`) keeps unlisted or
    // temporarily hidden collection items from being falsely flagged for removal when
    // Steam's anonymous Web API returns `result != 1` for them.
    for (wid, local_info) in &local_index.by_workshop_id {
        if !active_pkg_set.contains(&local_info.package_id) {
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
        if let Some(dependents) = reverse_deps.get(&local_info.package_id) {
            // Filter out dependents that are themselves being removed
            let staying_dependents: Vec<&String> = dependents
                .iter()
                .filter(|dep_name| *dep_name != &local_info.name)
                .collect();
            if !staying_dependents.is_empty() {
                let sample = staying_dependents
                    .iter()
                    .take(3)
                    .map(|s| s.as_str())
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

        let meta = metadata.get(wid);
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| local_info.name.clone());

        let preview = build_preview(
            Some(local_info),
            meta,
            Some(*wid),
            Some(local_info.package_id.clone()),
            "Workshop",
            "Pending Removal",
            Some(ChangeKind::Remove),
            warnings.clone(),
            thumbnails_dir,
        );
        pending_removes.push(PendingChange {
            workshop_id: *wid,
            package_id: Some(local_info.package_id.clone()),
            title,
            kind: ChangeKind::Remove,
            warnings,
            preview,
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
            let local_info = local_index.by_workshop_id.get(&entry.workshop_id);
            let meta = metadata.get(&entry.workshop_id);
            let title = meta
                .map(|m| m.title.clone())
                .or_else(|| local_info.map(|l| l.name.clone()))
                .unwrap_or_else(|| entry.title.clone());
            let still_in_delta = hidden_in_delta.contains(&entry.workshop_id);
            let status = match entry.kind {
                ChangeKind::Add => "Hidden Addition",
                ChangeKind::Remove => "Hidden Removal (Kept)",
            };
            let preview = build_preview(
                local_info,
                meta,
                Some(entry.workshop_id),
                local_info.map(|l| l.package_id.clone()),
                "Workshop",
                status,
                Some(entry.kind),
                Vec::new(),
                thumbnails_dir,
            );
            HiddenDisplayItem {
                workshop_id: entry.workshop_id,
                title,
                kind: entry.kind,
                still_in_delta,
                preview,
            }
        })
        .collect();
    hidden.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));

    // 4. Disabled mods: ALL installed mods on disk (Workshop + Local) NOT in ModsConfig.xml activeMods
    let mut seen_disabled_pkg = HashSet::new();
    let mut disabled: Vec<DisabledModItem> = Vec::new();
    for info in &local_index.all_installed {
        if info.source == ModSource::Dlc {
            continue;
        }
        if active_pkg_set.contains(&info.package_id) {
            continue;
        }
        if !seen_disabled_pkg.insert(info.package_id.clone()) {
            continue;
        }
        let meta = info.workshop_id.and_then(|wid| metadata.get(&wid));
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| info.name.clone());
        let in_upstream_pack = info
            .workshop_id
            .is_some_and(|wid| raw_upstream_ids.contains(&wid) || upstream_live_ids.contains(&wid));
        let source_label = match info.source {
            ModSource::Dlc => "DLC",
            ModSource::Local => "Local",
            ModSource::Workshop => "Workshop",
            ModSource::Missing => "Missing from disk",
        };
        let mut warnings = Vec::new();
        for dep in &info.dependencies {
            if !active_pkg_set.contains(&dep.package_id) {
                let dep_label = dep.display_name.as_deref().unwrap_or(&dep.package_id);
                warnings.push(format!("Requires inactive dependency: {dep_label}"));
            }
        }
        let preview = build_preview(
            Some(info),
            meta,
            info.workshop_id,
            Some(info.package_id.clone()),
            source_label,
            "Disabled on disk",
            None,
            warnings,
            thumbnails_dir,
        );
        disabled.push(DisabledModItem {
            package_id: info.package_id.clone(),
            title,
            source: info.source,
            workshop_id: info.workshop_id,
            in_upstream_pack,
            preview,
        });
    }
    disabled.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));

    // 5. Active mods: ALL entries from ModsConfig.xml (for the Entire List popup)
    let mut active: Vec<ActiveModItem> = Vec::with_capacity(mods_config.active_mods.len());
    for (idx, pkg) in mods_config.active_mods.iter().enumerate() {
        let local_info = local_index.by_package_id.get(pkg);
        let workshop_id = local_info.and_then(|l| l.workshop_id);
        let meta = workshop_id.and_then(|wid| metadata.get(&wid));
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
        let author = local_info
            .map(|l| l.author.clone())
            .unwrap_or_default();
        let can_disable = !is_protected_package_id(pkg);
        let in_upstream_pack = workshop_id
            .is_some_and(|wid| raw_upstream_ids.contains(&wid) || upstream_live_ids.contains(&wid));
        let source_label = match source {
            ModSource::Dlc => "Core / DLC",
            ModSource::Local => "Local",
            ModSource::Workshop => "Workshop",
            ModSource::Missing => "Missing from disk",
        };
        let status_label = if source == ModSource::Missing {
            "Active (missing)"
        } else {
            "Active"
        };
        let mut warnings = Vec::new();
        if let Some(info) = local_info {
            for dep in &info.dependencies {
                if !active_pkg_set.contains(&dep.package_id) {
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
        let preview = build_preview(
            local_info,
            meta,
            workshop_id,
            Some(pkg.clone()),
            source_label,
            status_label,
            None,
            warnings,
            thumbnails_dir,
        );
        active.push(ActiveModItem {
            load_order_index: idx + 1,
            package_id: pkg.clone(),
            title,
            author,
            source,
            workshop_id,
            can_disable,
            in_upstream_pack,
            preview,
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
    thumbnails_dir: &std::path::Path,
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
        .or_else(|| local.map(|l| l.description.clone()))
        .unwrap_or_default();

    let cached_thumb = workshop_id
        .map(|wid| thumbnails_dir.join(format!("{wid}.img")))
        .filter(|p| p.is_file());

    let preview_image_path = cached_thumb.or_else(|| local.and_then(|l| l.preview_image_path.clone()));

    let key = workshop_id
        .map(|w| format!("ws:{w}"))
        .or_else(|| package_id.as_ref().map(|p| format!("pkg:{p}")))
        .unwrap_or_else(|| title.clone());

    ModPreviewData {
        key,
        title,
        workshop_id,
        package_id,
        author: local
            .map(|l| l.author.clone())
            .filter(|a| !a.is_empty())
            .or_else(|| {
                meta.and_then(|m| m.creator_name.clone())
                    .filter(|a| !a.trim().is_empty())
            }),
        description,
        source_label: source_label.to_string(),
        status_label: status_label.to_string(),
        change_kind,
        file_size: meta
            .map(|m| m.file_size)
            .filter(|&s| s > 0)
            .or_else(|| local.and_then(|l| l.disk_size).filter(|&s| s > 0)),
        time_updated: meta
            .map(|m| m.time_updated)
            .filter(|&t| t > 0)
            .or_else(|| local.and_then(|l| l.disk_time_updated).filter(|&t| t > 0)),
        subscriptions: meta.map(|m| m.subscriptions).filter(|&s| s > 0),
        supported_versions: local.map(|l| l.supported_versions.clone()).unwrap_or_default(),
        tags: meta.map(|m| m.tags.clone()).unwrap_or_default(),
        dependencies: local.map(|l| l.dependencies.clone()).unwrap_or_default(),
        warnings,
        preview_image_path,
        preview_url: meta.and_then(|m| m.preview_url.clone()),
        workshop_url: workshop_id.map(workshop_url),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn make_local(pkg: &str, name: &str, source: ModSource, wid: Option<u64>, deps: &[&str]) -> LocalModInfo {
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
            if let Some(w) = info.workshop_id {
                index.by_workshop_id.insert(w, info.clone());
            }
            index.by_package_id.insert(info.package_id.clone(), info.clone());
            index.all_installed.push(info);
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

        // Pending: only 200 (Add) and 999 (Remove).
        // 555 is unlisted (absent from `upstream` live set) yet still in `raw_upstream`, so MUST NOT be flagged as a Removal!
        // 300 is disabled on disk, 400 & 761 are hidden, 888 is inactive on disk, local.custom is local!
        assert_eq!(snap.pending.len(), 2);
        assert_eq!(snap.pending[0].workshop_id, 200);
        assert_eq!(snap.pending[0].kind, ChangeKind::Add);
        assert_eq!(snap.pending[1].workshop_id, 999);
        assert_eq!(snap.pending[1].kind, ChangeKind::Remove);
        // Reverse dependency warning detected because pack.kept depends on pack.removed!
        assert!(!snap.pending[1].warnings.is_empty());

        // Disabled dropdown contains ALL inactive mods on disk (300 + 888)
        let disabled_pkgs: HashSet<&str> = snap.disabled.iter().map(|d| d.package_id.as_str()).collect();
        assert!(disabled_pkgs.contains("pack.disabled"));
        assert!(disabled_pkgs.contains("inactive.hugslib"));
        assert_eq!(snap.disabled.len(), 2);

        // Hidden contains 400 and 761
        assert_eq!(snap.hidden.len(), 2);

        // Active contains all 7 mods from ModsConfig.xml, Core cannot be disabled
        assert_eq!(snap.active.len(), 7);
        assert!(!snap.active[0].can_disable);
        assert!(snap.active[1].can_disable);
        // Unlisted pack mod keeps its in_upstream_pack badge
        let unlisted = snap.active.iter().find(|a| a.package_id == "pack.unlisted").unwrap();
        assert!(unlisted.in_upstream_pack);
        // Active ModsConfig entry with no files on disk is flagged as Missing (never Local!) with a warning
        let missing = snap.active.iter().find(|a| a.package_id == "orphan.missing").unwrap();
        assert_eq!(missing.source, ModSource::Missing);
        assert!(!missing.preview.warnings.is_empty());
    }
}
