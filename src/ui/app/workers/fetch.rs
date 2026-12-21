use super::{
    FETCH_POOL_THREADS, FetchJob, MAINTENANCE_RUNNING, MaintenanceGuard, PreviewSlot,
    ProgressionApp, STALE_META_AGE_HOURS, WorkerEvent,
};
use crate::core::diff::ModPreviewData;
use crate::core::state_store::{MetadataCache, WorkshopItemMeta};
use crate::rimworld::local_mods::LocalModIndex;
use crate::steam::web::SteamWebClient;
use async_channel::Sender;
use chrono::{Duration as ChronoDuration, Utc};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

pub(crate) fn spawn_fetch_pool(
    client: Option<SteamWebClient>,
    event_tx: Sender<WorkerEvent>,
    shutdown: Arc<AtomicBool>,
) -> Sender<FetchJob> {
    let (tx, rx) = async_channel::unbounded::<FetchJob>();
    for _ in 0..FETCH_POOL_THREADS {
        let rx = rx.clone();
        let client = client.clone();
        let event_tx = event_tx.clone();
        let shutdown = Arc::clone(&shutdown);
        thread::spawn(move || {
            while let Ok(job) = rx.recv_blocking() {
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                let Some(cli) = client.as_ref() else {
                    match job {
                        FetchJob::Meta { workshop_id } => {
                            let _ = event_tx.send_blocking(WorkerEvent::MetaFailed { workshop_id });
                        }
                        FetchJob::Thumbnail { workshop_id, .. } => {
                            let _ = event_tx.send_blocking(WorkerEvent::ThumbnailFinished {
                                workshop_id,
                                path: None,
                            });
                        }
                    }
                    continue;
                };
                match job {
                    FetchJob::Meta { workshop_id } => {
                        match cli.fetch_file_details(&[workshop_id]) {
                            Ok((live, _)) if !live.is_empty() => {
                                let mut live_arc: HashMap<u64, Arc<WorkshopItemMeta>> = live
                                    .into_iter()
                                    .map(|(w, m)| (w, Arc::new(m)))
                                    .collect();
                                let mut known = HashMap::new();
                                cli.resolve_missing_authors(
                                    &mut live_arc,
                                    &[workshop_id],
                                    &mut known,
                                );
                                let _ = event_tx.send_blocking(WorkerEvent::MetaFetched {
                                    items: live_arc,
                                    persist: true,
                                });
                            }
                            _ => {
                                let _ = event_tx
                                    .send_blocking(WorkerEvent::MetaFailed { workshop_id });
                            }
                        }
                    }
                    FetchJob::Thumbnail {
                        workshop_id,
                        url,
                        dest,
                    } => {
                        let path = cli.download_thumbnail(&url, &dest).ok().map(|()| dest);
                        let _ = event_tx.send_blocking(WorkerEvent::ThumbnailFinished {
                            workshop_id,
                            path,
                        });
                    }
                }
            }
        });
    }
    tx
}

impl ProgressionApp {
    pub(super) fn patch_preview_thumbnail(&mut self, workshop_id: u64, path: &std::path::Path) {
        for slot in [PreviewSlot::Main, PreviewSlot::Entire] {
            let state = match slot {
                PreviewSlot::Main => &mut self.main_preview,
                PreviewSlot::Entire => &mut self.entire_preview,
            };
            if let Some(shown) = &mut state.shown
                && shown.workshop_id == Some(workshop_id)
            {
                shown.preview_image_path = Some(path.to_path_buf());
            }
        }
    }

    pub(super) fn patch_preview_meta(&mut self, meta: &WorkshopItemMeta) {
        for slot in [PreviewSlot::Main, PreviewSlot::Entire] {
            let state = match slot {
                PreviewSlot::Main => &mut self.main_preview,
                PreviewSlot::Entire => &mut self.entire_preview,
            };
            let matches = state
                .shown
                .as_ref()
                .is_some_and(|s| s.workshop_id == Some(meta.workshop_id));
            if matches && let Some(mut updated) = state.shown.clone() {
                if !meta.title.trim().is_empty() {
                    updated.title = meta.title.clone();
                }
                if !meta.description.trim().is_empty() {
                    updated.description = meta.description.clone();
                }
                if meta.file_size > 0 {
                    updated.file_size = Some(meta.file_size);
                }
                if meta.time_updated > 0 {
                    updated.time_updated = Some(meta.time_updated);
                }
                if meta.subscriptions > 0 {
                    updated.subscriptions = Some(meta.subscriptions);
                }
                if !meta.tags.is_empty() {
                    updated.tags = meta.tags.clone();
                }
                if updated.author.is_none()
                    && let Some(name) = meta.creator_name.as_ref().filter(|a| !a.trim().is_empty())
                {
                    updated.author = Some(name.clone());
                }
                if updated.preview_url.is_none() {
                    updated.preview_url = meta.preview_url.clone();
                }
                state.set_shown(Some(updated));
            }
        }
    }

    /// Merges newly fetched metadata into `metadata.json` strictly on a background
    /// thread under the cache lock so concurrent maintenance/pruning is never overwritten.
    pub(super) fn merge_metadata_cache_async(&self, items: HashMap<u64, Arc<WorkshopItemMeta>>) {
        if items.is_empty() {
            return;
        }
        let dirs = self.dirs.clone();
        thread::spawn(move || {
            let _ = MetadataCache::update_on_disk(&dirs, |disk| {
                for (wid, meta) in items {
                    disk.dead_ids.remove(&wid);
                    disk.items.insert(wid, meta);
                }
                true
            });
        });
    }

    /// Runs silently after the UI is already interactive:
    /// 1. Single-flight guarded so rapid Refreshes never stack overlapping pruners.
    /// 2. Sweeps orphaned `.tmp` files from prior crashed runs and prunes unneeded
    ///    metadata/thumbnails safely via `MetadataCache::update_on_disk`.
    /// 3. Gently refreshes stale (>24h) cached metadata in small 50-item chunks,
    ///    checking the shutdown flag between chunks so closing the app stops cleanly.
    pub(super) fn spawn_background_cache_maintenance(&self, raw_upstream_ids: HashSet<u64>) {
        if MAINTENANCE_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        let shutdown = Arc::clone(&self.shutdown);
        let shared_client = self.web_client.clone();

        let mut keep_ids: HashSet<u64> = self.upstream_live_ids.clone();
        keep_ids.extend(self.local_index.by_workshop_id.keys().copied());
        keep_ids.extend(self.hidden_store.entries.keys().copied());
        for block in &self.history_store.blocks {
            for item in &block.items {
                keep_ids.insert(item.workshop_id);
            }
        }
        let keep_dead_ids = raw_upstream_ids;

        thread::spawn(move || {
            let _guard = MaintenanceGuard;
            if shutdown.load(Ordering::Relaxed) {
                return;
            }

            // 1. Prune unused entries/thumbnails & sweep crash-leftover `.tmp` files
            //    atomically against the latest on-disk cache.
            let mut stale_ids: Vec<u64> = Vec::new();
            let stale_cutoff = Utc::now() - ChronoDuration::hours(STALE_META_AGE_HOURS);
            let mut pruned_banners_total = 0usize;
            let _ = MetadataCache::update_on_disk(&dirs, |disk| {
                let (pruned_meta, pruned_thumbs) =
                    disk.prune_unused(&dirs, &keep_ids, &keep_dead_ids);
                // The carousel cycles through the whole pool, so keep about a
                // pool's worth (~35 KB each) instead of regenerating every run.
                let pruned_carousel =
                    crate::ui::discovery::prune_thumb_cache(&dirs.carousel_thumbs_dir, 1600);
                let pruned_banners =
                    crate::ui::discovery::prune_thumb_cache(&dirs.banner_thumbs_dir, 200);
                pruned_banners_total = pruned_banners;
                if pruned_meta > 0 || pruned_thumbs > 0 || pruned_carousel > 0 || pruned_banners > 0 {
                    tracing::info!(
                        "Background cache prune: removed {pruned_meta} metadata entries, {pruned_thumbs} thumbnails, {pruned_carousel} carousel thumbs, {pruned_banners} preview banners"
                    );
                }
                stale_ids = keep_ids
                    .iter()
                    .copied()
                    .filter(|wid| {
                        disk.items
                            .get(wid)
                            .is_some_and(|m| m.fetched_at < stale_cutoff)
                    })
                    .take(200)
                    .collect();
                pruned_meta > 0
            });

            if pruned_banners_total > 0 {
                let _ = tx.send_blocking(WorkerEvent::BannerThumbsPruned);
            }

            if stale_ids.is_empty() || shutdown.load(Ordering::Relaxed) {
                return;
            }

            // 2. Gently refresh stale items in small 50-item chunks, stopping cleanly on shutdown.
            let Some(client) = shared_client.or_else(|| SteamWebClient::new().ok()) else {
                return;
            };
            for chunk in stale_ids.chunks(50) {
                if shutdown.load(Ordering::Relaxed) {
                    return;
                }
                let Ok((live, dead)) = client.fetch_file_details(chunk) else {
                    break;
                };
                if live.is_empty() && dead.is_empty() {
                    continue;
                }
                let live_arc: HashMap<u64, Arc<WorkshopItemMeta>> =
                    live.into_iter().map(|(w, m)| (w, Arc::new(m))).collect();
                let live_for_ui = live_arc.clone();
                let now = Utc::now();
                let _ = MetadataCache::update_on_disk(&dirs, |disk| {
                    for wid in &dead {
                        disk.items.remove(wid);
                        disk.dead_ids.insert(*wid, now);
                    }
                    for (wid, meta) in live_arc {
                        disk.dead_ids.remove(&wid);
                        disk.items.insert(wid, meta);
                    }
                    true
                });
                if !live_for_ui.is_empty() && !shutdown.load(Ordering::Relaxed) {
                    let _ = tx.send_blocking(WorkerEvent::MetaFetched {
                        items: live_for_ui,
                        persist: false,
                    });
                }
            }
        });
    }

    pub(crate) fn request_lazy_metadata(&mut self, preview: &ModPreviewData) {
        let Some(wid) = preview.workshop_id else {
            return;
        };
        let is_known_dead = self.metadata_cache.dead_ids.contains_key(&wid);
        if !self.metadata_cache.items.contains_key(&wid)
            && !is_known_dead
            && self.loading_meta_wids.insert(wid)
        {
            let _ = self.fetch_tx.send_blocking(FetchJob::Meta { workshop_id: wid });
        } else if preview.preview_image_path.is_none()
            && let Some(url) = preview.preview_url.clone()
        {
            self.request_thumbnail_download(wid, url);
        }
    }

    pub(super) fn request_thumbnail_download(&mut self, workshop_id: u64, url: String) {
        let dest = MetadataCache::thumbnail_path(&self.dirs, workshop_id);
        if dest.is_file() || !self.requested_thumb_wids.insert(workshop_id) {
            return;
        }
        let _ = self.fetch_tx.send_blocking(FetchJob::Thumbnail {
            workshop_id,
            url,
            dest,
        });
    }

}

/// Maps `creator_steam_id -> display author` using cached persona names and
/// already-installed Workshop mods' `About.xml` `<author>` values (picking the
/// most common non-empty author string per creator ID).
pub(super) fn build_known_creators(
    local_index: &LocalModIndex,
    cached: &HashMap<u64, Arc<WorkshopItemMeta>>,
) -> HashMap<String, String> {
    let mut known: HashMap<String, String> = HashMap::new();
    let mut vote_counts: HashMap<&str, HashMap<&str, usize>> = HashMap::new();

    for (wid, meta) in cached {
        let Some(sid) = meta.creator_steam_id.as_deref() else {
            continue;
        };
        if let Some(name) = meta.creator_name.as_deref().filter(|n| !n.trim().is_empty()) {
            known.entry(sid.to_string()).or_insert_with(|| name.to_string());
        }
        if let Some(local) = local_index.by_workshop_id.get(wid) {
            let author = local.author.trim();
            if !author.is_empty() {
                *vote_counts.entry(sid).or_default().entry(author).or_insert(0) += 1;
            }
        }
    }

    for (sid, counts) in vote_counts {
        if known.contains_key(sid) {
            continue;
        }
        if let Some((best_author, _)) = counts
            .into_iter()
            .max_by(|(a_name, a_cnt), (b_name, b_cnt)| {
                a_cnt.cmp(b_cnt).then_with(|| b_name.len().cmp(&a_name.len()))
            })
        {
            known.insert(sid.to_string(), best_author.to_string());
        }
    }

    known
}
