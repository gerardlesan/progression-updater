use crate::ui::app::KEY_CONTEXT;
use crate::ui::theme::{Round, Shape, metal, palette};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// A square, icon-only command with a tooltip naming the command (and its
/// shortcut when `shortcut` is bound). The caller adds `on_click`; disabled
/// buttons keep their tooltip but dim and ignore the pointer.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    tooltip: impl Into<SharedString>,
    shortcut: Option<Box<dyn Action>>,
    enabled: bool,
) -> Stateful<Div> {
    let p = palette();
    let tooltip: SharedString = tooltip.into();
    div()
        .id(id)
        .size(px(30.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .round(Round::CONTROL)
        .child(metal(icon, px(16.)).when(!enabled, |icon| icon.opacity(0.3)))
        .tooltip(move |window, cx| {
            let tip = Tooltip::new(tooltip.clone());
            let tip = match &shortcut {
                Some(action) => tip.action(action.as_ref(), Some(KEY_CONTEXT)),
                None => tip,
            };
            tip.build(window, cx)
        })
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(p.wash_selected))
                .active(|s| s.bg(p.wash_pinned))
        })
}

/// An icon with a short text label, for the footer's secondary commands.
pub fn labeled_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    let p = palette();
    div()
        .id(id)
        .h(px(36.))
        .px_3()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .round(Round::BUTTON)
        .border_1()
        .border_color(p.border)
        .bg(p.surface_raised)
        .text_sm()
        .text_color(if enabled { p.text } else { p.text_subtle })
        .child(metal(icon, px(16.)).when(!enabled, |icon| icon.opacity(0.3)))
        .child(label.into())
        .when(enabled, |el| {
            el.cursor_pointer()
                .hover(|s| s.bg(p.surface_hover).border_color(p.border_strong))
                .active(|s| s.bg(p.surface))
        })
}

/// A small numeric badge (counts in tabs and buttons).
pub fn count_badge(count: usize, on_dark: bool) -> Div {
    let p = palette();
    count_badge_styled(
        count,
        px(18.),
        if on_dark { p.wash_pinned } else { p.wash_selected },
        Some(p.text_muted),
    )
}

/// Customizable pill count badge shared across tabs, Apply button, and footer buttons.
pub fn count_badge_styled(count: usize, min_w: Pixels, bg: Hsla, text_color: Option<Hsla>) -> Div {
    div()
        .min_w(min_w)
        .h(px(18.))
        .px_1p5()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .text_xs()
        .bg(bg)
        .when_some(text_color, |el, c| el.text_color(c))
        .child(count.to_string())
}
