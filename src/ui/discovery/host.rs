use super::{DiscoveryEvent, build_candidates, fingerprint_active};
use crate::ui::app::ProgressionApp;
use crate::ui::theme::{icon, metal, palette};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

impl ProgressionApp {
    /// Single-line "No delta" strip used by the minimal (`None`) empty view.
    pub(crate) fn render_empty_delta_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let active_count = self.snapshot.active.len();
        let summary = format!("{active_count} active mods match the Progression pack");

        h_flex()
            .h(px(44.))
            .flex_none()
            .px_4()
            .items_center()
            .justify_between()
            .gap_3()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(metal(icon::DELTA, px(14.)).opacity(0.9))
                    .child(
                        div()
                            .flex_none()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child("No delta"),
                    )
                    .child(div().flex_none().text_sm().text_color(p.text_subtle).child("·"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(summary),
                    ),
            )
            .child(self.render_undo_redo(cx))
    }

    /// Minimal empty state (the `None` empty-delta view, or no mods to show).
    pub(crate) fn render_empty_delta_none(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_empty_delta_bar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_8()
                    .child(metal(icon::DELTA, px(34.)).opacity(0.65))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child("Everything is up to date"),
                    ),
            )
    }

    /// The carousel view, which also draws the message above its cards.
    pub(crate) fn render_discovery_carousel(&self) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(palette().canvas)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.discovery.clone()),
            )
    }

    // ─── Discovery lifecycle hooks ───

    pub(crate) fn sync_discovery_pool(&mut self, cx: &mut Context<Self>) {
        let fingerprint = fingerprint_active(&self.snapshot.active);
        let active_count = self.snapshot.active.len();
        let candidates = build_candidates(
            &self.snapshot.active,
            &self.local_index,
            &self.dirs.thumbnails_dir,
        );
        let has_pool = !candidates.is_empty();
        let rebuilt = self
            .discovery
            .update(cx, |carousel, cx| carousel.set_pool(fingerprint, candidates, active_count, cx));
        if rebuilt {
            self.discovery_has_pool = has_pool;
            self.discovery_focus_key = None;
        }
    }

    pub(crate) fn is_discovery_active(&self) -> bool {
        self.is_confirmed_empty_delta()
            && self.config.empty_delta_view == crate::platform::paths::EmptyDeltaView::Discovery
            && self.discovery_has_pool
    }

    pub(crate) fn on_discovery_event(&mut self, ev: &DiscoveryEvent, cx: &mut Context<Self>) {
        match ev {
            DiscoveryEvent::Preview(key) => {
                self.discovery_focus_key = Some(key.clone());
                if self.is_discovery_active() {
                    self.show_discovery_preview(key);
                    cx.notify();
                }
            }
        }
    }

    /// Shows the carousel's focused mod when it becomes visible again.
    pub(crate) fn resume_discovery(&mut self, cx: &mut Context<Self>) {
        if !self.is_discovery_active() {
            return;
        }
        if let Some(key) = self.discovery_focus_key.clone() {
            self.show_discovery_preview(&key);
        }
        self.discovery.update(cx, |carousel, cx| carousel.on_shown(cx));
    }

    pub(crate) fn show_discovery_preview(&mut self, preview_key: &str) {
        if self
            .main_preview
            .shown
            .as_ref()
            .is_some_and(|p| p.key == preview_key)
        {
            return;
        }
        if let Some(preview) = self.find_preview(preview_key) {
            self.request_lazy_metadata(&preview);
            self.main_preview.clear_nav();
            self.main_preview.pinned = None;
            self.main_preview.set_shown(Some(preview));
        }
    }
}
