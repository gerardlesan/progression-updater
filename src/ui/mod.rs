//! Progression Updater's GPUI Kit interface.
//!
//! Each folder is one section of the window, and each section renders itself
//! through `impl ProgressionApp` blocks so the root view stays a thin layout:
//!
//! - `app`: the root view, its state, background workers, commands and key bindings
//! - `state`: pure, unit-tested models (selection, undo, grid rows, motion feedback)
//! - `theme`: the metallic dark palette and the gradient icon set
//! - `widgets`: small shared primitives (icon buttons, checkboxes)
//! - `header`: brand, the Delta / Hidden / Disabled tab selector, status and tools
//! - `grid`: the column grid with sorting, drag selection and drag and drop
//! - `discovery`: ambient Netflix-style mod discovery carousel when Delta is empty
//! - `preview`: the mod preview pane
//! - `footer`: Entire List, Apply (progress and sparks), Recent, Launch RimWorld
//! - `overlays`: modal shell, Entire List, Recent Additions/Removals, Settings, toasts

mod app;
mod discovery;
mod footer;
mod grid;
mod header;
mod overlays;
mod preview;
pub(crate) mod state;
pub mod theme;
mod widgets;

pub use app::{ProgressionApp, bind_keys};
