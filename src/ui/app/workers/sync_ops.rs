use super::*;
use super::fetch::build_known_creators;

impl ProgressionApp {
    pub(super) fn finish_sync(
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
        let index = self.safety_index.clone();
        let tx = self.event_tx.clone();

        thread::spawn(move || {
            let (batch, index) = analyze_removals(
                &candidates,
                &mods_cfg,
                &local_index,
                &saves_dir,
                &save_sel,
                index,
            );
            let _ = tx.send_blocking(WorkerEvent::SafetyComplete {
                generation,
                batch,
                index,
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
                &crate::core::sync::sync_stages(piggyback.is_some()),
                move |p| {
                    let _ = tx_progress.send_blocking(WorkerEvent::SyncProgress(p));
                },
            );
            let item_sizes = crate::core::sync::known_sizes(&cached_meta, items.iter().map(|i| i.workshop_id));
            let estimate = progress::BatchEstimate::from_timings(&timings, item_sizes);
            tracker.set_secs(progress::BATCH, crate::core::sync::sync_batch_secs(&estimate, &items, &[]));
            let mut extra_updates = Vec::new();
            let mut update_web_times = HashMap::new();
            let mut update_web_ok = false;
            let mut piggyback_trigger = None;
            if let Some((trigger, skip_current)) = piggyback {
                piggyback_trigger = Some(trigger);
                tracker.enter(progress::UPDATE_CHECK, "Checking Workshop mods for updates…");
                if let Ok(check) = crate::steam::updates::check_outdated_filtered(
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
            estimate.sizes.extend(crate::core::sync::known_sizes(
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
