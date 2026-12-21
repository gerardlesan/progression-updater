//! The root view: state, construction, and the top-level layout.

mod auto_update;
mod commands;
mod grids;
mod keys;
mod workers;

pub use keys::{KEY_CONTEXT, bind_keys};
pub(crate) use keys::{
    OpenEntireList, OpenRecent, Redo, Refresh, SelectAll, ShowDelta, ShowDisabled, ShowHidden, Undo,
};

use crate::platform::paths::{AppDirs, Config, ResolvedPaths};
use crate::core::diff::{DiffSnapshot, ModPreviewData};
use crate::rimworld::local_mods::LocalModIndex;
use crate::rimworld::mods_config::ModsConfig;
use crate::platform::process::RuntimeGuardStatus;
use crate::safety::{SafetyReport, SaveFileInfo, ActiveIndex};
use crate::core::state_store::{HiddenStore, HistoryStore, MetadataCache};
use crate::steam::web::SteamWebClient;
use crate::model::progress::Progress;
use crate::core::sync::DeleteTarget;
use crate::ui::discovery::{DiscoveryCarousel, ThumbQueue, spawn_thumb_pool};
use crate::ui::overlays::SettingsForm;
use crate::ui::preview::{
    BannerThumbCache, BbBlock, PreviewImageCache, PreviewPane, new_preview_image_cache,
    parse_bbcode,
};
use crate::ui::state::{Feedback, GridData, GridKind, Meter, Selection, Tab, Toast, UndoStack};
use crate::ui::theme::palette;
use async_channel::{Receiver, Sender};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
pub(crate) use auto_update::LaunchTarget;
pub(crate) use workers::WorkerEvent;
use workers::FetchJob;

/// One value per grid, indexed by [`GridKind`].
pub(crate) struct PerGrid<T>([T; 4]);

impl<T> PerGrid<T> {
    fn new(make: impl FnMut(usize) -> T) -> Self {
        Self(std::array::from_fn(make))
    }

    fn slot(kind: GridKind) -> usize {
        match kind {
            GridKind::Delta => 0,
            GridKind::Hidden => 1,
            GridKind::Disabled => 2,
            GridKind::Entire => 3,
        }
    }

    pub(crate) fn get(&self, kind: GridKind) -> &T {
        &self.0[Self::slot(kind)]
    }

    pub(crate) fn get_mut(&mut self, kind: GridKind) -> &mut T {
        &mut self.0[Self::slot(kind)]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Modal {
    None,
    EntireList,
    History,
    Settings,
    ConfirmDelete,
}


#[derive(Debug, Clone)]
pub(crate) struct ContextMenuState {
    pub kind: GridKind,
    pub position: Point<Pixels>,
    pub clicked_key: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncJobKind {
    Apply,
    Rollback,
    Delete,
}

#[derive(Debug, Clone)]
pub(crate) enum ApplyState {
    Idle,
    /// A job is running; `apply_meter` holds its progress and label.
    Running,
    Done { at: Instant, generation: u64 },
}

/// Which preview pane a hover or pin belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewSlot {
    Main,
    Entire,
}

const MAX_NAV_HISTORY: usize = 50;
/// Longest "Done!" waits on the Apply bar to fill.
const FINISH_HOLD: std::time::Duration = std::time::Duration::from_millis(700);

#[derive(Default)]
pub(crate) struct PreviewState {
    pub shown: Option<ModPreviewData>,
    pub pinned: Option<String>,
    pub parsed_description: Arc<Vec<BbBlock>>,
    /// Preview keys (`ws:<wid>` / `pkg:<pkg>`) rather than full cloned `ModPreviewData`
    /// structs, keeping navigation history under ~2 KB.
    pub back_stack: Vec<String>,
    pub forward_stack: Vec<String>,
}

impl PreviewState {
    pub(crate) fn set_shown(&mut self, next: Option<ModPreviewData>) {
        let same_desc = match (&self.shown, &next) {
            (Some(a), Some(b)) => a.description == b.description,
            (None, None) => true,
            _ => false,
        };
        if !same_desc {
            self.parsed_description = Arc::new(
                next.as_ref()
                    .map(|d| parse_bbcode(&d.description))
                    .unwrap_or_default(),
            );
        }
        self.shown = next;
    }

    pub(crate) fn clear_nav(&mut self) {
        self.back_stack.clear();
        self.forward_stack.clear();
    }

    pub(crate) fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub(crate) fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    /// Navigates from the current preview to a dependency, pushing the current
    /// preview key onto the back stack and clearing forward history.
    pub(crate) fn navigate_to(&mut self, next: ModPreviewData) {
        if self.shown.as_ref().map(|p| p.key.as_str()) == Some(next.key.as_str()) {
            self.pinned = Some(next.key.clone());
            return;
        }
        if let Some(current_key) = self.shown.as_ref().map(|p| p.key.clone()) {
            if self.back_stack.len() >= MAX_NAV_HISTORY {
                self.back_stack.remove(0);
            }
            self.back_stack.push(current_key);
        }
        self.forward_stack.clear();
        self.pinned = Some(next.key.clone());
        self.set_shown(Some(next));
    }

    pub(crate) fn pop_back_key(&mut self) -> Option<String> {
        let prev_key = self.back_stack.pop()?;
        if let Some(current_key) = self.shown.as_ref().map(|p| p.key.clone()) {
            self.forward_stack.push(current_key);
        }
        Some(prev_key)
    }

    pub(crate) fn pop_forward_key(&mut self) -> Option<String> {
        let next_key = self.forward_stack.pop()?;
        if let Some(current_key) = self.shown.as_ref().map(|p| p.key.clone()) {
            self.back_stack.push(current_key);
        }
        Some(next_key)
    }
}

pub struct ProgressionApp {
    // Backend state
    pub(crate) dirs: AppDirs,
    pub(crate) config: Config,
    pub(crate) paths: ResolvedPaths,
    pub(crate) hidden_store: HiddenStore,
    pub(crate) history_store: HistoryStore,
    pub(crate) metadata_cache: MetadataCache,
    pub(crate) upstream_live_ids: HashSet<u64>,
    pub(crate) raw_upstream_ids: HashSet<u64>,
    pub(crate) dead_upstream_count: usize,
    pub(crate) mods_config: Option<ModsConfig>,
    pub(crate) local_index: LocalModIndex,
    pub(crate) snapshot: DiffSnapshot,
    pub(crate) guard_status: RuntimeGuardStatus,
    pub(crate) safety_reports: HashMap<u64, Arc<SafetyReport>>,
    pub(crate) safety_saves: Vec<SaveFileInfo>,
    pub(crate) safety_scanned_save: Option<String>,
    /// What active mods provide and require, reused while they and their files are unchanged.
    pub(crate) safety_index: Option<std::sync::Arc<ActiveIndex>>,
    pub(crate) safety_scanning: bool,
    pub(crate) safety_generation: u64,
    pub(crate) save_picker_pos: Option<Point<Pixels>>,
    pub(crate) launch_save_menu_open: bool,

    // Grids
    pub(crate) tab: Tab,
    pub(crate) grids: PerGrid<GridData>,
    pub(crate) selections: PerGrid<Selection>,
    pub(crate) scrolls: PerGrid<UniformListScrollHandle>,
    pub(crate) failed_items: HashMap<u64, String>,

    // Previews
    pub(crate) main_preview: PreviewState,
    pub(crate) entire_preview: PreviewState,
    pub(crate) preview_image_cache: Entity<PreviewImageCache>,
    pub(crate) loading_meta_wids: HashSet<u64>,
    pub(crate) requested_thumb_wids: HashSet<u64>,
    /// The main preview pane as a cached view (see `preview::pane`).
    pub(crate) main_preview_pane: Entity<PreviewPane>,
    /// Mid-size banner copies by source image path (interior mutability so
    /// rendering can queue missing ones with bounded LRU eviction).
    pub(crate) banner_thumbs: RefCell<BannerThumbCache>,

    // Empty-delta Mod Discovery carousel
    pub(crate) discovery: Entity<DiscoveryCarousel>,
    pub(crate) discovery_has_pool: bool,
    /// The mod the carousel last asked the preview pane to show.
    pub(crate) discovery_focus_key: Option<String>,
    pub(crate) thumb_queue: ThumbQueue,

    // Overlays
    pub(crate) modal: Modal,
    pub(crate) modal_generation: u64,
    pub(crate) popup_scroll: crate::ui::overlays::SmoothScroll,
    pub(crate) context_menu: Option<ContextMenuState>,
    pub(crate) entire_search_input: Entity<InputState>,
    pub(crate) entire_query: String,
    pub(crate) history_selected: HashSet<(String, u64)>,
    pub(crate) pending_delete: Vec<DeleteTarget>,
    pub(crate) settings: SettingsForm,
    pub(crate) toast: Option<Toast>,
    pub(crate) auto_update: auto_update::AutoUpdate,

    // Apply, refresh, undo and motion feedback
    pub(crate) apply_state: ApplyState,
    pub(crate) is_refreshing: bool,
    pub(crate) has_confirmed_delta: bool,
    /// The shown Apply-button bar (Apply, Rollback, Delete, mod updates).
    pub(crate) apply_meter: Meter,
    /// The shown loading bar while mods and Workshop metadata load.
    pub(crate) refresh_meter: Meter,
    /// Why the last refresh failed, shown in place of the grid until one succeeds.
    pub(crate) refresh_error: Option<String>,
    pub(crate) undo: UndoStack,
    pub(crate) fx: Feedback,

    event_tx: Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
    /// Shared HTTP client reused across refresh, maintenance, lazy metadata, and thumbnails.
    pub(crate) web_client: Option<SteamWebClient>,
    /// Bounded 2-thread worker pool for lazy metadata and thumbnail downloads.
    pub(crate) fetch_tx: Sender<FetchJob>,
    pub(crate) shutdown: Arc<AtomicBool>,
    pub(crate) transient_wake_task: Option<Task<()>>,
    pub(crate) focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl ProgressionApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let dirs =
            AppDirs::discover().unwrap_or_else(|_| AppDirs::from_root(&PathBuf::from(".")));
        let _ = dirs.ensure_all();
        let config = Config::load(&dirs).unwrap_or_default();
        let paths = config.resolve_paths();

        let entire_search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search by name, author, packageId or Workshop ID")
        });
        let settings = SettingsForm::new(&config, &paths, window, cx);
        let (event_tx, event_rx) = async_channel::unbounded();
        let web_client = SteamWebClient::new().ok();
        let shutdown = Arc::new(AtomicBool::new(false));
        let fetch_tx =
            workers::spawn_fetch_pool(web_client.clone(), event_tx.clone(), Arc::clone(&shutdown));
        let thumb_queue = spawn_thumb_pool(event_tx.clone(), Arc::clone(&shutdown));
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let preview_image_cache = new_preview_image_cache(cx);
        let discovery = {
            let tx = thumb_queue.clone();
            let dir = dirs.carousel_thumbs_dir.clone();
            cx.new(|cx| DiscoveryCarousel::new(tx, dir, cx))
        };
        let subscriptions = Self::init_subscriptions(&entire_search_input, &discovery, window, cx);
        let app_entity = cx.entity();
        let main_preview_pane = cx.new(|cx| PreviewPane::new(&app_entity, PreviewSlot::Main, cx));
        Self::install_close_guard(window, Arc::clone(&shutdown), cx);

        let guard_status = RuntimeGuardStatus::probe();
        let auto_update =
            auto_update::AutoUpdate::new(guard_status.steam_running, config.auto_update_mods);
        let mut app = Self {
            hidden_store: HiddenStore::load(&dirs).unwrap_or_default(),
            history_store: HistoryStore::load(&dirs).unwrap_or_default(),
            // Loaded off the UI thread by the first refresh so the window opens immediately.
            metadata_cache: MetadataCache::default(),
            dirs,
            config,
            paths,
            upstream_live_ids: HashSet::new(),
            raw_upstream_ids: HashSet::new(),
            dead_upstream_count: 0,
            mods_config: None,
            local_index: LocalModIndex::default(),
            snapshot: DiffSnapshot::default(),
            guard_status,
            safety_reports: HashMap::new(),
            safety_saves: Vec::new(),
            safety_scanned_save: None,
            safety_index: None,
            safety_scanning: false,
            safety_generation: 0,
            save_picker_pos: None,
            launch_save_menu_open: false,
            tab: Tab::Delta,
            grids: PerGrid::new(|i| GridData::new(GridKind::ALL[i])),
            selections: PerGrid::new(|_| Selection::default()),
            scrolls: PerGrid::new(|_| UniformListScrollHandle::new()),
            failed_items: HashMap::new(),
            main_preview: PreviewState::default(),
            entire_preview: PreviewState::default(),
            preview_image_cache,
            loading_meta_wids: HashSet::new(),
            requested_thumb_wids: HashSet::new(),
            main_preview_pane,
            banner_thumbs: RefCell::new(BannerThumbCache::default()),
            discovery,
            discovery_has_pool: false,
            discovery_focus_key: None,
            thumb_queue,
            modal: Modal::None,
            modal_generation: 0,
            popup_scroll: crate::ui::overlays::SmoothScroll::new(),
            context_menu: None,
            entire_search_input,
            entire_query: String::new(),
            history_selected: HashSet::new(),
            pending_delete: Vec::new(),
            settings,
            toast: None,
            auto_update,
            apply_state: ApplyState::Idle,
            is_refreshing: false,
            has_confirmed_delta: false,
            apply_meter: Meter::default(),
            refresh_meter: Meter::default(),
            refresh_error: None,
            undo: UndoStack::default(),
            fx: Feedback::default(),
            event_tx,
            event_rx,
            web_client,
            fetch_tx,
            shutdown,
            transient_wake_task: None,
            focus_handle,
            _subscriptions: subscriptions,
        };

        app.start_event_pump(cx);
        app.start_guard_poller(cx);
        app.trigger_refresh(cx);
        app
    }

    pub(crate) fn visible_selected_count(&self, kind: GridKind) -> usize {
        self.grids
            .get(kind)
            .visible_selected_count(self.selections.get(kind))
    }

    pub(crate) fn has_visible_selection(&self, kind: GridKind) -> bool {
        self.grids
            .get(kind)
            .has_visible_selection(self.selections.get(kind))
    }

    pub(crate) fn is_syncing(&self) -> bool {
        matches!(self.apply_state, ApplyState::Running)
    }

    /// Starts the Apply-button bar for a new job.
    pub(crate) fn start_apply_job(&mut self, first: Progress) {
        self.apply_meter.restart(&first, Instant::now());
        self.apply_state = ApplyState::Running;
    }

    /// A job just finished well: the bar runs to 100% before "Done!" shows.
    pub(crate) fn finish_apply_job(&mut self, generation: u64) {
        let now = Instant::now();
        let label = self.apply_meter.label().to_string();
        self.apply_meter.sample(&Progress::at(1.0, label), now);
        self.apply_state = ApplyState::Done { at: now, generation };
    }

    /// "Done!" waits for the bar to fill (briefly) before it shows.
    pub(crate) fn apply_finishing(&self) -> bool {
        matches!(self.apply_state, ApplyState::Done { at, .. }
            if !self.apply_meter.is_full() && at.elapsed() < FINISH_HOLD)
    }

    /// Moves the shown bars on; true while another frame would show motion.
    fn tick_meters(&mut self, now: Instant) -> bool {
        let mut moving = false;
        if self.is_syncing() || self.apply_finishing() {
            self.apply_meter.tick(now);
            moving |= self.apply_meter.is_moving() || self.apply_finishing();
        }
        if self.is_refreshing {
            self.refresh_meter.tick(now);
            moving |= self.refresh_meter.is_moving();
        }
        moving
    }

    /// Mod config edits (disable, re-enable) are allowed right now.
    pub(crate) fn can_edit_config(&self) -> bool {
        self.guard_status.can_edit_mods_config() && !self.is_syncing()
    }

    pub(crate) fn autoload_mod_installed(&self) -> bool {
        crate::rimworld::autoload_mod::is_installed(&self.paths, self.mods_config.as_ref())
    }

    /// True when the Delta tab is active, refresh has finished, and 0 changes are pending.
    pub(crate) fn is_confirmed_empty_delta(&self) -> bool {
        self.tab == Tab::Delta
            && self.mods_config.is_some()
            && self.has_confirmed_delta
            && !self.is_refreshing
            && !self.grids.get(GridKind::Delta).has_any_rows()
    }

    fn init_subscriptions(
        entire_search_input: &Entity<InputState>,
        discovery: &Entity<DiscoveryCarousel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(
                entire_search_input,
                window,
                |this, input, ev: &InputEvent, _window, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.entire_query = input.read(cx).value().to_string();
                        this.refilter_entire();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(discovery, |this, _, ev, cx| {
                this.on_discovery_event(ev, cx);
            }),
            // Re-render on focus changes so the carousel holds its glides while the
            // window is in the background and resumes when it comes back.
            cx.observe_window_activation(window, |this, _, cx| {
                if this.is_discovery_active() {
                    this.discovery.update(cx, |carousel, cx| carousel.on_shown(cx));
                }
                cx.notify();
            }),
        ]
    }

    fn install_close_guard(
        window: &mut Window,
        shutdown: Arc<AtomicBool>,
        cx: &mut Context<Self>,
    ) {
        let view_weak = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_window, cx| {
            let syncing = view_weak
                .update(cx, |this, cx| {
                    if this.is_syncing() {
                        this.show_toast_and_wake(
                            "Wait for the running Steam sync to finish before closing",
                            crate::ui::state::Tone::Error,
                            false,
                            cx,
                        );
                        cx.notify();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
            if syncing {
                false
            } else {
                shutdown.store(true, Ordering::Relaxed);
                true
            }
        });
    }

    fn handle_root_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            if self.context_menu.is_some() {
                self.close_context_menu(cx);
            } else if self.save_picker_pos.is_some() {
                self.save_picker_pos = None;
                cx.notify();
            } else if self.launch_save_menu_open {
                self.launch_save_menu_open = false;
                cx.notify();
            } else if self.modal == Modal::Settings && self.settings.empty_delta_menu_open {
                self.settings.empty_delta_menu_open = false;
                cx.notify();
            } else if self.modal != Modal::None {
                self.close_modal(window, cx);
            } else if self.is_discovery_active() && self.discovery.read(cx).has_selection() {
                self.discovery.update(cx, |carousel, cx| carousel.unselect(cx));
            }
        } else if ev.keystroke.modifiers.alt && key == "left" {
            let slot = self.active_preview_slot();
            self.navigate_preview_back(slot, cx);
        } else if ev.keystroke.modifiers.alt && key == "right" {
            let slot = self.active_preview_slot();
            self.navigate_preview_forward(slot, cx);
        } else if self.context_menu.is_none()
            && matches!(self.modal, Modal::None | Modal::EntireList)
        {
            match key {
                "up" => self.step_grid_cursor(-1, cx),
                "down" => self.step_grid_cursor(1, cx),
                "space" if self.modal == Modal::None => self.toggle_focused_row(cx),
                _ => {}
            }
        }
    }
}

impl Render for ProgressionApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        if self.tick_meters(Instant::now()) {
            window.request_animation_frame();
        }
        let initial_loading = self.mods_config.is_none() && self.is_refreshing;
        let initial_error =
            self.mods_config.is_none() && !self.is_refreshing && self.refresh_error.is_some();

        let preview_sidebar = || {
            div()
                .w(relative(0.28))
                .min_w(px(280.))
                .max_w(px(380.))
                .h_full()
                .flex_none()
                .child(
                    self.main_preview_pane
                        .clone()
                        .cached(StyleRefinement::default().size_full()),
                )
        };
        let discovery_visible = self.is_discovery_active();
        if discovery_visible {
            let suspended = self.modal != Modal::None || !window.is_window_active();
            self.discovery
                .update(cx, |carousel, _| carousel.set_suspended(suspended));
        }

        let workspace: AnyElement = if initial_loading {
            self.render_loading_bar(cx).into_any_element()
        } else if initial_error {
            self.render_grid_error(cx).into_any_element()
        } else if discovery_visible {
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.render_discovery_carousel())
                .child(preview_sidebar())
                .into_any_element()
        } else if self.is_confirmed_empty_delta() {
            self.render_empty_delta_none(cx).into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.render_grid_panel(self.tab.grid(), cx))
                .child(preview_sidebar())
                .into_any_element()
        };

        v_flex()
            .id("progression-root")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(p.canvas)
            .text_color(p.text)
            .map(|el| self.bind_actions(el, cx))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.end_drag_paint();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if this.context_menu.is_some() {
                        this.close_context_menu(cx);
                    }
                    if this.save_picker_pos.is_some() {
                        this.save_picker_pos = None;
                        cx.notify();
                    }
                    if this.launch_save_menu_open {
                        this.launch_save_menu_open = false;
                        cx.notify();
                    }
                    if this.modal == Modal::None {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| {
                    let slot = this.active_preview_slot();
                    if this.navigate_preview_back(slot, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| {
                    let slot = this.active_preview_slot();
                    if this.navigate_preview_forward(slot, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_root_key_down(ev, window, cx);
            }))
            .child(self.render_header(cx))
            .child(workspace)
            .child(self.render_footer(cx))
            .children(self.render_toast(cx))
            .children(self.render_modal(cx))
            .children(self.render_save_picker_menu(window, cx))
            .children(self.render_launch_save_menu(window, cx))
            .children(self.render_context_menu(window, cx))
    }
}

use gpui_kit::prelude::FluentBuilder as _;
