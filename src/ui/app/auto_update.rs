//! Automatic mod updates (off until turned on in Settings): when the app opens,
//! when Steam starts, and right before Launch RimWorld, so the game starts with
//! the newest version of every Workshop mod. Steam itself installs a pending
//! RimWorld build when the launch goes through it.

use super::workers::WorkerEvent;
use super::{ApplyState, ProgressionApp};
use crate::autoload_mod;
use crate::mod_updates::{self, UpdateOutcome};
use crate::process_guard::{RuntimeGuardStatus, launch_rimworld};
use crate::sync::SyncProgress;
use crate::ui::state::Tone;
use gpui_kit::*;
use std::thread;
use std::time::{Duration, Instant};

/// Steam needs a moment after starting before Steamworks can sign in through it.
const STEAM_SETTLE: Duration = Duration::from_secs(20);
/// A background update that failed (Steam still signing in, say) runs once more after this.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Lets Steam notice the Steamworks helper has exited before a launch.
const HELPER_EXIT_GRACE: Duration = Duration::from_millis(1500);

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
}

impl AutoUpdate {
    pub(crate) fn new(steam_running: bool, enabled: bool) -> Self {
        Self {
            pending: enabled.then_some(UpdateTrigger::AppOpen),
            running: false,
            retried: false,
            steam_ready_at: steam_running.then(Instant::now),
        }
    }

    fn steam_ready(&self) -> bool {
        self.steam_ready_at.is_some_and(|t| Instant::now() >= t)
    }
}

impl ProgressionApp {
    /// Called by the guard poller whenever the process status changes.
    pub(super) fn on_guard_change(&mut self, old: &RuntimeGuardStatus) {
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
            self.spawn_mod_update(trigger, cx);
        }
    }

    /// Launch RimWorld, updating mods first when automatic updates are on. The
    /// Steam launch option already updates on every launch, so it is not doubled.
    pub(crate) fn request_launch(&mut self, target: LaunchTarget, cx: &mut Context<Self>) {
        self.launch_save_menu_open = false;
        if self.is_syncing() || self.guard_status.rimworld_running {
            cx.notify();
            return;
        }
        let update_first = self.config.auto_update_mods
            && self.guard_status.steam_running
            && !mod_updates::wrapper_installed(&self.paths.steam_root);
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
        self.apply_state = ApplyState::Running(SyncProgress {
            fraction: 0.02,
            label: label.into(),
        });
        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let client = self.web_client.clone();
        let tx = self.event_tx.clone();
        thread::spawn(move || {
            let progress_tx = tx.clone();
            let result = match mod_updates::lock_updates(&dirs, false) {
                None => Err("another mod update is already running".to_string()),
                Some(_lock) => mod_updates::update_mods(&paths, client.as_ref(), |fraction, label| {
                    let _ = progress_tx
                        .send_blocking(WorkerEvent::SyncProgress(SyncProgress { fraction, label }));
                })
                .map_err(|e| format!("{e:#}")),
            };
            let opened_steamworks = result.as_ref().map_or(true, |o| {
                !o.updated.is_empty() || o.already_current > 0 || !o.failed.is_empty()
            });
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
        if result.is_ok() {
            self.auto_update.retried = false;
        }
        let updated = result.as_ref().map_or(0, |o| o.updated.len());
        self.apply_state = if updated > 0 {
            ApplyState::Done {
                at: Instant::now(),
                generation: self.fx.next_gen(),
            }
        } else {
            ApplyState::Idle
        };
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
        if let Err(e) = launch_rimworld(&self.paths.steam_bin) {
            if matches!(target, LaunchTarget::Save(_)) {
                autoload_mod::clear_launch_save(&self.paths);
            }
            self.show_toast_and_wake(format!("Could not launch RimWorld: {e}"), Tone::Error, false, cx);
            return;
        }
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

    pub(crate) fn copy_launch_option(&mut self, cx: &mut Context<Self>) {
        let existing = mod_updates::read_launch_options(&self.paths.steam_root)
            .into_iter()
            .next()
            .unwrap_or_default();
        let option = mod_updates::compose_launch_option(&mod_updates::wrapper_exe(), &existing);
        cx.write_to_clipboard(ClipboardItem::new_string(option));
        let text = if existing.contains(mod_updates::PRELAUNCH_FLAG) {
            "Copied. It is already set in Steam"
        } else if existing.trim().is_empty() {
            "Copied. Paste it in Steam → RimWorld → Properties → Launch Options"
        } else {
            "Copied, combined with your current launch options. Replace them in Steam → RimWorld → Properties → Launch Options"
        };
        self.show_toast_and_wake(text, Tone::Info, false, cx);
        cx.notify();
    }
}
