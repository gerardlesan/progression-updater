//! The bottom bar: Entire List and Recent on the left, Apply centered, Launch RimWorld on the right.

mod apply_button;
mod sparks;

use crate::ui::app::{Modal, OpenEntireList, OpenRecent, ProgressionApp};
use crate::ui::theme::{chrome_fill, icon, palette};
use crate::ui::widgets::{count_badge, labeled_button};
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let can_launch = !self.is_syncing() && !self.guard_status.rimworld_running;
        let history_count = self.history_store.blocks.len();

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
                    .flex_1()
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
                    ),
            )
            // Apply sits in the exact middle: both sides take equal flexible space.
            .child(self.render_apply_button(cx))
            .child(
                h_flex().flex_1().justify_end().child(labeled_button(
                    "footer-launch",
                    icon::PLAY,
                    if self.guard_status.rimworld_running {
                        "RimWorld is running"
                    } else {
                        "Launch RimWorld"
                    },
                    can_launch,
                )
                .when(can_launch, |el| {
                    el.on_click(cx.listener(|this, _, _, cx| this.launch_game(cx)))
                })),
            )
    }
}
