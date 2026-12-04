//! Built-in tools, tool executor pipeline, hooks, and input registration.
//!
//! Extracted from the runtime crate (the historic `runtime/src/tools/` tree).

pub mod apply_patch;
pub mod coding;
pub mod collaboration;
pub mod delegate;
pub mod echo;
pub mod executor;
pub mod fs;
pub mod history;
pub mod hooks;
pub mod mcp;
pub mod mcp_config;
pub mod mcp_proxy;
pub mod memory;
mod patch_preflight;
pub mod repository;
pub mod request_input;
pub mod review;
pub mod runtime_context;
pub mod search;
pub mod session_evidence;
pub mod shell;
#[doc(hidden)]
pub mod tool_input;
pub mod web_fetch;

pub use executor::Executor;
