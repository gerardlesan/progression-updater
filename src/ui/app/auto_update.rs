//! Automatic mod updates (off until turned on in Settings): when the app opens,
//! when Steam starts, and right before Launch RimWorld, so the game starts with
//! the newest version of every Workshop mod. Steam itself installs a pending
//! RimWorld build when the launch goes through it.

use super::workers::WorkerEvent;
use super::{ApplyState, ProgressionApp};
use crate::rimworld::autoload_mod;
use crate::steam::updates::{self as mod_updates, UpdateOutcome};
use crate::platform::process::{RuntimeGuardStatus, launch_rimworld, start_steam_silently};
use crate::model::progress::Progress;
use crate::ui::state::Tone;
use gpui_kit::*;
use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Steam needs a moment after starting before Steamworks can sign in through it.
const STEAM_SETTLE: Duration = Duration::from_secs(20);
/// A background update that failed (Steam still signing in, say) runs once more after this.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Lets Steam notice the Steamworks helper has exited before a launch.
const HELPER_EXIT_GRACE: Duration = Duration::from_millis(1500);
/// Reuse a recent clean update check on Launch if Steam hasn't touched `appworkshop_*.acf`.
const CLEAN_CHECK_TTL: Duration = Duration::from_secs(45);
/// A launch whose game never shows up within this long failed in Steam or in a
/// launch-options wrapper, and the user hears about it.
const LAUNCH_WATCH: Duration = Duration::from_secs(90);
/// A launch queued behind a Steam that never came up is dropped after this, so
/// a much later Steam start never opens the game by surprise.
const STEAM_START_WAIT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LaunchTarget {
    MainMenu,
    Save(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateTrigger {
    AppOpen,
    SteamStarted,
    Launch(LaunchTarget),
}

#[derive(Debug, Default)]
pub(crate) struct AutoUpdate {
    pending: Option<UpdateTrigger>,
    running: bool,
    /// A failed background update was already retried once.
    retried: bool,
    /// When Steam counts as ready for Steamworks; `None` while it is not running.
    steam_ready_at: Option<Instant>,
    /// Legacy items Steam already confirmed had nothing to download for a given
    /// Web API `time_updated`, so we never wait 8 s on them twice.
    confirmed_current: HashMap<u64, i64>,
    /// Timestamp + `appworkshop_*.acf` mtime of the last clean update check.
    last_clean_check: Option<(Instant, Option<SystemTime>)>,
    /// When a launch was queued behind a Steam this app started.
    waiting_for_steam_since: Option<Instant>,
    /// When the last launch was handed to Steam, until RimWorld shows up.
    launched_at: Option<Instant>,
}

impl AutoUpdate {
    pub(crate) fn new(steam_running: bool, enabled: bool) -> Self {
        Self {
            pending: enabled.then_some(UpdateTrigger::AppOpen),
            running: false,
            retried: false,
            steam_ready_at: steam_running.then(Instant::now),
            confirmed_current: HashMap::new(),
            last_clean_check: None,
            waiting_for_steam_since: None,
            launched_at: None,
        }
    }

    fn steam_ready(&self) -> bool {
        self.steam_ready_at.is_some_and(|t| Instant::now() >= t)
    }

    fn has_fresh_clean_check(&self, paths: &crate::platform::paths::ResolvedPaths) -> bool {
        let Some((at, prev_mtime)) = self.last_clean_check else {
            return false;
        };
        at.elapsed() < CLEAN_CHECK_TTL && mod_updates::appworkshop_mtime(paths) == prev_mtime
    }

    /// Consumes a queued background auto-update when an Apply sync is about to
    /// open a Steamworks session anyway, so both share one helper process.
    pub(crate) fn take_pending_for_sync(&mut self) -> Option<(UpdateTrigger, HashMap<u64, i64>)> {
        if !self.running
            && let Some(trigger) = self.pending.take()
        {
            Some((trigger, self.confirmed_current.clone()))
        } else {
            None
        }
    }

    pub(crate) fn restore_pending(&mut self, trigger: UpdateTrigger) {
        self.pending.get_or_insert(trigger);
    }

    pub(crate) fn record_update_outcome(
        &mut self,
        paths: &crate::platform::paths::ResolvedPaths,
        confirmed_current: impl IntoIterator<Item = (u64, i64)>,
        web_ok: bool,
        had_failures: bool,
    ) {
        if web_ok {
            for (wid, ts) in confirmed_current {
                if ts > 0 {
                    self.confirmed_current.insert(wid, ts);
                }
            }
            if !had_failures {
                self.last_clean_check = Some((Instant::now(), mod_updates::appworkshop_mtime(paths)));
            }
        }
    }
}

impl ProgressionApp {
    /// Called by the guard poller whenever the process status changes.
    pub(super) fn on_guard_change(&mut self, old: &RuntimeGuardStatus) {
        if self.guard_status.rimworld_running {
            self.auto_update.launched_at = None;
        }
        if self.guard_status.steam_running && !old.steam_running {
            self.auto_update.steam_ready_at = Some(Instant::now() + STEAM_SETTLE);
            if self.config.auto_update_mods && self.auto_update.pending.is_none() {
                self.auto_update.pending = Some(UpdateTrigger::SteamStarted);
            }
        } else if !self.guard_status.steam_running {
            self.auto_update.steam_ready_at = None;
        }
    }

    /// Settings turned automatic updates on or off.
    pub(crate) fn on_auto_update_setting(&mut self, cx: &mut Context<Self>) {
        if self.config.auto_update_mods {
            self.auto_update.pending.get_or_insert(UpdateTrigger::AppOpen);
            self.maybe_start_auto_update(cx);
        } else {
            self.auto_update.pending = None;
        }
    }

    /// Starts a queued update once Steam is ready and nothing else is running.
    pub(super) fn maybe_start_auto_update(&mut self, cx: &mut Context<Self>) {
        self.check_launch_watch(cx);
        if let Some(since) = self.auto_update.waiting_for_steam_since
            && !self.guard_status.steam_running
            && since.elapsed() > STEAM_START_WAIT
        {
            self.auto_update.waiting_for_steam_since = None;
            if matches!(self.auto_update.pending, Some(UpdateTrigger::Launch(_))) {
                self.auto_update.pending = None;
            }
            self.show_toast_and_wake(
                "Steam did not start, so RimWorld was not launched",
                Tone::Error,
                false,
                cx,
            );
        }
        if self.auto_update.pending.is_none() {
            return;
        }
        if !self.config.auto_update_mods {
            self.auto_update.pending = None;
            return;
        }
        if self.auto_update.running
            || self.is_syncing()
            || self.is_refreshing
            || !self.auto_update.steam_ready()
            || self.guard_status.rimworld_running
        {
            return;
        }
        if let Some(trigger) = self.auto_update.pending.take() {
            self.auto_update.waiting_for_steam_since = None;
            self.spawn_mod_update(trigger, cx);
        }
    }

    /// Warns once when a launch never turned into a running RimWorld.
    fn check_launch_watch(&mut self, cx: &mut Context<Self>) {
        if let Some(at) = self.auto_update.launched_at
            && at.elapsed() > LAUNCH_WATCH
        {
            self.auto_update.launched_at = None;
            self.show_toast_and_wake(
                "RimWorld did not start. Check its Steam launch options; Steam's console log says why",
                Tone::Error,
                false,
                cx,
            );
        }
    }

    /// Launch RimWorld, updating mods first when automatic updates are on.
    pub(crate) fn request_launch(&mut self, target: LaunchTarget, cx: &mut Context<Self>) {
        self.launch_save_menu_open = false;
        if self.is_syncing() || self.guard_status.rimworld_running {
            cx.notify();
            return;
        }
        if self.auto_update.waiting_for_steam_since.is_some() {
            return;
        }
        if self.config.auto_update_mods && !self.guard_status.steam_running {
            // Bring Steam up in the tray, update mods through it, then launch.
            if let Err(e) = start_steam_silently(&self.paths.steam_bin) {
                self.show_toast_and_wake(format!("Could not start Steam: {e}"), Tone::Error, false, cx);
                return;
            }
            self.auto_update.waiting_for_steam_since = Some(Instant::now());
            self.auto_update.pending = Some(UpdateTrigger::Launch(target));
            self.show_toast_and_wake(
                "Starting Steam; mods update before RimWorld launches",
                Tone::Info,
                false,
                cx,
            );
            cx.notify();
            return;
        }
        let update_first = self.config.auto_update_mods
            && !self.auto_update.has_fresh_clean_check(&self.paths);
        if update_first {
            self.auto_update.pending = None;
            self.spawn_mod_update(UpdateTrigger::Launch(target), cx);
        } else {
            self.start_launch(target, None, cx);
        }
        cx.notify();
    }

    fn spawn_mod_update(&mut self, trigger: UpdateTrigger, cx: &mut Context<Self>) {
        self.auto_update.running = true;
        let label = match trigger {
            UpdateTrigger::Launch(_) => "Updating mods before launch…",
            _ => "Checking Workshop mods for updates…",
        };
        self.start_apply_job(Progress::at(0.0, label));
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let client = self.web_client.clone();
        let cached_meta = self.metadata_cache.items.clone();
        let skip_current = self.auto_update.confirmed_current.clone();
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let progress_tx = tx.clone();
            let result = mod_updates::update_mods(
                mod_updates::UpdateModsRequest {
                    paths: &paths,
                    dirs: &dirs,
                    client: client.as_ref(),
                    cached: Some(&cached_meta),
                    skip_current: &skip_current,
                    first_label: label,
                },
                move |p| {
                    let _ = progress_tx.send_blocking(WorkerEvent::SyncProgress(p));
                },
            )
            .map_err(|e| format!("{e:#}"));
            let opened_steamworks = result.as_ref().map_or(true, |o| o.opened_steamworks);
            if matches!(trigger, UpdateTrigger::Launch(_)) && opened_steamworks {
                thread::sleep(HELPER_EXIT_GRACE);
            }
            let _ = tx.send_blocking(WorkerEvent::ModUpdateFinished { trigger, result });
        });
        cx.notify();
    }

    pub(super) fn finish_mod_update(
        &mut self,
        trigger: UpdateTrigger,
        result: Result<UpdateOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        self.auto_update.running = false;
        if result.is_err()
            && !matches!(trigger, UpdateTrigger::Launch(_))
            && !self.auto_update.retried
            && self.auto_update.pending.is_none()
        {
            self.auto_update.retried = true;
            self.auto_update.pending = Some(trigger);
            if self.auto_update.steam_ready_at.is_some() {
                self.auto_update.steam_ready_at = Some(Instant::now() + RETRY_AFTER);
            }
            self.apply_state = ApplyState::Idle;
            cx.notify();
            return;
        }
        if let Ok(outcome) = &result {
            self.auto_update.retried = false;
            self.auto_update.record_update_outcome(
                &self.paths,
                outcome.already_current.iter().copied(),
                outcome.web_ok,
                !outcome.failed.is_empty(),
            );
        }
        let updated = result.as_ref().map_or(0, |o| o.updated.len());
        if updated > 0 {
            let generation = self.fx.next_gen();
            self.finish_apply_job(generation);
        } else {
            self.apply_state = ApplyState::Idle;
        }
        let summary = match &result {
            Ok(outcome) => outcome.summary().map(|text| {
                let tone = if outcome.failed.is_empty() { Tone::Success } else { Tone::Error };
                (text, tone)
            }),
            Err(e) => Some((format!("Mods were not updated: {e}"), Tone::Error)),
        };
        if updated > 0 {
            // New About.xml, sizes and dates for the updated mods.
            self.trigger_refresh(cx);
        }
        match trigger {
            UpdateTrigger::Launch(target) => self.start_launch(target, summary, cx),
            UpdateTrigger::AppOpen | UpdateTrigger::SteamStarted => {
                let branch_note = mod_updates::read_game_build(&self.paths)
                    .filter(|b| !b.on_stable())
                    .and_then(|b| b.launch_note());
                let toast = match (summary, branch_note) {
                    (Some((text, tone)), Some(note)) => Some((format!("{text}. {note}"), tone)),
                    (Some(s), None) => Some(s),
                    (None, Some(note)) => Some((note, Tone::Info)),
                    (None, None) => None,
                };
                if let Some((text, tone)) = toast {
                    self.show_toast_and_wake(text, tone, false, cx);
                }
            }
        }
        cx.notify();
    }

    /// Hands the launch to Steam, which installs a pending RimWorld build first.
    /// `update` is the result of the update that ran just before, if any.
    fn start_launch(
        &mut self,
        target: LaunchTarget,
        update: Option<(String, Tone)>,
        cx: &mut Context<Self>,
    ) {
        if self.guard_status.rimworld_running {
            return;
        }
        if let LaunchTarget::Save(name) = &target {
            if let Err(e) = autoload_mod::set_launch_save(&self.paths, name) {
                self.show_toast_and_wake(
                    format!("Could not prepare save autoload: {e}"),
                    Tone::Error,
                    false,
                    cx,
                );
                return;
            }
        } else {
            autoload_mod::clear_launch_save(&self.paths);
        }
        if let Err(e) = launch_rimworld(&self.paths.steam_bin, self.guard_status.steam_running) {
            if matches!(target, LaunchTarget::Save(_)) {
                autoload_mod::clear_launch_save(&self.paths);
            }
            self.show_toast_and_wake(format!("Could not launch RimWorld: {e}"), Tone::Error, false, cx);
            return;
        }
        self.auto_update.launched_at = Some(Instant::now());
        let mut text = match &target {
            LaunchTarget::MainMenu => "Launching RimWorld through Steam".to_string(),
            LaunchTarget::Save(name) => format!("Launching RimWorld into {name}"),
        };
        let mut tone = Tone::Info;
        if let Some((update_text, update_tone)) = update {
            text = format!("{update_text}. {text}");
            if update_tone == Tone::Error {
                tone = Tone::Error;
            }
        }
        if let Some(note) = mod_updates::read_game_build(&self.paths).and_then(|b| b.launch_note()) {
            text = format!("{text}. {note}");
        }
        self.show_toast_and_wake(text, tone, false, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::ResolvedPaths;

    fn dummy_paths() -> ResolvedPaths {
        let root = std::env::temp_dir().join("progressionupdt-autoupdate-test");
        ResolvedPaths {
            rimworld_dir: root.clone(),
            rimworld_data_dir: root.join("Data"),
            workshop_content_dir: root.join("workshop/content/294100"),
            local_mods_dir: root.join("Mods"),
            mods_config_path: root.join("ModsConfig.xml"),
            saves_dir: root.join("Saves"),
            steam_api_lib_path: root.join("libsteam_api.so"),
            steam_bin: "steam".into(),
        }
    }

    #[::core::prelude::v1::test]
    fn web_outage_or_failures_never_mark_clean_check() {
        let paths = dummy_paths();
        let mut au = AutoUpdate::new(true, true);
        au.record_update_outcome(&paths, [(10, 100)], false, false);
        assert!(!au.has_fresh_clean_check(&paths), "web outage must not suppress launch check");
        au.record_update_outcome(&paths, [], true, true);
        assert!(!au.has_fresh_clean_check(&paths), "failed updates must not suppress launch check");
        au.record_update_outcome(&paths, [], true, false);
        assert!(au.has_fresh_clean_check(&paths));
    }
}
