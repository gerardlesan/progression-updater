//! Background threads (Steam Web API, thumbnails, Steam sync) and the event
//! pump that brings their results back onto the UI thread.

use super::{ApplyState, ProgressionApp, RefreshProgress, SyncJobKind};
use crate::diff::ModPreviewData;
use crate::local_mods::LocalModIndex;
use crate::mods_config::ModsConfig;
use crate::process_guard::RuntimeGuardStatus;
use crate::state_store::{HistoryStore, MetadataCache, WorkshopItemMeta};
use crate::steam_web::SteamWebClient;
use crate::sync::{
    DeleteTarget, SyncActionItem, SyncOutcome, SyncProgress, execute_permanent_delete,
    execute_sync,
};
use crate::ui::state::Tone;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::thread;
use std::time::{Duration, Instant};

/// How long "Done!" and its sparks stay before the Apply button returns.
pub(crate) const DONE_DURATION: Duration = Duration::from_millis(1900);

pub(crate) enum WorkerEvent {
    RefreshProgress(RefreshProgress),
    RefreshComplete(Result<RefreshPayload, String>),
    MetaFetched { items: HashMap<u64, WorkshopItemMeta> },
    ThumbnailReady { workshop_id: u64 },
    SyncProgress(SyncProgress),
    SyncFinished {
        job: SyncJobKind,
        result: Result<SyncOutcome, String>,
    },
}

pub(crate) struct RefreshPayload {
    upstream_live_ids: HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: ModsConfig,
    local_index: LocalModIndex,
    metadata: HashMap<u64, WorkshopItemMeta>,
}

impl ProgressionApp {
    pub(super) fn start_event_pump(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let tick_ms = this
                    .read_with(cx, |app, _| match app.apply_state {
                        ApplyState::Running(_) => 50u64,
                        _ => 80u64,
                    })
                    .unwrap_or(100);
                cx.background_executor()
                    .timer(Duration::from_millis(tick_ms))
                    .await;
                let alive = this.update(cx, |app, cx| {
                    app.drain_worker_events(cx);
                    app.expire_transients(cx);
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
                        app.guard_status = status;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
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

    fn drain_worker_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok(ev) = self.event_rx.try_recv() {
            changed = true;
            match ev {
                WorkerEvent::RefreshProgress(progress) => {
                    self.refresh_progress = progress;
                }
                WorkerEvent::RefreshComplete(Ok(payload)) => {
                    self.is_refreshing = false;
                    self.has_confirmed_delta = true;
                    self.refresh_progress = RefreshProgress {
                        fraction: 1.0,
                        label: "Up to date".into(),
                    };
                    self.refresh_error = None;
                    self.upstream_live_ids = payload.upstream_live_ids;
                    self.dead_upstream_count = payload.dead_upstream_count;
                    self.mods_config = Some(payload.mods_config);
                    self.local_index = payload.local_index;
                    self.metadata_cache.items.extend(payload.metadata);
                    let _ = self.metadata_cache.save(&self.dirs);
                    self.rebuild_snapshot();

                    // Pre-fetch pending thumbnails so hover previews are instant.
                    let wanted: Vec<(u64, String)> = self
                        .snapshot
                        .pending
                        .iter()
                        .filter(|p| p.preview.preview_image_path.is_none())
                        .filter_map(|p| {
                            p.preview
                                .preview_url
                                .clone()
                                .map(|url| (p.workshop_id, url))
                        })
                        .collect();
                    for (wid, url) in wanted {
                        self.request_thumbnail_download(wid, url);
                    }
                }
                WorkerEvent::RefreshComplete(Err(err)) => {
                    self.is_refreshing = false;
                    self.show_toast(format!("Refresh failed: {err}"), Tone::Error, false);
                    self.refresh_error = Some(err);
                }
                WorkerEvent::MetaFetched { items } => {
                    for (wid, meta) in items {
                        self.loading_meta_wids.remove(&wid);
                        let thumb_url = meta.preview_url.clone();
                        self.metadata_cache.items.insert(wid, meta);
                        if let Some(url) = thumb_url {
                            self.request_thumbnail_download(wid, url);
                        }
                    }
                    let _ = self.metadata_cache.save(&self.dirs);
                    self.rebuild_snapshot();
                }
                WorkerEvent::ThumbnailReady { workshop_id } => {
                    self.requested_thumb_wids.remove(&workshop_id);
                    self.rebuild_snapshot();
                }
                WorkerEvent::SyncProgress(progress) => {
                    self.apply_state = ApplyState::Running(progress);
                }
                WorkerEvent::SyncFinished { job, result } => {
                    self.history_store = HistoryStore::load(&self.dirs).unwrap_or_default();
                    self.finish_sync(job, result, cx);
                }
            }
        }
        if changed {
            cx.notify();
        }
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
                    self.apply_state = ApplyState::Done {
                        at: Instant::now(),
                        generation,
                    };
                    let n = outcome.succeeded.len();
                    let msg = match job {
                        SyncJobKind::Delete if n > 0 => {
                            let noun = if n == 1 { "mod" } else { "mods" };
                            format!("Deleted {n} {noun} from disk (roll back in Recent to re-download)")
                        }
                        SyncJobKind::Delete => "Deleted from disk".into(),
                        _ => {
                            let noun = if n == 1 { "change" } else { "changes" };
                            format!("{verb} {n} {noun}")
                        }
                    };
                    self.show_toast(msg, Tone::Success, false);
                } else {
                    self.apply_state = ApplyState::Idle;
                    // Keep only the failed items checked so a retry is one click.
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

    pub(crate) fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        self.refresh_progress = RefreshProgress {
            fraction: 0.05,
            label: "Reading ModsConfig.xml…".into(),
        };
        let tx = self.event_tx.clone();
        let paths = self.paths.clone();
        let collection_ids = self.config.collection_ids.clone();
        let existing_cache = self.metadata_cache.items.clone();

        thread::spawn(move || {
            let emit = |fraction: f32, label: String| {
                let _ = tx.send(WorkerEvent::RefreshProgress(RefreshProgress {
                    fraction,
                    label,
                }));
            };
            let res = (|| -> anyhow::Result<RefreshPayload> {
                emit(0.08, "Reading ModsConfig.xml…".into());
                let mods_config = ModsConfig::load(&paths.mods_config_path)?;
                emit(0.18, "Scanning installed mods & Workshop manifest…".into());
                let local_index = LocalModIndex::scan(&paths);
                let client = SteamWebClient::new()?;

                emit(0.30, "Fetching Steam Workshop collections…".into());
                let raw_upstream = client.fetch_collections_recursive(&collection_ids)?;
                // Always validate upstream items so dead (result != 1) entries are dropped.
                let (live_map, dead_set) =
                    client.fetch_file_details_with_progress(&raw_upstream, |done, total| {
                        let frac = if total > 0 {
                            0.34 + 0.56 * (done as f32 / total as f32)
                        } else {
                            0.90
                        };
                        emit(
                            frac,
                            format!("Fetching Workshop metadata ({done}/{total})…"),
                        );
                    })?;
                let upstream_live_ids: HashSet<u64> = live_map.keys().copied().collect();

                // Also fetch metadata for active Workshop mods outside upstream (removal candidates).
                let active_set: HashSet<&str> =
                    mods_config.active_mods.iter().map(String::as_str).collect();
                let extra_removal_ids: Vec<u64> = local_index
                    .by_workshop_id
                    .iter()
                    .filter(|(wid, info)| {
                        active_set.contains(info.package_id.as_str())
                            && !upstream_live_ids.contains(wid)
                            && !existing_cache.contains_key(wid)
                    })
                    .map(|(&wid, _)| wid)
                    .collect();

                let mut metadata = live_map;
                if !extra_removal_ids.is_empty() {
                    emit(0.93, "Fetching details for local Workshop mods…".into());
                    if let Ok((extra_live, _)) = client.fetch_file_details(&extra_removal_ids) {
                        metadata.extend(extra_live);
                    }
                }

                emit(0.98, "Computing delta…".into());
                Ok(RefreshPayload {
                    upstream_live_ids,
                    dead_upstream_count: dead_set.len(),
                    mods_config,
                    local_index,
                    metadata,
                })
            })();
            let _ = tx.send(WorkerEvent::RefreshComplete(
                res.map_err(|e| format!("{e:#}")),
            ));
        });
        cx.notify();
    }

    pub(crate) fn request_lazy_metadata(&mut self, preview: &ModPreviewData) {
        let Some(wid) = preview.workshop_id else {
            return;
        };
        if !self.metadata_cache.items.contains_key(&wid) && self.loading_meta_wids.insert(wid) {
            let tx = self.event_tx.clone();
            thread::spawn(move || {
                if let Ok(client) = SteamWebClient::new()
                    && let Ok((live, _)) = client.fetch_file_details(&[wid])
                {
                    let _ = tx.send(WorkerEvent::MetaFetched { items: live });
                }
            });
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
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            if let Ok(client) = SteamWebClient::new()
                && client.download_thumbnail(&url, &dest).is_ok()
            {
                let _ = tx.send(WorkerEvent::ThumbnailReady { workshop_id });
            }
        });
    }

    pub(crate) fn launch_sync_worker(
        &mut self,
        items: Vec<SyncActionItem>,
        is_rollback: bool,
        cx: &mut Context<Self>,
    ) {
        self.failed_items.clear();
        self.apply_state = ApplyState::Running(SyncProgress {
            fraction: 0.02,
            label: "Starting Steam sync…".into(),
        });
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        let job = if is_rollback {
            SyncJobKind::Rollback
        } else {
            SyncJobKind::Apply
        };
        thread::spawn(move || {
            let tx_progress = tx.clone();
            let res = execute_sync(&paths, &dirs, &items, is_rollback, move |progress| {
                let _ = tx_progress.send(WorkerEvent::SyncProgress(progress));
            });
            let _ = tx.send(WorkerEvent::SyncFinished {
                job,
                result: res.map_err(|e| format!("{e:#}")),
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
        self.apply_state = ApplyState::Running(SyncProgress {
            fraction: 0.02,
            label: "Deleting from disk…".into(),
        });
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let tx_progress = tx.clone();
            let res = execute_permanent_delete(&paths, &dirs, &targets, move |progress| {
                let _ = tx_progress.send(WorkerEvent::SyncProgress(progress));
            });
            let _ = tx.send(WorkerEvent::SyncFinished {
                job: SyncJobKind::Delete,
                result: res.map_err(|e| format!("{e:#}")),
            });
        });
        cx.notify();
    }
}
