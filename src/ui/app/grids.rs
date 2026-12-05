//! Keeping the grid models in step with the snapshot, and the pointer
//! interactions every grid shares: selection, sorting, hover and pin.

use super::{ContextMenuState, Modal, PreviewSlot, PreviewState, ProgressionApp};
use crate::diff::{ModPreviewData, compute_snapshot};
use crate::local_mods::ModDependency;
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

    pub(crate) fn refresh_previews_in_place(&mut self) {
        self.refresh_previews();
    }

    fn rebuild_grids(&mut self) {
        for kind in GridKind::ALL {
            let rows = build_rows(kind, &self.snapshot, &self.safety_reports);
            let keys: HashSet<&str> = rows.iter().map(|r| r.key.as_ref()).collect();
            self.selections
                .get_mut(kind)
                .retain(|k| keys.contains(k));
            self.grids.get_mut(kind).rows = rows;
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
                .and_then(|r| self.preview_for(GridKind::Entire, r.src_idx));
            self.entire_preview.set_shown(first);
        }
    }

    /// Re-reads the shown previews from the new snapshot so fresh metadata and
    /// thumbnails appear in place.
    pub(crate) fn refresh_previews(&mut self) {
        for slot in [PreviewSlot::Main, PreviewSlot::Entire] {
            let current = self.preview_state(slot).shown.as_ref().map(|p| p.key.clone());
            let refreshed = current.and_then(|key| self.find_preview(&key));
            let fallback = if slot == PreviewSlot::Main {
                if self.is_discovery_active() {
                    self.discovery_focus_key
                        .clone()
                        .and_then(|key| self.find_preview(&key))
                } else {
                    let grid = self.grids.get(self.tab.grid());
                    grid.visible_row(0)
                        .and_then(|r| self.preview_for(self.tab.grid(), r.src_idx))
                }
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

    pub(crate) fn preview_for(&self, kind: GridKind, src_idx: usize) -> Option<ModPreviewData> {
        let meta = &self.metadata_cache.items;
        let thumbs = &self.dirs.thumbnails_dir;
        let mut preview = match kind {
            GridKind::Delta => self
                .snapshot
                .pending
                .get(src_idx)
                .map(|i| self.snapshot.build_preview_for_pending(i, &self.local_index, meta, thumbs)),
            GridKind::Hidden => self
                .snapshot
                .hidden
                .get(src_idx)
                .map(|i| self.snapshot.build_preview_for_hidden(i, &self.local_index, meta, thumbs)),
            GridKind::Disabled => self
                .snapshot
                .disabled
                .get(src_idx)
                .map(|i| self.snapshot.build_preview_for_disabled(i, &self.local_index, meta, thumbs)),
            GridKind::Entire => self
                .snapshot
                .active
                .get(src_idx)
                .map(|i| self.snapshot.build_preview_for_active(i, &self.local_index, meta, thumbs)),
        }?;
        self.attach_safety_to_preview(kind, src_idx, &mut preview);
        Some(preview)
    }

    fn attach_safety_to_preview(
        &self,
        kind: GridKind,
        src_idx: usize,
        preview: &mut ModPreviewData,
    ) {
        use crate::state_store::ChangeKind;
        let eligible_wid = match kind {
            GridKind::Delta => self
                .snapshot
                .pending
                .get(src_idx)
                .filter(|p| p.kind == ChangeKind::Remove)
                .map(|p| p.workshop_id),
            GridKind::Hidden => self
                .snapshot
                .hidden
                .get(src_idx)
                .filter(|h| h.kind == ChangeKind::Remove && h.is_active)
                .map(|h| h.workshop_id),
            _ => None,
        };
        if let Some(wid) = eligible_wid {
            preview.safety = self.safety_reports.get(&wid).cloned();
        }
    }

    pub(crate) fn find_preview(&self, key: &str) -> Option<ModPreviewData> {
        use crate::state_store::ChangeKind;
        let mut preview = self.snapshot.build_preview_by_key(
            key,
            &self.local_index,
            &self.metadata_cache.items,
            &self.dirs.thumbnails_dir,
        )?;
        if let Some(wid) = preview.workshop_id {
            let eligible = self
                .snapshot
                .pending
                .iter()
                .any(|p| p.workshop_id == wid && p.kind == ChangeKind::Remove)
                || self
                    .snapshot
                    .hidden
                    .iter()
                    .any(|h| h.workshop_id == wid && h.kind == ChangeKind::Remove && h.is_active);
            if eligible {
                preview.safety = self.safety_reports.get(&wid).cloned();
            }
        }
        Some(preview)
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

    pub(crate) fn active_preview_slot(&self) -> PreviewSlot {
        Self::slot_for(self.focused_grid())
    }

    pub(crate) fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.context_menu = None;
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.main_preview.clear_nav();
        if self.is_discovery_active() {
            self.resume_discovery(cx);
        } else {
            self.discovery
                .update(cx, |carousel, cx| carousel.cancel_drag(cx));
            if self.main_preview.pinned.is_none() {
                let kind = tab.grid();
                let first = self
                    .grids
                    .get(kind)
                    .visible_row(0)
                    .and_then(|r| self.preview_for(kind, r.src_idx));
                self.main_preview.set_shown(first);
            }
        }
        cx.notify();
    }

    // ─── Keyboard & dependency preview navigation ───

    /// Moves the preview cursor up or down in the focused grid, scrolling the
    /// row into view and pinning its preview so keyboard browsing feels instant.
    pub(crate) fn step_grid_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let kind = self.focused_grid();
        let count = self.grids.get(kind).order.len();
        if count == 0 {
            return;
        }
        let slot = Self::slot_for(kind);
        let current_pos = self
            .preview_state(slot)
            .shown
            .as_ref()
            .and_then(|shown| self.visible_pos_for_preview_key(kind, &shown.key));
        let next_pos = match current_pos {
            Some(cur) => {
                if delta < 0 {
                    cur.saturating_sub(delta.unsigned_abs())
                } else {
                    (cur + delta as usize).min(count - 1)
                }
            }
            None => {
                if delta < 0 {
                    count - 1
                } else {
                    0
                }
            }
        };
        let Some(src_idx) = self.grids.get(kind).visible_row(next_pos).map(|r| r.src_idx) else {
            return;
        };
        let Some(preview) = self.preview_for(kind, src_idx) else {
            return;
        };
        self.scrolls
            .get(kind)
            .scroll_to_item(next_pos, ScrollStrategy::Nearest);
        self.request_lazy_metadata(&preview);
        let state = self.preview_state_mut(slot);
        state.clear_nav();
        state.pinned = Some(preview.key.clone());
        state.set_shown(Some(preview));
        cx.notify();
    }

    /// Toggles selection on the currently focused/previewed row via Space.
    pub(crate) fn toggle_focused_row(&mut self, cx: &mut Context<Self>) {
        let kind = self.focused_grid();
        let slot = Self::slot_for(kind);
        let Some(shown_key) = self
            .preview_state(slot)
            .shown
            .as_ref()
            .map(|p| p.key.clone())
        else {
            return;
        };
        let Some(pos) = self.visible_pos_for_preview_key(kind, &shown_key) else {
            return;
        };
        let Some((row_key, locked)) = self
            .grids
            .get(kind)
            .visible_row(pos)
            .map(|r| (r.key.clone(), r.locked))
        else {
            return;
        };
        if locked {
            return;
        }
        self.selections.get_mut(kind).toggle_single(row_key.as_ref());
        self.fx.toggled([row_key.as_ref()]);
        self.schedule_transient_wakeup(cx);
        cx.notify();
    }

    /// Cheap check used while rendering dependency pills so we don't construct
    /// a full `ModPreviewData` for every pill on every paint frame.
    pub(crate) fn has_package(&self, package_id: &str) -> bool {
        let needle = package_id.trim().to_ascii_lowercase();
        let s = &self.snapshot;
        s.active.iter().any(|a| a.package_id == needle)
            || s.disabled.iter().any(|d| d.package_id == needle)
            || s.pending
                .iter()
                .any(|p| p.package_id.as_deref() == Some(needle.as_str()))
            || s.hidden
                .iter()
                .any(|h| h.package_id.as_deref() == Some(needle.as_str()))
    }

    /// Looks up a dependency across active, disabled, pending, and hidden snapshots.
    pub(crate) fn find_preview_by_package(&self, package_id: &str) -> Option<ModPreviewData> {
        let needle = package_id.trim().to_ascii_lowercase();
        let s = &self.snapshot;
        let meta = &self.metadata_cache.items;
        let thumbs = &self.dirs.thumbnails_dir;
        s.active
            .iter()
            .find(|a| a.package_id == needle)
            .map(|a| s.build_preview_for_active(a, &self.local_index, meta, thumbs))
            .or_else(|| {
                s.disabled
                    .iter()
                    .find(|d| d.package_id == needle)
                    .map(|d| s.build_preview_for_disabled(d, &self.local_index, meta, thumbs))
            })
            .or_else(|| {
                s.pending
                    .iter()
                    .find(|p| p.package_id.as_deref() == Some(needle.as_str()))
                    .map(|p| s.build_preview_for_pending(p, &self.local_index, meta, thumbs))
            })
            .or_else(|| {
                s.hidden
                    .iter()
                    .find(|h| h.package_id.as_deref() == Some(needle.as_str()))
                    .map(|h| s.build_preview_for_hidden(h, &self.local_index, meta, thumbs))
            })
    }

    /// Jumps the preview pane to a clicked dependency (recording the previous
    /// mod on the Back stack), or opens its Steam Workshop page if not installed.
    pub(crate) fn navigate_to_dependency(
        &mut self,
        slot: PreviewSlot,
        dep: &ModDependency,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.find_preview_by_package(&dep.package_id) {
            self.request_lazy_metadata(&target);
            self.scroll_grid_to_preview_key(slot, &target.key);
            self.preview_state_mut(slot).navigate_to(target);
            cx.notify();
            return;
        }
        if let Some(raw_url) = dep.steam_workshop_url.as_deref()
            && let Some(url) = normalize_workshop_url(raw_url)
        {
            self.open_workshop_or_external_url(&url, cx);
        }
    }

    pub(crate) fn navigate_preview_back(
        &mut self,
        slot: PreviewSlot,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(prev_key) = self.preview_state_mut(slot).pop_back_key() else {
            return false;
        };
        let Some(refreshed) = self.find_preview(&prev_key) else {
            self.preview_state_mut(slot).forward_stack.pop();
            return false;
        };
        self.request_lazy_metadata(&refreshed);
        self.scroll_grid_to_preview_key(slot, &refreshed.key);
        let state = self.preview_state_mut(slot);
        state.pinned = Some(refreshed.key.clone());
        state.set_shown(Some(refreshed));
        cx.notify();
        true
    }

    pub(crate) fn navigate_preview_forward(
        &mut self,
        slot: PreviewSlot,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next_key) = self.preview_state_mut(slot).pop_forward_key() else {
            return false;
        };
        let Some(refreshed) = self.find_preview(&next_key) else {
            self.preview_state_mut(slot).back_stack.pop();
            return false;
        };
        self.request_lazy_metadata(&refreshed);
        self.scroll_grid_to_preview_key(slot, &refreshed.key);
        let state = self.preview_state_mut(slot);
        state.pinned = Some(refreshed.key.clone());
        state.set_shown(Some(refreshed));
        cx.notify();
        true
    }

    pub(crate) fn visible_pos_for_preview_key(&self, kind: GridKind, preview_key: &str) -> Option<usize> {
        let grid = self.grids.get(kind);
        grid.order
            .iter()
            .position(|&row_idx| grid.rows[row_idx].preview_key.as_ref() == preview_key)
    }

    pub(crate) fn scroll_grid_to_preview_key(&self, slot: PreviewSlot, preview_key: &str) {
        let kind = match slot {
            PreviewSlot::Main => self.tab.grid(),
            PreviewSlot::Entire => GridKind::Entire,
        };
        if let Some(pos) = self.visible_pos_for_preview_key(kind, preview_key) {
            self.scrolls
                .get(kind)
                .scroll_to_item(pos, ScrollStrategy::Center);
        }
    }

    // ─── Pointer interactions ───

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
            let data = self.grids.get(kind);
            data.order
                .iter()
                .map(|&i| data.rows[i].key.as_ref())
                .filter(|k| selection.contains(k))
                .map(str::to_string)
                .collect()
        } else {
            vec![grabbed.to_string()]
        }
    }
}

/// Extracts a numeric Steam Workshop item ID from `steam://` or HTTPS
/// `steamcommunity.com` Workshop URLs.
fn extract_workshop_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("steam://url/CommunityFilePage/") {
        let len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        return (len > 0).then_some(&rest[..len]);
    }
    let inner = trimmed.strip_prefix("steam://openurl/").unwrap_or(trimmed);
    let no_scheme = inner
        .strip_prefix("https://")
        .or_else(|| inner.strip_prefix("http://"))?;
    let host_and_path = no_scheme.strip_prefix("www.").unwrap_or(no_scheme);
    let rest = host_and_path
        .strip_prefix("steamcommunity.com/sharedfiles/filedetails/")
        .or_else(|| host_and_path.strip_prefix("steamcommunity.com/workshop/filedetails/"))?;
    let query = rest.split_once('?')?.1;
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("id=") {
            let len = val.bytes().take_while(|b| b.is_ascii_digit()).count();
            if len > 0 {
                return Some(&val[..len]);
            }
        }
    }
    None
}

/// Converts Steam Workshop URLs (HTTPS or `steam://`) into native
/// `steam://url/CommunityFilePage/<id>` URIs so they open inside the Steam
/// client, while keeping other `steam://` or `http(s)://` links intact.
pub(crate) fn normalize_workshop_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(id) = extract_workshop_id(trimmed) {
        return Some(format!("steam://url/CommunityFilePage/{id}"));
    }
    if trimmed.starts_with("steam://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
    {
        return Some(trimmed.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::normalize_workshop_url;
    use crate::diff::ModPreviewData;
    use crate::ui::app::PreviewState;

    fn sample_preview(key: &str) -> ModPreviewData {
        ModPreviewData {
            key: key.to_string(),
            title: key.to_string(),
            workshop_id: None,
            package_id: Some(key.to_string()),
            author: None,
            description: String::new(),
            source_label: "Workshop".into(),
            status_label: "Active".into(),
            change_kind: None,
            file_size: None,
            time_updated: None,
            subscriptions: None,
            supported_versions: vec![],
            tags: vec![],
            dependencies: vec![],
            warnings: vec![],
            safety: None,
            preview_image_path: None,
            preview_url: None,
            workshop_url: None,
        }
    }

    #[::core::prelude::v1::test]
    fn preview_history_navigates_back_and_forward_and_truncates_on_new_branch() {
        let mut st = PreviewState::default();
        st.set_shown(Some(sample_preview("mod.a")));
        st.navigate_to(sample_preview("mod.b"));
        st.navigate_to(sample_preview("mod.c"));

        assert_eq!(st.shown.as_ref().unwrap().key, "mod.c");
        assert!(st.can_go_back());
        assert!(!st.can_go_forward());

        let back1 = st.pop_back_key().unwrap();
        assert_eq!(back1, "mod.b");
        st.set_shown(Some(sample_preview(&back1)));
        let back2 = st.pop_back_key().unwrap();
        assert_eq!(back2, "mod.a");
        st.set_shown(Some(sample_preview(&back2)));
        assert!(!st.can_go_back());
        assert!(st.can_go_forward());

        let fwd1 = st.pop_forward_key().unwrap();
        assert_eq!(fwd1, "mod.b");
        st.set_shown(Some(sample_preview(&fwd1)));
        // Navigating to a new dependency from B clears C from forward history
        st.navigate_to(sample_preview("mod.d"));
        assert!(!st.can_go_forward());
        assert_eq!(st.pop_back_key().unwrap(), "mod.b");
    }

    #[::core::prelude::v1::test]
    fn normalizes_steam_protocol_urls() {
        assert_eq!(
            normalize_workshop_url("steam://url/CommunityFilePage/2009463077").as_deref(),
            Some("steam://url/CommunityFilePage/2009463077")
        );
        assert_eq!(
            normalize_workshop_url(
                "steam://openurl/https://steamcommunity.com/sharedfiles/filedetails/?id=2009463077"
            )
            .as_deref(),
            Some("steam://url/CommunityFilePage/2009463077")
        );
        assert_eq!(
            normalize_workshop_url("https://steamcommunity.com/sharedfiles/filedetails/?id=123")
                .as_deref(),
            Some("steam://url/CommunityFilePage/123")
        );
        assert_eq!(
            normalize_workshop_url(
                "http://www.steamcommunity.com/workshop/filedetails/?searchtext=foo&id=456#top"
            )
            .as_deref(),
            Some("steam://url/CommunityFilePage/456")
        );
        assert_eq!(
            normalize_workshop_url("https://github.com/example/mod").as_deref(),
            Some("https://github.com/example/mod")
        );
        assert_eq!(normalize_workshop_url("not-a-url"), None);
    }
}
