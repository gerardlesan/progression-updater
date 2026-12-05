//! User commands: hide, unhide, disable, re-enable (all undoable), Apply,
//! rollback, modals, launching the game, and feedback toasts.

use super::{Modal, ProgressionApp};
use crate::app_meta::is_protected_package_id;
use crate::autoload_mod;
use crate::local_mods::{ModSource, parse_mod_folder};
use crate::mods_config::ModsConfig;
use crate::process_guard::{launch_rimworld, open_url};
use crate::safety::{SaveSelection, discover_saves};
use crate::state_store::HiddenEntry;
use crate::sync::{
    DeleteTarget, SyncActionItem, disable_mods_in_config, reenable_mods_in_config,
};
use crate::ui::overlays::build_rollback_plan;
use crate::ui::state::{GridKind, Toast, Tone, UndoOp};
use chrono::Utc;
use gpui_kit::*;
use std::time::Instant;

impl ProgressionApp {
    // ─── Undoable selection commands ───

    /// The toolbar's main command for a grid: hide (Delta), unhide (Hidden),
    /// re-enable (Disabled) or disable (Entire List) the selected rows.
    pub(crate) fn act_on_selection(&mut self, kind: GridKind, cx: &mut Context<Self>) {
        let data = self.grids.get(kind);
        let selection = self.selections.get(kind);
        let keys: Vec<String> = data
            .order
            .iter()
            .map(|&i| &data.rows[i])
            .filter(|r| selection.contains(r.key.as_ref()) && !r.locked)
            .map(|r| r.key.to_string())
            .collect();
        self.act_on_keys(kind, keys, cx);
    }

    pub(crate) fn act_on_keys(&mut self, kind: GridKind, keys: Vec<String>, cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        let op = match kind {
            GridKind::Delta => UndoOp::Hide(self.hidden_entries_for(&keys)),
            GridKind::Hidden => UndoOp::Unhide(
                keys.iter()
                    .filter_map(|k| k.parse::<u64>().ok())
                    .filter_map(|wid| self.hidden_store.entries.get(&wid).cloned())
                    .collect(),
            ),
            GridKind::Disabled => UndoOp::Enable(keys),
            GridKind::Entire => UndoOp::Disable(keys),
        };
        match self.run_op(&op, cx) {
            Ok(()) => {
                self.show_toast_and_wake(op.summary(), Tone::Success, true, cx);
                self.undo.record(op);
                self.trigger_safety_scan(cx);
            }
            Err(err) => self.show_toast_and_wake(err, Tone::Error, false, cx),
        }
        cx.notify();
    }

    pub(crate) fn undo_last(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.undo.take_undo() else {
            return;
        };
        let inverse = op.inverse();
        match self.run_op(&inverse, cx) {
            Ok(()) => {
                self.show_toast_and_wake(format!("Undone: {}", op.summary()), Tone::Info, false, cx);
                self.undo.undone(op);
                self.trigger_safety_scan(cx);
            }
            Err(err) => {
                self.undo.undo_failed(op);
                self.show_toast_and_wake(format!("Could not undo: {err}"), Tone::Error, false, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn redo_last(&mut self, cx: &mut Context<Self>) {
        let Some(op) = self.undo.take_redo() else {
            return;
        };
        match self.run_op(&op, cx) {
            Ok(()) => {
                self.show_toast_and_wake(format!("Redone: {}", op.summary()), Tone::Info, false, cx);
                self.undo.redone(op);
                self.trigger_safety_scan(cx);
            }
            Err(err) => {
                self.undo.redo_failed(op);
                self.show_toast_and_wake(format!("Could not redo: {err}"), Tone::Error, false, cx);
            }
        }
        cx.notify();
    }

    fn hidden_entries_for(&self, keys: &[String]) -> Vec<HiddenEntry> {
        let delta = self.grids.get(GridKind::Delta);
        keys.iter()
            .filter_map(|k| delta.row_by_key(k))
            .filter_map(|row| {
                Some(HiddenEntry {
                    workshop_id: row.workshop_id?,
                    title: row.title.to_string(),
                    kind: row.change?,
                    hidden_at: Utc::now(),
                })
            })
            .collect()
    }

    /// Runs one operation against the stores, then rebuilds and flashes the
    /// affected rows wherever they now appear.
    fn run_op(&mut self, op: &UndoOp, cx: &mut Context<Self>) -> Result<(), String> {
        if self.is_syncing() {
            return Err("Wait for the running sync to finish".into());
        }
        if op.touches_mods_config()
            && let Some(reason) = self.guard_status.block_reason_for_config()
        {
            return Err(reason);
        }
        let keys: Vec<String> = match op {
            UndoOp::Hide(entries) => {
                for entry in entries {
                    self.hidden_store.restore(entry.clone());
                }
                self.save_hidden()?;
                wid_keys(entries)
            }
            UndoOp::Unhide(entries) => {
                for entry in entries {
                    self.hidden_store.unhide(entry.workshop_id);
                }
                self.save_hidden()?;
                wid_keys(entries)
            }
            UndoOp::Disable(packages) => {
                disable_mods_in_config(&self.paths, &self.dirs, packages)
                    .map_err(|e| format!("{e:#}"))?;
                self.reload_mods_config();
                packages.clone()
            }
            UndoOp::Enable(packages) => {
                let hints = packages
                    .iter()
                    .map(|pkg| {
                        self.local_index
                            .by_package_id
                            .get(pkg)
                            .map(|info| info.order_hints())
                            .ok_or_else(|| format!("Mod files for {pkg} are no longer on disk"))
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                reenable_mods_in_config(&self.paths, &self.dirs, &hints, &self.local_index)
                    .map_err(|e| format!("{e:#}"))?;
                self.reload_mods_config();
                packages.clone()
            }
        };
        self.rebuild_snapshot();
        self.sync_discovery_pool(cx);
        self.fx.flash(keys.iter().map(String::as_str));
        Ok(())
    }

    fn save_hidden(&self) -> Result<(), String> {
        self.hidden_store
            .save(&self.dirs)
            .map_err(|e| format!("Could not save the hidden list: {e:#}"))
    }

    fn reload_mods_config(&mut self) {
        if let Ok(cfg) = ModsConfig::load(&self.paths.mods_config_path) {
            self.mods_config = Some(cfg);
        }
    }

    // ─── Steam sync ───

    pub(crate) fn apply_selected(&mut self, cx: &mut Context<Self>) {
        if self.is_syncing() {
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_sync() {
            self.show_toast(reason, Tone::Error, false);
            cx.notify();
            return;
        }
        let selection = self.selections.get(GridKind::Delta);
        let items: Vec<SyncActionItem> = self
            .snapshot
            .pending
            .iter()
            .filter(|c| selection.contains(&c.workshop_id.to_string()))
            .map(|c| SyncActionItem {
                workshop_id: c.workshop_id,
                title: c.title.clone(),
                action: c.kind,
                source_block_id: None,
                activate_on_add: true,
            })
            .collect();
        if !items.is_empty() {
            self.launch_sync_worker(items, false, cx);
        }
    }

    /// Disables any currently active, non-protected mods among the selection in
    /// Delta or Hidden (e.g. pending removals that are installed and active).
    pub(crate) fn disable_selected_in_grid(&mut self, kind: GridKind, cx: &mut Context<Self>) {
        let packages = self.disableable_packages_in_selection(kind);
        if packages.is_empty() {
            self.show_toast("None of the selected mods are currently active", Tone::Info, false);
            cx.notify();
            return;
        }
        let op = UndoOp::Disable(packages);
        match self.run_op(&op, cx) {
            Ok(()) => {
                self.show_toast_and_wake(op.summary(), Tone::Success, true, cx);
                self.undo.record(op);
                self.trigger_safety_scan(cx);
            }
            Err(err) => self.show_toast_and_wake(err, Tone::Error, false, cx),
        }
        cx.notify();
    }

    pub(crate) fn set_safety_save(&mut self, selection: SaveSelection, cx: &mut Context<Self>) {
        self.save_picker_pos = None;
        let next_val = selection.to_config_value();
        if self.config.safety_save == next_val {
            cx.notify();
            return;
        }
        self.config.safety_save = next_val;
        let _ = self.config.save(&self.dirs);
        self.trigger_safety_scan(cx);
    }

    pub(crate) fn disableable_packages_in_selection(&self, kind: GridKind) -> Vec<String> {
        let Some(mods_cfg) = &self.mods_config else {
            return Vec::new();
        };
        let data = self.grids.get(kind);
        let selection = self.selections.get(kind);
        data.order
            .iter()
            .map(|&i| &data.rows[i])
            .filter(|r| selection.contains(r.key.as_ref()) && !r.locked)
            .filter_map(|r| r.package_id.as_ref())
            .filter(|pkg| !is_protected_package_id(pkg) && mods_cfg.contains(pkg))
            .cloned()
            .collect()
    }

    /// Opens a confirmation popup before permanently deleting disabled mods
    /// from disk (calling out irreversible local-mod deletions).
    pub(crate) fn request_permanent_delete_selected_disabled(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_syncing() {
            return;
        }
        let data = self.grids.get(GridKind::Disabled);
        let selection = self.selections.get(GridKind::Disabled);
        let targets: Vec<DeleteTarget> = data
            .order
            .iter()
            .map(|&i| &data.rows[i])
            .filter(|r| selection.contains(r.key.as_ref()))
            .filter_map(|r| {
                let pkg = r.package_id.as_ref()?;
                let local = self.local_index.by_package_id.get(pkg)?;
                Some(DeleteTarget {
                    package_id: pkg.clone(),
                    title: r.title.to_string(),
                    workshop_id: local.workshop_id,
                    folder_path: local.folder_path.clone(),
                })
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let needs_steam = targets.iter().any(|t| t.workshop_id.is_some());
        if needs_steam {
            if let Some(reason) = self.guard_status.block_reason_for_sync() {
                self.show_toast_and_wake(reason, Tone::Error, false, cx);
                cx.notify();
                return;
            }
        } else if let Some(reason) = self.guard_status.block_reason_for_config() {
            self.show_toast_and_wake(reason, Tone::Error, false, cx);
            cx.notify();
            return;
        }
        self.pending_delete = targets;
        self.open_modal(Modal::ConfirmDelete, window, cx);
    }

    pub(crate) fn confirm_permanent_delete(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = std::mem::take(&mut self.pending_delete);
        self.close_modal(window, cx);
        if !targets.is_empty() {
            self.launch_delete_worker(targets, cx);
        }
    }

    pub(crate) fn rollback_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_syncing() {
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_sync() {
            self.show_toast(reason, Tone::Error, false);
            cx.notify();
            return;
        }
        let items = build_rollback_plan(&self.history_store, &self.history_selected);
        if items.is_empty() {
            return;
        }
        self.history_selected.clear();
        self.close_modal(window, cx);
        self.launch_sync_worker(items, true, cx);
    }

    pub(crate) fn open_workshop_or_external_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Err(e) = open_url(&self.paths.steam_bin, url) {
            self.show_toast_and_wake(format!("Could not open link: {e}"), Tone::Error, false, cx);
        }
    }

    pub(crate) fn launch_game(&mut self, cx: &mut Context<Self>) {
        self.launch_save_menu_open = false;
        autoload_mod::clear_launch_save(&self.paths);
        match launch_rimworld(&self.paths.steam_bin) {
            Ok(()) => self.show_toast_and_wake("Launching RimWorld through Steam", Tone::Info, false, cx),
            Err(e) => self.show_toast_and_wake(format!("Could not launch RimWorld: {e}"), Tone::Error, false, cx),
        }
        cx.notify();
    }

    pub(crate) fn launch_game_into_save(&mut self, save_display_name: String, cx: &mut Context<Self>) {
        self.launch_save_menu_open = false;
        if self.is_syncing() || self.guard_status.rimworld_running {
            cx.notify();
            return;
        }
        if let Err(e) = autoload_mod::set_launch_save(&self.paths, &save_display_name) {
            self.show_toast_and_wake(
                format!("Could not prepare save autoload: {e}"),
                Tone::Error,
                false,
                cx,
            );
            cx.notify();
            return;
        }
        match launch_rimworld(&self.paths.steam_bin) {
            Ok(()) => self.show_toast_and_wake(
                format!("Launching RimWorld into {save_display_name}"),
                Tone::Info,
                false,
                cx,
            ),
            Err(e) => {
                autoload_mod::clear_launch_save(&self.paths);
                self.show_toast_and_wake(
                    format!("Could not launch RimWorld: {e}"),
                    Tone::Error,
                    false,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn open_launch_save_menu(&mut self, cx: &mut Context<Self>) {
        if !self.autoload_mod_installed() || self.is_syncing() || self.guard_status.rimworld_running {
            return;
        }
        self.context_menu = None;
        self.save_picker_pos = None;
        if self.launch_save_menu_open {
            self.launch_save_menu_open = false;
        } else {
            self.safety_saves = discover_saves(&self.paths.saves_dir);
            self.launch_save_menu_open = true;
        }
        cx.notify();
    }

    pub(crate) fn install_autoload_mod(&mut self, cx: &mut Context<Self>) {
        if self.is_syncing() {
            self.show_toast_and_wake("Wait for the running sync to finish", Tone::Error, false, cx);
            cx.notify();
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_config() {
            self.show_toast_and_wake(reason, Tone::Error, false, cx);
            cx.notify();
            return;
        }
        match autoload_mod::install(&self.paths, &self.dirs, &self.local_index) {
            Ok(()) => {
                if let Some(info) =
                    parse_mod_folder(&autoload_mod::mod_dir(&self.paths), ModSource::Local, None)
                {
                    self.local_index
                        .by_package_id
                        .insert(info.package_id.clone(), std::sync::Arc::new(info));
                }
                self.reload_mods_config();
                self.rebuild_snapshot();
                self.show_toast_and_wake(
                    "Installed Save Autoload helper mod",
                    Tone::Success,
                    false,
                    cx,
                );
            }
            Err(e) => {
                self.show_toast_and_wake(
                    format!("Could not install helper mod: {e:#}"),
                    Tone::Error,
                    false,
                    cx,
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn uninstall_autoload_mod(&mut self, cx: &mut Context<Self>) {
        if self.is_syncing() {
            self.show_toast_and_wake("Wait for the running sync to finish", Tone::Error, false, cx);
            cx.notify();
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_config() {
            self.show_toast_and_wake(reason, Tone::Error, false, cx);
            cx.notify();
            return;
        }
        match autoload_mod::uninstall(&self.paths, &self.dirs) {
            Ok(()) => {
                self.launch_save_menu_open = false;
                self.local_index
                    .by_package_id
                    .remove(autoload_mod::AUTOLOAD_MOD_PACKAGE_ID);
                self.reload_mods_config();
                self.rebuild_snapshot();
                self.show_toast_and_wake(
                    "Uninstalled Save Autoload helper mod",
                    Tone::Info,
                    false,
                    cx,
                );
            }
            Err(e) => {
                self.show_toast_and_wake(
                    format!("Could not uninstall helper mod: {e:#}"),
                    Tone::Error,
                    false,
                    cx,
                );
            }
        }
        cx.notify();
    }

    // ─── Modals ───

    pub(crate) fn open_modal(&mut self, modal: Modal, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.save_picker_pos = None;
        self.launch_save_menu_open = false;
        if self.modal == modal {
            return;
        }
        self.discovery
            .update(cx, |carousel, cx| carousel.cancel_drag(cx));
        self.modal = modal;
        self.modal_generation += 1;
        if modal == Modal::EntireList {
            self.refilter_entire();
            self.entire_search_input
                .update(cx, |state, cx| state.focus(window, cx));
        } else if modal == Modal::Settings {
            self.settings.sync_from_config(&self.config);
        }
        cx.notify();
    }

    /// Opens Entire List jumped directly to a mod (used from the Mod Discovery preview pane).
    pub(crate) fn open_mod_in_entire_list(
        &mut self,
        preview_key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.entire_query.is_empty() {
            self.entire_query.clear();
            self.entire_search_input
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        self.open_modal(Modal::EntireList, window, cx);
        if let Some(preview) = self.find_preview(preview_key) {
            self.request_lazy_metadata(&preview);
            self.entire_preview.clear_nav();
            self.entire_preview.pinned = Some(preview.key.clone());
            self.entire_preview.set_shown(Some(preview.clone()));
            self.scroll_grid_to_preview_key(super::PreviewSlot::Entire, &preview.key);
            if let Some(pos) = self.visible_pos_for_preview_key(GridKind::Entire, &preview.key)
                && let Some(row) = self.grids.get(GridKind::Entire).visible_row(pos)
            {
                let row_key = row.key.to_string();
                self.fx.flash([row_key.as_str()]);
                self.schedule_transient_wakeup(cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn close_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.modal = Modal::None;
        self.settings.empty_delta_menu_open = false;
        self.pending_delete.clear();
        self.end_drag_paint();
        self.focus_handle.focus(window, cx);
        self.resume_discovery(cx);
        cx.notify();
    }

    pub(crate) fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.settings.read(self.config.safety_save.clone(), cx) {
            Ok(config) => {
                let needs_refresh = config.collection_ids != self.config.collection_ids
                    || config.mods_config_path != self.config.mods_config_path
                    || config.workshop_content_dir != self.config.workshop_content_dir
                    || config.local_mods_dir != self.config.local_mods_dir
                    || config.rimworld_dir != self.config.rimworld_dir
                    || config.steam_api_so_path != self.config.steam_api_so_path
                    || config.steam_bin != self.config.steam_bin;
                self.config = config;
                self.paths = self.config.resolve_paths();
                if let Err(e) = self.config.save(&self.dirs) {
                    self.show_toast_and_wake(format!("Could not save settings: {e}"), Tone::Error, false, cx);
                } else {
                    self.close_modal(window, cx);
                    self.show_toast_and_wake("Settings saved", Tone::Success, false, cx);
                    if needs_refresh {
                        self.trigger_refresh(cx);
                    } else {
                        self.sync_discovery_pool(cx);
                        self.refresh_previews();
                        self.resume_discovery(cx);
                    }
                }
            }
            Err(message) => self.show_toast_and_wake(message, Tone::Error, false, cx),
        }
        cx.notify();
    }

    // ─── Feedback ───

    pub(crate) fn show_toast_and_wake(
        &mut self,
        text: impl Into<String>,
        tone: Tone,
        undoable: bool,
        cx: &mut Context<Self>,
    ) {
        self.show_toast(text, tone, undoable);
        self.schedule_transient_wakeup(cx);
    }

    pub(crate) fn show_toast(&mut self, text: impl Into<String>, tone: Tone, undoable: bool) {
        self.toast = Some(Toast {
            id: self.fx.next_gen(),
            text: text.into(),
            tone,
            undoable,
            shown_at: Instant::now(),
        });
    }
}

fn wid_keys(entries: &[HiddenEntry]) -> Vec<String> {
    entries.iter().map(|e| e.workshop_id.to_string()).collect()
}
