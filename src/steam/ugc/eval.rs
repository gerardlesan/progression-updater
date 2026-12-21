use super::batch::{
    BatchLoopState, InstallPhase, PendingInstall, PendingRemoval, PendingUpdate, RemovalPhase,
};
use super::progress::{DL_STEP_QUEUED, DL_STEP_REQUESTED, DL_STEP_UNPACKING};
use super::protocol::ItemPoll;
use super::update_watch::UpdateVerdict;
use super::{
    CONFIRMED_UNSUB_SETTLE, FALLBACK_UNSUB_SETTLE, ITEM_STATE_DOWNLOAD_PENDING,
    ITEM_STATE_DOWNLOADING, ITEM_STATE_INSTALLED, ITEM_STATE_NEEDS_UPDATE, ITEM_STATE_SUBSCRIBED,
    SyncBatchSpec,
};
use crate::util::fs::find_about_xml;
use anyhow::{Result, anyhow};
use std::time::{Duration, Instant};

pub(super) struct PollTargets {
    pub(super) wids: Vec<u64>,
    pub(super) rem_indices: Vec<usize>,
    pub(super) ins_indices: Vec<usize>,
    pub(super) update_offset: usize,
}

pub(super) struct TickEnv<'a> {
    pub(super) spec: &'a SyncBatchSpec<'a>,
    pub(super) now: Instant,
    pub(super) any_download_active: bool,
    pub(super) retrigger_interval: Duration,
}

#[derive(Default)]
pub(super) struct TickScratch {
    pub(super) retrigger_dls: Vec<u64>,
    pub(super) active_downloads: usize,
    pub(super) spotlight_dl: Option<(bool, String, u64, u64)>,
}

pub(super) fn collect_poll_targets(
    pending_removals: &[PendingRemoval],
    pending_installs: &[PendingInstall],
    pending_updates: &[PendingUpdate],
) -> PollTargets {
    let mut wids = Vec::new();
    let mut rem_indices = Vec::new();
    let mut ins_indices = Vec::new();
    for (idx, r) in pending_removals.iter().enumerate() {
        if matches!(r.phase, RemovalPhase::Settling { .. }) {
            wids.push(r.workshop_id);
            rem_indices.push(idx);
        }
    }
    for (idx, i) in pending_installs.iter().enumerate() {
        if matches!(i.phase, InstallPhase::Downloading { .. }) {
            wids.push(i.workshop_id);
            ins_indices.push(idx);
        }
    }
    let update_offset = wids.len();
    for u in pending_updates {
        wids.push(u.workshop_id);
    }
    PollTargets {
        wids,
        rem_indices,
        ins_indices,
        update_offset,
    }
}

impl BatchLoopState {
    pub(super) fn eval_installs(
        &mut self,
        polls: &[ItemPoll],
        poll_indices: &[usize],
        env: &TickEnv<'_>,
        scratch: &mut TickScratch,
    ) -> (Vec<(usize, Result<()>)>, bool) {
        let (spec, now, any_download_active, retrigger_interval) =
            (env.spec, env.now, env.any_download_active, env.retrigger_interval);
        let mut ins_done: Vec<(usize, Result<()>)> = Vec::new();
        let mut active_dl_timed_out = false;
        let mut retrigger_candidate: Option<(usize, Instant)> = None;
        for (pos, &idx) in poll_indices.iter().enumerate() {
            let poll = polls.get(pos).copied().unwrap_or_default();
            let wid = self.pending_installs[idx].workshop_id;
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
                self.batch_dl_progress_at = now;
                ins_done.push((idx, Ok(())));
                continue;
            }

            let retried_sub = self.pending_installs[idx].retried_subscribe;
            let item = &mut self.pending_installs[idx];
            let mut resub = false;
            if let InstallPhase::Downloading {
                queued_at,
                last_trigger_at,
                clock,
            } = &mut item.phase
            {
                if clock.observe(is_actively_downloading, dl, now) {
                    self.batch_dl_progress_at = now;
                }
                let load = &mut item.load;
                load.active = is_actively_downloading;
                load.step_frac = load.step_frac.max(DL_STEP_QUEUED);
                if let Some((got, tot)) = dl {
                    if load.observe_total(&spec.estimate, tot) != 0.0 {
                        self.scale.resized();
                    }
                    load.byte_frac =
                        load.byte_frac.max((got as f32 / tot.max(1) as f32).clamp(0.0, 1.0));
                    if got >= tot && tot > 0 {
                        load.step_frac = DL_STEP_UNPACKING;
                    }
                    scratch.active_downloads += 1;
                    if scratch.spotlight_dl.is_none() {
                        scratch.spotlight_dl = Some((false, item.title.clone(), got, tot));
                    }
                } else if is_installed {
                    load.byte_frac = 1.0;
                    load.step_frac = DL_STEP_UNPACKING;
                } else if is_downloading {
                    scratch.active_downloads += 1;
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
                    && now.duration_since(self.last_retrigger_at) >= retrigger_interval
                    && retrigger_candidate.is_none_or(|(_, prev_at)| *last_trigger_at < prev_at)
                {
                    retrigger_candidate = Some((idx, *last_trigger_at));
                }

                if clock.is_stalled(
                    is_actively_downloading,
                    any_download_active || active_dl_timed_out,
                    self.batch_dl_progress_at,
                    now,
                    spec.install_timeout,
                ) {
                    if is_actively_downloading {
                        active_dl_timed_out = true;
                        self.batch_dl_progress_at = now;
                    }
                    ins_done.push((
                        idx,
                        Err(anyhow!(
                            "timed out waiting for Steam to download Workshop item {wid} (state=0x{state:x})"
                        )),
                    ));
                    continue;
                }
            }
            if resub {
                self.pending_installs[idx].retried_subscribe = true;
                self.pending_installs[idx].phase = InstallPhase::Queued {
                    ready_at: now,
                    attempts: 1,
                };
            }
        }
        if let Some((idx, _)) = retrigger_candidate
            && !ins_done.iter().any(|(done_idx, _)| *done_idx == idx)
        {
            if let InstallPhase::Downloading {
                last_trigger_at, ..
            } = &mut self.pending_installs[idx].phase
            {
                *last_trigger_at = now;
            }
            self.last_retrigger_at = now;
            scratch.retrigger_dls.push(self.pending_installs[idx].workshop_id);
        }
        (ins_done, active_dl_timed_out)
    }

    pub(super) fn eval_settling_removals(
        &mut self,
        poll_rem_indices: &[usize],
        polls: &[ItemPoll],
        spec: &SyncBatchSpec<'_>,
        now: Instant,
    ) -> Vec<(usize, Result<()>)> {
        let mut rem_done = Vec::new();
        for (pos, &idx) in poll_rem_indices.iter().enumerate() {
            let poll = polls.get(pos).copied().unwrap_or_default();
            let wid = self.pending_removals[idx].workshop_id;
            let dispatched_at = self.pending_removals[idx].dispatched_at.unwrap_or(now);
            let retried = self.pending_removals[idx].retried_in_settle;
            let state = poll.state;
            let still_subscribed = (state & ITEM_STATE_SUBSCRIBED) != 0;

            let mut requeue = false;
            if let RemovalPhase::Settling {
                started_at,
                unsubscribed_since,
                rpc_confirmed,
                fail_if_subscribed,
            } = &mut self.pending_removals[idx].phase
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
                        || now.duration_since(*unsubscribed_since.get_or_insert(now))
                            >= settle_needed;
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
                self.pending_removals[idx].retried_in_settle = true;
                self.pending_removals[idx].phase = RemovalPhase::Queued {
                    ready_at: now,
                    attempts: 1,
                };
            }
        }
        rem_done
    }

    pub(super) fn prescan_downloads(
        &self,
        poll_ins_indices: &[usize],
        ins_poll_offset: usize,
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
            if let InstallPhase::Downloading { clock, .. } = &self.pending_installs[idx].phase
                && clock.poll_shows_progress(active_now, poll.download)
            {
                any_progress = true;
            }
        }
        for (pos, u) in self.pending_updates.iter().enumerate() {
            let poll = polls.get(update_poll_offset + pos).copied().unwrap_or_default();
            let active_now = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
            if active_now {
                any_download_active = true;
            }
            if u.watch.clock.poll_shows_progress(active_now, poll.download) {
                any_progress = true;
            }
        }
        (any_download_active, any_progress)
    }

    pub(super) fn bump_sibling_clocks(&mut self, at: Instant) {
        for item in &mut self.pending_installs {
            if let InstallPhase::Downloading { clock, .. } = &mut item.phase {
                clock.bump(at);
            }
        }
        for u in &mut self.pending_updates {
            u.watch.clock.bump(at);
        }
    }

    pub(super) fn eval_updates(
        &mut self,
        polls: &[ItemPoll],
        env: &TickEnv<'_>,
        mut queue_busy: bool,
        scratch: &mut TickScratch,
    ) -> (Vec<(usize, Result<bool>)>, bool) {
        let (spec, now, any_download_active, retrigger_interval) =
            (env.spec, env.now, env.any_download_active, env.retrigger_interval);
        let mut upd_done: Vec<(usize, Result<bool>)> = Vec::new();
        let mut update_active_timed_out = false;
        for (pos, u) in self.pending_updates.iter_mut().enumerate() {
            let poll = polls.get(pos).copied().unwrap_or_default();
            let is_actively_downloading = (poll.state & ITEM_STATE_DOWNLOADING) != 0;
            match u.watch.observe_in_queue(
                poll.state,
                poll.download,
                now,
                spec.update_timeout,
                self.batch_dl_progress_at,
                queue_busy,
            ) {
                UpdateVerdict::Waiting { retrigger } => {
                    if retrigger
                        && !any_download_active
                        && scratch.retrigger_dls.is_empty()
                        && now.duration_since(self.last_retrigger_at) >= retrigger_interval
                    {
                        u.watch.mark_retriggered();
                        self.last_retrigger_at = now;
                        scratch.retrigger_dls.push(u.workshop_id);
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
                        if u.load.observe_total(&spec.estimate, tot) != 0.0 {
                            self.scale.resized();
                        }
                        scratch.active_downloads += 1;
                        if scratch.spotlight_dl.is_none() {
                            scratch.spotlight_dl = Some((true, u.title.clone(), got, tot));
                        }
                    }
                }
                UpdateVerdict::Done(downloaded) => {
                    if downloaded {
                        self.batch_dl_progress_at = now;
                    }
                    upd_done.push((pos, Ok(downloaded)));
                }
                UpdateVerdict::Stalled => {
                    if is_actively_downloading {
                        update_active_timed_out = true;
                        queue_busy = true;
                        self.batch_dl_progress_at = now;
                    }
                    upd_done.push((
                        pos,
                        Err(anyhow::Error::new(super::UgcError::transient(format!(
                            "Steam did not download Workshop item {} (state=0x{:x})",
                            u.workshop_id, poll.state
                        )))),
                    ));
                }
            }
        }
        (upd_done, update_active_timed_out)
    }
}
