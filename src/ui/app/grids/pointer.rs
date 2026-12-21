//! Mouse hover, click/double-click, context-menu selection, checkbox drag-paint,
//! sorting, and drag-and-drop payload helpers shared across every grid.

use crate::ui::app::{ContextMenuState, PreviewSlot, ProgressionApp};
use crate::ui::state::{Column, GridKind};
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn hover_row(&mut self, kind: GridKind, src_idx: usize, cx: &mut Context<Self>) {
        let slot = Self::slot_for(kind);
        if self.preview_state(slot).pinned.is_some() {
            return;
        }
        let Some(preview) = self.preview_for(kind, src_idx) else {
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
        let Some(preview) = self.preview_for(kind, src_idx) else {
            return;
        };
        let state = self.preview_state_mut(slot);
        if state.pinned.as_deref() == Some(preview.key.as_str()) {
            state.pinned = None;
        } else {
            state.clear_nav();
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
        if let Some(preview) = self.preview_for(kind, src_idx) {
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

    /// Right-clicking a row opens the contextual menu. If the clicked row is not
    /// already in the current selection, replaces the selection with it so utility
    /// and bulk actions always agree on the target.
    pub(crate) fn open_context_menu(
        &mut self,
        kind: GridKind,
        key: String,
        locked: bool,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let selection = self.selections.get_mut(kind);
        if !locked && !selection.contains(&key) {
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
            .visible_rows()
            .filter(|r| !r.locked)
            .map(|r| r.key.as_ref())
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
            self.grids
                .get(kind)
                .selected_visible_rows(selection)
                .map(|r| r.key.to_string())
                .collect()
        } else {
            vec![grabbed.to_string()]
        }
    }
}
