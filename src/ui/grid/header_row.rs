//! Column headers: click to sort, and the select-all checkbox above the checkbox column.

use super::{CHECK_COLUMN_WIDTH, cell};
use crate::ui::app::{ProgressionApp, SelectAll};
use crate::ui::state::GridKind;
use crate::ui::theme::{icon, metal, palette};
use crate::ui::widgets::{CheckState, check_box};
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

impl ProgressionApp {
    pub(crate) fn render_grid_header(&self, kind: GridKind, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let data = self.grids.get(kind);
        let selection = self.selections.get(kind);
        let selectable: Vec<&str> = data
            .order
            .iter()
            .map(|&i| &data.rows[i])
            .filter(|r| !r.locked)
            .map(|r| r.key.as_str())
            .collect();
        let state = if selection.all_selected(&selectable) {
            CheckState::On
        } else if selection.any_selected(&selectable) {
            CheckState::Mixed
        } else {
            CheckState::Off
        };

        h_flex()
            .h(px(32.))
            .flex_none()
            .px_3()
            .items_center()
            .bg(p.surface)
            .border_b_1()
            .border_color(p.border)
            .text_xs()
            .text_color(p.text_subtle)
            .children(kind.columns().iter().map(|&column| {
                let sort = data.sort;
                let sorted = sort.column == column;
                let label = column.label();
                cell(column)
                    .id(ElementId::Name(format!("sort-{}-{column:?}", kind.slug()).into()))
                    .h_full()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|s| s.text_color(p.text_muted))
                    .when(sorted, |el| el.text_color(p.text))
                    .child(label)
                    .when(sorted, |el| {
                        el.child(metal(
                            if sort.descending {
                                icon::SORT_DOWN
                            } else {
                                icon::SORT_UP
                            },
                            px(12.),
                        ))
                    })
                    .tooltip(move |window, cx| {
                        Tooltip::new(format!("Sort by {}", column.description().to_lowercase()))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.sort_by(kind, column, cx)))
            }))
            .child(
                div()
                    .id(ElementId::Name(format!("select-all-{}", kind.slug()).into()))
                    .w(px(CHECK_COLUMN_WIDTH))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .child(check_box(state, None))
                    .tooltip(|window, cx| {
                        Tooltip::new("Select all")
                            .action(&SelectAll, Some(crate::ui::app::KEY_CONTEXT))
                            .build(window, cx)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_all(kind, cx))),
            )
    }
}
