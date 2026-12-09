//! Everything that floats above the main window: the official popup window
//! module, the four modal popups, floating pickers, and the feedback toast.

mod confirm_delete;
mod context_menu;
mod entire_list;
mod history;
mod launch_save_menu;
mod popup;
mod save_picker;
mod settings;
mod toast;

pub use entire_list::fuzzy_filter_active_mods;
pub use history::build_rollback_plan;
pub(crate) use popup::{
    PopupBody, PopupFooter, PopupWindow, SmoothScroll, popup_danger_button, popup_ghost_button,
    popup_primary_button,
};
pub use settings::SettingsForm;

use crate::ui::app::{Modal, ProgressionApp};
use gpui_kit::*;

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
}
