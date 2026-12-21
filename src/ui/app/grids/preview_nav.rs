//! Keyboard cursor browsing, dependency-pill lookup, and preview Back/Forward history.

use super::normalize_workshop_url;
use crate::core::diff::ModPreviewData;
use crate::model::ids::PackageId;
use crate::rimworld::local_mods::ModDependency;
use crate::ui::app::{PreviewSlot, ProgressionApp};
use crate::ui::state::GridKind;
use gpui_kit::*;

impl ProgressionApp {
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
    pub(crate) fn has_package(&self, package_id: &PackageId) -> bool {
        let s = &self.snapshot;
        s.active
            .iter()
            .any(|a| a.package_id.matches_steam_variant(package_id))
            || s.disabled
                .iter()
                .any(|d| d.package_id.matches_steam_variant(package_id))
            || s.pending.iter().any(|p| {
                p.package_id
                    .as_ref()
                    .is_some_and(|id| id.matches_steam_variant(package_id))
            })
            || s.hidden.iter().any(|h| {
                h.package_id
                    .as_ref()
                    .is_some_and(|id| id.matches_steam_variant(package_id))
            })
    }

    /// Looks up a dependency across active, disabled, pending, and hidden snapshots.
    pub(crate) fn find_preview_by_package(&self, package_id: &PackageId) -> Option<ModPreviewData> {
        let s = &self.snapshot;
        let meta = &self.metadata_cache.items;
        let thumbs = &self.dirs.thumbnails_dir;
        let mut preview = s
            .active
            .iter()
            .find(|a| a.package_id.matches_steam_variant(package_id))
            .map(|a| s.build_preview_for_active(a, &self.local_index, meta, thumbs))
            .or_else(|| {
                s.disabled
                    .iter()
                    .find(|d| d.package_id.matches_steam_variant(package_id))
                    .map(|d| s.build_preview_for_disabled(d, &self.local_index, meta, thumbs))
            })
            .or_else(|| {
                s.pending
                    .iter()
                    .find(|p| {
                        p.package_id
                            .as_ref()
                            .is_some_and(|id| id.matches_steam_variant(package_id))
                    })
                    .map(|p| s.build_preview_for_pending(p, &self.local_index, meta, thumbs))
            })
            .or_else(|| {
                s.hidden
                    .iter()
                    .find(|h| {
                        h.package_id
                            .as_ref()
                            .is_some_and(|id| id.matches_steam_variant(package_id))
                    })
                    .map(|h| s.build_preview_for_hidden(h, &self.local_index, meta, thumbs))
            })?;
        self.attach_safety(&mut preview);
        Some(preview)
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

    fn navigate_preview_step(
        &mut self,
        slot: PreviewSlot,
        forward: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.preview_state_mut(slot);
        let pushed_opposite = state.shown.is_some();
        let Some(target_key) = (if forward {
            state.pop_forward_key()
        } else {
            state.pop_back_key()
        }) else {
            return false;
        };
        let Some(refreshed) = self.find_preview(&target_key) else {
            if pushed_opposite {
                let state = self.preview_state_mut(slot);
                if forward {
                    state.back_stack.pop();
                } else {
                    state.forward_stack.pop();
                }
            }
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

    pub(crate) fn navigate_preview_back(
        &mut self,
        slot: PreviewSlot,
        cx: &mut Context<Self>,
    ) -> bool {
        self.navigate_preview_step(slot, false, cx)
    }

    pub(crate) fn navigate_preview_forward(
        &mut self,
        slot: PreviewSlot,
        cx: &mut Context<Self>,
    ) -> bool {
        self.navigate_preview_step(slot, true, cx)
    }

    pub(crate) fn visible_pos_for_preview_key(
        &self,
        kind: GridKind,
        preview_key: &str,
    ) -> Option<usize> {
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
}

#[cfg(test)]
mod tests {
    use crate::core::diff::ModPreviewData;
    use crate::model::ids::PackageId;
    use crate::ui::app::PreviewState;

    fn sample_preview(key: &str) -> ModPreviewData {
        ModPreviewData {
            key: key.to_string(),
            title: key.to_string(),
            workshop_id: None,
            package_id: Some(PackageId::new(key)),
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
        st.navigate_to(sample_preview("mod.d"));
        assert!(!st.can_go_forward());
        assert_eq!(st.pop_back_key().unwrap(), "mod.b");
    }
}
