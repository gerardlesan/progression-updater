//! The pill-shaped Delta / Hidden / Disabled selector. Its indicator glides
//! between tabs on a spring, its count badges pulse when a count changes, and
//! the Delta and Hidden pills accept rows dragged from the other grid.

use crate::ui::app::ProgressionApp;
use crate::ui::grid::DraggedRows;
use crate::ui::state::{GridKind, Tab};
use crate::ui::theme::{graphite_fill, icon, metal, palette};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::time::Duration;

const SEGMENT_WIDTH: f32 = 124.;
const INSET: f32 = 3.;

/// Which grid's rows a tab accepts as a drop, and what dropping means.
fn accepts(tab: Tab, from: GridKind) -> bool {
    matches!(
        (tab, from),
        (Tab::Hidden, GridKind::Delta) | (Tab::Delta, GridKind::Hidden)
    )
}

fn tab_icon(tab: Tab) -> &'static str {
    match tab {
        Tab::Delta => icon::DELTA,
        Tab::Hidden => icon::HIDE,
        Tab::Disabled => icon::DISABLED,
    }
}

fn tab_tooltip(tab: Tab) -> (&'static str, Box<dyn Action>) {
    use crate::ui::app::{ShowDelta, ShowDisabled, ShowHidden};
    match tab {
        Tab::Delta => ("Pending additions and removals", Box::new(ShowDelta)),
        Tab::Hidden => ("Changes you set aside", Box::new(ShowHidden)),
        Tab::Disabled => ("Installed but inactive mods", Box::new(ShowDisabled)),
    }
}

impl ProgressionApp {
    pub(super) fn render_tab_selector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let target_left = px(INSET + self.tab.index() as f32 * SEGMENT_WIDTH);
        let indicator = div()
            .absolute()
            .top(px(INSET))
            .bottom(px(INSET))
            .w(px(SEGMENT_WIDTH))
            .rounded_full()
            .bg(graphite_fill())
            .border_1()
            .border_color(p.border_strong)
            .shadow_sm()
            .with_spring(
                "tab-indicator",
                SpringAnimation::new(SpringConfig::new(460., 42., 1.)).to(target_left),
                |el, left| el.left(left),
            );

        div()
            .relative()
            .h(px(36.))
            .p(px(INSET))
            .flex()
            .rounded_full()
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .child(indicator)
            .children(
                Tab::ALL
                    .into_iter()
                    .map(|tab| self.render_tab_segment(tab, cx).into_any_element())
                    .collect::<Vec<_>>(),
            )
    }

    fn render_tab_segment(&self, tab: Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let active = self.tab == tab;
        let index = tab.index();
        let count = match tab {
            Tab::Delta => self.snapshot.pending.len(),
            Tab::Hidden => self.snapshot.hidden.len(),
            Tab::Disabled => self.snapshot.disabled.len(),
        };
        let bump = self.fx.tab_bump(index);

        let badge = div()
            .min_w(px(20.))
            .h(px(18.))
            .px_1p5()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .text_xs()
            .bg(p.wash_selected)
            .text_color(if active { p.text } else { p.text_muted })
            .child(count.to_string());
        let badge = if bump > 0 {
            let base_a = p.wash_selected.a;
            badge
                .with_animation(
                    ElementId::Name(format!("tab-bump-{index}-{bump}").into()),
                    Animation::new(Duration::from_millis(650)).with_easing(ease_out_quint()),
                    move |el, t| el.bg(hsla(0.0, 0.0, 1.0, base_a + 0.22 * (1.0 - t))),
                )
                .into_any_element()
        } else {
            badge.into_any_element()
        };

        let (tip, action) = tab_tooltip(tab);
        div()
            .id(("tab-segment", index))
            .w(px(SEGMENT_WIDTH))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded_full()
            .cursor_pointer()
            .child(metal(tab_icon(tab), px(14.)).opacity(if active { 1.0 } else { 0.55 }))
            .child(
                div()
                    .text_sm()
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active { p.text } else { p.text_muted })
                    .child(tab.label()),
            )
            .child(badge)
            .when(!active, |el| el.hover(|s| s.bg(p.wash_hover)))
            .tooltip(move |window, cx| {
                Tooltip::new(tip)
                    .action(action.as_ref(), Some(crate::ui::app::KEY_CONTEXT))
                    .build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            .can_drop(move |dragged, _, _| {
                dragged
                    .downcast_ref::<DraggedRows>()
                    .is_some_and(|d| accepts(tab, d.from))
            })
            .drag_over::<DraggedRows>(move |style, dragged, _, _| {
                if accepts(tab, dragged.from) {
                    style.bg(p.wash_drop).border_1().border_color(p.silver)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedRows, _, cx| {
                if accepts(tab, dragged.from) {
                    let keys = this.drag_keys(dragged.from, &dragged.grabbed);
                    this.act_on_keys(dragged.from, keys, cx);
                }
            }))
    }
}
