//! Background threads (Steam Web API, thumbnails, Steam sync, cache pruning)
//! and a reactive async channel loop that delivers results onto the UI thread
//! with zero polling and zero idle CPU.

use super::{ApplyState, PreviewSlot, ProgressionApp, SyncJobKind};
use crate::core::diff::ModPreviewData;
use crate::rimworld::local_mods::LocalModIndex;
use crate::rimworld::mods_config::ModsConfig;
use crate::platform::process::RuntimeGuardStatus;
use crate::safety::{
    SafetyBatchResult, SaveSelection, ActiveIndex, analyze_removals,
    collect_removal_candidates,
};
use crate::core::state_store::{HistoryStore, MetadataCache, WorkshopItemMeta};
use crate::core::progress::{self, Progress, Step, Tracker};
use crate::steam::web::SteamWebClient;
use crate::core::sync::{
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
pub(super) const FETCH_POOL_THREADS: usize = 2;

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

pub(super) static MAINTENANCE_RUNNING: AtomicBool = AtomicBool::new(false);

pub(super) struct MaintenanceGuard;
impl Drop for MaintenanceGuard {
    fn drop(&mut self) {
        MAINTENANCE_RUNNING.store(false, Ordering::Release);
    }
}

/// How long "Done!" and its sparks stay before the Apply button returns.
pub(crate) const DONE_DURATION: Duration = Duration::from_millis(1900);

/// Cached live metadata older than this is gently refreshed in the background.
pub(super) const STALE_META_AGE_HOURS: i64 = 24;
/// Pending delta additions older than this are re-checked on refresh.
pub(super) const DELTA_FRESH_AGE_HOURS: i64 = 1;
/// Dead Workshop IDs (`result != 1`) are remembered for this long before re-checking.
pub(super) const DEAD_ID_TTL_HOURS: i64 = 24;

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
        index: std::sync::Arc<ActiveIndex>,
    },
    ModUpdateFinished {
        trigger: super::auto_update::UpdateTrigger,
        result: Result<crate::steam::updates::UpdateOutcome, String>,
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



mod fetch;
mod sync_ops;
pub(crate) use fetch::spawn_fetch_pool;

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
    pub(super) fn expire_transients(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn handle_worker_event(&mut self, ev: WorkerEvent, cx: &mut Context<Self>) {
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
                index,
            } => {
                if generation != self.safety_generation {
                    return;
                }
                self.safety_scanning = false;
                self.safety_reports = batch.reports;
                self.safety_saves = batch.available_saves;
                self.safety_scanned_save = batch.scanned_save;
                self.safety_index = Some(index);
                self.rebuild_grids_only();
                self.refresh_previews_in_place();
            }
        }
    }

}
