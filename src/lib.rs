//! Library surface for Progression Updater.
//!
//! Exposes the layered domain modules so integration tests in `tests/` can test
//! real cross-module behavior directly while `src/main.rs` stays a thin binary entrypoint.

pub mod app_meta;
pub mod core;
pub mod model;
pub mod platform;
pub mod rimworld;
pub mod safety;
pub mod steam;
pub mod ui;
pub mod util;
