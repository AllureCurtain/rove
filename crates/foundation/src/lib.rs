//! `rove-foundation` — bottom-layer crate extracted from `rove-runtime`.
//!
//! Holds the serialized identity/lifecycle data and workspace-boundary types:
//! runtime identity, task types, durable stream events, sessions, secret
//! redaction, capability snapshots, workspace detection + path boundary,
//! prompt metadata, content hashing, agent leaf identities, MCP snapshot
//! records, environment ports + records, and the planning/execution lifecycle
//! records. Behaviour (engine loops, planning evaluation, tool execution,
//! MCP transport) stays in `rove-engine` — the execution-environment
//! port (`ExecutionEnvironment`, `WorkspaceFileSystem`, `ProcessHost`, the
//! `Local*`/`InMemory*` implementations) is a foundation concern because both
//! the engine and the tool layer dispatch through it.

pub mod agents_leaves;
pub mod approval_rules;
pub mod boundary;
pub mod capability;
pub mod compaction_facts;
pub mod environment;
pub mod environment_types;
pub mod events;
pub mod execution;
pub mod hashing;
pub mod mcp_types;
mod process_sandbox;
pub mod prompt_metadata;
pub mod root;
pub mod runtime_identity;
pub mod secret_patterns;
pub mod secrets;
pub mod selector;
pub mod session;
pub mod types;
pub mod user_input;

pub use agents_leaves::*;
pub use boundary::*;
pub use capability::*;
pub use compaction_facts::*;
pub use environment::*;
pub use environment_types::*;
pub use events::*;
pub use execution::*;
pub use hashing::*;
pub use mcp_types::*;
pub use prompt_metadata::{
    PromptBuildMetadata, estimate_message_tokens, estimate_messages_tokens, message_bytes,
    prompt_cache_key, prompt_hash, stable_hash, tool_signature,
};
pub use root::*;
pub use runtime_identity::*;
pub use selector::*;
pub use session::*;
pub use types::*;

pub mod text;
