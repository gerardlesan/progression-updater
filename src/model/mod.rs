//! Pure shared domain models, value types, ACF metadata, and progress tracking.
//! Depends only on `util` and `app_meta` — never on `platform`, `rimworld`, `steam`, `safety`, `core`, or `ui`.

pub mod acf;
pub mod ids;
pub mod meta;
pub mod progress;
