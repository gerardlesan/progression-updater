mod preview;
pub use preview::ModPreviewData;

use crate::app_meta::is_protected_package_id;
use crate::core::state_store::{ChangeKind, HiddenStore, WorkshopItemMeta};
use crate::model::ids::{PackageId, PackageSet};
use crate::rimworld::local_mods::{LocalModIndex, LocalModInfo, ModSource};
use crate::rimworld::mods_config::ModsConfig;
use crate::safety::RemovalCandidate;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct PendingChange {
    pub workshop_id: u64,
    pub package_id: Option<PackageId>,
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
    pub package_id: Option<PackageId>,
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
    pub package_id: PackageId,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub in_upstream_pack: bool,
    /// Display timestamp (remote Workshop update time if cached, else on-disk timestamp).
    pub time_updated: Option<i64>,
    pub disk_size: Option<u64>,
    pub disk_time_updated: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ActiveModItem {
    pub load_order_index: usize,
    pub package_id: PackageId,
    pub preview_key: String,
    pub title: String,
    pub author: String,
    pub source: ModSource,
    pub workshop_id: Option<u64>,
    pub can_disable: bool,
    pub in_upstream_pack: bool,
    /// Display timestamp (remote Workshop update time if cached, else on-disk timestamp).
    pub time_updated: Option<i64>,
    pub disk_size: Option<u64>,
    pub disk_time_updated: Option<i64>,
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

        let apply_patch = |title: &mut String,
                           author: &mut String,
                           file_size: Option<&mut Option<u64>>,
                           time_updated: &mut Option<i64>| {
            if let Some(t) = fresh_title {
                *title = t.to_string();
            }
            if author.is_empty()
                && let Some(a) = fresh_author
            {
                *author = a.to_string();
            }
            if let Some(fsz) = file_size
                && meta.file_size > 0
            {
                *fsz = Some(meta.file_size);
            }
            if meta.time_updated > 0 {
                *time_updated = Some(meta.time_updated);
            }
        };

        for item in &mut self.pending {
            if item.workshop_id == meta.workshop_id {
                apply_patch(
                    &mut item.title,
                    &mut item.author,
                    Some(&mut item.file_size),
                    &mut item.time_updated,
                );
                changed = true;
            }
        }
        for item in &mut self.hidden {
            if item.workshop_id == meta.workshop_id {
                apply_patch(&mut item.title, &mut item.author, None, &mut item.time_updated);
                changed = true;
            }
        }
        for item in &mut self.disabled {
            if item.workshop_id == Some(meta.workshop_id) {
                apply_patch(&mut item.title, &mut item.author, None, &mut item.time_updated);
                changed = true;
            }
        }
        for item in &mut self.active {
            if item.workshop_id == Some(meta.workshop_id) {
                apply_patch(&mut item.title, &mut item.author, None, &mut item.time_updated);
                changed = true;
            }
        }
        changed
    }
}

pub fn make_preview_key(workshop_id: Option<u64>, package_id: Option<&str>, fallback: &str) -> String {
    workshop_id
        .map(|w| format!("ws:{w}"))
        .or_else(|| package_id.map(|p| format!("pkg:{p}")))
        .unwrap_or_else(|| fallback.to_string())
}

pub(super) fn resolve_author(local: Option<&LocalModInfo>, meta: Option<&WorkshopItemMeta>) -> String {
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

pub(super) fn resolve_file_size(
    local: Option<&LocalModInfo>,
    meta: Option<&WorkshopItemMeta>,
) -> Option<u64> {
    meta.map(|m| m.file_size)
        .filter(|&s| s > 0)
        .or_else(|| local.and_then(|l| l.disk_size).filter(|&s| s > 0))
}

pub(super) fn resolve_time_updated(
    local: Option<&LocalModInfo>,
    meta: Option<&WorkshopItemMeta>,
) -> Option<i64> {
    meta.map(|m| m.time_updated)
        .filter(|&t| t > 0)
        .or_else(|| local.and_then(|l| l.disk_time_updated).filter(|&t| t > 0))
}

struct SnapshotCtx<'a> {
    upstream_live_ids: &'a HashSet<u64>,
    raw_upstream_ids: &'a HashSet<u64>,
    mods_config: &'a ModsConfig,
    local_index: &'a LocalModIndex,
    hidden_store: &'a HiddenStore,
    metadata: &'a HashMap<u64, Arc<WorkshopItemMeta>>,
    active_pkg_set: PackageSet,
}

/// Keyed by canonical `_steam`-stripped package ID so `author.mod` and `author.mod_steam`
/// match consistently when checking reverse dependencies.
type ReverseDeps<'a> = HashMap<&'a str, Vec<(&'a PackageId, &'a str)>>;

fn build_reverse_deps<'a>(
    mods_config: &'a ModsConfig,
    local_index: &'a LocalModIndex,
) -> ReverseDeps<'a> {
    let mut reverse_deps: ReverseDeps<'a> = HashMap::new();
    for pkg in &mods_config.active_mods {
        if let Some(info) = local_index.get_by_package(pkg) {
            for dep in &info.dependencies {
                reverse_deps
                    .entry(dep.package_id.base_without_steam())
                    .or_default()
                    .push((&info.package_id, info.name.as_str()));
            }
        }
    }
    reverse_deps
}

fn build_pending_changes(ctx: &SnapshotCtx<'_>, reverse_deps: &ReverseDeps<'_>) -> (Vec<PendingChange>, HashSet<u64>) {
    let mut pending_adds: Vec<PendingChange> = Vec::new();
    let mut pending_removes: Vec<PendingChange> = Vec::new();
    let mut hidden_in_delta: HashSet<u64> = HashSet::new();

    for &wid in ctx.upstream_live_ids {
        if ctx.local_index.by_workshop_id.contains_key(&wid) {
            continue;
        }
        if ctx.hidden_store.is_hidden(wid) {
            hidden_in_delta.insert(wid);
            continue;
        }
        let meta = ctx.metadata.get(&wid).map(Arc::as_ref);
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

    for (wid, local_arc) in &ctx.local_index.by_workshop_id {
        let local_info = local_arc.as_ref();
        if !ctx.active_pkg_set.contains(&local_info.package_id)
            || ctx.raw_upstream_ids.contains(wid)
            || ctx.upstream_live_ids.contains(wid)
        {
            continue;
        }
        if ctx.hidden_store.is_hidden(*wid) {
            hidden_in_delta.insert(*wid);
            continue;
        }
        let warnings = removal_warnings(ctx, local_info, reverse_deps);
        let meta = ctx.metadata.get(wid).map(Arc::as_ref);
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

    pending_adds.sort_by_key(|a| a.title.to_ascii_lowercase());
    pending_removes.sort_by_key(|a| a.title.to_ascii_lowercase());
    let mut pending = Vec::with_capacity(pending_adds.len() + pending_removes.len());
    pending.extend(pending_adds);
    pending.extend(pending_removes);
    (pending, hidden_in_delta)
}

fn removal_warnings(
    ctx: &SnapshotCtx<'_>,
    local_info: &LocalModInfo,
    reverse_deps: &ReverseDeps<'_>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let pack_copy = ctx.local_index.staying_copy(local_info, |w| {
        !ctx.raw_upstream_ids.contains(&w) && !ctx.upstream_live_ids.contains(&w)
    });
    if let Some(kept) = pack_copy {
        let name = &kept.name;
        warnings.push(format!(
            "Duplicate of {name} (same package ID): removing this copy keeps {name} enabled"
        ));
    } else if let Some(dependents) = reverse_deps.get(local_info.package_id.base_without_steam()) {
        let staying_dependents: Vec<&str> = dependents
            .iter()
            .filter(|(dep_pkg, _)| !dep_pkg.matches_steam_variant(&local_info.package_id))
            .map(|(_, dep_name)| *dep_name)
            .collect();
        if !staying_dependents.is_empty() {
            let sample = staying_dependents.iter().take(3).copied().collect::<Vec<_>>().join(", ");
            let more = if staying_dependents.len() > 3 {
                format!(" +{} more", staying_dependents.len() - 3)
            } else {
                String::new()
            };
            warnings.push(format!("Required by active mod(s): {sample}{more}"));
        }
    }
    warnings
}

fn build_hidden_items(ctx: &SnapshotCtx<'_>, hidden_in_delta: &HashSet<u64>) -> Vec<HiddenDisplayItem> {
    let mut hidden: Vec<HiddenDisplayItem> = ctx
        .hidden_store
        .entries
        .values()
        .map(|entry| {
            let local_info = ctx.local_index.by_workshop_id.get(&entry.workshop_id).map(Arc::as_ref);
            let meta = ctx.metadata.get(&entry.workshop_id).map(Arc::as_ref);
            let title = meta
                .map(|m| m.title.clone())
                .filter(|t| !t.trim().is_empty())
                .or_else(|| local_info.map(|l| l.name.clone()))
                .unwrap_or_else(|| entry.title.clone());
            let still_in_delta = hidden_in_delta.contains(&entry.workshop_id);
            let pkg = local_info.map(|l| l.package_id.clone());
            let is_active = pkg.as_ref().is_some_and(|p| ctx.active_pkg_set.contains(p));
            let preview_key =
                make_preview_key(Some(entry.workshop_id), pkg.as_deref(), &title);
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
    hidden.sort_by_key(|a| a.title.to_ascii_lowercase());
    hidden
}

fn build_disabled_items(ctx: &SnapshotCtx<'_>) -> Vec<DisabledModItem> {
    let mut seen_disabled_pkg: HashSet<&str> = HashSet::new();
    let mut disabled: Vec<DisabledModItem> = Vec::new();
    for info_arc in &ctx.local_index.all_installed {
        let info = info_arc.as_ref();
        if info.source == ModSource::Dlc
            || ctx.active_pkg_set.contains(&info.package_id)
            || !seen_disabled_pkg.insert(info.package_id.as_str())
        {
            continue;
        }
        let meta = info.workshop_id.and_then(|wid| ctx.metadata.get(&wid)).map(Arc::as_ref);
        let title = meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| info.name.clone());
        let in_upstream_pack = info
            .workshop_id
            .is_some_and(|wid| ctx.raw_upstream_ids.contains(&wid) || ctx.upstream_live_ids.contains(&wid));
        let warnings = info
            .dependencies
            .iter()
            .filter(|dep| !ctx.active_pkg_set.contains(&dep.package_id))
            .map(|dep| {
                let dep_label = dep.display_name.as_deref().unwrap_or(&dep.package_id);
                format!("Requires inactive dependency: {dep_label}")
            })
            .collect();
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
            disk_size: info.disk_size,
            disk_time_updated: info.disk_time_updated,
            warnings,
        });
    }
    disabled.sort_by_key(|a| a.title.to_ascii_lowercase());
    disabled
}

fn build_active_items(ctx: &SnapshotCtx<'_>) -> Vec<ActiveModItem> {
    let mut active: Vec<ActiveModItem> = Vec::with_capacity(ctx.mods_config.active_mods.len());
    for (idx, pkg) in ctx.mods_config.active_mods.iter().enumerate() {
        let local_info = ctx.local_index.get_by_package(pkg).map(Arc::as_ref);
        let workshop_id = local_info.and_then(|l| l.workshop_id);
        let meta = workshop_id.and_then(|wid| ctx.metadata.get(&wid)).map(Arc::as_ref);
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
            .unwrap_or_else(|| pkg.as_str().to_string());
        let in_upstream_pack = workshop_id
            .is_some_and(|wid| ctx.raw_upstream_ids.contains(&wid) || ctx.upstream_live_ids.contains(&wid));
        let warnings = if let Some(info) = local_info {
            info.dependencies
                .iter()
                .filter(|dep| !ctx.active_pkg_set.contains(&dep.package_id))
                .map(|dep| {
                    let dep_label = dep.display_name.as_deref().unwrap_or(&dep.package_id);
                    format!("Missing dependency: {dep_label}")
                })
                .collect()
        } else if source == ModSource::Missing {
            vec![
                "Listed in ModsConfig.xml, but no mod folder was found on disk. RimWorld skips missing mods until downloaded or disabled."
                    .to_string(),
            ]
        } else {
            Vec::new()
        };
        let preview_key = make_preview_key(workshop_id, Some(pkg), &title);
        active.push(ActiveModItem {
            load_order_index: idx + 1,
            package_id: pkg.clone(),
            preview_key,
            title,
            author: resolve_author(local_info, meta),
            source,
            workshop_id,
            can_disable: !is_protected_package_id(pkg),
            in_upstream_pack,
            time_updated: resolve_time_updated(local_info, meta),
            disk_size: local_info.and_then(|l| l.disk_size),
            disk_time_updated: local_info.and_then(|l| l.disk_time_updated),
            warnings,
        });
    }
    active
}

pub fn compute_snapshot(
    upstream_live_ids: &HashSet<u64>,
    raw_upstream_ids: &HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    hidden_store: &HiddenStore,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> DiffSnapshot {
    let ctx = SnapshotCtx {
        upstream_live_ids,
        raw_upstream_ids,
        mods_config,
        local_index,
        hidden_store,
        metadata,
        active_pkg_set: mods_config.active_mods.iter().cloned().collect(),
    };
    let reverse_deps = build_reverse_deps(mods_config, local_index);
    let (pending, hidden_in_delta) = build_pending_changes(&ctx, &reverse_deps);
    let hidden = build_hidden_items(&ctx, &hidden_in_delta);
    let disabled = build_disabled_items(&ctx);
    let active = build_active_items(&ctx);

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

/// Builds `RemovalCandidate`s from the current snapshot:
/// - All Pending Removals in Delta
/// - All Hidden Removals that are still active in `ModsConfig.xml`
pub fn collect_removal_candidates(
    snapshot: &DiffSnapshot,
    mods_config: &ModsConfig,
    local_index: &LocalModIndex,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> Vec<RemovalCandidate> {
    let active_set: PackageSet = mods_config.active_mods.iter().cloned().collect();
    let mut out = Vec::new();
    let mut seen_wids = HashSet::new();

    for p in &snapshot.pending {
        if p.kind != ChangeKind::Remove || !seen_wids.insert(p.workshop_id) {
            continue;
        }
        if let Some(local) = local_index.by_workshop_id.get(&p.workshop_id) {
            out.push(candidate_from_local(p.workshop_id, local, true, metadata));
        }
    }

    for h in &snapshot.hidden {
        if h.kind != ChangeKind::Remove {
            continue;
        }
        let Some(local) = local_index.by_workshop_id.get(&h.workshop_id) else {
            continue;
        };
        if !active_set.contains(&local.package_id) || !seen_wids.insert(h.workshop_id) {
            continue;
        }
        out.push(candidate_from_local(h.workshop_id, local, false, metadata));
    }

    out
}

fn candidate_from_local(
    workshop_id: u64,
    local: &LocalModInfo,
    is_pending_removal: bool,
    metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> RemovalCandidate {
    let workshop_description = metadata
        .get(&workshop_id)
        .map(|m| m.description.clone())
        .filter(|d| !d.trim().is_empty());
    RemovalCandidate {
        workshop_id,
        package_id: local.package_id.clone(),
        folder_path: local.folder_path.clone(),
        is_pending_removal,
        workshop_description,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rimworld::local_mods::ModDependency;
    use std::path::{Path, PathBuf};

    fn make_local(
        pkg: &str,
        name: &str,
        source: ModSource,
        wid: Option<u64>,
        deps: &[&str],
    ) -> LocalModInfo {
        LocalModInfo {
            package_id: PackageId::new(pkg),
            name: name.to_string(),
            author: "Author".to_string(),
            description: "Desc".to_string(),
            supported_versions: vec!["1.6".to_string()],
            dependencies: deps
                .iter()
                .map(|d| ModDependency {
                    package_id: PackageId::new(d),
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
