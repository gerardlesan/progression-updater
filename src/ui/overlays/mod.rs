//! Everything that floats above the main window: the modal shell and its
//! three popups, and the feedback toast.

mod confirm_delete;
mod context_menu;
mod entire_list;
mod history;
mod launch_save_menu;
mod save_picker;
mod settings;
mod toast;

pub use entire_list::fuzzy_filter_active_mods;
pub use history::build_rollback_plan;
pub use settings::SettingsForm;

use crate::ui::app::{Modal, ProgressionApp};
use crate::ui::theme::{icon, metal, palette};
use crate::ui::widgets::icon_button;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use std::time::Duration;

/// Static parts of a modal's frame.
pub(crate) struct ModalFrame {
    pub id: &'static str,
    pub width: Length,
    pub height: Length,
    pub glyph: &'static str,
    pub title: &'static str,
    pub subtitle: String,
}

impl ProgressionApp {
    pub(crate) fn render_modal(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.modal {
            Modal::None => None,
            Modal::EntireList => Some(self.render_entire_list(cx)),
            Modal::History => Some(self.render_history(cx)),
            Modal::Settings => Some(self.render_settings(cx)),
            Modal::ConfirmDelete => Some(self.render_confirm_delete(cx)),
        }
    }

    /// Backdrop plus panel. The backdrop occludes the window below, so rows
    /// underneath can be neither hovered nor clicked while a popup is open;
    /// clicking it (or Escape) closes the popup.
    pub(crate) fn modal_shell(
        &self,
        frame: ModalFrame,
        body: AnyElement,
        footer: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = palette();
        let generation = self.modal_generation as usize;
        let header = h_flex()
            .flex_none()
            .px_4()
            .py_3()
            .gap_3()
            .items_center()
            .border_b_1()
            .border_color(p.border_subtle)
            .bg(p.surface)
            .child(metal(frame.glyph, px(18.)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .child(frame.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .truncate()
                            .child(frame.subtitle),
                    ),
            )
            .child(
                icon_button(
                    (frame.id, 2usize),
                    icon::CLOSE,
                    "Close (Esc)",
                    None,
                    true,
                )
                .on_click(cx.listener(|this, _, window, cx| this.close_modal(window, cx))),
            );

        let panel = v_flex()
            .id((frame.id, 1usize))
            .relative()
            .w(frame.width)
            .h(frame.height)
            .rounded(px(12.))
            .bg(p.canvas)
            .border_1()
            .border_color(p.border)
            .shadow_2xl()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .children(footer)
            .with_animation(
                (frame.id, generation),
                Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
                |el, t| el.opacity(t).top(px(10. * (1. - t))),
            );

        div()
            .id((frame.id, 0usize))
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(p.overlay)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.close_modal(window, cx)),
            )
            .child(panel)
            .with_animation(
                ("modal-backdrop", generation),
                Animation::new(Duration::from_millis(160)),
                |el, t| el.opacity(t),
            )
            .into_any_element()
    }
}
