//! Derivation of model-visible history items from the engine event stream.
//!
//! Instead of asking resume to heuristically
//! reclassify audit events, the engine derives every model-visible item once —
//! at the single choke point where durable trace lines are written — and
//! persists it explicitly as a `TraceEntry::History` line. The derivation
//! rules intentionally mirror `state::artifacts::RunArtifactRecorder` so the
//! trace history stream and the persisted snapshot stay reconcilable.
//!
//! Pure presentation/audit events yield no items and never reach a model
//! request, so the projected history holds model-visible content only.

use std::collections::{HashMap, HashSet};

use rove_core::history::HistoryItem;
use rove_core::{CallId, ToolExecutionMetadata, ToolExecutionStatus};
use rove_models::{InternalCallId, Message, ToolCallRef, ToolResultStatus};

use rove_foundation::events::StreamEvent;

#[derive(Debug)]
struct PendingTool {
    tool_use_id: Option<String>,
    internal_call_id: InternalCallId,
    name: String,
}

/// Stateful projector over one run's event stream.
///
/// Events must be fed in emission order; the returned items are the exact
/// model-visible additions the corresponding events represent.
#[derive(Debug, Default)]
pub(crate) struct HistoryProjector {
    user_message_emitted: bool,
    message_sequences: Vec<u64>,
    pending_tools: HashMap<CallId, PendingTool>,
    pending_hooks: HashSet<CallId>,
    pending_steers: HashMap<String, String>,
    pending_messages: HashMap<String, String>,
}

impl HistoryProjector {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn recorded(&mut self, item: &HistoryItem, seq: u64) {
        if matches!(item, HistoryItem::Message(_)) {
            self.message_sequences.push(seq);
        }
    }

    /// Project one event into zero or more model-visible history items.
    pub(crate) fn project(&mut self, event: &StreamEvent) -> Vec<HistoryItem> {
        match event {
            StreamEvent::RunStarted {
                user_message,
                content_blocks,
                ..
            } => {
                if self.user_message_emitted {
                    return Vec::new();
                }
                self.user_message_emitted = true;
                let mut message = Message::user(user_message.clone());
                message.content_blocks = content_blocks.clone();
                vec![HistoryItem::Message(message)]
            }
            StreamEvent::PromptCompacted {
                summary: Some(summary),
                state,
                ..
            } => {
                let Some(retain) = state.retained_history_messages else {
                    return Vec::new();
                };
                let covered = self.message_sequences.len().saturating_sub(retain);
                let cutoff = self.message_sequences[..covered]
                    .last()
                    .copied()
                    .unwrap_or(0);
                vec![HistoryItem::Compacted(rove_core::history::CompactedItem {
                    compacted_through_seq: Some(cutoff),
                    summary: summary.clone(),
                    covered_messages: u32::try_from(state.source_message_count).unwrap_or(u32::MAX),
                })]
            }
            StreamEvent::LlmMessage {
                full, tool_calls, ..
            } => {
                vec![HistoryItem::Message(assistant_message(full, tool_calls))]
            }
            // An accepted steer is not yet part of prompt history; only an
            // applied steer enters the model-visible conversation.
            StreamEvent::SteerAccepted { id, content } => {
                self.pending_steers.insert(id.clone(), content.clone());
                Vec::new()
            }
            StreamEvent::SteerApplied { id, content_blocks } => {
                match self.pending_steers.remove(id) {
                    Some(content) => {
                        let mut user = Message::user(content);
                        user.content_blocks.clone_from(content_blocks);
                        vec![HistoryItem::Message(user)]
                    }
                    None => Vec::new(),
                }
            }
            StreamEvent::MessageQueued { id, content } => {
                self.pending_messages.insert(id.clone(), content.clone());
                Vec::new()
            }
            StreamEvent::MessageAppliedCurrentRun { id, content_blocks } => {
                match self.pending_messages.remove(id) {
                    Some(content) => {
                        let mut user = Message::user(content);
                        user.content_blocks.clone_from(content_blocks);
                        vec![HistoryItem::Message(user)]
                    }
                    None => Vec::new(),
                }
            }
            StreamEvent::ToolCallStarted {
                hook,
                call_id,
                tool_use_id,
                name,
                ..
            } => {
                if hook.is_some() {
                    self.pending_hooks.insert(*call_id);
                    return Vec::new();
                }
                self.pending_tools.insert(
                    *call_id,
                    PendingTool {
                        tool_use_id: tool_use_id.clone(),
                        internal_call_id: internal_call_id_for(call_id),
                        name: name.clone(),
                    },
                );
                Vec::new()
            }
            StreamEvent::ToolCallCompleted { call_id, result } => {
                if self.pending_hooks.remove(call_id) {
                    return Vec::new();
                }
                let pending = self.pending_tools.remove(call_id);
                let message = Message::tool_with_status(
                    result.output.clone(),
                    pending.as_ref().and_then(|tool| tool.tool_use_id.clone()),
                    Some(
                        pending
                            .as_ref()
                            .map(|tool| tool.internal_call_id.clone())
                            .unwrap_or_else(|| internal_call_id_for(call_id)),
                    ),
                    pending.as_ref().map(|tool| tool.name.clone()),
                    canonical_status(&result.metadata.status),
                );
                vec![HistoryItem::Message(message)]
            }
            StreamEvent::ToolCallSkipped {
                hook: None,
                call_id,
                tool_use_id,
                name,
                reason,
                status,
            } => {
                let status = if *status == rove_foundation::events::ToolSkipStatus::Rejected {
                    ToolResultStatus::Rejected
                } else {
                    ToolResultStatus::Error
                };
                vec![HistoryItem::Message(Message::tool_with_status(
                    format!("Error: {reason}"),
                    tool_use_id.clone(),
                    Some(internal_call_id_for(call_id)),
                    Some(name.clone()),
                    status,
                ))]
            }
            StreamEvent::ToolCallFailed {
                call_id,
                error,
                metadata,
            } => {
                if self.pending_hooks.remove(call_id) {
                    return Vec::new();
                }
                let pending = self.pending_tools.remove(call_id);
                let message = Message::tool_with_status(
                    format!("Error: {error}"),
                    pending.as_ref().and_then(|tool| tool.tool_use_id.clone()),
                    Some(
                        pending
                            .as_ref()
                            .map(|tool| tool.internal_call_id.clone())
                            .unwrap_or_else(|| internal_call_id_for(call_id)),
                    ),
                    pending.as_ref().map(|tool| tool.name.clone()),
                    canonical_failure_status(metadata),
                );
                vec![HistoryItem::Message(message)]
            }
            _ => Vec::new(),
        }
    }
}

fn assistant_message(full: &str, tool_calls: &[ToolCallRef]) -> Message {
    if tool_calls.is_empty() {
        Message::assistant(full.to_string())
    } else {
        Message::assistant_with_tool_calls(full.to_string(), tool_calls.to_vec())
    }
}

fn internal_call_id_for(call_id: &CallId) -> InternalCallId {
    InternalCallId::new(call_id.to_string()).unwrap_or_else(|_| {
        InternalCallId::new(format!("runtime-call-{call_id}")).expect("runtime call id is bounded")
    })
}

fn canonical_status(status: &ToolExecutionStatus) -> ToolResultStatus {
    match status {
        ToolExecutionStatus::Ok => ToolResultStatus::Ok,
        ToolExecutionStatus::Rejected => ToolResultStatus::Rejected,
        ToolExecutionStatus::PartialSuccess => ToolResultStatus::Partial,
        ToolExecutionStatus::Error => ToolResultStatus::Error,
    }
}

fn canonical_failure_status(metadata: &ToolExecutionMetadata) -> ToolResultStatus {
    match metadata.status {
        ToolExecutionStatus::Rejected => ToolResultStatus::Rejected,
        ToolExecutionStatus::PartialSuccess => ToolResultStatus::Partial,
        _ => ToolResultStatus::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_core::ToolResult;
    use rove_models::{Role, Usage};

    fn llm_message_event(text: &str, calls: Vec<ToolCallRef>) -> StreamEvent {
        StreamEvent::LlmMessage {
            full: text.to_string(),
            usage: Usage::default(),
            tool_calls: calls,
            assistant_turn: None,
            aborted: false,
        }
    }

    fn ok_result(call_id: CallId) -> ToolResult {
        ToolResult {
            call_id,
            output: "file body".to_string(),
            mutations: Vec::new(),
            metadata: ToolExecutionMetadata::default(),
            envelope: None,
        }
    }

    /// The soul of the Phase 2 contract: replaying projected items must
    /// reproduce exactly the model-visible conversation the kernel held.
    #[test]
    fn projected_items_replay_into_the_kernel_conversation() {
        let mut projector = HistoryProjector::new();
        let started = StreamEvent::RunStarted {
            run_id: rove_foundation::types::RunId::new(),
            job_id: rove_foundation::types::JobId::new(),
            user_message: "fix the bug".to_string(),
            content_blocks: Vec::new(),
        };
        // Presentation-only noise that must not leak into history.
        let chunk = StreamEvent::LlmChunk {
            delta: "thi".to_string(),
        };
        let assistant = llm_message_event(
            "on it",
            vec![ToolCallRef {
                id: "call_1".to_string(),
                name: "fs_read".to_string(),
                args: serde_json::json!({"path": "a.rs"}),
            }],
        );
        let tool_started = StreamEvent::ToolCallStarted {
            hook: None,
            call_id: CallId::new(),
            tool_use_id: Some("call_1".to_string()),
            name: "fs_read".to_string(),
            args: serde_json::json!({"path": "a.rs"}),
        };
        let completed = CallId::new();
        let tool_completed = StreamEvent::ToolCallCompleted {
            call_id: completed,
            result: ok_result(completed),
        };
        let final_message = llm_message_event("done", Vec::new());

        let mut items = Vec::new();
        for event in [
            &started,
            &chunk,
            &assistant,
            &tool_started,
            &tool_completed,
            &final_message,
        ] {
            items.extend(projector.project(event));
        }

        let messages = rove_core::history::history_to_messages(&items);
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[0].content, "fix the bug");
        assert_eq!(messages[1].content, "on it");
        assert_eq!(messages[1].tool_calls.len(), 1);
        assert_eq!(messages[2].role, Role::Tool);
        assert_eq!(
            messages[2].internal_call_id,
            Some(rove_models::InternalCallId::new(completed.to_string()).unwrap())
        );
        assert_eq!(messages[3].content, "done");
    }

    /// A steer enters history exactly when it is applied, not when accepted.
    #[test]
    fn steer_enters_history_only_when_applied() {
        let mut projector = HistoryProjector::new();
        assert!(
            projector
                .project(&StreamEvent::RunStarted {
                    run_id: rove_foundation::types::RunId::new(),
                    job_id: rove_foundation::types::JobId::new(),
                    user_message: "goal".to_string(),
                    content_blocks: Vec::new(),
                })
                .len()
                == 1
        );
        assert!(
            projector
                .project(&StreamEvent::SteerAccepted {
                    id: "s-1".to_string(),
                    content: "also add tests".to_string(),
                })
                .is_empty()
        );
        let applied = projector.project(&StreamEvent::SteerApplied {
            content_blocks: Vec::new(),
            id: "s-1".to_string(),
        });
        assert_eq!(applied.len(), 1);

        let messages = rove_core::history::history_to_messages(&applied);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[0].content, "also add tests");
    }

    /// Failed tool calls still produce a canonical tool message so a resumed
    /// provider conversation stays structurally valid.
    #[test]
    fn failed_tool_calls_project_canonical_tool_messages() {
        let mut projector = HistoryProjector::new();
        let call = CallId::new();
        assert!(
            projector
                .project(&StreamEvent::ToolCallStarted {
                    hook: None,
                    call_id: call,
                    tool_use_id: None,
                    name: "shell".to_string(),
                    args: serde_json::json!({}),
                })
                .is_empty()
        );
        let failed = StreamEvent::ToolCallFailed {
            call_id: call,
            error: rove_core::ToolError::InvalidArgs {
                reason: "timeout".to_string(),
            },
            metadata: ToolExecutionMetadata::default(),
        };
        let messages = rove_core::history::history_to_messages(&projector.project(&failed));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, Role::Tool);
        assert!(messages[0].content.contains("timeout"));
        assert_eq!(
            messages[0].tool_result_status,
            Some(rove_models::ToolResultStatus::Error)
        );
    }

    /// Only the first run-start user message becomes history; duplicate
    /// lifecycle replays stay idempotent.
    #[test]
    fn run_start_is_idempotent() {
        let mut projector = HistoryProjector::new();
        let event = StreamEvent::RunStarted {
            run_id: rove_foundation::types::RunId::new(),
            job_id: rove_foundation::types::JobId::new(),
            user_message: "once".to_string(),
            content_blocks: Vec::new(),
        };
        assert_eq!(projector.project(&event).len(), 1);
        assert!(projector.project(&event).is_empty());
    }

    /// Delegated events are excluded from the parent's model-visible history:
    /// a wrapped tool call must never surface as a tool message in the parent
    /// conversation, or the parent model would see a subagent's work as its own.
    /// Only the top-level `delegate`/`task` tool result enters history.
    #[test]
    fn subagent_events_project_nothing_into_parent_history() {
        let mut projector = HistoryProjector::new();
        let parent_call = CallId::new();
        let child_call = CallId::new();
        let wrapped = |inner: StreamEvent| StreamEvent::SubagentEvent {
            parent_call_id: parent_call,
            event: Box::new(inner),
        };

        for event in [
            wrapped(StreamEvent::LlmChunk {
                delta: "child thinking".to_string(),
            }),
            wrapped(StreamEvent::LlmMessage {
                full: "child answer".to_string(),
                usage: Usage::default(),
                tool_calls: Vec::new(),
                assistant_turn: None,
                aborted: false,
            }),
            wrapped(StreamEvent::ToolCallStarted {
                hook: None,
                call_id: child_call,
                tool_use_id: None,
                name: "fs_read".to_string(),
                args: serde_json::json!({"path": "a.rs"}),
            }),
            wrapped(StreamEvent::ToolCallCompleted {
                call_id: child_call,
                result: ok_result(child_call),
            }),
        ] {
            assert!(
                projector.project(&event).is_empty(),
                "wrapped event must not project model-visible history"
            );
        }
    }
}
