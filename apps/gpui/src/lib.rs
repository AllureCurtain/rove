//! Shared GPUI rendering experiment with deterministic transcript fixtures.
#[cfg(target_family = "wasm")]
mod accessibility;
pub mod approval;
#[cfg(target_family = "wasm")]
mod catalog;
#[cfg(target_family = "wasm")]
mod chat;
pub mod conversation;
#[cfg(all(feature = "desktop", not(target_family = "wasm")))]
pub mod desktop;
pub mod generated;
mod host;
#[cfg(target_family = "wasm")]
mod job;
#[cfg(not(target_family = "wasm"))]
mod measure;
mod rich;
mod theme;
mod transcript;

pub use host::run;
