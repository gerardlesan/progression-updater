use super::*;

/// What one polled item update has come to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdateVerdict {
    Waiting { retrigger: bool },
    /// `true` when Steam was seen downloading it.
    Done(bool),
    Stalled,
}

/// Follows one `DownloadItem` request through Steam's item state flags. Right
/// after the request Steam may still report the old copy as installed and
/// clean, so "done" needs either a download seen and then settled, or a quiet
/// grace period in which Steam never started one.
#[derive(Debug, Clone)]
pub(super) struct UpdateWatch {
    pub(super) last_progress_at: Instant,
    pub(super) last_bytes: u64,
    pub(super) saw_busy: bool,
    pub(super) was_downloading: bool,
    pub(super) idle_since: Option<Instant>,
    pub(super) clean_since: Option<Instant>,
    pub(super) retriggered: bool,
    pub(super) fraction: f32,
}

pub(super) const UPDATE_SETTLE: Duration = Duration::from_secs(1);
pub(super) const UPDATE_QUIET_GRACE: Duration = Duration::from_secs(8);
pub(super) const UPDATE_RETRIGGER_AFTER: Duration = Duration::from_secs(4);

impl UpdateWatch {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            last_progress_at: now,
            last_bytes: 0,
            saw_busy: false,
            was_downloading: false,
            idle_since: None,
            clean_since: None,
            retriggered: false,
            fraction: 0.0,
        }
    }

    pub(super) fn mark_retriggered(&mut self) {
        self.retriggered = true;
    }

    #[cfg(test)]
    pub(super) fn observe(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
    ) -> UpdateVerdict {
        self.observe_in_queue(state, dl, now, timeout, self.last_progress_at, false)
    }

    pub(super) fn observe_in_queue(
        &mut self,
        state: u32,
        dl: Option<(u64, u64)>,
        now: Instant,
        timeout: Duration,
        queue_progress_at: Instant,
        any_download_active: bool,
    ) -> UpdateVerdict {
        let is_actively_downloading = (state & ITEM_STATE_DOWNLOADING) != 0;
        let busy = state & (ITEM_STATE_NEEDS_UPDATE | ITEM_STATE_DOWNLOADING | ITEM_STATE_DOWNLOAD_PENDING) != 0;
        if is_actively_downloading && !self.was_downloading {
            self.last_progress_at = now;
        }
        self.was_downloading = is_actively_downloading;
        if busy {
            self.saw_busy = true;
            self.clean_since = None;
        }
        if any_download_active {
            self.idle_since = None;
        }
        if let Some((got, tot)) = dl {
            if got > self.last_bytes {
                self.last_bytes = got;
                self.last_progress_at = now;
            }
            self.fraction = (got as f32 / tot.max(1) as f32).clamp(0.0, 0.99);
        }
        if !busy && state & ITEM_STATE_INSTALLED != 0 {
            if self.saw_busy {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_SETTLE {
                    return UpdateVerdict::Done(true);
                }
                return UpdateVerdict::Waiting { retrigger: false };
            } else if !any_download_active {
                let since = *self.clean_since.get_or_insert(now);
                if now.duration_since(since) >= UPDATE_QUIET_GRACE {
                    return UpdateVerdict::Done(false);
                }
            } else {
                self.clean_since = None;
            }
        }
        if is_actively_downloading {
            if now.duration_since(self.last_progress_at) > timeout {
                return UpdateVerdict::Stalled;
            }
        } else {
            self.last_progress_at = self.last_progress_at.max(queue_progress_at);
            if !any_download_active && now.duration_since(self.last_progress_at) > timeout {
                return UpdateVerdict::Stalled;
            }
        }
        let retrigger = if !any_download_active && !self.saw_busy && !self.retriggered {
            let idle = *self.idle_since.get_or_insert(now);
            now.duration_since(idle) >= UPDATE_RETRIGGER_AFTER
        } else {
            false
        };
        UpdateVerdict::Waiting { retrigger }
    }
}

