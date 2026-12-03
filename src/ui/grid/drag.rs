use crate::ui::state::GridKind;
use crate::ui::theme::{icon, metal, palette};
use gpui_kit::*;

/// Drag payload for rows. It carries only the grabbed row; the drop resolves
/// the whole selection when the grabbed row is part of it, so building the
/// payload for every visible row stays cheap.
#[derive(Debug, Clone)]
pub struct DraggedRows {
    pub from: GridKind,
    pub grabbed: String,
    pub count: usize,
    pub title: String,
}

impl Render for DraggedRows {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = palette();
        let (glyph, verb) = match self.from {
            GridKind::Hidden => (icon::UNHIDE, "Back to Delta"),
            _ => (icon::HIDE, "Hide"),
        };
        let what = if self.count == 1 {
            self.title.clone()
        } else {
            format!("{} mods", self.count)
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(30.))
            .px_3()
            .max_w(px(320.))
            .rounded_full()
            .bg(p.surface_raised)
            .border_1()
            .border_color(p.border_strong)
            .shadow_lg()
            .text_sm()
            .text_color(p.text)
            .child(metal(glyph, px(14.)))
            .child(div().truncate().child(what))
            .child(div().text_xs().text_color(p.text_muted).child(verb))
    }
}
