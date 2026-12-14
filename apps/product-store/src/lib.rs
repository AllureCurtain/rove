//! API-global ProductStore.
//!
//! Owns the product control-plane contracts (workspaces, sessions, messages,
//! controls, preferences, provider selections, reviews, attachments metadata)
//! and the SQLite catalog behind them. It holds no canonical runtime events:
//! transcripts are projected from each workspace's StateStore by `rove-api`.
//! `rove-api` re-exports everything here under `rove_api::product`.

pub mod attachment_paths;
mod canvas;
mod canvas_export;
mod canvas_store;
mod collaboration;
mod contracts;
pub mod cursor;
mod delivery;
pub mod delivery_export;
pub mod delivery_git;
mod delivery_store;
pub mod delivery_validation;
mod memory_procedures;
pub mod ownership;
pub mod pricing;
pub mod secret_patterns;
pub mod store;
pub mod text;
mod workbench;
mod workbench_control;

pub use canvas::*;
pub use canvas_export::{CanvasExportError, render_canvas_html};
pub use canvas_store::CanvasStore;
pub use collaboration::*;
pub use contracts::*;
pub use cursor::{
    ProductCursorError, ProductMessageSearchCursor, ProductSearchCursor, ProductSessionCursor,
    ProductTraceCursorPosition, SESSION_RANK_ARCHIVED, SESSION_RANK_LIVE,
};
pub use delivery::*;
pub use delivery_store::*;
pub use memory_procedures::*;
pub use workbench::*;
pub use workbench_control::WorkbenchControlStore;
