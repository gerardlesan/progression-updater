//! Entire List: every active mod in the same column grid, with instant fuzzy
//! search, a preview pane, and disabling the selection.

mod fuzzy;

pub use fuzzy::fuzzy_filter_active_mods;

use super::{PopupBody, PopupWindow};
use crate::rimworld::local_mods::ModSource;
use crate::ui::app::{PreviewSlot, ProgressionApp};
use crate::ui::state::GridKind;
use crate::ui::theme::{icon, metal, palette};
use gpui_kit::component::input::Input;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_entire_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = palette();
        let kind = GridKind::Entire;
        let shown = self.grids.get(kind).order.len();
        let total = self.snapshot.active.len();
        let selected = self.visible_selected_count(kind);

        let toolbar = h_flex()
            .px_3()
            .py_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(p.border_subtle)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.entire_search_input)
                        .prefix(metal(icon::SEARCH, px(14.)))
                        .cleanable(true),
                ),
            )
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(if selected > 0 { p.text } else { p.text_muted })
                    .child(if selected > 0 {
                        format!("{selected} selected")
                    } else {
                        format!("{shown} of {total}")
                    }),
            )
            .child(self.render_selection_command(kind, cx))
            .child(div().w(px(1.)).h(px(18.)).mx_1().bg(p.border))
            .child(self.render_undo_redo(cx));

        let body = h_flex()
            .flex_1()
            .min_h_0()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(toolbar)
                    .child(self.render_grid(kind, cx)),
            )
            .child(
                div()
                    .w(relative(0.3))
                    .min_w(px(280.))
                    .max_w(px(380.))
                    .h_full()
                    .flex_none()
                    .child(self.render_preview(PreviewSlot::Entire, cx)),
            )
            .into_any_element();

        let missing = self
            .snapshot
            .active
            .iter()
            .filter(|a| a.source == ModSource::Missing)
            .count();
        let subtitle = if missing > 0 {
            format!("{total} active mods · {missing} missing on disk")
        } else {
            format!("{total} active mods in load order")
        };

        self.render_popup(
            PopupWindow {
                id: "entire-list",
                width: relative(0.92).into(),
                height: relative(0.88).into(),
                glyph: icon::LIST,
                title: "Entire List",
                subtitle,
                body: PopupBody::Custom(body),
                footer: None,
            },
            cx,
        )
    }
}
