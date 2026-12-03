//! Keeping the grid models in step with the snapshot, and the pointer
//! interactions every grid shares: selection, sorting, hover and pin.

use super::{ContextMenuState, Modal, PreviewSlot, PreviewState, ProgressionApp};
use crate::diff::{ModPreviewData, compute_snapshot};
use crate::ui::overlays::fuzzy_filter_active_mods;
use crate::ui::state::{Column, GridKind, Tab, build_rows};
use gpui_kit::*;
use std::collections::HashSet;

impl ProgressionApp {
    pub(crate) fn rebuild_snapshot(&mut self) {
        let Some(mods_cfg) = &self.mods_config else {
            return;
        };
        self.snapshot = compute_snapshot(
            &self.upstream_live_ids,
            &self.raw_upstream_ids,
            self.dead_upstream_count,
            mods_cfg,
            &self.local_index,
            &self.hidden_store,
            &self.metadata_cache.items,
            &self.dirs.thumbnails_dir,
        );
        self.rebuild_grids();
        self.refresh_previews();
        self.fx.note_counts([
            self.snapshot.pending.len(),
            self.snapshot.hidden.len(),
            self.snapshot.disabled.len(),
        ]);
    }

    pub(crate) fn rebuild_grids_only(&mut self) {
        self.rebuild_grids();
    }

    fn rebuild_grids(&mut self) {
        for kind in GridKind::ALL {
            let rows = build_rows(kind, &self.snapshot);
            let keys: HashSet<String> = rows.iter().map(|r| r.key.clone()).collect();
            self.grids.get_mut(kind).rows = rows;
            self.selections
                .get_mut(kind)
                .retain(|k| keys.contains(k));
        }
        for kind in [GridKind::Delta, GridKind::Hidden, GridKind::Disabled] {
            self.grids.get_mut(kind).sort_rows();
        }
        self.refilter_entire();
    }

    /// The Entire List shows fuzzy-match order while searching, the chosen sort otherwise.
    pub(crate) fn refilter_entire(&mut self) {
        let data = self.grids.get_mut(GridKind::Entire);
        if self.entire_query.trim().is_empty() {
            data.sort_rows();
        } else {
            data.order = fuzzy_filter_active_mods(&self.snapshot.active, &self.entire_query);
        }
        if self.entire_preview.shown.is_none() {
            let first = self
                .grids
                .get(GridKind::Entire)
                .visible_row(0)
                .and_then(|r| self.preview_for(GridKind::Entire, r.src_idx))
                .cloned();
            self.entire_preview.set_shown(first);
        }
    }

    /// Re-reads the shown previews from the new snapshot so fresh metadata and
    /// thumbnails appear in place.
    fn refresh_previews(&mut self) {
        for slot in [PreviewSlot::Main, PreviewSlot::Entire] {
            let current = self.preview_state(slot).shown.as_ref().map(|p| p.key.clone());
            let refreshed = current.and_then(|key| self.find_preview(&key));
            let fallback = if slot == PreviewSlot::Main {
                let grid = self.grids.get(self.tab.grid());
                grid.visible_row(0)
                    .and_then(|r| self.preview_for(self.tab.grid(), r.src_idx))
                    .cloned()
            } else {
                None
            };
            let state = self.preview_state_mut(slot);
            state.set_shown(refreshed.or(fallback));
            if state.pinned.is_some()
                && state.pinned.as_deref() != state.shown.as_ref().map(|p| p.key.as_str())
            {
                state.pinned = None;
            }
        }
    }

    pub(crate) fn preview_for(&self, kind: GridKind, src_idx: usize) -> Option<&ModPreviewData> {
        match kind {
            GridKind::Delta => self.snapshot.pending.get(src_idx).map(|i| &i.preview),
            GridKind::Hidden => self.snapshot.hidden.get(src_idx).map(|i| &i.preview),
            GridKind::Disabled => self.snapshot.disabled.get(src_idx).map(|i| &i.preview),
            GridKind::Entire => self.snapshot.active.get(src_idx).map(|i| &i.preview),
        }
    }

    fn find_preview(&self, key: &str) -> Option<ModPreviewData> {
        let s = &self.snapshot;
        s.pending
            .iter()
            .map(|i| &i.preview)
            .chain(s.active.iter().map(|i| &i.preview))
            .chain(s.disabled.iter().map(|i| &i.preview))
            .chain(s.hidden.iter().map(|i| &i.preview))
            .find(|p| p.key == key)
            .cloned()
    }

    pub(crate) fn preview_state(&self, slot: PreviewSlot) -> &PreviewState {
        match slot {
            PreviewSlot::Main => &self.main_preview,
            PreviewSlot::Entire => &self.entire_preview,
        }
    }

    fn preview_state_mut(&mut self, slot: PreviewSlot) -> &mut PreviewState {
        match slot {
            PreviewSlot::Main => &mut self.main_preview,
            PreviewSlot::Entire => &mut self.entire_preview,
        }
    }

    pub(crate) fn slot_for(kind: GridKind) -> PreviewSlot {
        if kind == GridKind::Entire {
            PreviewSlot::Entire
        } else {
            PreviewSlot::Main
        }
    }

    /// The grid keyboard commands act on: the Entire List while it is open, else the current tab.
    pub(crate) fn focused_grid(&self) -> GridKind {
        if self.modal == Modal::EntireList {
            GridKind::Entire
        } else {
            self.tab.grid()
        }
    }

    pub(crate) fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.context_menu = None;
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        if self.main_preview.pinned.is_none() {
            let kind = tab.grid();
            let first = self
                .grids
                .get(kind)
                .visible_row(0)
                .and_then(|r| self.preview_for(kind, r.src_idx))
                .cloned();
            self.main_preview.set_shown(first);
        }
        cx.notify();
    }

    // ─── Pointer interactions ───

    pub(crate) fn hover_row(&mut self, kind: GridKind, src_idx: usize, cx: &mut Context<Self>) {
        let slot = Self::slot_for(kind);
        if self.preview_state(slot).pinned.is_some() {
            return;
        }
        let Some(preview) = self.preview_for(kind, src_idx).cloned() else {
            return;
        };
        if self.preview_state(slot).shown.as_ref().map(|p| &p.key) == Some(&preview.key) {
            return;
        }
        self.request_lazy_metadata(&preview);
        self.preview_state_mut(slot).set_shown(Some(preview));
        cx.notify();
    }

    /// Row click pins its preview; clicking the pinned row again unpins it.
    pub(crate) fn click_row(&mut self, kind: GridKind, src_idx: usize, cx: &mut Context<Self>) {
        self.context_menu = None;
        let slot = Self::slot_for(kind);
        let Some(preview) = self.preview_for(kind, src_idx).cloned() else {
            return;
        };
        let state = self.preview_state_mut(slot);
        if state.pinned.as_deref() == Some(preview.key.as_str()) {
            state.pinned = None;
        } else {
            state.pinned = Some(preview.key.clone());
            self.request_lazy_metadata(&preview);
            self.preview_state_mut(slot).set_shown(Some(preview));
        }
        cx.notify();
    }

    /// Double-clicking a row selects or deselects it without unpinning its preview.
    pub(crate) fn double_click_row(
        &mut self,
        kind: GridKind,
        key: &str,
        locked: bool,
        src_idx: usize,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if !locked {
            self.selections.get_mut(kind).toggle_single(key);
            self.fx.toggled([key]);
        }
        let slot = Self::slot_for(kind);
        if let Some(preview) = self.preview_for(kind, src_idx).cloned() {
            self.request_lazy_metadata(&preview);
            let state = self.preview_state_mut(slot);
            state.pinned = Some(preview.key.clone());
            state.set_shown(Some(preview));
        }
        self.schedule_transient_wakeup(cx);
        cx.notify();
    }

    /// Clicking empty space inside a grid column clears the implicit pin.
    pub(crate) fn unpin_preview(&mut self, slot: PreviewSlot, cx: &mut Context<Self>) {
        self.context_menu = None;
        let state = self.preview_state_mut(slot);
        if state.pinned.is_some() {
            state.pinned = None;
            cx.notify();
        }
    }

    /// Right-clicking a row opens the contextual menu, automatically selecting
    /// that row if nothing else in the grid is selected yet.
    pub(crate) fn open_context_menu(
        &mut self,
        kind: GridKind,
        key: String,
        locked: bool,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let selection = self.selections.get_mut(kind);
        if selection.is_empty() && !locked {
            selection.select_single(&key);
            self.fx.toggled([key.as_str()]);
        self.schedule_transient_wakeup(cx);
        }
        self.context_menu = Some(ContextMenuState {
            kind,
            position,
            clicked_key: key,
        });
        cx.notify();
    }

    pub(crate) fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn press_check(
        &mut self,
        kind: GridKind,
        pos: usize,
        shift: bool,
        cx: &mut Context<Self>,
    ) {
        let data = self.grids.get(kind);
        let keys = data.visible_keys();
        let changed = self.selections.get_mut(kind).press(&keys, pos, shift);
        self.fx.toggled(changed.iter().map(String::as_str));
        self.schedule_transient_wakeup(cx);
        cx.notify();
    }

    pub(crate) fn paint_check(&mut self, kind: GridKind, key: &str, cx: &mut Context<Self>) {
        if self.selections.get_mut(kind).paint_over(key) {
            self.fx.toggled([key]);
            self.schedule_transient_wakeup(cx);
            cx.notify();
        }
    }

    pub(crate) fn end_drag_paint(&mut self) {
        for kind in GridKind::ALL {
            self.selections.get_mut(kind).end_paint();
        }
    }

    pub(crate) fn toggle_all(&mut self, kind: GridKind, cx: &mut Context<Self>) {
        let data = self.grids.get(kind);
        let keys: Vec<&str> = data
            .order
            .iter()
            .map(|&i| &data.rows[i])
            .filter(|r| !r.locked)
            .map(|r| r.key.as_str())
            .collect();
        self.selections.get_mut(kind).toggle_all(&keys);
        self.fx.toggled(keys);
        self.schedule_transient_wakeup(cx);
        cx.notify();
    }

    pub(crate) fn sort_by(&mut self, kind: GridKind, column: Column, cx: &mut Context<Self>) {
        let data = self.grids.get_mut(kind);
        data.sort = data.sort.clicked(column);
        if kind == GridKind::Entire {
            self.refilter_entire();
        } else {
            self.grids.get_mut(kind).sort_rows();
        }
        cx.notify();
    }

    /// Keys a drag from `kind` carries: the whole selection when the grabbed row is selected.
    pub(crate) fn drag_keys(&self, kind: GridKind, grabbed: &str) -> Vec<String> {
        let selection = self.selections.get(kind);
        if selection.contains(grabbed) {
            let data = self.grids.get(kind);
            data.order
                .iter()
                .map(|&i| &data.rows[i].key)
                .filter(|k| selection.contains(k))
                .cloned()
                .collect()
        } else {
            vec![grabbed.to_string()]
        }
    }
}
