//! The window header: brand on the left, the tab selector in the middle,
//! runtime status and tools on the right.

mod tab_selector;

use crate::app_meta::APP_NAME;
use crate::ui::app::{Modal, ProgressionApp, Refresh};
use crate::ui::theme::{chrome_fill, flat, icon, logo, palette};
use crate::ui::widgets::icon_button;
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;
use std::time::Duration;

impl ProgressionApp {
    pub(crate) fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        h_flex()
            .h(px(56.))
            .flex_none()
            .px_4()
            .items_center()
            .bg(chrome_fill())
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2p5()
                    .child(logo(px(22.)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .truncate()
                            .child(APP_NAME),
                    ),
            )
            .child(self.render_tab_selector(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .justify_end()
                    .items_center()
                    .gap_1()
                    .children(self.render_guard_status())
                    .child(self.render_refresh_button(cx))
                    .child(
                        icon_button("header-settings", icon::SETTINGS, "Settings", None, true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_modal(Modal::Settings, window, cx)
                            })),
                    ),
            )
    }

    /// Shown only when something blocks syncing or editing.
    fn render_guard_status(&self) -> Option<impl IntoElement> {
        let p = palette();
        let g = &self.guard_status;
        let (label, detail) = if g.rimworld_running {
            ("RimWorld is running", "Close RimWorld to apply or edit mods")
        } else if g.rimsort_running {
            ("RimSort is running", "Close RimSort to apply or edit mods")
        } else if !g.steam_running {
            ("Steam is offline", "Start Steam to apply or roll back")
        } else {
            return None;
        };
        Some(
            h_flex()
                .id("guard-status")
                .mr_2()
                .h(px(26.))
                .px_2p5()
                .gap_1p5()
                .items_center()
                .rounded_full()
                .bg(p.warning_wash)
                .text_xs()
                .text_color(p.warning)
                .child(div().size(px(6.)).rounded_full().bg(p.warning))
                .child(label)
                .tooltip(move |window, cx| Tooltip::new(detail).build(window, cx)),
        )
    }

    fn render_refresh_button(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.is_refreshing {
            return icon_button(
                "header-refresh",
                icon::REFRESH,
                "Refresh from Steam",
                Some(Box::new(Refresh)),
                true,
            )
            .on_click(cx.listener(|this, _, _, cx| this.trigger_refresh(cx)))
            .into_any_element();
        }
        let p = palette();
        div()
            .id("header-refresh-busy")
            .size(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .child(
                flat(icon::REFRESH, px(16.), p.text).with_animation(
                    "refresh-spin",
                    Animation::new(Duration::from_millis(900)).repeat(),
                    |svg, t| svg.with_transformation(Transformation::rotate(percentage(t))),
                ),
            )
            .tooltip(|window, cx| Tooltip::new("Refreshing from Steam").build(window, cx))
            .into_any_element()
    }
}
