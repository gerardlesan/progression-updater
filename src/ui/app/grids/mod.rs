//! Keeping the grid models in step with the snapshot, plus preview navigation
//! and pointer interactions split into focused submodules.

mod pointer;
mod preview_nav;

pub(crate) use crate::util::url::normalize_workshop_url;

use super::{Modal, PreviewSlot, PreviewState, ProgressionApp};
use crate::core::diff::{ModPreviewData, compute_snapshot};
use crate::ui::overlays::fuzzy_filter_active_mods;
use crate::ui::state::{GridKind, Tab, build_rows, is_removal_safety_eligible};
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
        self.attach_safety(&mut preview);
        Some(preview)
    }

    pub(super) fn attach_safety(&self, preview: &mut ModPreviewData) {
        let Some(wid) = preview.workshop_id else {
            return;
        };
        let eligible = self
            .snapshot
            .pending
            .iter()
            .any(|p| p.workshop_id == wid && is_removal_safety_eligible(p.kind, true))
            || self
                .snapshot
                .hidden
                .iter()
                .any(|h| h.workshop_id == wid && is_removal_safety_eligible(h.kind, h.is_active));
        if eligible {
            preview.safety = self.safety_reports.get(&wid).cloned();
        }
    }

    pub(crate) fn find_preview(&self, key: &str) -> Option<ModPreviewData> {
        let mut preview = self.snapshot.build_preview_by_key(
            key,
            &self.local_index,
            &self.metadata_cache.items,
            &self.dirs.thumbnails_dir,
        )?;
        self.attach_safety(&mut preview);
        Some(preview)
    }

    pub(crate) fn preview_state(&self, slot: PreviewSlot) -> &PreviewState {
        match slot {
            PreviewSlot::Main => &self.main_preview,
            PreviewSlot::Entire => &self.entire_preview,
        }
    }

    pub(super) fn preview_state_mut(&mut self, slot: PreviewSlot) -> &mut PreviewState {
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
}
