//! The bottom bar: Entire List, Recent and a compact Apply aligned on the left, Launch RimWorld on the right.

mod apply_button;
mod sparks;

use crate::ui::app::{Modal, OpenEntireList, OpenRecent, ProgressionApp};
use crate::ui::theme::{Round, Shape, Sides, chrome_fill, icon, metal, palette};
use crate::ui::widgets::{count_badge, labeled_button};
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let can_launch = !self.is_syncing() && !self.guard_status.rimworld_running;
        let history_count = self.history_store.pending_rollback_count();

        h_flex()
            .h(px(64.))
            .flex_none()
            .px_4()
            .items_center()
            .justify_between()
            .bg(chrome_fill())
            .border_t_1()
            .border_color(p.border_subtle)
            .child(
                h_flex()
                    .items_center()
                    .gap_2p5()
                    .child(
                        labeled_button("footer-entire", icon::LIST, "Entire List", true)
                            .child(count_badge(self.snapshot.active.len(), true))
                            .tooltip(|window, cx| {
                                Tooltip::new("All active mods, with fuzzy search")
                                    .action(&OpenEntireList, Some(crate::ui::app::KEY_CONTEXT))
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_modal(Modal::EntireList, window, cx)
                            })),
                    )
                    .child(
                        labeled_button("footer-recent", icon::RECENT, "Recent", true)
                            .when(history_count > 0, |el| {
                                el.child(count_badge(history_count, true))
                            })
                            .tooltip(|window, cx| {
                                Tooltip::new("Recent additions and removals, with rollback")
                                    .action(&OpenRecent, Some(crate::ui::app::KEY_CONTEXT))
                                    .build(window, cx)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_modal(Modal::History, window, cx)
                            })),
                    )
                    .child(self.render_apply_button(cx)),
            )
            .child(self.render_launch_button(can_launch, cx))
    }

    fn render_launch_button(&self, can_launch: bool, cx: &mut Context<Self>) -> AnyElement {
        let label = if self.guard_status.rimworld_running {
            "RimWorld is running"
        } else {
            "Launch RimWorld"
        };

        if !self.autoload_mod_installed() {
            return labeled_button("footer-launch", icon::PLAY, label, can_launch)
                .when(can_launch, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.launch_game(cx)))
                })
                .into_any_element();
        }

        let p = palette();
        let menu_open = self.launch_save_menu_open;
        let main_half = div()
            .id("footer-launch")
            .h_full()
            .flush(Round::BUTTON, Sides::LEFT)
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .text_color(if can_launch { p.text } else { p.text_subtle })
            .child(metal(icon::PLAY, px(16.)).when(!can_launch, |icon| icon.opacity(0.3)))
            .child(label)
            .when(can_launch, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(p.surface_hover))
                    .active(move |s| s.bg(p.surface))
                    .on_click(cx.listener(|this, _, _, cx| this.launch_game(cx)))
            });

        let arrow_half = div()
            .id("footer-launch-saves")
            .h_full()
            .w(px(30.))
            .flush(Round::BUTTON, Sides::RIGHT)
            .flex()
            .items_center()
            .justify_center()
            .border_l_1()
            .border_color(p.border)
            .when(menu_open && can_launch, |el| el.bg(p.surface_hover))
            .child(metal(icon::SORT_UP, px(14.)).when(!can_launch, |icon| icon.opacity(0.3)))
            .tooltip(|window, cx| Tooltip::new("Launch directly into a save").build(window, cx))
            .when(can_launch, |el| {
                el.cursor_pointer()
                    .hover(move |s| s.bg(p.surface_hover))
                    .active(move |s| s.bg(p.surface))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, _, cx| this.open_launch_save_menu(cx)))
            });

        h_flex()
            .id("footer-launch-split")
            .h(px(36.))
            .flex_none()
            .items_center()
            .round(Round::BUTTON)
            .border_1()
            .border_color(if menu_open && can_launch {
                p.border_strong
            } else {
                p.border
            })
            .bg(p.surface_raised)
            .overflow_hidden()
            .when(can_launch, |el| {
                el.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_launch_save_menu(cx);
                    }),
                )
            })
            .child(main_half)
            .child(arrow_half)
            .into_any_element()
    }
}
