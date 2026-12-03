//! Keyboard actions and their bindings.

use super::{Modal, ProgressionApp};
use crate::ui::state::Tab;
use gpui_kit::*;

pub const KEY_CONTEXT: &str = "ProgressionUpdater";

actions!(
    progression_updater,
    [
        Undo,
        Redo,
        SelectAll,
        ShowDelta,
        ShowHidden,
        ShowDisabled,
        Refresh,
        OpenEntireList,
        OpenRecent,
    ]
);

/// Registers the app's key bindings. Text inputs bind their own Ctrl+Z and
/// Ctrl+A deeper in the tree, so typing in a search field keeps text undo.
pub fn bind_keys(cx: &mut App) {
    let ctx = Some(KEY_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("ctrl-z", Undo, ctx),
        KeyBinding::new("ctrl-y", Redo, ctx),
        KeyBinding::new("ctrl-shift-z", Redo, ctx),
        KeyBinding::new("ctrl-a", SelectAll, ctx),
        KeyBinding::new("ctrl-1", ShowDelta, ctx),
        KeyBinding::new("ctrl-2", ShowHidden, ctx),
        KeyBinding::new("ctrl-3", ShowDisabled, ctx),
        KeyBinding::new("f5", Refresh, ctx),
        KeyBinding::new("ctrl-r", Refresh, ctx),
        KeyBinding::new("ctrl-f", OpenEntireList, ctx),
        KeyBinding::new("ctrl-e", OpenRecent, ctx),
    ]);
}

impl ProgressionApp {
    pub(super) fn bind_actions(&self, el: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        el.on_action(cx.listener(|this, _: &Undo, _, cx| this.undo_last(cx)))
            .on_action(cx.listener(|this, _: &Redo, _, cx| this.redo_last(cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                let kind = this.focused_grid();
                this.toggle_all(kind, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowDelta, _, cx| {
                if this.modal == Modal::None {
                    this.set_tab(Tab::Delta, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowHidden, _, cx| {
                if this.modal == Modal::None {
                    this.set_tab(Tab::Hidden, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowDisabled, _, cx| {
                if this.modal == Modal::None {
                    this.set_tab(Tab::Disabled, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.trigger_refresh(cx)))
            .on_action(cx.listener(|this, _: &OpenEntireList, window, cx| {
                this.open_modal(Modal::EntireList, window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenRecent, window, cx| {
                this.open_modal(Modal::History, window, cx)
            }))
    }
}
