use super::*;

/// Steam `EResult` codes that are transient (IPC failure, generic fail, timeout,
/// busy, rate limit, service unavailable) and worth retrying with backoff.
pub(super) fn is_retryable_eresult(code: i32) -> bool {
    matches!(code, 0 | 2 | 16 | 20 | 25 | 35)
}

pub(super) fn retry_backoff(attempts: u8) -> Duration {
    match attempts {
        0 | 1 => Duration::from_millis(1200),
        _ => Duration::from_millis(2500),
    }
}

pub(super) enum RpcResolution {
    StillPending,
    Confirmed,
    Unavailable,
    RetryAfter(Duration),
    PermanentFail(i32),
    TimedOut,
}

pub(super) fn resolve_rpc_status(
    status: ApiCallStatus,
    sent_at: Instant,
    attempts: u8,
    now: Instant,
) -> RpcResolution {
    match status {
        ApiCallStatus::Ok => RpcResolution::Confirmed,
        ApiCallStatus::Unavailable => RpcResolution::Unavailable,
        ApiCallStatus::Failed(code) if is_retryable_eresult(code) && attempts < 3 => {
            RpcResolution::RetryAfter(retry_backoff(attempts))
        }
        ApiCallStatus::Failed(code) => RpcResolution::PermanentFail(code),
        ApiCallStatus::Pending if now.duration_since(sent_at) > RPC_TIMEOUT => {
            RpcResolution::TimedOut
        }
        ApiCallStatus::Pending => RpcResolution::StillPending,
    }
}

pub(super) enum RemovalPhase {
    Queued { ready_at: Instant, attempts: u8 },
    Unsubscribing { handle: u64, sent_at: Instant, attempts: u8 },
    Settling {
        started_at: Instant,
        unsubscribed_since: Option<Instant>,
        rpc_confirmed: bool,
        fail_if_subscribed: Option<i32>,
    },
}

pub(super) struct PendingRemoval {
    pub(super) workshop_id: u64,
    pub(super) title: String,
    /// Expected seconds (see `BatchEstimate`).
    pub(super) weight: f32,
    pub(super) dispatched_at: Option<Instant>,
    pub(super) retried_in_settle: bool,
    pub(super) phase: RemovalPhase,
}

pub(super) enum InstallPhase {
    Queued { ready_at: Instant, attempts: u8 },
    Subscribing { handle: u64, sent_at: Instant, attempts: u8 },
    Downloading {
        queued_at: Instant,
        last_progress_at: Instant,
        last_trigger_at: Instant,
        last_bytes: u64,
        was_downloading: bool,
    },
}

pub(super) struct PendingInstall {
    pub(super) workshop_id: u64,
    pub(super) title: String,
    pub(super) retried_subscribe: bool,
    pub(super) phase: InstallPhase,
    pub(super) load: DownloadLoad,
}

pub(super) struct PendingUpdate {
    pub(super) workshop_id: u64,
    pub(super) title: String,
    pub(super) watch: UpdateWatch,
    pub(super) load: DownloadLoad,
}

pub(super) fn sync_batch_with_ops<O, P, C>(
    ops: &O,
    spec: &SyncBatchSpec<'_>,
    poll_interval: Duration,
    on_progress: P,
    on_event: C,
) -> BatchStats
where
    O: UgcOps,
    P: FnMut(Step, String),
    C: FnMut(SyncBatchEvent),
{
    sync_batch_core(
        ops,
        spec,
        poll_interval,
        INSTALL_RETRIGGER_INTERVAL,
        on_progress,
        on_event,
    )
}

pub(super) fn sync_batch_core<O, P, C>(
    ops: &O,
    spec: &SyncBatchSpec<'_>,
    poll_interval: Duration,
    retrigger_interval: Duration,
    mut on_progress: P,
    mut on_event: C,
) -> BatchStats
where
    O: UgcOps,
    P: FnMut(Step, String),
    C: FnMut(SyncBatchEvent),
{
    let total = spec.removals.len() + spec.installs.len() + spec.updates.len();
    let mut stats = BatchStats::default();
    if total == 0 {
        return stats;
    }
    let est = &spec.estimate;

    let start = Instant::now();
    let (mut pending_removals, mut pending_installs, mut pending_updates) =
        init_pending_queues(spec, start);
    let mut scale = BatchScale::new(batch_load(&pending_removals, &pending_installs, &pending_updates, est).0);
    let mut prev_tick = start;

    if !pending_updates.is_empty() {
        let update_wids: Vec<u64> = pending_updates.iter().map(|u| u.workshop_id).collect();
        ops.trigger_downloads(&update_wids);
    }

    let mut finished = 0usize;
    let mut utils_available = true;
    let mut next_fallback_dispatch = start;
    // Steam downloads Workshop items serially (one active job/validation at a time).
    // Track queue-wide download progress so items waiting in DOWNLOAD_PENDING do not
    // time out while another item in the batch is actively downloading or validating.
    let mut batch_dl_progress_at = start;
    let mut last_retrigger_at = start;

    while !pending_removals.is_empty() || !pending_installs.is_empty() || !pending_updates.is_empty()
    {
        if ops.is_broken() {
            let err = || anyhow!("Steamworks helper disconnected");
            for r in pending_removals.drain(..) {
                on_event(SyncBatchEvent::RemovalDone(r.workshop_id, Err(err())));
            }
            for i in pending_installs.drain(..) {
                on_event(SyncBatchEvent::InstallDone(i.workshop_id, Err(err())));
            }
            for u in pending_updates.drain(..) {
                on_event(SyncBatchEvent::UpdateDone(u.workshop_id, Err(err())));
            }
            on_event(SyncBatchEvent::TickFlush);
            return stats;
        }

        let now = Instant::now();
        let tick_secs = now.duration_since(prev_tick).as_secs_f32();
        prev_tick = now;
        if pending_installs.iter().any(|i| i.load.active) || pending_updates.iter().any(|u| u.load.active) {
            stats.active_download_secs += tick_secs;
        }

        // 1. Dispatch a concurrent window of SubscribeItem / UnsubscribeItem RPCs.
        dispatch_rpc_window(
            ops,
            &mut pending_removals,
            &mut pending_installs,
            utils_available,
            &mut next_fallback_dispatch,
            now,
        );

        // 2. Poll all in-flight RPC handles in one batched helper call.
        let mut completed_this_tick = false;
        for (wid, code) in poll_in_flight_rpcs(
            ops,
            &mut pending_removals,
            &mut pending_installs,
            &mut utils_available,
            now,
        ) {
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::InstallDone(
                wid,
                Err(anyhow!(
                    "Steam SubscribeItem failed for Workshop item {wid} (EResult={code})"
                )),
            ));
        }

        // 3. Poll all active removals, downloads, and updates in ONE batched helper call.
        let mut poll_wids: Vec<u64> = Vec::new();
        let mut poll_rem_indices: Vec<usize> = Vec::new();
        let mut poll_ins_indices: Vec<usize> = Vec::new();
        for (idx, r) in pending_removals.iter().enumerate() {
            if matches!(r.phase, RemovalPhase::Settling { .. }) {
                poll_wids.push(r.workshop_id);
                poll_rem_indices.push(idx);
            }
        }
        for (idx, i) in pending_installs.iter().enumerate() {
            if matches!(i.phase, InstallPhase::Downloading { .. }) {
                poll_wids.push(i.workshop_id);
                poll_ins_indices.push(idx);
            }
        }
        let update_poll_offset = poll_wids.len();
        for u in &pending_updates {
            poll_wids.push(u.workshop_id);
        }

        let polls = if poll_wids.is_empty() {
            Vec::new()
        } else {
            ops.poll_items(&poll_wids)
        };
        if ops.is_broken() {
            continue;
        }

        let mut retrigger_dls: Vec<u64> = Vec::new();
        let mut active_downloads = 0usize;
        let mut spotlight_dl: Option<(bool, String, u64, u64)> = None;

        // 3a. Evaluate settling removals.
        let rem_done = eval_settling_removals(
            &mut pending_removals,
            &poll_rem_indices,
            &polls,
            spec,
            now,
        );
        for (idx, res) in rem_done.into_iter().rev() {
            let done_item = pending_removals.remove(idx);
            if res.is_ok() {
                stats.removals += 1;
                stats.removal_wall = now.duration_since(start).as_secs_f32();
            }
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::RemovalDone(done_item.workshop_id, res));
        }

        // Pre-scan download/update polls so queue-wide progress and active-download
        // state are known before checking any individual item's timeout or retrigger.
        let ins_poll_offset = poll_rem_indices.len();
        let (any_download_active, any_byte_progress) = prescan_downloads(
            &pending_installs,
            &poll_ins_indices,
            ins_poll_offset,
            &pending_updates,
            update_poll_offset,
            &polls,
        );
        if any_byte_progress {
            batch_dl_progress_at = now;
        }

        // 3b. Evaluate downloading installs.
        let mut ins_done: Vec<(usize, Result<()>)> = Vec::new();
        let mut active_dl_timed_out = false;
        let mut retrigger_candidate: Option<(usize, Instant)> = None;
        for (pos, &idx) in poll_ins_indices.iter().enumerate() {
            let poll = polls.get(ins_poll_offset + pos).copied().unwrap_or_default();
            let wid = pending_installs[idx].workshop_id;
            let state = poll.state;
            let dl = poll.download;
            let is_actively_downloading = (state & ITEM_STATE_DOWNLOADING) != 0;
            let is_downloading =
                (state & (ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING)) != 0;
            let is_installed = (state & ITEM_STATE_INSTALLED) != 0
                && (state & ITEM_STATE_NEEDS_UPDATE) == 0
                && !is_downloading;

            if spec
                .workshop_content_dir
                .is_some_and(|d| find_about_xml(&d.join(wid.to_string())).is_some())
                && !is_downloading
            {
                batch_dl_progress_at = now;
                ins_done.push((idx, Ok(())));
                continue;
            }

            let retried_sub = pending_installs[idx].retried_subscribe;
            let item = &mut pending_installs[idx];
            let mut resub = false;
            if let InstallPhase::Downloading {
                queued_at,
                last_progress_at,
                last_trigger_at,
                last_bytes,
                was_downloading,
            } = &mut item.phase
            {
                if is_actively_downloading && !*was_downloading {
                    *last_progress_at = now;
                    batch_dl_progress_at = now;
                }
                *was_downloading = is_actively_downloading;
                let load = &mut item.load;
                load.active = is_actively_downloading;
                load.step_frac = load.step_frac.max(DL_STEP_QUEUED);
                if let Some((got, tot)) = dl {
                    if got > *last_bytes {
                        *last_bytes = got;
                        *last_progress_at = now;
                        batch_dl_progress_at = now;
                    }
                    if load.observe_total(est, tot) != 0.0 {
                        scale.resized();
                    }
                    load.byte_frac = load.byte_frac.max((got as f32 / tot.max(1) as f32).clamp(0.0, 1.0));
                    if got >= tot && tot > 0 {
                        load.step_frac = DL_STEP_UNPACKING;
                    }
                    active_downloads += 1;
                    if spotlight_dl.is_none() {
                        spotlight_dl = Some((false, item.title.clone(), got, tot));
                    }
                } else if is_installed {
                    load.byte_frac = 1.0;
                    load.step_frac = DL_STEP_UNPACKING;
                } else if is_downloading {
                    active_downloads += 1;
                }

                if !retried_sub
                    && now.duration_since(*queued_at) > Duration::from_secs(10)
                    && (state & ITEM_STATE_SUBSCRIBED) == 0
                {
                    resub = true;
                } else if !any_download_active
                    && now.duration_since(*queued_at) > retrigger_interval
                    && !is_downloading
                    && (state & ITEM_STATE_INSTALLED) == 0
                    && now.duration_since(*last_trigger_at) >= retrigger_interval
                    && now.duration_since(last_retrigger_at) >= retrigger_interval
                {
                    let pick = match retrigger_candidate {
                        Some((_, prev_at)) => *last_trigger_at < prev_at,
                        None => true,
                    };
                    if pick {
                        retrigger_candidate = Some((idx, *last_trigger_at));
                    }
                }

                // Active downloads time out on their own progress clock; queued items
                // stay anchored to queue-wide progress so they get a full timeout
                // window once they actually receive the active download slot.
                if is_actively_downloading {
                    if now.duration_since(*last_progress_at) > spec.install_timeout {
                        active_dl_timed_out = true;
                        batch_dl_progress_at = now;
                        ins_done.push((
                            idx,
                            Err(anyhow!(
                                "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                            )),
                        ));
                        continue;
                    }
                } else {
                    *last_progress_at = (*last_progress_at).max(batch_dl_progress_at);
                    if !any_download_active
                        && !active_dl_timed_out
                        && now.duration_since(*last_progress_at) > spec.install_timeout
                    {
                        ins_done.push((
                            idx,
                            Err(anyhow!(
                                "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                            )),
                        ));
                        continue;
                    }
                }
            }
            if resub {
                pending_installs[idx].retried_subscribe = true;
                pending_installs[idx].phase = InstallPhase::Queued { ready_at: now, attempts: 1 };
            }
        }
        if active_dl_timed_out {
            bump_sibling_clocks(&mut pending_installs, &mut pending_updates, batch_dl_progress_at);
        }
        if let Some((idx, _)) = retrigger_candidate
            && !ins_done.iter().any(|(done_idx, _)| *done_idx == idx)
        {
            if let InstallPhase::Downloading { last_trigger_at, .. } =
                &mut pending_installs[idx].phase
            {
                *last_trigger_at = now;
            }
            last_retrigger_at = now;
            retrigger_dls.push(pending_installs[idx].workshop_id);
        }
        for (idx, res) in ins_done.into_iter().rev() {
            let done_item = pending_installs.remove(idx);
            if res.is_ok() {
                stats.downloads += 1;
                stats.download_wall = now.duration_since(start).as_secs_f32();
                if done_item.load.byte_frac > 0.0 {
                    stats.bytes += done_item.load.bytes as u64;
                }
            }
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::InstallDone(done_item.workshop_id, res));
        }

        // 3c. Evaluate updates.
        let mut update_ctx = UpdateTickCtx {
            polls: &polls[update_poll_offset..],
            est,
            scale: &mut scale,
            spec,
            now,
            any_download_active,
            queue_busy: any_download_active || active_dl_timed_out,
            retrigger_interval,
            batch_dl_progress_at: &mut batch_dl_progress_at,
            last_retrigger_at: &mut last_retrigger_at,
            retrigger_dls: &mut retrigger_dls,
            active_downloads: &mut active_downloads,
            spotlight_dl: &mut spotlight_dl,
        };
        let (upd_done, update_active_timed_out) = eval_updates(&mut pending_updates, &mut update_ctx);
        if update_active_timed_out {
            bump_sibling_clocks(&mut pending_installs, &mut pending_updates, batch_dl_progress_at);
        }
        for (idx, res) in upd_done.into_iter().rev() {
            let done_item = pending_updates.remove(idx);
            if res.is_ok() {
                stats.downloads += 1;
                stats.download_wall = now.duration_since(start).as_secs_f32();
                if done_item.load.byte_frac > 0.0 {
                    stats.bytes += done_item.load.bytes as u64;
                }
            }
            finished += 1;
            completed_this_tick = true;
            on_event(SyncBatchEvent::UpdateDone(done_item.workshop_id, res));
        }

        if !retrigger_dls.is_empty() {
            ops.trigger_downloads(&retrigger_dls);
        }
        if completed_this_tick {
            on_event(SyncBatchEvent::TickFlush);
        }

        let remaining = pending_removals.len() + pending_installs.len() + pending_updates.len();
        let (left, under_way) = batch_load(&pending_removals, &pending_installs, &pending_updates, est);
        let step = scale.step(left, under_way);
        let label = format_batch_label(
            (finished + 1).min(total),
            total,
            remaining,
            active_downloads,
            spotlight_dl,
            &pending_removals,
            &pending_installs,
            &pending_updates,
        );
        on_progress(step, label);

        if remaining > 0 && !poll_interval.is_zero() {
            thread::sleep(poll_interval);
        }
    }
    stats
}

fn init_pending_queues(
    spec: &SyncBatchSpec<'_>,
    start: Instant,
) -> (Vec<PendingRemoval>, Vec<PendingInstall>, Vec<PendingUpdate>) {
    let est = &spec.estimate;
    let removals = spec
        .removals
        .iter()
        .map(|(wid, title)| PendingRemoval {
            workshop_id: *wid,
            title: title.clone(),
            weight: est.removal_secs,
            dispatched_at: None,
            retried_in_settle: false,
            phase: RemovalPhase::Queued { ready_at: start, attempts: 0 },
        })
        .collect();
    let installs = spec
        .installs
        .iter()
        .map(|(wid, title)| PendingInstall {
            workshop_id: *wid,
            title: title.clone(),
            retried_subscribe: false,
            phase: InstallPhase::Queued { ready_at: start, attempts: 0 },
            load: DownloadLoad::new(est, est.bytes_for(*wid, false)),
        })
        .collect();
    let updates = spec
        .updates
        .iter()
        .map(|(wid, title)| PendingUpdate {
            workshop_id: *wid,
            title: title.clone(),
            watch: UpdateWatch::new(start),
            load: DownloadLoad::new(est, est.bytes_for(*wid, true)),
        })
        .collect();
    (removals, installs, updates)
}

fn eval_settling_removals(
    pending_removals: &mut [PendingRemoval],
    poll_rem_indices: &[usize],
    polls: &[ItemPoll],
    spec: &SyncBatchSpec<'_>,
    now: Instant,
) -> Vec<(usize, Result<()>)> {
    let mut rem_done = Vec::new();
    for (pos, &idx) in poll_rem_indices.iter().enumerate() {
        let poll = polls.get(pos).copied().unwrap_or_default();
        let wid = pending_removals[idx].workshop_id;
        let dispatched_at = pending_removals[idx].dispatched_at.unwrap_or(now);
        let retried = pending_removals[idx].retried_in_settle;
        let state = poll.state;
        let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

        let mut requeue = false;
        if let RemovalPhase::Settling {
            started_at,
            unsubscribed_since,
            rpc_confirmed,
            fail_if_subscribed,
        } = &mut pending_removals[idx].phase
        {
            if !still_subscribed {
                let dir_missing = spec
                    .workshop_content_dir
                    .is_none_or(|d| !d.join(wid.to_string()).exists());
                let settle_needed = if *rpc_confirmed {
                    CONFIRMED_UNSUB_SETTLE
                } else {
                    FALLBACK_UNSUB_SETTLE
                };
                let ready = dir_missing
                    || now.duration_since(*unsubscribed_since.get_or_insert(now)) >= settle_needed;
                if ready {
                    rem_done.push((idx, Ok(())));
                    continue;
                }
            } else if let Some(code) = *fail_if_subscribed {
                rem_done.push((
                    idx,
                    Err(anyhow!(
                        "Steam UnsubscribeItem failed for Workshop item {wid} (EResult={code}, state=0x{state:x})"
                    )),
                ));
                continue;
            } else {
                *unsubscribed_since = None;
                if !retried && now.duration_since(*started_at) > Duration::from_secs(4) {
                    requeue = true;
                }
            }

            if now.duration_since(dispatched_at) > spec.uninstall_timeout {
                rem_done.push((
                    idx,
                    if !still_subscribed {
                        Ok(())
                    } else {
                        Err(anyhow!(
                            "timed out waiting for Steam to unsubscribe Workshop item {wid} (state=0x{state:x})"
                        ))
                    },
                ));
                continue;
            }
        }
        if requeue {
            pending_removals[idx].retried_in_settle = true;
            pending_removals[idx].phase = RemovalPhase::Queued { ready_at: now, attempts: 1 };
        }
    }
    rem_done
}

fn prescan_downloads(
    pending_installs: &[PendingInstall],
    poll_ins_indices: &[usize],
    ins_poll_offset: usize,
    pending_updates: &[PendingUpdate],
    update_poll_offset: usize,
    polls: &[ItemPoll],
) -> (bool, bool) {
    let mut any_download_active = false;
    let mut any_progress = false;
    for (pos, &idx) in poll_ins_indices.iter().enumerate() {
        let poll = polls.get(ins_poll_offset + pos).copied().unwrap_or_default();
        let active_now = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
        if active_now {
            any_download_active = true;
        }
        if let InstallPhase::Downloading { last_bytes, was_downloading, .. } =
            &pending_installs[idx].phase
        {
            if active_now && !*was_downloading {
                any_progress = true;
            }
            if let Some((got, _)) = poll.download
                && got > *last_bytes
            {
                any_progress = true;
            }
        }
    }
    for (pos, u) in pending_updates.iter().enumerate() {
        let poll = polls.get(update_poll_offset + pos).copied().unwrap_or_default();
        let active_now = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
        if active_now {
            any_download_active = true;
            if !u.watch.was_downloading {
                any_progress = true;
            }
        }
        if let Some((got, _)) = poll.download
            && got > u.watch.last_bytes
        {
            any_progress = true;
        }
    }
    (any_download_active, any_progress)
}

fn bump_sibling_clocks(
    pending_installs: &mut [PendingInstall],
    pending_updates: &mut [PendingUpdate],
    at: Instant,
) {
    for item in pending_installs {
        if let InstallPhase::Downloading { last_progress_at, .. } = &mut item.phase {
            *last_progress_at = (*last_progress_at).max(at);
        }
    }
    for u in pending_updates {
        u.watch.last_progress_at = u.watch.last_progress_at.max(at);
    }
}

struct UpdateTickCtx<'a> {
    polls: &'a [ItemPoll],
    est: &'a BatchEstimate,
    scale: &'a mut BatchScale,
    spec: &'a SyncBatchSpec<'a>,
    now: Instant,
    any_download_active: bool,
    queue_busy: bool,
    retrigger_interval: Duration,
    batch_dl_progress_at: &'a mut Instant,
    last_retrigger_at: &'a mut Instant,
    retrigger_dls: &'a mut Vec<u64>,
    active_downloads: &'a mut usize,
    spotlight_dl: &'a mut Option<(bool, String, u64, u64)>,
}

fn eval_updates(
    pending_updates: &mut [PendingUpdate],
    ctx: &mut UpdateTickCtx<'_>,
) -> (Vec<(usize, Result<bool>)>, bool) {
    let mut upd_done: Vec<(usize, Result<bool>)> = Vec::new();
    let mut update_active_timed_out = false;
    for (pos, u) in pending_updates.iter_mut().enumerate() {
        let poll = ctx.polls.get(pos).copied().unwrap_or_default();
        let is_actively_downloading = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
        match u.watch.observe_in_queue(
            poll.state,
            poll.download,
            ctx.now,
            ctx.spec.update_timeout,
            *ctx.batch_dl_progress_at,
            ctx.queue_busy,
        ) {
            UpdateVerdict::Waiting { retrigger } => {
                if retrigger
                    && !ctx.any_download_active
                    && ctx.retrigger_dls.is_empty()
                    && ctx.now.duration_since(*ctx.last_retrigger_at) >= ctx.retrigger_interval
                {
                    u.watch.mark_retriggered();
                    *ctx.last_retrigger_at = ctx.now;
                    ctx.retrigger_dls.push(u.workshop_id);
                }
                u.load.active = is_actively_downloading;
                u.load.byte_frac = u.load.byte_frac.max(u.watch.fraction);
                let step = if u.watch.saw_busy && u.watch.clean_since.is_some() {
                    u.load.byte_frac = 1.0;
                    DL_STEP_UNPACKING
                } else if u.watch.saw_busy {
                    DL_STEP_QUEUED
                } else {
                    DL_STEP_REQUESTED
                };
                u.load.step_frac = u.load.step_frac.max(step);
                if let Some((got, tot)) = poll.download {
                    if u.load.observe_total(ctx.est, tot) != 0.0 {
                        ctx.scale.resized();
                    }
                    *ctx.active_downloads += 1;
                    if ctx.spotlight_dl.is_none() {
                        *ctx.spotlight_dl = Some((true, u.title.clone(), got, tot));
                    }
                }
            }
            UpdateVerdict::Done(downloaded) => {
                if downloaded {
                    *ctx.batch_dl_progress_at = ctx.now;
                }
                upd_done.push((pos, Ok(downloaded)));
            }
            UpdateVerdict::Stalled => {
                if is_actively_downloading {
                    update_active_timed_out = true;
                    *ctx.batch_dl_progress_at = ctx.now;
                }
                upd_done.push((
                    pos,
                    Err(anyhow!(
                        "Steam did not download Workshop item {} (state=0x{:x})",
                        u.workshop_id,
                        poll.state
                    )),
                ));
            }
        }
    }
    (upd_done, update_active_timed_out)
}

