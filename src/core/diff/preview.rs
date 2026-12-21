use super::{
    ActiveModItem, DiffSnapshot, DisabledModItem, HiddenDisplayItem, PendingChange,
    make_preview_key, resolve_author, resolve_file_size, resolve_time_updated,
};
use crate::app_meta::workshop_url;
use crate::core::state_store::{ChangeKind, WorkshopItemMeta};
use crate::model::ids::PackageId;
use crate::rimworld::local_mods::{
    LocalModIndex, LocalModInfo, ModDependency, ModSource, read_about_description,
};
use crate::safety::SafetyReport;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Preview details built on demand for the currently hovered or pinned mod.
#[derive(Debug, Clone)]
pub struct ModPreviewData {
    pub key: String,
    pub title: String,
    pub workshop_id: Option<u64>,
    pub package_id: Option<PackageId>,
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

impl DiffSnapshot {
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
        build_preview(PreviewBuildArgs {
            local,
            meta,
            workshop_id: Some(item.workshop_id),
            package_id: item.package_id.clone(),
            source_label: "Workshop",
            status_label: status,
            change_kind: Some(item.kind),
            warnings: item.warnings.clone(),
            thumbnails_dir,
        })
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
        build_preview(PreviewBuildArgs {
            local,
            meta,
            workshop_id: Some(item.workshop_id),
            package_id: item.package_id.clone(),
            source_label: "Workshop",
            status_label: status,
            change_kind: Some(item.kind),
            warnings: Vec::new(),
            thumbnails_dir,
        })
    }

    pub fn build_preview_for_disabled(
        &self,
        item: &DisabledModItem,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .get_by_package(&item.package_id)
            .map(Arc::as_ref);
        let meta = item
            .workshop_id
            .and_then(|wid| metadata.get(&wid))
            .map(Arc::as_ref);
        build_preview(PreviewBuildArgs {
            local,
            meta,
            workshop_id: item.workshop_id,
            package_id: Some(item.package_id.clone()),
            source_label: source_label(item.source, false),
            status_label: "Disabled on disk",
            change_kind: None,
            warnings: item.warnings.clone(),
            thumbnails_dir,
        })
    }

    pub fn build_preview_for_active(
        &self,
        item: &ActiveModItem,
        local_index: &LocalModIndex,
        metadata: &HashMap<u64, Arc<WorkshopItemMeta>>,
        thumbnails_dir: &Path,
    ) -> ModPreviewData {
        let local = local_index
            .get_by_package(&item.package_id)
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
        build_preview(PreviewBuildArgs {
            local,
            meta,
            workshop_id: item.workshop_id,
            package_id: Some(item.package_id.clone()),
            source_label: source_label(item.source, true),
            status_label: status,
            change_kind: None,
            warnings: item.warnings.clone(),
            thumbnails_dir,
        })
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

fn source_label(source: ModSource, active_view: bool) -> &'static str {
    match source {
        ModSource::Dlc if active_view => "Core / DLC",
        ModSource::Dlc => "DLC",
        ModSource::Local => "Local",
        ModSource::Workshop => "Workshop",
        ModSource::Missing => "Missing from disk",
    }
}

struct PreviewBuildArgs<'a> {
    local: Option<&'a LocalModInfo>,
    meta: Option<&'a WorkshopItemMeta>,
    workshop_id: Option<u64>,
    package_id: Option<PackageId>,
    source_label: &'a str,
    status_label: &'a str,
    change_kind: Option<ChangeKind>,
    warnings: Vec<String>,
    thumbnails_dir: &'a Path,
}

fn build_preview(args: PreviewBuildArgs<'_>) -> ModPreviewData {
    let PreviewBuildArgs {
        local,
        meta,
        workshop_id,
        package_id,
        source_label,
        status_label,
        change_kind,
        warnings,
        thumbnails_dir,
    } = args;
    let title = meta
        .map(|m| m.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| local.map(|l| l.name.clone()))
        .or_else(|| package_id.as_ref().map(|p| p.as_str().to_string()))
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
