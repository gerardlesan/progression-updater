pub mod bbcode;
pub mod entire_list;
pub mod history_modal;
pub mod preview_pane;
pub mod sparks;
pub mod theme;

use crate::app_meta::{APP_NAME, APP_VERSION, workshop_url};
use crate::config::{AppDirs, Config, ResolvedPaths};
use crate::diff::{DiffSnapshot, ModPreviewData, compute_snapshot};
use crate::local_mods::{LocalModIndex, ModSource};
use crate::mods_config::ModsConfig;
use crate::process_guard::{RuntimeGuardStatus, launch_rimworld, open_external_url};
use crate::state_store::{
    BlockKind, ChangeKind, HiddenStore, HistoryStore, MetadataCache, WorkshopItemMeta,
};
use crate::steam_web::SteamWebClient;
use crate::sync::{
    SyncActionItem, SyncOutcome, SyncProgress, disable_mod_in_config, execute_sync,
    reenable_mod_in_config,
};
use crate::ui::entire_list::fuzzy_filter_active_mods;
use crate::ui::history_modal::{block_kind_label, build_rollback_plan};
use crate::ui::preview_pane::{PreviewPaneOptions, render_preview_pane};
use crate::ui::sparks::render_corporate_sparks;
use crate::ui::theme::palette;
use chrono::Local;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingFilter {
    All,
    Additions,
    Removals,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopDropdown {
    None,
    Hidden,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveModal {
    None,
    EntireList,
    History,
    Settings,
}

#[derive(Debug, Clone)]
enum ApplyButtonState {
    Idle,
    Running(SyncProgress),
    Done { started_at: Instant },
}

enum WorkerEvent {
    RefreshComplete(Result<RefreshPayload, String>),
    MetaFetched {
        items: HashMap<u64, WorkshopItemMeta>,
    },
    ThumbnailReady {
        workshop_id: u64,
    },
    SyncProgress(SyncProgress),
    SyncFinished {
        is_rollback: bool,
        result: Result<SyncOutcome, String>,
    },
}

struct RefreshPayload {
    upstream_live_ids: HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: ModsConfig,
    local_index: LocalModIndex,
    metadata: HashMap<u64, WorkshopItemMeta>,
}

pub struct ProgressionApp {
    dirs: AppDirs,
    config: Config,
    paths: ResolvedPaths,
    hidden_store: HiddenStore,
    history_store: HistoryStore,
    metadata_cache: MetadataCache,

    upstream_live_ids: HashSet<u64>,
    dead_upstream_count: usize,
    mods_config: Option<ModsConfig>,
    local_index: LocalModIndex,
    snapshot: DiffSnapshot,

    // Runtime guards
    guard_status: RuntimeGuardStatus,

    // Main list selection & interaction state
    pending_filter: PendingFilter,
    selected_wids: HashSet<u64>,
    last_anchor_idx: Option<usize>,
    drag_paint: Option<bool>,
    failed_items: HashMap<u64, String>,

    // Preview sidebar state (main window)
    hovered_preview: Option<ModPreviewData>,
    pinned_preview_key: Option<String>,
    loading_meta_wids: HashSet<u64>,
    requested_thumb_wids: HashSet<u64>,

    // Top dropdowns & modals
    top_dropdown: TopDropdown,
    active_modal: ActiveModal,

    // Entire List modal state
    entire_search_input: Entity<InputState>,
    entire_query: String,
    entire_filtered_indices: Vec<usize>,
    entire_hovered_preview: Option<ModPreviewData>,
    entire_pinned_key: Option<String>,

    // History modal state
    history_selected: HashSet<(String, u64)>,

    // Settings modal inputs
    settings_collections_input: Entity<InputState>,
    settings_mods_config_input: Entity<InputState>,
    settings_workshop_input: Entity<InputState>,
    settings_local_mods_input: Entity<InputState>,
    settings_rimworld_input: Entity<InputState>,
    settings_steam_so_input: Entity<InputState>,
    settings_steam_bin_input: Entity<InputState>,

    // Apply button & spark celebration
    apply_state: ApplyButtonState,

    // Status & loading
    is_refreshing: bool,
    banner_message: Option<(String, bool)>, // (text, is_error)

    // Worker event receivers
    event_tx: mpsc::Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ProgressionApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dirs = AppDirs::discover().unwrap_or_else(|_| AppDirs::from_root(&PathBuf::from(".")));
        let _ = dirs.ensure_all();
        let config = Config::load(&dirs).unwrap_or_default();
        let paths = config.resolve_paths();
        let hidden_store = HiddenStore::load(&dirs).unwrap_or_default();
        let history_store = HistoryStore::load(&dirs).unwrap_or_default();
        let metadata_cache = MetadataCache::load(&dirs).unwrap_or_default();

        let entire_search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Fuzzy search active mods by name, author, packageId, or Workshop ID…")
        });

        let settings_collections_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Comma-separated Workshop Collection IDs")
                .default_value(format_collection_ids(&config.collection_ids))
        });
        let settings_mods_config_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(paths.mods_config_path.display().to_string())
                .default_value(opt_path_str(&config.mods_config_path))
        });
        let settings_workshop_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(paths.workshop_content_dir.display().to_string())
                .default_value(opt_path_str(&config.workshop_content_dir))
        });
        let settings_local_mods_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(paths.local_mods_dir.display().to_string())
                .default_value(opt_path_str(&config.local_mods_dir))
        });
        let settings_rimworld_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(paths.rimworld_dir.display().to_string())
                .default_value(opt_path_str(&config.rimworld_dir))
        });
        let settings_steam_so_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(paths.steam_api_so_path.display().to_string())
                .default_value(opt_path_str(&config.steam_api_so_path))
        });
        let settings_steam_bin_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("steam")
                .default_value(config.steam_bin.clone().unwrap_or_default())
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(&entire_search_input, window, {
            let input = entire_search_input.clone();
            move |this, _, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let q = input.read(cx).value().to_string();
                    this.entire_query = q;
                    this.recompute_entire_filter();
                    cx.notify();
                }
            }
        }));

        let (event_tx, event_rx) = mpsc::channel();
        let guard_status = RuntimeGuardStatus::probe();
        let focus_handle = cx.focus_handle();

        let mut app = Self {
            dirs,
            config,
            paths,
            hidden_store,
            history_store,
            metadata_cache,
            upstream_live_ids: HashSet::new(),
            dead_upstream_count: 0,
            mods_config: None,
            local_index: LocalModIndex::default(),
            snapshot: DiffSnapshot::default(),
            guard_status,
            pending_filter: PendingFilter::All,
            selected_wids: HashSet::new(),
            last_anchor_idx: None,
            drag_paint: None,
            failed_items: HashMap::new(),
            hovered_preview: None,
            pinned_preview_key: None,
            loading_meta_wids: HashSet::new(),
            requested_thumb_wids: HashSet::new(),
            top_dropdown: TopDropdown::None,
            active_modal: ActiveModal::None,
            entire_search_input,
            entire_query: String::new(),
            entire_filtered_indices: Vec::new(),
            entire_hovered_preview: None,
            entire_pinned_key: None,
            history_selected: HashSet::new(),
            settings_collections_input,
            settings_mods_config_input,
            settings_workshop_input,
            settings_local_mods_input,
            settings_rimworld_input,
            settings_steam_so_input,
            settings_steam_bin_input,
            apply_state: ApplyButtonState::Idle,
            is_refreshing: false,
            banner_message: None,
            event_tx,
            event_rx,
            focus_handle,
            _subscriptions: subscriptions,
        };

        app.start_event_pump(cx);
        app.start_guard_poller(cx);
        app.trigger_refresh(cx);
        app
    }

    fn start_event_pump(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                let tick_ms = this
                    .read_with(cx, |app, _| match &app.apply_state {
                        ApplyButtonState::Done { .. } => 16u64, // ~60fps spark animation
                        ApplyButtonState::Running(_) => 50u64,
                        ApplyButtonState::Idle => 80u64,
                    })
                    .unwrap_or(100);

                cx.background_executor()
                    .timer(Duration::from_millis(tick_ms))
                    .await;

                let keep_going = this.update(cx, |app, cx| {
                    app.drain_worker_events(cx);
                    // Advance Done! celebration timer
                    if let ApplyButtonState::Done { started_at } = app.apply_state {
                        if started_at.elapsed() >= Duration::from_millis(1850) {
                            app.apply_state = ApplyButtonState::Idle;
                        }
                        cx.notify();
                    }
                });
                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_guard_poller(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(3))
                    .await;
                let status = cx
                    .background_executor()
                    .spawn(async move { RuntimeGuardStatus::probe() })
                    .await;
                let res = this.update(cx, |app, cx| {
                    if app.guard_status != status {
                        app.guard_status = status;
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn drain_worker_events(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        while let Ok(ev) = self.event_rx.try_recv() {
            changed = true;
            match ev {
                WorkerEvent::RefreshComplete(Ok(payload)) => {
                    self.is_refreshing = false;
                    self.upstream_live_ids = payload.upstream_live_ids;
                    self.dead_upstream_count = payload.dead_upstream_count;
                    self.mods_config = Some(payload.mods_config);
                    self.local_index = payload.local_index;
                    for (wid, meta) in payload.metadata {
                        self.metadata_cache.items.insert(wid, meta);
                    }
                    let _ = self.metadata_cache.save(&self.dirs);
                    self.rebuild_snapshot();

                    // Pre-fetch thumbnails for pending delta items so hover previews are instant
                    let delta_thumbs: Vec<(u64, String)> = self
                        .snapshot
                        .pending
                        .iter()
                        .filter_map(|p| {
                            if p.preview.preview_image_path.is_some() {
                                return None;
                            }
                            p.preview
                                .preview_url
                                .as_ref()
                                .map(|u| (p.workshop_id, u.clone()))
                        })
                        .collect();
                    for (wid, url) in delta_thumbs {
                        self.request_thumbnail_download(wid, url);
                    }
                }
                WorkerEvent::RefreshComplete(Err(err)) => {
                    self.is_refreshing = false;
                    self.banner_message = Some((format!("Refresh failed: {err}"), true));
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
                    self.apply_state = ApplyButtonState::Running(progress);
                }
                WorkerEvent::SyncFinished {
                    is_rollback,
                    result,
                } => {
                    self.history_store = HistoryStore::load(&self.dirs).unwrap_or_default();
                    match result {
                        Ok(outcome) => {
                            if let Some(bak) = &outcome.backup_path {
                                tracing::info!("ModsConfig.xml backup saved at {bak}");
                            }
                            self.failed_items = outcome.failed.clone();
                            if outcome.failed.is_empty() {
                                self.selected_wids.clear();
                                self.apply_state = ApplyButtonState::Done {
                                    started_at: Instant::now(),
                                };
                                let verb = if is_rollback {
                                    "Rolled back"
                                } else {
                                    "Applied"
                                };
                                self.banner_message = Some((
                                    format!(
                                        "{verb} {} mod change(s) cleanly.",
                                        outcome.succeeded.len()
                                    ),
                                    false,
                                ));
                            } else {
                                self.apply_state = ApplyButtonState::Idle;
                                // Keep only failed items checked so user can retry immediately
                                self.selected_wids = outcome.failed.keys().copied().collect();
                                self.banner_message = Some((
                                    format!(
                                        "Committed {} succeeded mod(s), but {} failed (still selected for retry).",
                                        outcome.succeeded.len(),
                                        outcome.failed.len()
                                    ),
                                    true,
                                ));
                            }
                            self.trigger_refresh(cx);
                        }
                        Err(err) => {
                            self.apply_state = ApplyButtonState::Idle;
                            self.banner_message = Some((format!("Sync aborted: {err}"), true));
                        }
                    }
                }
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn trigger_refresh(&mut self, cx: &mut Context<Self>) {
        if self.is_refreshing {
            return;
        }
        self.is_refreshing = true;
        self.banner_message = None;
        let tx = self.event_tx.clone();
        let paths = self.paths.clone();
        let collection_ids = self.config.collection_ids.clone();
        let existing_cache = self.metadata_cache.items.clone();

        thread::spawn(move || {
            let res = (|| -> anyhow::Result<RefreshPayload> {
                let mods_config = ModsConfig::load(&paths.mods_config_path)?;
                let local_index = LocalModIndex::scan(&paths);
                let client = SteamWebClient::new()?;

                let raw_upstream = client.fetch_collections_recursive(&collection_ids)?;
                // Fetch details for upstream mods that aren't cached OR aren't on disk yet
                // (we always validate upstream items so dead result != 1 entries are filtered out!)
                let (live_map, dead_set) = client.fetch_file_details(&raw_upstream)?;
                let upstream_live_ids: HashSet<u64> = live_map.keys().copied().collect();

                // Also fetch metadata for active Workshop mods NOT in upstream (potential Removals) if missing from cache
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

                let mut merged_meta = live_map;
                if !extra_removal_ids.is_empty()
                    && let Ok((extra_live, _)) = client.fetch_file_details(&extra_removal_ids)
                {
                    merged_meta.extend(extra_live);
                }

                Ok(RefreshPayload {
                    upstream_live_ids,
                    dead_upstream_count: dead_set.len(),
                    mods_config,
                    local_index,
                    metadata: merged_meta,
                })
            })();

            let _ = tx.send(WorkerEvent::RefreshComplete(
                res.map_err(|e| format!("{e:#}")),
            ));
        });
        cx.notify();
    }

    fn rebuild_snapshot(&mut self) {
        let Some(mods_cfg) = &self.mods_config else {
            return;
        };
        self.snapshot = compute_snapshot(
            &self.upstream_live_ids,
            self.dead_upstream_count,
            mods_cfg,
            &self.local_index,
            &self.hidden_store,
            &self.metadata_cache.items,
            &self.dirs.thumbnails_dir,
        );

        // Keep only still-pending selections
        let pending_ids: HashSet<u64> = self
            .snapshot
            .pending
            .iter()
            .map(|c| c.workshop_id)
            .collect();
        self.selected_wids.retain(|id| pending_ids.contains(id));

        // Refresh hovered/pinned preview data in place if present
        if let Some(cur) = self.hovered_preview.as_ref().map(|p| p.key.clone()) {
            self.hovered_preview = self.find_preview_by_key(&cur);
        }
        if self.hovered_preview.is_none() {
            self.hovered_preview = self.snapshot.pending.first().map(|p| p.preview.clone());
        }
        if let Some(cur) = self.entire_hovered_preview.as_ref().map(|p| p.key.clone()) {
            self.entire_hovered_preview = self.find_preview_by_key(&cur);
        }
        self.recompute_entire_filter();
    }

    fn find_preview_by_key(&self, key: &str) -> Option<ModPreviewData> {
        if let Some(p) = self.snapshot.pending.iter().find(|p| p.preview.key == key) {
            return Some(p.preview.clone());
        }
        if let Some(a) = self.snapshot.active.iter().find(|a| a.preview.key == key) {
            return Some(a.preview.clone());
        }
        if let Some(d) = self.snapshot.disabled.iter().find(|d| d.preview.key == key) {
            return Some(d.preview.clone());
        }
        if let Some(h) = self.snapshot.hidden.iter().find(|h| h.preview.key == key) {
            return Some(h.preview.clone());
        }
        None
    }

    fn recompute_entire_filter(&mut self) {
        self.entire_filtered_indices =
            fuzzy_filter_active_mods(&self.snapshot.active, &self.entire_query);
        if self.entire_hovered_preview.is_none()
            && let Some(&first_idx) = self.entire_filtered_indices.first()
            && let Some(item) = self.snapshot.active.get(first_idx)
        {
            self.entire_hovered_preview = Some(item.preview.clone());
        }
    }

    fn request_lazy_metadata_for_preview(&mut self, preview: &ModPreviewData) {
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

    fn visible_pending_indices(&self) -> Vec<usize> {
        self.snapshot
            .pending
            .iter()
            .enumerate()
            .filter(|(_, item)| match self.pending_filter {
                PendingFilter::All => true,
                PendingFilter::Additions => item.kind == ChangeKind::Add,
                PendingFilter::Removals => item.kind == ChangeKind::Remove,
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn toggle_select_all_visible(&mut self, cx: &mut Context<Self>) {
        let vis = self.visible_pending_indices();
        let all_selected = !vis.is_empty()
            && vis
                .iter()
                .all(|&idx| self.selected_wids.contains(&self.snapshot.pending[idx].workshop_id));
        if all_selected {
            for idx in vis {
                self.selected_wids
                    .remove(&self.snapshot.pending[idx].workshop_id);
            }
        } else {
            for idx in vis {
                self.selected_wids
                    .insert(self.snapshot.pending[idx].workshop_id);
            }
        }
        cx.notify();
    }

    fn handle_checkbox_mouse_down(
        &mut self,
        vis_pos: usize,
        wid: u64,
        shift_held: bool,
        cx: &mut Context<Self>,
    ) {
        let target_checked = !self.selected_wids.contains(&wid);
        if shift_held && let Some(anchor) = self.last_anchor_idx {
            let vis = self.visible_pending_indices();
            let lo = anchor.min(vis_pos);
            let hi = anchor.max(vis_pos).min(vis.len().saturating_sub(1));
            for pos in lo..=hi {
                let item_wid = self.snapshot.pending[vis[pos]].workshop_id;
                if target_checked {
                    self.selected_wids.insert(item_wid);
                } else {
                    self.selected_wids.remove(&item_wid);
                }
            }
        } else {
            if target_checked {
                self.selected_wids.insert(wid);
            } else {
                self.selected_wids.remove(&wid);
            }
            self.drag_paint = Some(target_checked);
        }
        self.last_anchor_idx = Some(vis_pos);
        cx.notify();
    }

    fn handle_checkbox_drag_over(&mut self, wid: u64, cx: &mut Context<Self>) {
        let Some(target_checked) = self.drag_paint else {
            return;
        };
        let changed = if target_checked {
            self.selected_wids.insert(wid)
        } else {
            self.selected_wids.remove(&wid)
        };
        if changed {
            cx.notify();
        }
    }

    fn hide_pending_mod(&mut self, wid: u64, title: String, kind: ChangeKind, cx: &mut Context<Self>) {
        self.hidden_store.hide(wid, title, kind);
        let _ = self.hidden_store.save(&self.dirs);
        self.selected_wids.remove(&wid);
        self.rebuild_snapshot();
        cx.notify();
    }

    fn unhide_mod(&mut self, wid: u64, cx: &mut Context<Self>) {
        self.hidden_store.unhide(wid);
        let _ = self.hidden_store.save(&self.dirs);
        self.rebuild_snapshot();
        cx.notify();
    }

    fn disable_active_mod(&mut self, package_id: &str, cx: &mut Context<Self>) {
        match disable_mod_in_config(&self.paths, package_id) {
            Ok(()) => {
                if let Ok(cfg) = ModsConfig::load(&self.paths.mods_config_path) {
                    self.mods_config = Some(cfg);
                    self.rebuild_snapshot();
                }
                self.banner_message = Some((format!("Disabled {package_id} (kept on disk)."), false));
            }
            Err(e) => {
                self.banner_message = Some((format!("Could not disable mod: {e}"), true));
            }
        }
        cx.notify();
    }

    fn reenable_disabled_mod(&mut self, package_id: &str, cx: &mut Context<Self>) {
        let Some(info) = self.local_index.by_package_id.get(package_id).cloned() else {
            self.banner_message = Some((format!("Mod files for {package_id} not found on disk."), true));
            cx.notify();
            return;
        };
        match reenable_mod_in_config(&self.paths, &info.order_hints()) {
            Ok(()) => {
                if let Ok(cfg) = ModsConfig::load(&self.paths.mods_config_path) {
                    self.mods_config = Some(cfg);
                    self.rebuild_snapshot();
                }
                self.banner_message = Some((format!("Re-enabled {} into ModsConfig.xml.", info.name), false));
            }
            Err(e) => {
                self.banner_message = Some((format!("Could not re-enable mod: {e}"), true));
            }
        }
        cx.notify();
    }

    fn start_apply_selected(&mut self, cx: &mut Context<Self>) {
        if matches!(self.apply_state, ApplyButtonState::Running(_)) {
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_sync() {
            self.banner_message = Some((reason, true));
            cx.notify();
            return;
        }

        let items: Vec<SyncActionItem> = self
            .snapshot
            .pending
            .iter()
            .filter(|c| self.selected_wids.contains(&c.workshop_id))
            .map(|c| SyncActionItem {
                workshop_id: c.workshop_id,
                title: c.title.clone(),
                action: c.kind,
                source_block_id: None,
            })
            .collect();

        if items.is_empty() {
            return;
        }

        self.launch_sync_worker(items, false, cx);
    }

    fn start_rollback_selected(&mut self, cx: &mut Context<Self>) {
        if matches!(self.apply_state, ApplyButtonState::Running(_)) {
            return;
        }
        if let Some(reason) = self.guard_status.block_reason_for_sync() {
            self.banner_message = Some((reason, true));
            cx.notify();
            return;
        }
        let items = build_rollback_plan(&self.history_store, &self.history_selected);
        if items.is_empty() {
            return;
        }
        self.history_selected.clear();
        self.active_modal = ActiveModal::None;
        self.launch_sync_worker(items, true, cx);
    }

    fn launch_sync_worker(
        &mut self,
        items: Vec<SyncActionItem>,
        is_rollback: bool,
        cx: &mut Context<Self>,
    ) {
        self.failed_items.clear();
        self.banner_message = None;
        self.apply_state = ApplyButtonState::Running(SyncProgress {
            fraction: 0.02,
            label: "Starting Steam sync…".into(),
        });

        let paths = self.paths.clone();
        let dirs = self.dirs.clone();
        let tx = self.event_tx.clone();

        thread::spawn(move || {
            let tx_prog = tx.clone();
            let res = execute_sync(&paths, &dirs, &items, is_rollback, move |prog| {
                let _ = tx_prog.send(WorkerEvent::SyncProgress(prog));
            });
            let _ = tx.send(WorkerEvent::SyncFinished {
                is_rollback,
                result: res.map_err(|e| format!("{e:#}")),
            });
        });
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let raw_cols = self.settings_collections_input.read(cx).value().to_string();
        let parsed_cols: Vec<u64> = raw_cols
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter_map(|tok| tok.trim().parse::<u64>().ok())
            .collect();

        if parsed_cols.is_empty() {
            self.banner_message = Some(("Enter at least one numeric Steam Workshop Collection ID.".into(), true));
            cx.notify();
            return;
        }

        let opt_path = |input: &Entity<InputState>, cx: &Context<Self>| -> Option<PathBuf> {
            let s = input.read(cx).value().trim().to_string();
            if s.is_empty() { None } else { Some(PathBuf::from(s)) }
        };
        let opt_str = |input: &Entity<InputState>, cx: &Context<Self>| -> Option<String> {
            let s = input.read(cx).value().trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        };

        self.config = Config {
            collection_ids: parsed_cols,
            mods_config_path: opt_path(&self.settings_mods_config_input, cx),
            workshop_content_dir: opt_path(&self.settings_workshop_input, cx),
            local_mods_dir: opt_path(&self.settings_local_mods_input, cx),
            rimworld_dir: opt_path(&self.settings_rimworld_input, cx),
            steam_api_so_path: opt_path(&self.settings_steam_so_input, cx),
            steam_bin: opt_str(&self.settings_steam_bin_input, cx),
        };
        self.paths = self.config.resolve_paths();
        if let Err(e) = self.config.save(&self.dirs) {
            self.banner_message = Some((format!("Failed saving settings: {e}"), true));
        } else {
            self.active_modal = ActiveModal::None;
            self.trigger_refresh(cx);
        }
        cx.notify();
    }

    fn reset_settings_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let def = Config::default();
        self.settings_collections_input.update(cx, |s, cx| {
            s.set_value(format_collection_ids(&def.collection_ids), window, cx);
        });
        for inp in [
            &self.settings_mods_config_input,
            &self.settings_workshop_input,
            &self.settings_local_mods_input,
            &self.settings_rimworld_input,
            &self.settings_steam_so_input,
            &self.settings_steam_bin_input,
        ] {
            inp.update(cx, |s, cx| s.set_value("", window, cx));
        }
        cx.notify();
    }

    // ─────────────────────────── RENDERERS ───────────────────────────

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let hidden_count = self.snapshot.hidden.len();
        let disabled_count = self.snapshot.disabled.len();
        let hidden_open = self.top_dropdown == TopDropdown::Hidden;
        let disabled_open = self.top_dropdown == TopDropdown::Disabled;

        let guard_pill = if self.guard_status.rimworld_running {
            Some(("RimWorld running · Locked", p.warning, p.warning_bg, p.warning_border))
        } else if self.guard_status.rimsort_running {
            Some(("RimSort running · Locked", p.warning, p.warning_bg, p.warning_border))
        } else if !self.guard_status.steam_running {
            Some(("Steam offline · Read-only", p.remove, p.remove_bg, p.remove_border))
        } else {
            None
        };

        let mut right_group = h_flex().items_center().gap_2();

        // Subtle Hidden dropdown pill
        right_group = right_group.child(
            div()
                .id("top-hidden-pill")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(if hidden_open { p.accent_soft } else { p.surface_elevated })
                .border_1()
                .border_color(if hidden_open { p.accent_border } else { p.border_subtle })
                .hover(|s| s.bg(p.surface_hover))
                .text_xs()
                .text_color(if hidden_open { p.accent_hover } else { p.text_muted })
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.top_dropdown = if this.top_dropdown == TopDropdown::Hidden {
                        TopDropdown::None
                    } else {
                        TopDropdown::Hidden
                    };
                    cx.notify();
                }))
                .child(format!("Hidden ({hidden_count}) ▾")),
        );

        // Subtle Disabled dropdown pill
        right_group = right_group.child(
            div()
                .id("top-disabled-pill")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(if disabled_open { p.accent_soft } else { p.surface_elevated })
                .border_1()
                .border_color(if disabled_open { p.accent_border } else { p.border_subtle })
                .hover(|s| s.bg(p.surface_hover))
                .text_xs()
                .text_color(if disabled_open { p.accent_hover } else { p.text_muted })
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.top_dropdown = if this.top_dropdown == TopDropdown::Disabled {
                        TopDropdown::None
                    } else {
                        TopDropdown::Disabled
                    };
                    cx.notify();
                }))
                .child(format!("Disabled ({disabled_count}) ▾")),
        );

        if let Some((text, fg, bg, border)) = guard_pill {
            right_group = right_group.child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child(text),
            );
        }

        // Refresh button
        right_group = right_group.child(
            div()
                .id("top-refresh-btn")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(p.surface_elevated)
                .border_1()
                .border_color(p.border_subtle)
                .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                .text_xs()
                .text_color(if self.is_refreshing { p.accent_hover } else { p.text_muted })
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.top_dropdown = TopDropdown::None;
                    this.trigger_refresh(cx);
                }))
                .child(if self.is_refreshing { "Syncing…" } else { "↻ Refresh" }),
        );

        // Settings button
        right_group = right_group.child(
            div()
                .id("top-settings-btn")
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(p.surface_elevated)
                .border_1()
                .border_color(p.border_subtle)
                .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                .text_xs()
                .text_color(p.text_muted)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.top_dropdown = TopDropdown::None;
                    this.active_modal = ActiveModal::Settings;
                    cx.notify();
                }))
                .child("⚙ Settings"),
        );

        h_flex()
            .h(px(50.))
            .px_4()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border_subtle)
            .items_center()
            .justify_between()
            .child(
                // Left: App Logo + Title
                h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        svg()
                            .path("app/logo.svg")
                            .size(px(26.))
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(APP_NAME),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(p.accent_soft)
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.accent_hover)
                            .child(format!("v{APP_VERSION}")),
                    ),
            )
            .child(right_group)
    }

    fn render_top_dropdown_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = palette();
        match self.top_dropdown {
            TopDropdown::None => None,
            TopDropdown::Hidden => {
                let mut rows = v_flex()
                    .id("hidden-dropdown-scroll")
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p_1p5()
                    .gap_1();

                if self.snapshot.hidden.is_empty() {
                    rows = rows.child(
                        div()
                            .p_4()
                            .text_xs()
                            .text_color(p.text_muted)
                            .text_center()
                            .child("No hidden mods. Use Hide on any pending item to exclude it from Select All."),
                    );
                } else {
                    for (idx, item) in self.snapshot.hidden.iter().enumerate() {
                        let wid = item.workshop_id;
                        let preview = item.preview.clone();
                        let (sym, fg, bg) = match item.kind {
                            ChangeKind::Add => ("+", p.add, p.add_bg),
                            ChangeKind::Remove => ("−", p.remove, p.remove_bg),
                        };
                        rows = rows.child(
                            h_flex()
                                .id(("hidden-row", idx))
                                .px_2()
                                .py_1p5()
                                .rounded_md()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .hover(|s| s.bg(p.surface_hover))
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered && this.pinned_preview_key.is_none() {
                                        this.hovered_preview = Some(preview.clone());
                                        this.request_lazy_metadata_for_preview(&preview);
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .w(px(18.))
                                                .h(px(18.))
                                                .rounded_sm()
                                                .bg(bg)
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(fg)
                                                .child(sym),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_xs()
                                                .text_color(if item.still_in_delta {
                                                    p.text
                                                } else {
                                                    p.text_subtle
                                                })
                                                .child(item.title.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .id(("unhide-btn", idx))
                                        .cursor_pointer()
                                        .px_2()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(p.accent_soft)
                                        .border_1()
                                        .border_color(p.accent_border)
                                        .hover(|s| s.bg(p.accent).text_color(p.accent_fg))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.accent_hover)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.unhide_mod(wid, cx);
                                            }),
                                        )
                                        .child("Unhide"),
                                ),
                        );
                    }
                }

                Some(
                    div()
                        .id("hidden-dropdown-panel")
                        .absolute()
                        .top(px(54.))
                        .right(px(180.))
                        .w(px(400.))
                        .rounded_lg()
                        .bg(p.surface_elevated)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(p.border_subtle)
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .child(format!("Hidden Mods ({})", self.snapshot.hidden.len())),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_subtle)
                                        .child("Excluded from Select All"),
                                ),
                        )
                        .child(rows)
                        .into_any_element(),
                )
            }
            TopDropdown::Disabled => {
                let can_edit = self.guard_status.can_edit_mods_config()
                    && !matches!(self.apply_state, ApplyButtonState::Running(_));

                let mut rows = v_flex()
                    .id("disabled-dropdown-scroll")
                    .max_h(px(340.))
                    .overflow_y_scroll()
                    .p_1p5()
                    .gap_1();

                if self.snapshot.disabled.is_empty() {
                    rows = rows.child(
                        div()
                            .p_4()
                            .text_xs()
                            .text_color(p.text_muted)
                            .text_center()
                            .child("No disabled mods on disk."),
                    );
                } else {
                    for (idx, item) in self.snapshot.disabled.iter().enumerate() {
                        let pkg = item.package_id.clone();
                        let wid = item.workshop_id;
                        let preview = item.preview.clone();
                        let src_label = match item.source {
                            ModSource::Workshop => "Workshop",
                            ModSource::Local => "Local",
                            ModSource::Dlc => "DLC",
                        };
                        let mut actions = h_flex().items_center().gap_1p5();
                        if let Some(w) = wid {
                            let url = workshop_url(w);
                            actions = actions.child(
                                div()
                                    .id(("disabled-ws-btn", idx))
                                    .cursor_pointer()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(p.surface)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .hover(|s| s.bg(p.surface_hover))
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = open_external_url(&url);
                                    })
                                    .child("↗"),
                            );
                        }
                        actions = actions.child(
                            div()
                                .id(("reenable-btn", idx))
                                .cursor_pointer()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(if can_edit { p.accent_soft } else { p.surface })
                                .border_1()
                                .border_color(if can_edit {
                                    p.accent_border
                                } else {
                                    p.border_subtle
                                })
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if can_edit {
                                    p.accent_hover
                                } else {
                                    p.text_subtle
                                })
                                .when(can_edit, |d| {
                                    d.hover(|s| s.bg(p.accent).text_color(p.accent_fg))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.reenable_disabled_mod(&pkg, cx);
                                            }),
                                        )
                                })
                                .child("Re-enable"),
                        );

                        rows = rows.child(
                            h_flex()
                                .id(("disabled-row", idx))
                                .px_2()
                                .py_1p5()
                                .rounded_md()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .hover(|s| s.bg(p.surface_hover))
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered && this.pinned_preview_key.is_none() {
                                        this.hovered_preview = Some(preview.clone());
                                        this.request_lazy_metadata_for_preview(&preview);
                                        cx.notify();
                                    }
                                }))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text)
                                                .child(item.title.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(p.text_subtle)
                                                .child(if item.in_upstream_pack {
                                                    format!("{src_label} · Pack · {}", item.package_id)
                                                } else {
                                                    format!("{src_label} · {}", item.package_id)
                                                }),
                                        ),
                                )
                                .child(actions),
                        );
                    }
                }

                Some(
                    div()
                        .id("disabled-dropdown-panel")
                        .absolute()
                        .top(px(54.))
                        .right(px(120.))
                        .w(px(440.))
                        .rounded_lg()
                        .bg(p.surface_elevated)
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .px_3()
                                .py_2()
                                .border_b_1()
                                .border_color(p.border_subtle)
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .child(format!(
                                            "Disabled on Disk ({})",
                                            self.snapshot.disabled.len()
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_subtle)
                                        .child("Installed but inactive"),
                                ),
                        )
                        .child(rows)
                        .into_any_element(),
                )
            }
        }
    }

    fn render_main_list_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let visible_indices = self.visible_pending_indices();
        let total_pending = self.snapshot.pending.len();
        let add_count = self.snapshot.pending_additions_count();
        let rem_count = self.snapshot.pending_removals_count();
        let selected_count = self.selected_wids.len();
        let all_visible_selected = !visible_indices.is_empty()
            && visible_indices
                .iter()
                .all(|&idx| self.selected_wids.contains(&self.snapshot.pending[idx].workshop_id));

        let filter_chip = |id: &'static str, label: String, filter: PendingFilter| {
            let active = self.pending_filter == filter;
            div()
                .id(id)
                .cursor_pointer()
                .px_2p5()
                .py_1()
                .rounded_md()
                .bg(if active { p.accent_soft } else { p.surface })
                .border_1()
                .border_color(if active {
                    p.accent_border
                } else {
                    p.border_subtle
                })
                .hover(|s| s.bg(p.surface_hover))
                .text_xs()
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(if active { p.accent_hover } else { p.text_muted })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.pending_filter = filter;
                        this.last_anchor_idx = None;
                        cx.notify();
                    }),
                )
                .child(label)
        };

        // List toolbar
        let toolbar = h_flex()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(p.border_subtle)
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(filter_chip(
                        "filter-all",
                        format!("All ({total_pending})"),
                        PendingFilter::All,
                    ))
                    .child(filter_chip(
                        "filter-add",
                        format!("+ Additions ({add_count})"),
                        PendingFilter::Additions,
                    ))
                    .child(filter_chip(
                        "filter-rem",
                        format!("− Removals ({rem_count})"),
                        PendingFilter::Removals,
                    )),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("{selected_count} selected · drag or Shift+click")),
                    )
                    .child(
                        div()
                            .id("select-all-btn")
                            .cursor_pointer()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(p.surface_elevated)
                            .border_1()
                            .border_color(p.border)
                            .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.toggle_select_all_visible(cx);
                                }),
                            )
                            .child(if all_visible_selected {
                                "Clear All"
                            } else {
                                "Select All"
                            }),
                    ),
            );

        // Optional status/error banner
        let banner = self.banner_message.as_ref().map(|(msg, is_err)| {
            let (fg, bg, border) = if *is_err {
                (p.remove, p.remove_bg, p.remove_border)
            } else {
                (p.add, p.add_bg, p.add_border)
            };
            h_flex()
                .mx_4()
                .mt_2p5()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(bg)
                .border_1()
                .border_color(border)
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(msg.clone()),
                )
                .child(
                    div()
                        .id("dismiss-banner")
                        .cursor_pointer()
                        .text_xs()
                        .text_color(fg)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.banner_message = None;
                                cx.notify();
                            }),
                        )
                        .child("✕"),
                )
        });

        let list_body: AnyElement = if self.is_refreshing && self.mods_config.is_none() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.accent_hover)
                        .child("Scanning local RimWorld mods & Progression collections…"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Fetching Steam Workshop metadata in batches"),
                )
                .into_any_element()
        } else if visible_indices.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    div()
                        .w(px(44.))
                        .h(px(44.))
                        .rounded_full()
                        .bg(p.add_bg)
                        .border_1()
                        .border_color(p.add_border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_lg()
                        .text_color(p.add)
                        .child("✓"),
                )
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(if total_pending == 0 {
                            "Progression pack is up to date"
                        } else {
                            "No changes match this filter"
                        }),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!(
                            "{} active mods · {} upstream pack mods ({} dead skipped)",
                            self.snapshot.active.len(),
                            self.snapshot.upstream_live_ids.len(),
                            self.snapshot.dead_upstream_count
                        )),
                )
                .into_any_element()
        } else {
            let vis_clone = visible_indices.clone();
            let count = vis_clone.len();
            uniform_list(
                "pending-mods-list",
                count,
                cx.processor(move |this, range: Range<usize>, _window, cx| {
                    let p = palette();
                    range
                        .map(|vis_pos| {
                            let snap_idx = vis_clone[vis_pos];
                            let item = &this.snapshot.pending[snap_idx];
                            let wid = item.workshop_id;
                            let title = item.title.clone();
                            let kind = item.kind;
                            let preview = item.preview.clone();
                            let checked = this.selected_wids.contains(&wid);
                            let is_pinned =
                                this.pinned_preview_key.as_deref() == Some(preview.key.as_str());
                            let is_hovered_active = this
                                .hovered_preview
                                .as_ref()
                                .is_some_and(|h| h.key == preview.key);
                            let err_msg = this.failed_items.get(&wid).cloned();

                            let (sym, badge_fg, badge_bg, badge_border) = match kind {
                                ChangeKind::Add => ("+", p.add, p.add_bg, p.add_border),
                                ChangeKind::Remove => ("−", p.remove, p.remove_bg, p.remove_border),
                            };

                            let subtitle = match (&item.package_id, &err_msg) {
                                (_, Some(err)) => format!("Failed: {err}"),
                                (Some(pkg), None) => format!("{pkg} · ID {wid}"),
                                (None, None) => format!("Steam Workshop #{wid}"),
                            };

                            let mut title_row = h_flex().items_center().gap_2().child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text)
                                    .child(title.clone()),
                            );
                            if !item.warnings.is_empty() {
                                title_row = title_row.child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(p.warning_bg)
                                        .border_1()
                                        .border_color(p.warning_border)
                                        .text_xs()
                                        .text_color(p.warning)
                                        .child("⚠ Dep"),
                                );
                            }
                            if is_pinned {
                                title_row = title_row.child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(p.accent_soft)
                                        .text_xs()
                                        .text_color(p.accent_hover)
                                        .child("Pinned"),
                                );
                            }

                            let preview_for_hover = preview.clone();
                            let preview_for_click = preview.clone();
                            let title_for_hide = title.clone();

                            h_flex()
                                .id(("pending-row", wid as usize))
                                .h(px(54.))
                                .px_4()
                                .border_b_1()
                                .border_color(p.border_subtle)
                                .bg(if is_pinned {
                                    p.accent_soft
                                } else if checked {
                                    hsla(292.0 / 360.0, 0.45, 0.50, 0.08)
                                } else if is_hovered_active {
                                    p.surface_hover
                                } else {
                                    p.canvas
                                })
                                .hover(|s| s.bg(p.surface_hover))
                                .items_center()
                                .gap_3()
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if *hovered && this.pinned_preview_key.is_none() {
                                        this.hovered_preview = Some(preview_for_hover.clone());
                                        this.request_lazy_metadata_for_preview(&preview_for_hover);
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        if this.pinned_preview_key.as_deref()
                                            == Some(preview_for_click.key.as_str())
                                        {
                                            this.pinned_preview_key = None;
                                        } else {
                                            this.pinned_preview_key =
                                                Some(preview_for_click.key.clone());
                                            this.hovered_preview = Some(preview_for_click.clone());
                                            this.request_lazy_metadata_for_preview(
                                                &preview_for_click,
                                            );
                                        }
                                        cx.notify();
                                    }),
                                )
                                // Change symbol (+ / -)
                                .child(
                                    div()
                                        .w(px(24.))
                                        .h(px(24.))
                                        .rounded_md()
                                        .bg(badge_bg)
                                        .border_1()
                                        .border_color(badge_border)
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_sm()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(badge_fg)
                                        .child(sym),
                                )
                                // Title + subtitle
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(title_row)
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .text_color(if err_msg.is_some() {
                                                    p.remove
                                                } else {
                                                    p.text_subtle
                                                })
                                                .child(subtitle),
                                        ),
                                )
                                // Hide button
                                .child(
                                    div()
                                        .id(("hide-row-btn", wid as usize))
                                        .cursor_pointer()
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(p.surface_elevated)
                                        .border_1()
                                        .border_color(p.border_subtle)
                                        .hover(|s| {
                                            s.bg(p.surface_hover).border_color(p.accent_border)
                                        })
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.hide_pending_mod(
                                                    wid,
                                                    title_for_hide.clone(),
                                                    kind,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .child("Hide"),
                                )
                                // Right-side checkbox column (click, Shift+click, drag-paint)
                                .child(
                                    div()
                                        .id(("check-col", wid as usize))
                                        .w(px(40.))
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.handle_checkbox_mouse_down(
                                                    vis_pos,
                                                    wid,
                                                    ev.modifiers.shift,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .on_mouse_move(cx.listener(
                                            move |this, ev: &MouseMoveEvent, _, cx| {
                                                if ev.pressed_button == Some(MouseButton::Left) {
                                                    this.handle_checkbox_drag_over(wid, cx);
                                                }
                                            },
                                        ))
                                        .child(
                                            div()
                                                .w(px(20.))
                                                .h(px(20.))
                                                .rounded_sm()
                                                .border_1()
                                                .border_color(if checked {
                                                    p.accent
                                                } else {
                                                    p.border
                                                })
                                                .bg(if checked {
                                                    p.accent
                                                } else {
                                                    p.surface_elevated
                                                })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_xs()
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.accent_fg)
                                                .child(if checked { "✓" } else { "" }),
                                        ),
                                )
                        })
                        .collect()
                }),
            )
            .flex_1()
            .size_full()
            .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(p.canvas)
            .child(toolbar)
            .children(banner)
            .child(list_body)
    }

    fn render_bottom_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let selected_count = self.selected_wids.len();
        let active_count = self.snapshot.active.len();
        let history_count = self.history_store.blocks.len();
        let is_running = matches!(self.apply_state, ApplyButtonState::Running(_));
        let can_apply = selected_count > 0 && self.guard_status.can_sync_steam() && !is_running;

        // Hero Apply button (Idle -> live Progress Fill -> Done! + corporate sparks -> Idle)
        let apply_btn: AnyElement = match &self.apply_state {
            ApplyButtonState::Idle => div()
                .id("apply-btn-idle")
                .h(px(36.))
                .min_w(px(148.))
                .px_4()
                .rounded_md()
                .bg(if can_apply {
                    p.accent
                } else {
                    p.surface_elevated
                })
                .border_1()
                .border_color(if can_apply {
                    p.accent_hover
                } else {
                    p.border_subtle
                })
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if can_apply {
                    p.accent_fg
                } else {
                    p.text_subtle
                })
                .when(can_apply, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(p.accent_hover))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.start_apply_selected(cx);
                            }),
                        )
                })
                .child(if selected_count == 0 {
                    "Apply".to_string()
                } else {
                    format!("Apply ({selected_count})")
                })
                .into_any_element(),

            ApplyButtonState::Running(prog) => {
                let frac = prog.fraction.clamp(0.03, 1.0);
                div()
                    .id("apply-btn-progress")
                    .relative()
                    .h(px(36.))
                    .min_w(px(240.))
                    .max_w(px(360.))
                    .rounded_md()
                    .overflow_hidden()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.accent_border)
                    .child(
                        // Progress fill bar
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(relative(frac))
                            .bg(p.accent),
                    )
                    .child(
                        div()
                            .relative()
                            .size_full()
                            .px_3()
                            .flex()
                            .items_center()
                            .justify_center()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(prog.label.clone()),
                    )
                    .into_any_element()
            }

            ApplyButtonState::Done { started_at } => {
                let t = (started_at.elapsed().as_secs_f32() / 1.85).clamp(0.0, 1.0);
                div()
                    .id("apply-btn-done")
                    .relative()
                    .h(px(36.))
                    .min_w(px(148.))
                    .px_4()
                    .rounded_md()
                    .bg(p.accent)
                    .border_1()
                    .border_color(p.accent_hover)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(render_corporate_sparks(t))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.accent_fg)
                            .child("Done! ✓"),
                    )
                    .into_any_element()
            }
        };

        // Bottom-left group: Entire List, Apply, Recent Additions/Removals
        let left_group = h_flex()
            .items_center()
            .gap_2p5()
            .child(
                div()
                    .id("bottom-entire-list-btn")
                    .cursor_pointer()
                    .h(px(36.))
                    .px_3()
                    .rounded_md()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border)
                    .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.top_dropdown = TopDropdown::None;
                            this.active_modal = ActiveModal::EntireList;
                            this.recompute_entire_filter();
                            this.entire_search_input
                                .update(cx, |state, cx| state.focus(window, cx));
                            cx.notify();
                        }),
                    )
                    .child("Entire List")
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(p.surface)
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("{active_count}")),
                    ),
            )
            .child(apply_btn)
            .child(
                div()
                    .id("bottom-history-btn")
                    .cursor_pointer()
                    .h(px(36.))
                    .px_3()
                    .rounded_md()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border)
                    .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.top_dropdown = TopDropdown::None;
                            this.active_modal = ActiveModal::History;
                            cx.notify();
                        }),
                    )
                    .child("Recent Additions/Removals")
                    .when(history_count > 0, |d| {
                        d.child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(p.surface)
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(format!("{history_count}")),
                        )
                    }),
            );

        // Bottom-right: Launch RimWorld button
        let can_launch = !is_running && !self.guard_status.rimworld_running;
        let launch_btn = div()
            .id("bottom-launch-rimworld-btn")
            .h(px(36.))
            .px_3p5()
            .rounded_md()
            .bg(if can_launch {
                p.surface_elevated
            } else {
                p.surface
            })
            .border_1()
            .border_color(if can_launch {
                p.accent_border
            } else {
                p.border_subtle
            })
            .flex()
            .items_center()
            .gap_1p5()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if can_launch {
                p.accent_hover
            } else {
                p.text_subtle
            })
            .when(can_launch, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(p.accent_soft).border_color(p.accent))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            match launch_rimworld(&this.paths.steam_bin) {
                                Ok(()) => {
                                    this.banner_message =
                                        Some(("Launching RimWorld via Steam…".into(), false));
                                }
                                Err(e) => {
                                    this.banner_message =
                                        Some((format!("Failed launching RimWorld: {e}"), true));
                                }
                            }
                            cx.notify();
                        }),
                    )
            })
            .child(if self.guard_status.rimworld_running {
                "RimWorld Running"
            } else {
                "▶ Launch RimWorld"
            });

        h_flex()
            .h(px(58.))
            .px_4()
            .bg(p.surface)
            .border_t_1()
            .border_color(p.border_subtle)
            .items_center()
            .justify_between()
            .child(left_group)
            .child(launch_btn)
    }

    fn render_active_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.active_modal {
            ActiveModal::None => None,
            ActiveModal::EntireList => Some(self.render_entire_list_modal(cx)),
            ActiveModal::History => Some(self.render_history_modal(cx)),
            ActiveModal::Settings => Some(self.render_settings_modal(cx)),
        }
    }

    fn render_entire_list_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let filtered = self.entire_filtered_indices.clone();
        let total_active = self.snapshot.active.len();
        let shown = filtered.len();
        let can_edit = self.guard_status.can_edit_mods_config()
            && !matches!(self.apply_state, ApplyButtonState::Running(_));

        let active_preview = self.entire_hovered_preview.as_ref();
        let is_loading_meta = active_preview
            .and_then(|pr| pr.workshop_id)
            .is_some_and(|w| self.loading_meta_wids.contains(&w));
        let pinned = self.entire_pinned_key.is_some();

        let unpin_cb: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>> = if pinned {
            let view = cx.entity().downgrade();
            Some(Box::new(move |_, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.entire_pinned_key = None;
                    cx.notify();
                });
            }))
        } else {
            None
        };

        let list_elem = uniform_list(
            "entire-active-mods-list",
            shown,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let p = palette();
                range
                    .map(|pos| {
                        let idx = filtered[pos];
                        let item = &this.snapshot.active[idx];
                        let pkg = item.package_id.clone();
                        let preview = item.preview.clone();
                        let is_pinned =
                            this.entire_pinned_key.as_deref() == Some(preview.key.as_str());

                        let (src_label, src_color) = match item.source {
                            ModSource::Dlc => ("Core/DLC", p.accent_hover),
                            ModSource::Local => ("Local", p.warning),
                            ModSource::Workshop if item.in_upstream_pack => ("Pack", p.accent_hover),
                            ModSource::Workshop => ("Workshop", p.text_muted),
                        };

                        let preview_hover = preview.clone();
                        let preview_click = preview.clone();

                        let mut actions = h_flex().items_center().gap_1p5();
                        if let Some(wid) = item.workshop_id {
                            let url = workshop_url(wid);
                            actions = actions.child(
                                div()
                                    .id(("entire-ws", idx))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(p.surface_elevated)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .hover(|s| s.bg(p.surface_hover).border_color(p.accent_border))
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                        cx.stop_propagation();
                                        let _ = open_external_url(&url);
                                    })
                                    .child("Workshop ↗"),
                            );
                        }
                        if item.can_disable {
                            let pkg_disable = pkg.clone();
                            actions = actions.child(
                                div()
                                    .id(("entire-disable", idx))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(if can_edit { p.remove_bg } else { p.surface })
                                    .border_1()
                                    .border_color(if can_edit {
                                        p.remove_border
                                    } else {
                                        p.border_subtle
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if can_edit { p.remove } else { p.text_subtle })
                                    .when(can_edit, |d| {
                                        d.cursor_pointer()
                                            .hover(|s| s.bg(p.remove).text_color(p.accent_fg))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.disable_active_mod(&pkg_disable, cx);
                                                }),
                                            )
                                    })
                                    .child("Disable"),
                            );
                        } else {
                            actions = actions.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(p.surface)
                                    .text_xs()
                                    .text_color(p.text_subtle)
                                    .child("Protected"),
                            );
                        }

                        h_flex()
                            .id(("entire-row", idx))
                            .h(px(46.))
                            .px_3()
                            .border_b_1()
                            .border_color(p.border_subtle)
                            .bg(if is_pinned { p.accent_soft } else { p.canvas })
                            .hover(|s| s.bg(p.surface_hover))
                            .items_center()
                            .gap_2p5()
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered && this.entire_pinned_key.is_none() {
                                    this.entire_hovered_preview = Some(preview_hover.clone());
                                    this.request_lazy_metadata_for_preview(&preview_hover);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    if this.entire_pinned_key.as_deref()
                                        == Some(preview_click.key.as_str())
                                    {
                                        this.entire_pinned_key = None;
                                    } else {
                                        this.entire_pinned_key = Some(preview_click.key.clone());
                                        this.entire_hovered_preview = Some(preview_click.clone());
                                        this.request_lazy_metadata_for_preview(&preview_click);
                                    }
                                    cx.notify();
                                }),
                            )
                            .child(
                                div()
                                    .w(px(38.))
                                    .text_xs()
                                    .text_color(p.text_subtle)
                                    .child(format!("#{}", item.load_order_index)),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text)
                                            .child(item.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(p.text_subtle)
                                            .child(pkg),
                                    ),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(p.surface_elevated)
                                    .text_xs()
                                    .text_color(src_color)
                                    .child(src_label),
                            )
                            .child(actions)
                    })
                    .collect()
            }),
        )
        .flex_1()
        .size_full();

        self.wrap_modal(
            "entire-list-modal",
            relative(0.88),
            relative(0.84),
            "Active Mods — Entire List",
            format!("{shown} / {total_active} active mods"),
            h_flex()
                .flex_1()
                .min_h_0()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(
                            div()
                                .p_2p5()
                                .border_b_1()
                                .border_color(p.border_subtle)
                                .bg(p.surface)
                                .child(Input::new(&self.entire_search_input)),
                        )
                        .child(list_elem),
                )
                .child(
                    div()
                        .w(relative(0.28))
                        .min_w(px(260.))
                        .max_w(px(360.))
                        .h_full()
                        .child(render_preview_pane(
                            "entire-preview",
                            active_preview,
                            PreviewPaneOptions {
                                pinned,
                                is_loading_meta,
                            },
                            unpin_cb,
                            None,
                        )),
                )
                .into_any_element(),
            None,
            cx,
        )
    }

    fn render_history_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let selected_count = self.history_selected.len();
        let can_rollback = selected_count > 0
            && self.guard_status.can_sync_steam()
            && !matches!(self.apply_state, ApplyButtonState::Running(_));

        let mut list = v_flex()
            .id("history-blocks-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .gap_3();

        if self.history_store.blocks.is_empty() {
            list = list.child(
                v_flex()
                    .py_10()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text)
                            .child("No update history yet"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Applied updates and rollbacks will appear here as selectable blocks."),
                    ),
            );
        } else {
            for (b_idx, block) in self.history_store.blocks.iter().enumerate() {
                let bid = block.id.clone();
                let local_ts = block
                    .timestamp
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string();
                let remaining_rollbackable = block.pending_rollback_count();
                let selectable_wids: Vec<u64> = block
                    .items
                    .iter()
                    .filter(|i| !i.rolled_back)
                    .map(|i| i.workshop_id)
                    .collect();
                let block_all_selected = remaining_rollbackable > 0
                    && selectable_wids
                        .iter()
                        .all(|w| self.history_selected.contains(&(bid.clone(), *w)));

                let adds = block
                    .items
                    .iter()
                    .filter(|i| i.action == ChangeKind::Add)
                    .count();
                let rems = block
                    .items
                    .iter()
                    .filter(|i| i.action == ChangeKind::Remove)
                    .count();

                let bid_for_all = bid.clone();
                let wids_for_all = selectable_wids.clone();

                let mut block_card = v_flex()
                    .rounded_lg()
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border_subtle)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .px_3()
                            .py_2()
                            .bg(p.surface_elevated)
                            .border_b_1()
                            .border_color(p.border_subtle)
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py_0p5()
                                            .rounded_sm()
                                            .bg(if block.kind == BlockKind::Rollback {
                                                p.warning_bg
                                            } else {
                                                p.accent_soft
                                            })
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if block.kind == BlockKind::Rollback {
                                                p.warning
                                            } else {
                                                p.accent_hover
                                            })
                                            .child(block_kind_label(block.kind)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .child(local_ts),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_subtle)
                                            .child(format!("+{adds} / −{rems}")),
                                    ),
                            )
                            .child(
                                div()
                                    .id(("block-select-all", b_idx))
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(if block_all_selected {
                                        p.accent
                                    } else {
                                        p.surface
                                    })
                                    .border_1()
                                    .border_color(if block_all_selected {
                                        p.accent_hover
                                    } else {
                                        p.border
                                    })
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if selectable_wids.is_empty() {
                                        p.text_subtle
                                    } else if block_all_selected {
                                        p.accent_fg
                                    } else {
                                        p.text_muted
                                    })
                                    .when(!selectable_wids.is_empty(), |d| {
                                        d.cursor_pointer().on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if block_all_selected {
                                                    for w in &wids_for_all {
                                                        this.history_selected
                                                            .remove(&(bid_for_all.clone(), *w));
                                                    }
                                                } else {
                                                    for w in &wids_for_all {
                                                        this.history_selected
                                                            .insert((bid_for_all.clone(), *w));
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .child(if selectable_wids.is_empty() {
                                        "All Rolled Back"
                                    } else if block_all_selected {
                                        "Deselect Block"
                                    } else {
                                        "Select Block"
                                    }),
                            ),
                    );

                for (i_idx, item) in block.items.iter().enumerate() {
                    let wid = item.workshop_id;
                    let key = (bid.clone(), wid);
                    let checked = self.history_selected.contains(&key);
                    let (sym, fg, bg) = match item.action {
                        ChangeKind::Add => ("+", p.add, p.add_bg),
                        ChangeKind::Remove => ("−", p.remove, p.remove_bg),
                    };

                    let key_click = key.clone();
                    block_card = block_card.child(
                        h_flex()
                            .id(("hist-item", b_idx * 10000 + i_idx))
                            .px_3()
                            .py_1p5()
                            .border_b_1()
                            .border_color(p.border_subtle)
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .hover(|s| s.bg(p.surface_hover))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w(px(18.))
                                            .h(px(18.))
                                            .rounded_sm()
                                            .bg(bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(fg)
                                            .child(sym),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(if item.rolled_back {
                                                p.text_subtle
                                            } else {
                                                p.text
                                            })
                                            .child(item.title.clone()),
                                    )
                                    .when(item.rolled_back, |d| {
                                        d.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded_sm()
                                                .bg(p.surface_elevated)
                                                .text_xs()
                                                .text_color(p.text_subtle)
                                                .child("Rolled back"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id(("hist-check", b_idx * 10000 + i_idx))
                                    .w(px(18.))
                                    .h(px(18.))
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if item.rolled_back {
                                        p.border_subtle
                                    } else if checked {
                                        p.accent
                                    } else {
                                        p.border
                                    })
                                    .bg(if item.rolled_back {
                                        p.surface
                                    } else if checked {
                                        p.accent
                                    } else {
                                        p.surface_elevated
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(p.accent_fg)
                                    .when(!item.rolled_back, |d| {
                                        d.cursor_pointer().on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _, _, cx| {
                                                if !this.history_selected.remove(&key_click) {
                                                    this.history_selected
                                                        .insert(key_click.clone());
                                                }
                                                cx.notify();
                                            }),
                                        )
                                    })
                                    .child(if checked { "✓" } else { "" }),
                            ),
                    );
                }

                list = list.child(block_card);
            }
        }

        let footer = h_flex()
            .px_4()
            .py_2p5()
            .border_t_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Rolling back runs the inverse Steam sync and returns items to the main list."),
            )
            .child(
                div()
                    .id("rollback-selected-btn")
                    .px_3p5()
                    .py_1p5()
                    .rounded_md()
                    .bg(if can_rollback {
                        p.accent
                    } else {
                        p.surface_elevated
                    })
                    .border_1()
                    .border_color(if can_rollback {
                        p.accent_hover
                    } else {
                        p.border_subtle
                    })
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if can_rollback {
                        p.accent_fg
                    } else {
                        p.text_subtle
                    })
                    .when(can_rollback, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(p.accent_hover))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.start_rollback_selected(cx);
                                }),
                            )
                    })
                    .child(if selected_count == 0 {
                        "Roll Back Selected".to_string()
                    } else {
                        format!("Roll Back Selected ({selected_count})")
                    }),
            )
            .into_any_element();

        self.wrap_modal(
            "history-modal",
            px(740.),
            relative(0.76),
            "Recent Additions / Removals",
            format!("{} update block(s)", self.history_store.blocks.len()),
            list.into_any_element(),
            Some(footer),
            cx,
        )
    }

    fn render_settings_modal(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();

        let field = |label: &'static str, hint: &'static str, input: &Entity<InputState>| {
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(label),
                        )
                        .child(div().text_xs().text_color(p.text_subtle).child(hint)),
                )
                .child(Input::new(input))
        };

        let body = v_flex()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
            .child(field(
                "Steam Workshop Collection IDs",
                "Comma-separated (sub-collections expanded recursively)",
                &self.settings_collections_input,
            ))
            .child(field(
                "ModsConfig.xml Path Override",
                "Leave blank for auto-detect",
                &self.settings_mods_config_input,
            ))
            .child(field(
                "Workshop Content Directory Override",
                "steamapps/workshop/content/294100",
                &self.settings_workshop_input,
            ))
            .child(field(
                "Local RimWorld/Mods Directory Override",
                "Optional",
                &self.settings_local_mods_input,
            ))
            .child(field(
                "RimWorld Install Directory Override",
                "Optional",
                &self.settings_rimworld_input,
            ))
            .child(field(
                "libsteam_api.so Path Override",
                "Optional",
                &self.settings_steam_so_input,
            ))
            .child(field(
                "Steam Binary Override",
                "Default: steam",
                &self.settings_steam_bin_input,
            ))
            .into_any_element();

        let footer = h_flex()
            .px_4()
            .py_2p5()
            .border_t_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .items_center()
            .justify_between()
            .child(
                div()
                    .id("settings-reset-btn")
                    .cursor_pointer()
                    .px_3()
                    .py_1p5()
                    .rounded_md()
                    .bg(p.surface_elevated)
                    .border_1()
                    .border_color(p.border)
                    .hover(|s| s.bg(p.surface_hover))
                    .text_xs()
                    .text_color(p.text_muted)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.reset_settings_defaults(window, cx);
                        }),
                    )
                    .child("Reset Defaults"),
            )
            .child(
                div()
                    .id("settings-save-btn")
                    .cursor_pointer()
                    .px_4()
                    .py_1p5()
                    .rounded_md()
                    .bg(p.accent)
                    .hover(|s| s.bg(p.accent_hover))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_fg)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            this.save_settings(cx);
                        }),
                    )
                    .child("Save & Refresh"),
            )
            .into_any_element();

        self.wrap_modal(
            "settings-modal",
            px(640.),
            px(560.),
            "Settings",
            format!("Config: {}", self.dirs.config_file().display()),
            body,
            Some(footer),
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn wrap_modal(
        &self,
        id: &'static str,
        width: impl Into<Length>,
        height: impl Into<Length>,
        title: &'static str,
        subtitle: String,
        body: AnyElement,
        footer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette();
        div()
            .id((id, 0usize))
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.65))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.active_modal = ActiveModal::None;
                    cx.notify();
                }),
            )
            .child(
                v_flex()
                    .id((id, 1usize))
                    .w(width.into())
                    .h(height.into())
                    .rounded_xl()
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border)
                    .shadow_2xl()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        h_flex()
                            .px_4()
                            .py_3()
                            .bg(p.surface)
                            .border_b_1()
                            .border_color(p.border_subtle)
                            .items_center()
                            .justify_between()
                            .child(
                                v_flex()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_subtle)
                                            .child(subtitle),
                                    ),
                            )
                            .child(
                                div()
                                    .id((id, 2usize))
                                    .cursor_pointer()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(p.surface_elevated)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .hover(|s| s.bg(p.surface_hover))
                                    .text_xs()
                                    .text_color(p.text_muted)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _, cx| {
                                            this.active_modal = ActiveModal::None;
                                            cx.notify();
                                        }),
                                    )
                                    .child("Esc · Close"),
                            ),
                    )
                    .child(body)
                    .children(footer),
            )
            .into_any_element()
    }
}

impl Render for ProgressionApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();

        let main_preview = self.hovered_preview.as_ref();
        let is_loading_meta = main_preview
            .and_then(|pr| pr.workshop_id)
            .is_some_and(|w| self.loading_meta_wids.contains(&w));
        let pinned = self.pinned_preview_key.is_some();

        let unpin_cb: Option<Box<dyn Fn(&mut Window, &mut App) + 'static>> = if pinned {
            let view = cx.entity().downgrade();
            Some(Box::new(move |_, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.pinned_preview_key = None;
                    cx.notify();
                });
            }))
        } else {
            None
        };

        // Optional Hide button inside preview sidebar when previewing a pending item
        let extra_preview_action: Option<(
            SharedString,
            Hsla,
            Box<dyn Fn(&mut Window, &mut App) + 'static>,
        )> = main_preview.and_then(|pr| {
            let wid = pr.workshop_id?;
            let kind = pr.change_kind?;
            if self.hidden_store.is_hidden(wid) {
                return None;
            }
            let title = pr.title.clone();
            let view = cx.entity().downgrade();
            Some((
                "Hide".into(),
                p.text_muted,
                Box::new(move |_: &mut Window, cx: &mut App| {
                    let _ = view.update(cx, |this, cx| {
                        this.hide_pending_mod(wid, title.clone(), kind, cx);
                    });
                }) as Box<dyn Fn(&mut Window, &mut App) + 'static>,
            ))
        });

        v_flex()
            .id("progression-root")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(p.canvas)
            .text_color(p.text)
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.drag_paint = None;
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.top_dropdown != TopDropdown::None {
                        this.top_dropdown = TopDropdown::None;
                        cx.notify();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    if this.active_modal != ActiveModal::None {
                        this.active_modal = ActiveModal::None;
                        cx.notify();
                    } else if this.top_dropdown != TopDropdown::None {
                        this.top_dropdown = TopDropdown::None;
                        cx.notify();
                    }
                }
            }))
            // 1. Top bar
            .child(self.render_top_bar(cx))
            // 2. Main split view (left ~72% list, right 25-30% max preview sidebar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_main_list_pane(cx))
                    .child(
                        div()
                            .w(relative(0.28))
                            .min_w(px(270.))
                            .max_w(px(390.))
                            .h_full()
                            .child(render_preview_pane(
                                "main-preview",
                                main_preview,
                                PreviewPaneOptions {
                                    pinned,
                                    is_loading_meta,
                                },
                                unpin_cb,
                                extra_preview_action,
                            )),
                    ),
            )
            // 3. Bottom action bar
            .child(self.render_bottom_bar(cx))
            // 4. Floating top dropdowns (Hidden / Disabled)
            .children(self.render_top_dropdown_panel(cx))
            // 5. In-app modal popups (Entire List / Recent Additions & Removals / Settings)
            .children(self.render_active_modal(cx))
    }
}

fn format_collection_ids(ids: &[u64]) -> String {
    ids.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn opt_path_str(p: &Option<PathBuf>) -> String {
    p.as_ref()
        .map(|x| x.display().to_string())
        .unwrap_or_default()
}
