use super::eval::{
    InstallTickCtx, PollTargets, UpdateTickCtx, bump_sibling_clocks, collect_poll_targets,
    eval_installs, eval_settling_removals, eval_updates, prescan_downloads,
};
use super::progress::{BatchLabelCtx, BatchScale, DownloadLoad, batch_load, format_batch_label};
use super::protocol::{ApiCallStatus, ItemPoll};
use super::rpc::{dispatch_rpc_window, poll_in_flight_rpcs};
use super::update_watch::{QueueDownloadClock, UpdateWatch};
use super::{INSTALL_RETRIGGER_INTERVAL, RPC_TIMEOUT, SyncBatchEvent, SyncBatchSpec, UgcOps};
use crate::model::progress::{BatchEstimate, BatchStats, Step};
use anyhow::{Result, anyhow};
use std::thread;
use std::time::{Duration, Instant};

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
        last_trigger_at: Instant,
        clock: QueueDownloadClock,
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
    let stats = BatchStats::default();
    if total == 0 {
        return stats;
    }
    let est = &spec.estimate;

    let start = Instant::now();
    let (pending_removals, pending_installs, pending_updates) =
        init_pending_queues(spec, start);
    let scale =
        BatchScale::new(batch_load(&pending_removals, &pending_installs, &pending_updates, est).0);

    if !pending_updates.is_empty() {
        let update_wids: Vec<u64> = pending_updates.iter().map(|u| u.workshop_id).collect();
        ops.trigger_downloads(&update_wids);
    }

    let mut state = BatchLoopState {
        pending_removals,
        pending_installs,
        pending_updates,
        scale,
        stats,
        start,
        prev_tick: start,
        finished: 0,
        utils_available: true,
        next_fallback_dispatch: start,
        // Steam downloads Workshop items serially (one active job/validation at a time).
        // Track queue-wide download progress so items waiting in DOWNLOAD_PENDING do not
        // time out while another item in the batch is actively downloading or validating.
        batch_dl_progress_at: start,
        last_retrigger_at: start,
    };

    while state.has_pending() {
        if ops.is_broken() {
            fail_all_on_broken_helper(
                &mut state.pending_removals,
                &mut state.pending_installs,
                &mut state.pending_updates,
                &mut on_event,
            );
            return state.stats;
        }

        let now = Instant::now();
        state.record_active_tick(now);

        // 1. Dispatch & poll concurrent SubscribeItem / UnsubscribeItem RPCs.
        let mut completed_this_tick = state.step_rpcs(ops, now, &mut on_event);

        // 2. Poll all active removals, downloads, and updates in ONE batched helper call.
        let targets = collect_poll_targets(
            &state.pending_removals,
            &state.pending_installs,
            &state.pending_updates,
        );
        let polls = if targets.wids.is_empty() {
            Vec::new()
        } else {
            ops.poll_items(&targets.wids)
        };
        if ops.is_broken() {
            continue;
        }

        // 3. Evaluate settling removals, installs, and updates.
        let eval =
            state.evaluate_polls(spec, &targets, &polls, now, retrigger_interval, &mut on_event);
        completed_this_tick |= eval.completed;

        if !eval.retrigger_dls.is_empty() {
            ops.trigger_downloads(&eval.retrigger_dls);
        }
        if completed_this_tick {
            on_event(SyncBatchEvent::TickFlush);
        }

        let remaining = state.emit_progress(
            total,
            eval.active_downloads,
            eval.spotlight_dl,
            est,
            &mut on_progress,
        );
        if remaining > 0 && !poll_interval.is_zero() {
            thread::sleep(poll_interval);
        }
    }
    state.stats
}

struct PollEvalResult {
    completed: bool,
    active_downloads: usize,
    spotlight_dl: Option<(bool, String, u64, u64)>,
    retrigger_dls: Vec<u64>,
}

struct BatchLoopState {
    pending_removals: Vec<PendingRemoval>,
    pending_installs: Vec<PendingInstall>,
    pending_updates: Vec<PendingUpdate>,
    scale: BatchScale,
    stats: BatchStats,
    start: Instant,
    prev_tick: Instant,
    finished: usize,
    utils_available: bool,
    next_fallback_dispatch: Instant,
    batch_dl_progress_at: Instant,
    last_retrigger_at: Instant,
}

impl BatchLoopState {
    fn has_pending(&self) -> bool {
        !self.pending_removals.is_empty()
            || !self.pending_installs.is_empty()
            || !self.pending_updates.is_empty()
    }

    fn record_active_tick(&mut self, now: Instant) {
        let tick_secs = now.duration_since(self.prev_tick).as_secs_f32();
        self.prev_tick = now;
        if self.pending_installs.iter().any(|i| i.load.active)
            || self.pending_updates.iter().any(|u| u.load.active)
        {
            self.stats.active_download_secs += tick_secs;
        }
    }

    fn step_rpcs<O: UgcOps>(
        &mut self,
        ops: &O,
        now: Instant,
        on_event: &mut impl FnMut(SyncBatchEvent),
    ) -> bool {
        dispatch_rpc_window(
            ops,
            &mut self.pending_removals,
            &mut self.pending_installs,
            self.utils_available,
            &mut self.next_fallback_dispatch,
            now,
        );
        let mut completed = false;
        for (wid, code) in poll_in_flight_rpcs(
            ops,
            &mut self.pending_removals,
            &mut self.pending_installs,
            &mut self.utils_available,
            now,
        ) {
            self.finished += 1;
            completed = true;
            on_event(SyncBatchEvent::InstallDone(
                wid,
                Err(anyhow!(
                    "Steam SubscribeItem failed for Workshop item {wid} (EResult={code})"
                )),
            ));
        }
        completed
    }

    fn evaluate_polls(
        &mut self,
        spec: &SyncBatchSpec<'_>,
        targets: &PollTargets,
        polls: &[ItemPoll],
        now: Instant,
        retrigger_interval: Duration,
        on_event: &mut impl FnMut(SyncBatchEvent),
    ) -> PollEvalResult {
        let mut retrigger_dls: Vec<u64> = Vec::new();
        let mut active_downloads = 0usize;
        let mut spotlight_dl: Option<(bool, String, u64, u64)> = None;

        let rem_done = eval_settling_removals(
            &mut self.pending_removals,
            &targets.rem_indices,
            polls,
            spec,
            now,
        );
        let mut completed = drain_completed_removals(
            &mut self.pending_removals,
            rem_done,
            self.start,
            now,
            &mut self.stats,
            &mut self.finished,
            on_event,
        );

        let ins_poll_offset = targets.rem_indices.len();
        let (any_download_active, any_byte_progress) = prescan_downloads(
            &self.pending_installs,
            &targets.ins_indices,
            ins_poll_offset,
            &self.pending_updates,
            targets.update_offset,
            polls,
        );
        if any_byte_progress {
            self.batch_dl_progress_at = now;
        }

        let mut ins_ctx = InstallTickCtx {
            polls: &polls[ins_poll_offset..],
            poll_indices: &targets.ins_indices,
            est: &spec.estimate,
            scale: &mut self.scale,
            spec,
            now,
            any_download_active,
            retrigger_interval,
            batch_dl_progress_at: &mut self.batch_dl_progress_at,
            last_retrigger_at: &mut self.last_retrigger_at,
            retrigger_dls: &mut retrigger_dls,
            active_downloads: &mut active_downloads,
            spotlight_dl: &mut spotlight_dl,
        };
        let (ins_done, active_dl_timed_out) = eval_installs(&mut self.pending_installs, &mut ins_ctx);
        if active_dl_timed_out {
            bump_sibling_clocks(
                &mut self.pending_installs,
                &mut self.pending_updates,
                self.batch_dl_progress_at,
            );
        }
        completed |= drain_completed_installs(
            &mut self.pending_installs,
            ins_done,
            self.start,
            now,
            &mut self.stats,
            &mut self.finished,
            on_event,
        );

        let mut update_ctx = UpdateTickCtx {
            polls: &polls[targets.update_offset..],
            est: &spec.estimate,
            scale: &mut self.scale,
            spec,
            now,
            any_download_active,
            queue_busy: any_download_active || active_dl_timed_out,
            retrigger_interval,
            batch_dl_progress_at: &mut self.batch_dl_progress_at,
            last_retrigger_at: &mut self.last_retrigger_at,
            retrigger_dls: &mut retrigger_dls,
            active_downloads: &mut active_downloads,
            spotlight_dl: &mut spotlight_dl,
        };
        let (upd_done, update_active_timed_out) =
            eval_updates(&mut self.pending_updates, &mut update_ctx);
        if update_active_timed_out {
            bump_sibling_clocks(
                &mut self.pending_installs,
                &mut self.pending_updates,
                self.batch_dl_progress_at,
            );
        }
        completed |= drain_completed_updates(
            &mut self.pending_updates,
            upd_done,
            self.start,
            now,
            &mut self.stats,
            &mut self.finished,
            on_event,
        );

        PollEvalResult {
            completed,
            active_downloads,
            spotlight_dl,
            retrigger_dls,
        }
    }

    fn emit_progress(
        &mut self,
        total: usize,
        active_downloads: usize,
        spotlight_dl: Option<(bool, String, u64, u64)>,
        est: &BatchEstimate,
        on_progress: &mut impl FnMut(Step, String),
    ) -> usize {
        let remaining =
            self.pending_removals.len() + self.pending_installs.len() + self.pending_updates.len();
        let (left, under_way) =
            batch_load(&self.pending_removals, &self.pending_installs, &self.pending_updates, est);
        let step = self.scale.step(left, under_way);
        let label = format_batch_label(BatchLabelCtx {
            done_plus: (self.finished + 1).min(total),
            total,
            remaining,
            active_downloads,
            spotlight_dl,
            pending_removals: &self.pending_removals,
            pending_installs: &self.pending_installs,
            pending_updates: &self.pending_updates,
        });
        on_progress(step, label);
        remaining
    }
}

fn drain_completed_removals(
    pending_removals: &mut Vec<PendingRemoval>,
    rem_done: Vec<(usize, Result<()>)>,
    start: Instant,
    now: Instant,
    stats: &mut BatchStats,
    finished: &mut usize,
    on_event: &mut impl FnMut(SyncBatchEvent),
) -> bool {
    let any = !rem_done.is_empty();
    for (idx, res) in rem_done.into_iter().rev() {
        let done_item = pending_removals.remove(idx);
        if res.is_ok() {
            stats.removals += 1;
            stats.removal_wall = now.duration_since(start).as_secs_f32();
        }
        *finished += 1;
        on_event(SyncBatchEvent::RemovalDone(done_item.workshop_id, res));
    }
    any
}

fn drain_completed_installs(
    pending_installs: &mut Vec<PendingInstall>,
    ins_done: Vec<(usize, Result<()>)>,
    start: Instant,
    now: Instant,
    stats: &mut BatchStats,
    finished: &mut usize,
    on_event: &mut impl FnMut(SyncBatchEvent),
) -> bool {
    let any = !ins_done.is_empty();
    for (idx, res) in ins_done.into_iter().rev() {
        let done_item = pending_installs.remove(idx);
        if res.is_ok() {
            stats.downloads += 1;
            stats.download_wall = now.duration_since(start).as_secs_f32();
            if done_item.load.byte_frac > 0.0 {
                stats.bytes += done_item.load.bytes as u64;
            }
        }
        *finished += 1;
        on_event(SyncBatchEvent::InstallDone(done_item.workshop_id, res));
    }
    any
}

fn drain_completed_updates(
    pending_updates: &mut Vec<PendingUpdate>,
    upd_done: Vec<(usize, Result<bool>)>,
    start: Instant,
    now: Instant,
    stats: &mut BatchStats,
    finished: &mut usize,
    on_event: &mut impl FnMut(SyncBatchEvent),
) -> bool {
    let any = !upd_done.is_empty();
    for (idx, res) in upd_done.into_iter().rev() {
        let done_item = pending_updates.remove(idx);
        if matches!(res, Ok(true)) {
            stats.downloads += 1;
            stats.download_wall = now.duration_since(start).as_secs_f32();
            if done_item.load.byte_frac > 0.0 {
                stats.bytes += done_item.load.bytes as u64;
            }
        }
        *finished += 1;
        on_event(SyncBatchEvent::UpdateDone(done_item.workshop_id, res));
    }
    any
}

fn fail_all_on_broken_helper(
    pending_removals: &mut Vec<PendingRemoval>,
    pending_installs: &mut Vec<PendingInstall>,
    pending_updates: &mut Vec<PendingUpdate>,
    on_event: &mut impl FnMut(SyncBatchEvent),
) {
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

