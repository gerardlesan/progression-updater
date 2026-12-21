//! View-model state for grids, selection, progress meters, feedback, and undo.

mod feedback;
mod grid_model;
mod meter;
mod selection;
mod undo;

pub use feedback::{Feedback, Toast, Tone};
pub use grid_model::{
    Column, GridData, GridKind, GridRow, Tab, build_rows, is_removal_safety_eligible,
};
pub use meter::Meter;
pub use selection::Selection;
pub use undo::{UndoOp, UndoStack};
