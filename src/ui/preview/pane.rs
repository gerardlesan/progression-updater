//! The main preview pane as its own cached view.
//!
//! The pane re-renders only when the app notifies. Frames the Mod Discovery
//! carousel draws while animating reuse the pane's last layout and paint
//! instead of rebuilding its description, properties and dependencies.

use crate::ui::app::{PreviewSlot, ProgressionApp};
use gpui_kit::*;

pub(crate) struct PreviewPane {
    app: WeakEntity<ProgressionApp>,
    slot: PreviewSlot,
    _observe_app: Subscription,
}

impl PreviewPane {
    pub(crate) fn new(app: &Entity<ProgressionApp>, slot: PreviewSlot, cx: &mut Context<Self>) -> Self {
        Self {
            app: app.downgrade(),
            slot,
            _observe_app: cx.observe(app, |_, _, cx| cx.notify()),
        }
    }
}

impl Render for PreviewPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let slot = self.slot;
        match self.app.upgrade() {
            Some(app) => app.update(cx, |app, cx| app.render_preview(slot, cx).into_any_element()),
            None => div().into_any_element(),
        }
    }
}
