//! Background threads (Steam Web API, thumbnails, Steam sync, cache pruning)
//! and a reactive async channel loop that delivers results onto the UI thread
//! with zero polling and zero idle CPU.

use super::{ApplyState, PreviewSlot, ProgressionApp, SyncJobKind};
use crate::diff::ModPreviewData;
use crate::local_mods::LocalModIndex;
use crate::mods_config::ModsConfig;
use crate::process_guard::RuntimeGuardStatus;
use crate::safety::{
    SafetyBatchResult, SaveSelection, StayingAssemblyCache, analyze_removals,
    collect_removal_candidates,
};
use crate::state_store::{HistoryStore, MetadataCache, WorkshopItemMeta};
use crate::progress::{self, Progress, Step, Tracker};
use crate::steam_web::SteamWebClient;
use crate::sync::{
    DeleteTarget, SyncActionItem, SyncOutcome, execute_permanent_delete,
    execute_sync,
};
use crate::ui::state::Tone;
use async_channel::Sender;
use chrono::{Duration as ChronoDuration, Utc};
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Small bounded pool size for lazy metadata & thumbnail downloads.
const FETCH_POOL_THREADS: usize = 2;

pub(crate) enum FetchJob {
    Meta { workshop_id: u64 },
    Thumbnail {
        workshop_id: u64,
        url: String,
        dest: PathBuf,
    },
}

/// Spawns a tiny persistent pool sharing one `SteamWebClient` (one TLS store,
/// one connection pool, one internal runtime) instead of spawning an OS thread
/// + Tokio runtime on every hovered mod or thumbnail.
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
        let shutdown = shutdown.clone();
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

static MAINTENANCE_RUNNING: AtomicBool = AtomicBool::new(false);

struct MaintenanceGuard;
impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        MAINTENANCE_RUNNING.store(false, Ordering::Release);
    }
}

/// How long "Done!" and its sparks stay before the Apply button returns.
pub(crate) const DONE_DURATION: Duration = Duration::from_millis(1900);

/// Cached live metadata older than this is gently refreshed in the background.
const STALE_META_AGE_HOURS: i64 = 24;
/// Pending delta additions older than this are re-checked on refresh.
const DELTA_FRESH_AGE_HOURS: i64 = 1;
/// Dead Workshop IDs (`result != 1`) are remembered for this long before re-checking.
const DEAD_ID_TTL_HOURS: i64 = 24;

pub(crate) enum WorkerEvent {
    RefreshProgress(Progress),
    RefreshComplete(Result<RefreshPayload, String>),
    MetaFetched {
        items: HashMap<u64, Arc<WorkshopItemMeta>>,
        persist: bool,
    },
    MetaFailed {
        workshop_id: u64,
    },
    ThumbnailFinished {
        workshop_id: u64,
        path: Option<PathBuf>,
    },
    ThumbReady {
        target: crate::ui::discovery::ThumbTarget,
        path: Option<PathBuf>,
    },
    SyncProgress(Progress),
    SyncFinished {
        job: SyncJobKind,
        result: Result<SyncOutcome, String>,
        piggyback_trigger: Option<super::auto_update::UpdateTrigger>,
        update_web_ok: bool,
        update_web_times: HashMap<u64, i64>,
    },
    SafetyComplete {
        generation: u64,
        batch: SafetyBatchResult,
        asm_cache: StayingAssemblyCache,
    },
    ModUpdateFinished {
        trigger: super::auto_update::UpdateTrigger,
        result: Result<crate::mod_updates::UpdateOutcome, String>,
    },
}

pub(crate) struct RefreshPayload {
    upstream_live_ids: HashSet<u64>,
    raw_upstream_ids: HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: ModsConfig,
    local_index: LocalModIndex,
    metadata_cache: MetadataCache,
}

impl ProgressionApp {
    /// Reactive event receiver: sleeps completely when idle, wakes in <1ms when
    /// any background worker sends an event, and batches simultaneous events in
    /// one frame.
    pub(super) fn start_event_pump(&mut self, cx: &mut Context<Self>) {
        let rx = self.event_rx.clone();
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |app, cx| {
                    for ev in batch {
                        app.handle_worker_event(ev, cx);
                    }
                    app.schedule_transient_wakeup(cx);
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn start_guard_poller(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let status = cx
                    .background_executor()
                    .spawn(async move { RuntimeGuardStatus::probe() })
                    .await;
                let alive = this.update(cx, |app, cx| {
                    if app.guard_status != status {
                        let old = std::mem::replace(&mut app.guard_status, status);
                        app.on_guard_change(&old);
                        cx.notify();
                    }
                    app.maybe_start_auto_update(cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Schedules a single wake-up for the soonest transient deadline (toast,
    /// Done! celebration, or row/checkbox feedback expiry). When nothing is
    /// pending, no timer runs at all.
    pub(crate) fn schedule_transient_wakeup(&mut self, cx: &mut Context<Self>) {
        let mut soonest: Option<Duration> = None;
        let mut consider = |d: Duration| {
            soonest = Some(match soonest {
                Some(prev) => prev.min(d),
                None => d,
            });
        };

        if let ApplyState::Done { at, .. } = self.apply_state {
            consider(DONE_DURATION.saturating_sub(at.elapsed()));
        }
        if let Some(toast) = &self.toast {
            consider(toast.remaining());
        }
        if let Some(fx_rem) = self.fx.next_expiry() {
            consider(fx_rem);
        }

        let Some(delay) = soonest else {
            self.transient_wake_task = None;
            return;
        };
        let wait = delay.max(Duration::from_millis(16));
        self.transient_wake_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |app, cx| {
                app.expire_transients(cx);
                app.schedule_transient_wakeup(cx);
            });
        }));
    }

    /// Ends "Done!", hides old toasts and forgets finished motion events.
    fn expire_transients(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if let ApplyState::Done { at, .. } = self.apply_state
            && at.elapsed() >= DONE_DURATION
        {
            self.apply_state = ApplyState::Idle;
            changed = true;
        }
        if self.toast.as_ref().is_some_and(|t| t.expired()) {
            self.toast = None;
            changed = true;
        }
        changed |= self.fx.prune();
        if changed {
            cx.notify();
        }
    }

    fn handle_worker_event(&mut self, ev: WorkerEvent, cx: &mut Context<Self>) {
        match ev {
            WorkerEvent::RefreshProgress(progress) => {
                self.refresh_meter.sample(&progress, Instant::now());
            }
            WorkerEvent::RefreshComplete(Ok(payload)) => {
                self.is_refreshing = false;
                self.has_confirmed_delta = true;
                self.refresh_meter
                    .sample(&Progress::at(1.0, "Up to date"), Instant::now());
                self.refresh_error = None;
                self.upstream_live_ids = payload.upstream_live_ids;
                self.raw_upstream_ids = payload.raw_upstream_ids.clone();
                self.dead_upstream_count = payload.dead_upstream_count;
                self.mods_config = Some(payload.mods_config);
                self.local_index = payload.local_index;
                self.metadata_cache = payload.metadata_cache;
                self.rebuild_snapshot();
                self.sync_discovery_pool(cx);
                self.trigger_safety_scan(cx);
                self.maybe_start_auto_update(cx);

                // Pre-fetch pending thumbnails so hover previews are instant.
                let wanted: Vec<(u64, String)> = self
                    .snapshot
                    .pending
                    .iter()
                    .filter(|p| {
                        !MetadataCache::thumbnail_path(&self.dirs, p.workshop_id).is_file()
                    })
                    .filter_map(|p| {
                        self.metadata_cache
                            .items
                            .get(&p.workshop_id)
                            .and_then(|m| m.preview_url.clone())
                            .map(|url| (p.workshop_id, url))
                    })
                    .collect();
                for (wid, url) in wanted {
                    self.request_thumbnail_download(wid, url);
                }

                // Prune unneeded cache entries/thumbnails & refresh stale metadata silently in background.
                self.spawn_background_cache_maintenance(payload.raw_upstream_ids);
            }
            WorkerEvent::RefreshComplete(Err(err)) => {
                self.is_refreshing = false;
                self.show_toast(format!("Refresh failed: {err}"), Tone::Error, false);
                self.refresh_error = Some(err);
            }
            WorkerEvent::MetaFetched { items, persist } => {
                let mut any_patched = false;
                let items_to_persist = persist.then(|| items.clone());
                for (wid, meta) in items {
                    self.loading_meta_wids.remove(&wid);
                    let thumb_url = meta.preview_url.clone();
                    any_patched |= self.snapshot.patch_metadata(&meta);
                    self.patch_preview_meta(&meta);
                    self.metadata_cache.items.insert(wid, meta);
                    if let Some(url) = thumb_url {
                        self.request_thumbnail_download(wid, url);
                    }
                }
                if any_patched {
                    self.rebuild_grids_only();
                }
                if let Some(delta_items) = items_to_persist {
                    self.merge_metadata_cache_async(delta_items);
                }
            }
            WorkerEvent::MetaFailed { workshop_id } => {
                self.loading_meta_wids.remove(&workshop_id);
            }
            WorkerEvent::ThumbnailFinished { workshop_id, path } => {
                self.requested_thumb_wids.remove(&workshop_id);
                if let Some(p) = path {
                    self.patch_preview_thumbnail(workshop_id, &p);
                }
            }
            WorkerEvent::ThumbReady { target, path } => match target {
                crate::ui::discovery::ThumbTarget::Carousel(key) => {
                    self.discovery
                        .update(cx, |carousel, cx| carousel.thumb_ready(&key, path, cx));
                }
                crate::ui::discovery::ThumbTarget::Banner(src) => {
                    // A failed copy falls back to the original image.
                    let shown = path.unwrap_or_else(|| src.clone());
                    self.banner_thumbs
                        .borrow_mut()
                        .insert(src, crate::ui::preview::BannerThumb::Ready(shown));
                }
            },
            WorkerEvent::SyncProgress(progress) => {
                // A late report from a job already finished must not revive its bar.
                if self.is_syncing() {
                    self.apply_meter.sample(&progress, Instant::now());
                }
            }
            WorkerEvent::SyncFinished {
                job,
                result,
                piggyback_trigger,
                update_web_ok,
                update_web_times,
            } => {
                self.history_store = HistoryStore::load(&self.dirs).unwrap_or_default();
                if let Some(trigger) = piggyback_trigger {
                    match &result {
                        Ok(outcome) => {
                            let had_failures = !outcome.failed_updates.is_empty();
                            self.auto_update.record_update_outcome(
                                &self.paths,
                                outcome.already_current_updates.iter().filter_map(|wid| {
                                    update_web_times.get(wid).map(|&ts| (*wid, ts))
                                }),
                                update_web_ok,
                                had_failures,
                            );
                            if !update_web_ok || had_failures {
                                self.auto_update.restore_pending(trigger);
                            }
                        }
                        Err(_) => self.auto_update.restore_pending(trigger),
                    }
                }
                self.finish_sync(job, result, cx);
            }
            WorkerEvent::ModUpdateFinished { trigger, result } => {
                self.finish_mod_update(trigger, result, cx);
            }
            WorkerEvent::SafetyComplete {
                generation,
                batch,
                asm_cache,
            } => {
                if generation != self.safety_generation {
                    return;
                }
                self.safety_scanning = false;
                self.safety_reports = batch.reports;
                self.safety_saves = batch.available_saves;
                self.safety_scanned_save = batch.scanned_save;
                self.safety_asm_cache = Some(asm_cache);
                self.rebuild_grids_only();
                self.refresh_previews_in_place();
            }
        }
    }

    fn patch_preview_thumbnail(&mut self, workshop_id: u64, path: &std::path::Path) {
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

    fn patch_preview_meta(&mut self, meta: &WorkshopItemMeta) {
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
    fn merge_metadata_cache_async(&self, items: HashMap<u64, Arc<WorkshopItemMeta>>) {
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
    fn spawn_background_cache_maintenance(&self, raw_upstream_ids: HashSet<u64>) {
        if MAINTENANCE_RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        let shutdown = self.shutdown.clone();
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
            let _ = MetadataCache::update_on_disk(&dirs, |disk| {
                let (pruned_meta, pruned_thumbs) =
                    disk.prune_unused(&dirs, &keep_ids, &keep_dead_ids);
                // The carousel cycles through the whole pool, so keep about a
                // pool's worth (~35 KB each) instead of regenerating every run.
                let pruned_carousel =
                    crate::ui::discovery::prune_carousel_thumb_cache(&dirs.carousel_thumbs_dir, 1600)
                        + crate::ui::discovery::prune_carousel_thumb_cache(
                            &dirs.banner_thumbs_dir,
                            200,
                        );
                if pruned_meta > 0 || pruned_thumbs > 0 || pruned_carousel > 0 {
                    tracing::info!(
                        "Background cache prune: removed {pruned_meta} metadata entries, {pruned_thumbs} thumbnails, {pruned_carousel} carousel thumbnails"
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

    fn finish_sync(
        &mut self,
        job: SyncJobKind,
        result: Result<SyncOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::state::GridKind;
        match result {
            Ok(outcome) => {
                if let Some(bak) = &outcome.backup_path {
                    tracing::info!("ModsConfig.xml backup saved at {bak}");
                }
                self.failed_items = outcome.failed.clone();
                let verb = match job {
                    SyncJobKind::Apply => "Applied",
                    SyncJobKind::Rollback => "Rolled back",
                    SyncJobKind::Delete => "Deleted",
                };
                if outcome.failed.is_empty() {
                    if job == SyncJobKind::Delete {
                        self.selections.get_mut(GridKind::Disabled).clear();
                    } else {
                        self.selections.get_mut(GridKind::Delta).clear();
                    }
                    let generation = self.fx.next_gen();
                    self.finish_apply_job(generation);
                    let n = outcome.succeeded.len();
                    let msg = match job {
                        SyncJobKind::Delete if n > 0 => {
                            let noun = if n == 1 { "mod" } else { "mods" };
                            format!(
                                "Deleted {n} {noun} from disk (roll back in Recent to re-download)"
                            )
                        }
                        SyncJobKind::Delete => "Deleted from disk".into(),
                        _ => {
                            let noun = if n == 1 { "change" } else { "changes" };
                            let upd = outcome.updated_mods.len();
                            let upd_fail = outcome.failed_updates.len();
                            match (upd, upd_fail) {
                                (0, 0) => format!("{verb} {n} {noun}"),
                                (u, 0) => {
                                    let unoun = if u == 1 { "mod" } else { "mods" };
                                    format!("{verb} {n} {noun} and updated {u} {unoun}")
                                }
                                (0, f) => {
                                    let fnoun = if f == 1 { "mod" } else { "mods" };
                                    format!("{verb} {n} {noun} ({f} {fnoun} failed to update)")
                                }
                                (u, f) => {
                                    format!("{verb} {n} {noun}, updated {u} ({f} failed to update)")
                                }
                            }
                        }
                    };
                    let tone = if outcome.failed_updates.is_empty() {
                        Tone::Success
                    } else {
                        Tone::Error
                    };
                    self.show_toast(msg, tone, false);
                } else {
                    self.apply_state = ApplyState::Idle;
                    let delta = self.selections.get_mut(GridKind::Delta);
                    delta.clear();
                    let failed: Vec<String> =
                        outcome.failed.keys().map(|w| w.to_string()).collect();
                    delta.insert_all(failed.iter().map(String::as_str));
                    self.show_toast(
                        format!(
                            "{verb} {}, {} failed and stay selected for a retry",
                            outcome.succeeded.len(),
                            outcome.failed.len()
                        ),
                        Tone::Error,
                        false,
                    );
                }
                self.trigger_refresh(cx);
            }
            Err(err) => {
                self.apply_state = ApplyState::Idle;
                self.show_toast(format!("Sync stopped: {err}"), Tone::Error, false);
            }
        }
    }

    pub(crate) fn trigger_safety_scan(&mut self, cx: &mut Context<Self>) {
        let Some(mods_cfg) = self.mods_config.clone() else {
            return;
        };
        let candidates = collect_removal_candidates(
            &self.snapshot,
            &mods_cfg,
            &self.local_index,
            &self.metadata_cache.items,
        );
        self.safety_generation = self.safety_generation.wrapping_add(1);
        let generation = self.safety_generation;
        self.safety_scanning = true;

        let local_index = self.local_index.clone();
        let saves_dir = self.paths.saves_dir.clone();
        let save_sel = SaveSelection::from_config_value(self.config.safety_save.as_deref());
        let asm_cache = self.safety_asm_cache.clone();
        let tx = self.event_tx.clone();

        thread::spawn(move || {
            let (batch, next_cache) = analyze_removals(
                &candidates,
                &mods_cfg,
                &local_index,
                &saves_dir,
                &save_sel,
                asm_cache.as_ref(),
            );
            let _ = tx.send_blocking(WorkerEvent::SafetyComplete {
                generation,
                batch,
                asm_cache: next_cache,
            });
        });
        cx.notify();
    }

    pub(crate) fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        self.refresh_meter
            .restart(&Progress::at(0.0, "Scanning local mods & cache…"), Instant::now());
        let tx = self.event_tx.clone();
        let dirs = self.dirs.clone();
        let paths = self.paths.clone();
        let collection_ids = self.config.collection_ids.clone();
        let shared_client = self.web_client.clone();
        // Cloning `MetadataCache` now only bumps `Arc` refcounts (~37 KB instead of ~15 MB).
        let in_memory_cache = if self.metadata_cache.items.is_empty()
            && self.metadata_cache.dead_ids.is_empty()
        {
            None
        } else {
            Some(self.metadata_cache.clone())
        };

        thread::spawn(move || {
            let timings = progress::timings(&dirs);
            let metadata_secs = timings.get(progress::REFRESH_METADATA);
            let progress_tx = tx.clone();
            let mut tracker = Tracker::new(
                &timings,
                &[
                    progress::REFRESH_SCAN,
                    progress::REFRESH_COLLECTIONS,
                    progress::REFRESH_METADATA,
                    progress::REFRESH_AUTHORS,
                    progress::REFRESH_SAVE,
                ],
                move |p| {
                    let _ = progress_tx.send_blocking(WorkerEvent::RefreshProgress(p));
                },
            );
            let res = (|| -> anyhow::Result<RefreshPayload> {
                tracker.enter(progress::REFRESH_SCAN, "Reading ModsConfig.xml & cache…");
                let mods_config = ModsConfig::load(&paths.mods_config_path)?;
                let target_ver = mods_config.major_minor();
                let (local_index, mut cache) = std::thread::scope(|s| {
                    let h_local = s.spawn(|| {
                        LocalModIndex::scan_for_version(&paths, target_ver.as_deref())
                    });
                    let h_cache = s.spawn(|| {
                        in_memory_cache
                            .unwrap_or_else(|| MetadataCache::load(&dirs).unwrap_or_default())
                    });
                    let local = h_local
                        .join()
                        .map_err(|_| anyhow::anyhow!("local scan worker panicked"))?;
                    let cache = h_cache
                        .join()
                        .map_err(|_| anyhow::anyhow!("cache load worker panicked"))?;
                    Ok::<_, anyhow::Error>((local, cache))
                })?;

                tracker.enter(progress::REFRESH_COLLECTIONS, "Checking Steam Workshop collections…");
                let client = match shared_client {
                    Some(c) => c,
                    None => SteamWebClient::new()?,
                };
                let raw_upstream = client.fetch_collections_recursive(&collection_ids)?;
                let raw_upstream_set: HashSet<u64> = raw_upstream.iter().copied().collect();

                let now = Utc::now();
                let dead_cutoff = now - ChronoDuration::hours(DEAD_ID_TTL_HOURS);
                let delta_fresh_cutoff = now - ChronoDuration::hours(DELTA_FRESH_AGE_HOURS);

                // Only fetch Workshop details for:
                // 1) Upstream IDs not yet cached as live and not freshly verified dead
                // 2) Pending Additions whose cached metadata is > 1h old
                // 3) Active Removal candidates not yet cached and not freshly verified dead
                let mut ids_to_fetch: Vec<u64> = Vec::new();
                let mut seen_fetch: HashSet<u64> = HashSet::new();

                for &wid in &raw_upstream {
                    let is_fresh_dead = cache
                        .dead_ids
                        .get(&wid)
                        .is_some_and(|ts| *ts >= dead_cutoff);
                    if is_fresh_dead {
                        continue;
                    }
                    let needs_fetch = match cache.items.get(&wid) {
                        None => true,
                        Some(m) => {
                            !local_index.by_workshop_id.contains_key(&wid)
                                && m.fetched_at < delta_fresh_cutoff
                        }
                    };
                    if needs_fetch && seen_fetch.insert(wid) {
                        ids_to_fetch.push(wid);
                    }
                }

                let active_set: HashSet<&str> =
                    mods_config.active_mods.iter().map(String::as_str).collect();
                for (&wid, info) in &local_index.by_workshop_id {
                    if !active_set.contains(info.package_id.as_str())
                        || raw_upstream_set.contains(&wid)
                    {
                        continue;
                    }
                    let is_fresh_dead = cache
                        .dead_ids
                        .get(&wid)
                        .is_some_and(|ts| *ts >= dead_cutoff);
                    if !cache.items.contains_key(&wid)
                        && !is_fresh_dead
                        && seen_fetch.insert(wid)
                    {
                        ids_to_fetch.push(wid);
                    }
                }

                let mut fetched_live: HashMap<u64, Arc<WorkshopItemMeta>> = HashMap::new();
                let mut fetched_dead: HashSet<u64> = HashSet::new();
                if !ids_to_fetch.is_empty() {
                    // Batches of 100 IDs, four fetched at a time.
                    let batches = ids_to_fetch.len().div_ceil(100);
                    let fetch_step = |done: usize| {
                        let in_flight = (batches - done.min(batches)).min(4);
                        let share = in_flight as f32 / batches as f32;
                        Step {
                            ceiling: (done + in_flight) as f32 / batches as f32,
                            eta: metadata_secs * share,
                            ..Step::counted(done, batches, 0.0)
                        }
                    };
                    tracker.enter(
                        progress::REFRESH_METADATA,
                        format!("Fetching Workshop metadata (0/{batches})…"),
                    );
                    tracker.step(fetch_step(0), format!("Fetching Workshop metadata (0/{batches})…"));
                    let (live_map, dead_set) =
                        client.fetch_file_details_with_progress(&ids_to_fetch, |done, total| {
                            tracker.step(
                                fetch_step(done),
                                format!("Fetching Workshop metadata ({done}/{total})…"),
                            );
                        })?;
                    for (wid, meta) in live_map {
                        let arc = Arc::new(meta);
                        cache.dead_ids.remove(&wid);
                        cache.items.insert(wid, Arc::clone(&arc));
                        fetched_live.insert(wid, arc);
                    }
                    for wid in dead_set {
                        cache.items.remove(&wid);
                        cache.dead_ids.insert(wid, now);
                        fetched_dead.insert(wid);
                    }
                }

                let mut upstream_live_ids: HashSet<u64> = HashSet::with_capacity(raw_upstream.len());
                let mut dead_upstream_count = 0usize;
                for &wid in &raw_upstream {
                    if cache.items.contains_key(&wid) {
                        upstream_live_ids.insert(wid);
                    } else if cache.dead_ids.contains_key(&wid)
                        && !local_index.by_workshop_id.contains_key(&wid)
                    {
                        dead_upstream_count += 1;
                    }
                }

                // Resolve missing author display names for pending additions (installed mods
                // already have authors from About.xml; we seed `known_creators` from them first
                // so known modpack authors like `ferny` resolve with zero extra network calls).
                let addition_wids: Vec<u64> = upstream_live_ids
                    .iter()
                    .copied()
                    .filter(|wid| !local_index.by_workshop_id.contains_key(wid))
                    .collect();
                if !addition_wids.is_empty() {
                    tracker.enter_keep_label(progress::REFRESH_AUTHORS);
                    let mut known_creators = build_known_creators(&local_index, &cache.items);
                    let updated_author_wids = client.resolve_missing_authors(
                        &mut cache.items,
                        &addition_wids,
                        &mut known_creators,
                    );
                    for wid in updated_author_wids {
                        if let Some(meta) = cache.items.get(&wid) {
                            fetched_live.insert(wid, meta.clone());
                        }
                    }
                }

                tracker.enter(progress::REFRESH_SAVE, "Computing delta…");
                if !fetched_live.is_empty() || !fetched_dead.is_empty() {
                    let _ = MetadataCache::update_on_disk(&dirs, |disk| {
                        for (wid, meta) in fetched_live {
                            disk.dead_ids.remove(&wid);
                            disk.items.insert(wid, meta);
                        }
                        for wid in fetched_dead {
                            disk.items.remove(&wid);
                            disk.dead_ids.insert(wid, now);
                        }
                        true
                    });
                }

                Ok(RefreshPayload {
                    upstream_live_ids,
                    raw_upstream_ids: raw_upstream_set,
                    dead_upstream_count,
                    mods_config,
                    local_index,
                    metadata_cache: cache,
                })
            })();
            tracker.close();
            if res.is_ok() {
                progress::learn(&dirs, &tracker.measured());
            }
            let _ = tx.send_blocking(WorkerEvent::RefreshComplete(
                res.map_err(|e| format!("{e:#}")),
            ));
        });
        cx.notify();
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

    fn request_thumbnail_download(&mut self, workshop_id: u64, url: String) {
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

    pub(crate) fn launch_sync_worker(
        &mut self,
        items: Vec<SyncActionItem>,
        is_rollback: bool,
        cx: &mut Context<Self>,
    ) {
        self.failed_items.clear();
        self.start_apply_job(Progress::at(0.0, "Starting Steam sync…"));
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        let client = self.web_client.clone();
        let job = if is_rollback {
            SyncJobKind::Rollback
        } else {
            SyncJobKind::Apply
        };
        // If automatic mod updates are enabled and queued, piggyback them onto
        // this Steamworks helper session so everything runs concurrently in one pass.
        let piggyback = if job == SyncJobKind::Apply
            && self.config.auto_update_mods
            && self.guard_status.steam_running
        {
            self.auto_update.take_pending_for_sync()
        } else {
            None
        };
        // Bumps `Arc` refcounts only; sizes for the progress estimate are read on the worker.
        let cached_meta = self.metadata_cache.items.clone();
        thread::spawn(move || {
            let tx_progress = tx.clone();
            let timings = progress::timings(&dirs);
            let mut tracker = Tracker::new(
                &timings,
                &crate::sync::sync_stages(piggyback.is_some()),
                move |p| {
                    let _ = tx_progress.send_blocking(WorkerEvent::SyncProgress(p));
                },
            );
            let item_sizes = crate::sync::known_sizes(&cached_meta, items.iter().map(|i| i.workshop_id));
            let estimate = progress::BatchEstimate::from_timings(&timings, item_sizes);
            tracker.set_secs(progress::BATCH, crate::sync::sync_batch_secs(&estimate, &items, &[]));
            let mut extra_updates = Vec::new();
            let mut update_web_times = HashMap::new();
            let mut update_web_ok = false;
            let mut piggyback_trigger = None;
            if let Some((trigger, skip_current)) = piggyback {
                piggyback_trigger = Some(trigger);
                tracker.enter(progress::UPDATE_CHECK, "Checking Workshop mods for updates…");
                if let Ok(check) = crate::mod_updates::check_outdated_filtered(
                    &paths,
                    client.as_ref(),
                    Some(&cached_meta),
                    &skip_current,
                ) {
                    extra_updates = check.outdated;
                    update_web_times = check.web_times;
                    update_web_ok = check.web_error.is_none();
                }
            }
            let mut estimate = estimate;
            estimate.sizes.extend(crate::sync::known_sizes(
                &cached_meta,
                extra_updates.iter().map(|(w, _)| *w),
            ));
            let res = execute_sync(
                &paths,
                &dirs,
                &items,
                &extra_updates,
                is_rollback,
                estimate,
                &mut tracker,
            );
            let _ = tx.send_blocking(WorkerEvent::SyncFinished {
                job,
                result: res.map_err(|e| format!("{e:#}")),
                piggyback_trigger,
                update_web_ok,
                update_web_times,
            });
        });
        cx.notify();
    }

    pub(crate) fn launch_delete_worker(
        &mut self,
        targets: Vec<DeleteTarget>,
        cx: &mut Context<Self>,
    ) {
        self.failed_items.clear();
        self.start_apply_job(Progress::at(0.0, "Deleting from disk…"));
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let tx_progress = tx.clone();
            let res = execute_permanent_delete(&paths, &dirs, &targets, move |progress| {
                let _ = tx_progress.send_blocking(WorkerEvent::SyncProgress(progress));
            });
            let _ = tx.send_blocking(WorkerEvent::SyncFinished {
                job: SyncJobKind::Delete,
                result: res.map_err(|e| format!("{e:#}")),
                piggyback_trigger: None,
                update_web_ok: false,
                update_web_times: HashMap::new(),
            });
        });
        cx.notify();
    }
}

/// Maps `creator_steam_id -> display author` using cached persona names and
/// already-installed Workshop mods' `About.xml` `<author>` values (picking the
/// most common non-empty author string per creator ID).
fn build_known_creators(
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
