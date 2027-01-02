use super::window::TurnWindow;
use std::collections::HashSet;
use std::ops::Range;

use rove_foundation::prompt_metadata::{
    PromptBuildMetadata, message_bytes, prompt_hash, stable_hash,
};
use rove_models::{Message, Role};

pub use rove_foundation::prompt_metadata::{estimate_message_tokens, estimate_messages_tokens};

/// Manages prompt construction and context budget.
///
/// Responsible for assembling the full prompt from:
/// - System prompt (from file)
/// - Memory context
/// - Conversation history
/// - Current user message
///
/// M0: Simple concatenation. M1+: budget-aware truncation/summarization.
pub struct ContextManager {
    system_prompt: String,
    history_limit: HistoryLimit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub soft_limit_tokens: usize,
    pub hard_limit_tokens: usize,
    pub reserved_tokens: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBuild {
    pub messages: Vec<Message>,
    pub token_estimate: usize,
    pub included_history_messages: usize,
    pub dropped_history_messages: usize,
    pub over_hard_limit: bool,
    pub auto_compaction_needed: bool,
    pub metadata: PromptBuildMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactionMode {
    None,
    Automatic,
    Degraded,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionDecision {
    pub mode: CompactionMode,
    pub circuit_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub consecutive_failures: u32,
    pub failure_threshold: u32,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            consecutive_failures: 0,
            failure_threshold: 3,
        }
    }
}

impl CompactionPolicy {
    pub fn decide(&self, context: &ContextBuild, budget: ContextBudget) -> CompactionDecision {
        if self.consecutive_failures >= self.failure_threshold.max(1) {
            return CompactionDecision {
                mode: CompactionMode::Disabled,
                circuit_open: true,
            };
        }

        if context.over_hard_limit {
            return CompactionDecision {
                mode: CompactionMode::Degraded,
                circuit_open: false,
            };
        }

        if context.auto_compaction_needed
            || context.token_estimate
                >= budget
                    .soft_limit_tokens
                    .saturating_sub(budget.reserved_tokens)
        {
            return CompactionDecision {
                mode: CompactionMode::Automatic,
                circuit_open: false,
            };
        }

        CompactionDecision {
            mode: CompactionMode::None,
            circuit_open: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryLimit {
    MessageCount(usize),
    TokenBudget(ContextBudget),
}

impl ContextManager {
    pub fn new(system_prompt: String) -> Self {
        Self {
            system_prompt,
            history_limit: HistoryLimit::MessageCount(20),
        }
    }

    pub fn with_max_history(system_prompt: String, max_history: usize) -> Self {
        Self {
            system_prompt,
            history_limit: HistoryLimit::MessageCount(max_history),
        }
    }

    pub fn with_token_budget(system_prompt: String, budget: ContextBudget) -> Self {
        Self {
            system_prompt,
            history_limit: HistoryLimit::TokenBudget(budget),
        }
    }

    /// Build the full message list to send to the LLM.
    pub fn build(
        &self,
        user_message: &str,
        working_memory: &[Message],
        history: &[Message],
    ) -> Vec<Message> {
        self.build_with_checkpoint(user_message, working_memory, None, history)
            .messages
    }

    pub fn build_with_checkpoint(
        &self,
        user_message: &str,
        working_memory: &[Message],
        compact_summary: Option<&str>,
        history: &[Message],
    ) -> ContextBuild {
        self.build_with_required_history(
            user_message,
            working_memory,
            compact_summary,
            history,
            &[],
        )
    }

    /// Build a prompt with a bounded recent suffix that must remain available
    /// for the next model turn. Planned steps use this for their in-flight
    /// model/tool round instead of placing volatile results in the stable
    /// working-memory prefix.
    pub fn build_with_required_history(
        &self,
        user_message: &str,
        working_memory: &[Message],
        compact_summary: Option<&str>,
        history: &[Message],
        required_history: &[Message],
    ) -> ContextBuild {
        let window = TurnWindow::new(Some(history.len()), &[]);
        self.build_turn(
            &window,
            Message::user(user_message),
            working_memory,
            compact_summary,
            history,
            required_history,
        )
    }

    /// Insert the task once, between inherited history and this task's turns.
    /// A window cursor only advances after a successful compaction.
    pub(crate) fn build_turn(
        &self,
        window: &TurnWindow,
        goal: Message,
        working_memory: &[Message],
        compact_summary: Option<&str>,
        history: &[Message],
        required_history: &[Message],
    ) -> ContextBuild {
        let stable_prefix_hash = self.stable_prefix_hash(working_memory, compact_summary);
        let history = &history[window.compacted.min(history.len())..];
        let mut prefix = vec![Message::system(self.system_prompt.clone())];
        prefix.extend_from_slice(working_memory);
        if let Some(summary) = compact_summary {
            prefix.push(compact_summary_message(summary));
        }
        let units = replay_safe_history_suffix_units(history);
        let mut start = units.first().map_or(history.len(), |unit| unit.start);
        let assemble = |start: usize| {
            let mut messages = prefix.clone();
            if let Some(goal_pos) = window.goal_position.filter(|&pos| window.compacted <= pos) {
                let split = goal_pos
                    .saturating_sub(window.compacted)
                    .clamp(start, history.len());
                messages.extend_from_slice(&history[start..split]);
                messages.push(goal.clone());
                messages.extend_from_slice(&history[split..]);
            } else {
                messages.extend_from_slice(&history[start..]);
            }
            messages.extend_from_slice(required_history);
            messages
        };
        let mut messages = assemble(start);
        let mut estimate = window.estimate(&messages);
        let mut over_hard_limit = false;
        let mut pressure = false;
        match self.history_limit {
            HistoryLimit::MessageCount(max_history) => {
                let limit = max_history.saturating_sub(required_history.len());
                if history.len() - start > limit {
                    start = units
                        .iter()
                        .find(|unit| history.len() - unit.start <= limit)
                        .map_or(history.len(), |unit| unit.start);
                    messages = assemble(start);
                    estimate = window.estimate(&messages);
                }
            }
            HistoryLimit::TokenBudget(budget) => {
                let soft = budget
                    .soft_limit_tokens
                    .saturating_sub(budget.reserved_tokens);
                let hard = budget
                    .hard_limit_tokens
                    .saturating_sub(budget.reserved_tokens);
                pressure = estimate >= soft;
                if estimate > soft.min(hard) {
                    let required = window.estimate(&assemble(history.len()));
                    let target = prompt_target_limit(budget, required);
                    let mut available = target.saturating_sub(required);
                    // Leave room for subsequent turns following a large compaction.
                    if available > 4096 {
                        available = available * 3 / 4;
                    }
                    start = history.len();
                    for unit in units.iter().rev() {
                        let cost = estimate_messages_tokens(&history[unit.clone()])
                            .saturating_mul(window.ratio)
                            .div_ceil(100);
                        if cost > available {
                            break;
                        }
                        available -= cost;
                        start = unit.start;
                    }
                    messages = assemble(start);
                    estimate = window.estimate(&messages);
                }
                over_hard_limit = estimate > hard;
            }
        }
        let included = history.len() - start + required_history.len();
        let metadata =
            self.build_metadata(&messages, estimate, included, start, &stable_prefix_hash);
        ContextBuild {
            messages,
            token_estimate: estimate,
            included_history_messages: included,
            dropped_history_messages: start,
            over_hard_limit,
            auto_compaction_needed: pressure || start > 0,
            metadata,
        }
    }

    /// Append a trusted runtime-owned role instruction to the stable prefix.
    pub fn append_system_prompt(&mut self, instructions: &str) {
        self.system_prompt.push_str("\n\n");
        self.system_prompt.push_str(instructions);
    }

    /// Get the system prompt.
    pub(crate) fn soft_limit(&self) -> Option<usize> {
        match self.history_limit {
            HistoryLimit::TokenBudget(budget) => Some(
                budget
                    .soft_limit_tokens
                    .saturating_sub(budget.reserved_tokens),
            ),
            HistoryLimit::MessageCount(_) => None,
        }
    }

    pub fn system_prompt(&self) -> &str {
        &self.system_prompt
    }

    fn build_metadata(
        &self,
        messages: &[Message],
        token_estimate: usize,
        included_history_messages: usize,
        dropped_history_messages: usize,
        stable_prefix_hash: &str,
    ) -> PromptBuildMetadata {
        PromptBuildMetadata {
            prompt_hash: prompt_hash(messages),
            stable_prefix_hash: stable_prefix_hash.to_string(),
            workspace_fingerprint: String::new(),
            tool_signature: String::new(),
            token_estimate,
            included_history_messages,
            dropped_history_messages,
            system_prompt_bytes: self.system_prompt.len(),
            stable_prefix_bytes: messages
                .iter()
                .take_while(|message| message.role == Role::System)
                .map(message_bytes)
                .sum(),
            history_bytes: messages
                .iter()
                .filter(|message| matches!(message.role, Role::Assistant | Role::Tool))
                .map(message_bytes)
                .sum(),
            total_bytes: messages.iter().map(message_bytes).sum(),
            referenced_tool_results: messages
                .iter()
                .filter(|message| {
                    message.role == Role::Tool
                        && message.content.starts_with("[tool result reference]")
                })
                .count(),
            prompt_cache_key: None,
            compact_boundary_seq: None,
            cache_key_anchor: None,
            cache_break_reason: None,
            // Bounded pruning facts belong to the compaction probe's request,
            // not to the prompt window, so the builder starts them empty and the
            // loops record them after a probe actually ran.
            pruned_tool_results: 0,
            pruned_payload_bytes: 0,
            pruned_excerpt_bytes: 0,
            pruned_omitted_messages: 0,
            pruned_omitted_bytes: 0,
            pruned_payload_digests: Vec::new(),
            pruning_policy: None,
        }
    }

    fn stable_prefix_hash(
        &self,
        working_memory: &[Message],
        compact_summary: Option<&str>,
    ) -> String {
        if working_memory.is_empty() && compact_summary.is_none() {
            return stable_hash(&self.system_prompt);
        }
        stable_hash(
            &serde_json::json!({
                "system_prompt": self.system_prompt,
                "working_memory": working_memory,
                "compact_summary": compact_summary,
            })
            .to_string(),
        )
    }
}

pub(crate) fn replay_safe_history_suffix_units(history: &[Message]) -> Vec<Range<usize>> {
    let mut units = Vec::new();
    let mut index = 0;

    while index < history.len() {
        let message = &history[index];
        if message.role == Role::Assistant && !message.tool_calls.is_empty() {
            let start = index;
            index += 1;

            let mut result_ids = HashSet::new();
            let mut valid_results = true;
            while index < history.len()
                && history[index].role == Role::Tool
                && history[index].tool_call_id.is_some()
            {
                let result_id = history[index].tool_call_id.as_deref().unwrap_or_default();
                valid_results &=
                    !result_id.trim().is_empty() && result_ids.insert(result_id.to_string());
                index += 1;
            }

            let mut call_ids = HashSet::new();
            let valid_calls = message
                .tool_calls
                .iter()
                .all(|call| !call.id.trim().is_empty() && call_ids.insert(call.id.clone()));
            if valid_calls && valid_results && call_ids == result_ids {
                units.push(start..index);
            }
            continue;
        }

        if message.role == Role::Tool && message.tool_call_id.is_some() {
            index += 1;
            continue;
        }

        units.push(index..index + 1);
        index += 1;
    }

    let mut suffix = Vec::new();
    let mut expected_end = history.len();
    for unit in units.into_iter().rev() {
        if unit.end != expected_end {
            break;
        }
        expected_end = unit.start;
        suffix.push(unit);
    }
    suffix.reverse();
    suffix
}

pub fn session_summary_message(summary: &str) -> Message {
    Message::system(format!("Session summary: {summary}"))
}

pub fn compact_summary_message(summary: &str) -> Message {
    Message::user(format!("Compact summary: {summary}"))
}

pub fn durable_memory_message(index: &str) -> Message {
    Message::system(format!("Durable memory:\n{}", index.trim_end()))
}

fn prompt_target_limit(budget: ContextBudget, required_tokens: usize) -> usize {
    let hard_available = budget
        .hard_limit_tokens
        .saturating_sub(budget.reserved_tokens);
    let soft_available = budget
        .soft_limit_tokens
        .saturating_sub(budget.reserved_tokens);
    hard_available.min(soft_available.max(required_tokens))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_models::{ContentBlock, ToolCallRef};

    fn parallel_native_tool_round() -> Vec<Message> {
        vec![
            Message::assistant_with_tool_calls(
                "parallel tools",
                vec![
                    ToolCallRef {
                        id: "call-a".to_string(),
                        name: "tool_a".to_string(),
                        args: serde_json::json!({}),
                    },
                    ToolCallRef {
                        id: "call-b".to_string(),
                        name: "tool_b".to_string(),
                        args: serde_json::json!({}),
                    },
                ],
            ),
            Message::tool("result a", Some("call-a".to_string())),
            Message::tool("result b", Some("call-b".to_string())),
        ]
    }

    #[test]
    fn estimate_message_tokens_counts_structured_tool_calls() {
        let plain = Message::assistant("");
        let with_tool_call = Message::assistant_with_tool_calls(
            "",
            vec![ToolCallRef {
                id: "toolu_1".to_string(),
                name: "echo".to_string(),
                args: serde_json::json!({
                    "message": "this argument text must count against context budget"
                }),
            }],
        );

        assert!(estimate_message_tokens(&with_tool_call) > estimate_message_tokens(&plain));
    }

    #[test]
    fn message_count_history_limit_keeps_native_tool_rounds_atomic() {
        let round = parallel_native_tool_round();
        let mut history = vec![Message::user("older")];
        history.extend(round.clone());

        let too_small = ContextManager::with_max_history("system".to_string(), 2)
            .build_with_checkpoint("current", &[], None, &history);
        assert_eq!(too_small.included_history_messages, 0);
        assert_eq!(too_small.dropped_history_messages, history.len());
        assert_eq!(
            too_small.messages,
            vec![Message::system("system"), Message::user("current")]
        );

        let exact = ContextManager::with_max_history("system".to_string(), round.len())
            .build_with_checkpoint("current", &[], None, &history);
        assert_eq!(exact.included_history_messages, round.len());
        assert_eq!(exact.dropped_history_messages, 1);
        assert_eq!(&exact.messages[1..=round.len()], round.as_slice());
    }

    #[test]
    fn token_history_limit_keeps_native_tool_rounds_atomic() {
        let round = parallel_native_tool_round();
        let required_tokens =
            estimate_messages_tokens(&[Message::system("system"), Message::user("current")]);
        let partial_round_limit = required_tokens + estimate_messages_tokens(&round[1..]);
        let too_small = ContextManager::with_token_budget(
            "system".to_string(),
            ContextBudget {
                soft_limit_tokens: partial_round_limit,
                hard_limit_tokens: partial_round_limit,
                reserved_tokens: 0,
            },
        )
        .build_with_checkpoint("current", &[], None, &round);
        assert_eq!(too_small.included_history_messages, 0);
        assert_eq!(too_small.dropped_history_messages, round.len());
        assert!(
            too_small
                .messages
                .iter()
                .all(|message| { message.role != Role::Tool && message.tool_calls.is_empty() })
        );

        let complete_round_limit = required_tokens + estimate_messages_tokens(&round);
        let exact = ContextManager::with_token_budget(
            "system".to_string(),
            ContextBudget {
                soft_limit_tokens: complete_round_limit,
                hard_limit_tokens: complete_round_limit,
                reserved_tokens: 0,
            },
        )
        .build_with_checkpoint("current", &[], None, &round);
        assert_eq!(exact.included_history_messages, round.len());
        assert_eq!(&exact.messages[1..=round.len()], round.as_slice());
    }

    #[test]
    fn history_selection_drops_an_incomplete_native_tool_round() {
        let mut incomplete = parallel_native_tool_round();
        incomplete.pop();

        let built = ContextManager::with_max_history("system".to_string(), 20)
            .build_with_checkpoint("current", &[], None, &incomplete);

        assert_eq!(built.included_history_messages, 0);
        assert_eq!(built.dropped_history_messages, incomplete.len());
        assert_eq!(
            built.messages,
            vec![Message::system("system"), Message::user("current")]
        );
    }

    #[test]
    fn history_selection_preserves_compatibility_tool_results_without_ids() {
        let compatibility_result = Message::tool("compatibility result", None);
        let history = vec![
            Message::assistant("compatibility call"),
            compatibility_result.clone(),
        ];

        let built = ContextManager::with_max_history("system".to_string(), 1)
            .build_with_checkpoint("current", &[], None, &history);

        assert_eq!(built.included_history_messages, 1);
        assert_eq!(built.dropped_history_messages, 1);
        assert_eq!(built.messages[1], compatibility_result);
    }

    #[test]
    fn history_selection_keeps_a_safe_suffix_after_an_invalid_round() {
        let mut history = parallel_native_tool_round();
        history.pop();
        history.push(Message::assistant("safe suffix"));

        let built = ContextManager::with_max_history("system".to_string(), 20)
            .build_with_checkpoint("current", &[], None, &history);

        assert_eq!(built.included_history_messages, 1);
        assert_eq!(built.dropped_history_messages, history.len() - 1);
        assert_eq!(built.messages[1], Message::assistant("safe suffix"));
    }

    #[test]
    fn build_metadata_matches_prompt_and_history_selection() {
        let context = ContextManager::with_max_history("system".to_string(), 1);
        let history = vec![Message::user("old"), Message::assistant("new")];

        let built = context.build_with_checkpoint("current", &[], None, &history);

        assert_eq!(
            built.metadata.prompt_hash,
            rove_foundation::prompt_metadata::prompt_hash(&built.messages)
        );
        assert_eq!(
            built.metadata.stable_prefix_hash,
            rove_foundation::prompt_metadata::stable_hash("system")
        );
        assert_eq!(built.metadata.token_estimate, built.token_estimate);
        assert_eq!(built.metadata.included_history_messages, 1);
        assert_eq!(built.metadata.dropped_history_messages, 1);
        assert!(built.metadata.workspace_fingerprint.is_empty());
        assert!(built.metadata.tool_signature.is_empty());
        assert!(built.metadata.prompt_cache_key.is_none());
    }

    #[test]
    fn stable_prefix_hash_changes_with_memory_and_compact_summary() {
        let context = ContextManager::with_max_history("system".to_string(), 4);
        let first_memory = vec![Message::system("Durable memory:\none")];
        let second_memory = vec![Message::system("Durable memory:\ntwo")];

        let first = context.build_with_checkpoint("first", &first_memory, Some("summary"), &[]);
        let second = context.build_with_checkpoint("second", &second_memory, Some("summary"), &[]);
        let third =
            context.build_with_checkpoint("third", &second_memory, Some("new summary"), &[]);

        assert_ne!(
            first.metadata.stable_prefix_hash,
            second.metadata.stable_prefix_hash
        );
        assert_ne!(
            second.metadata.stable_prefix_hash,
            third.metadata.stable_prefix_hash
        );
    }

    #[test]
    fn context_manager_keeps_stable_prefix_on_repeated_builds() {
        let context = ContextManager::with_max_history("system".to_string(), 4);
        let working_memory = vec![Message::system("Durable memory:\nproject facts")];

        let first =
            context.build_with_checkpoint("first", &working_memory, Some("stable summary"), &[]);
        let second =
            context.build_with_checkpoint("second", &working_memory, Some("stable summary"), &[]);

        assert!(first.messages.iter().any(|msg| msg.content == "system"));
        assert!(
            first
                .messages
                .iter()
                .any(|msg| msg.content == "Durable memory:\nproject facts")
        );
        assert!(
            first
                .messages
                .iter()
                .any(|msg| msg.content == "Compact summary: stable summary")
        );
        assert!(second.messages.iter().any(|msg| msg.content == "system"));
        assert!(
            second
                .messages
                .iter()
                .any(|msg| msg.content == "Durable memory:\nproject facts")
        );
        assert!(
            second
                .messages
                .iter()
                .any(|msg| msg.content == "Compact summary: stable summary")
        );
        assert_eq!(
            first.metadata.stable_prefix_hash,
            second.metadata.stable_prefix_hash
        );
    }

    fn artifact_result(call: &str, content: &str, artifact: &str) -> Vec<Message> {
        let mut result = Message::tool(content, Some(call.to_string()));
        result.content_blocks = vec![
            ContentBlock::text(content),
            ContentBlock::RichReference {
                kind: "tool_artifact".to_string(),
                reference: artifact.to_string(),
                mime_type: Some("text/plain".to_string()),
                title: Some(format!("{} bytes sha256:abc", content.len())),
            },
        ];
        vec![
            Message::assistant_with_tool_calls(
                "",
                vec![ToolCallRef {
                    id: call.to_string(),
                    name: "read_file".to_string(),
                    args: serde_json::json!({"path":"Cargo.toml"}),
                }],
            ),
            result,
        ]
    }

    #[test]
    fn duplicate_artifacts_preserve_the_existing_prefix_without_pressure() {
        let mut history = artifact_result(
            "call-a",
            "full old payload",
            "art_shared_shared_shared_shared_shared12",
        );
        history.extend(artifact_result(
            "call-b",
            "full current payload",
            "art_shared_shared_shared_shared_shared12",
        ));
        let context = ContextManager::with_max_history("system".to_string(), 8)
            .build_with_checkpoint("continue", &[], None, &history);
        let tools = context
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0].content, "full old payload");
        assert_eq!(tools[1].content, "full current payload");
        assert_eq!(context.metadata.referenced_tool_results, 0);
        assert_eq!(
            context.metadata.total_bytes,
            context.messages.iter().map(message_bytes).sum::<usize>()
        );

        let replay = ContextManager::with_max_history("system".to_string(), 8)
            .build_with_checkpoint("continue", &[], None, &history);
        assert_eq!(
            serde_json::to_vec(&context.messages).unwrap(),
            serde_json::to_vec(&replay.messages).unwrap()
        );
    }

    #[test]
    fn unique_older_artifact_stays_inline() {
        let mut history = artifact_result(
            "call-a",
            "unique old payload",
            "art_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        history.extend(artifact_result(
            "call-b",
            "current payload",
            "art_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ));
        let context = ContextManager::with_max_history("system".to_string(), 8)
            .build_with_checkpoint("continue", &[], None, &history);
        let tools = context
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tools[0].content, "unique old payload");
        assert_eq!(tools[1].content, "current payload");
        assert_eq!(context.metadata.referenced_tool_results, 0);
    }

    #[test]
    fn every_result_in_the_current_parallel_tool_round_stays_inline() {
        let mut history =
            artifact_result("old", "old payload", "art_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        history.push(Message::assistant_with_tool_calls(
            "",
            vec![
                ToolCallRef {
                    id: "batch-a".to_string(),
                    name: "read_file".to_string(),
                    args: serde_json::json!({"path":"a"}),
                },
                ToolCallRef {
                    id: "batch-b".to_string(),
                    name: "read_file".to_string(),
                    args: serde_json::json!({"path":"b"}),
                },
            ],
        ));
        for (call, content, artifact) in [
            (
                "batch-a",
                "current a",
                "art_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            ),
            (
                "batch-b",
                "current b",
                "art_cccccccccccccccccccccccccccccccc",
            ),
        ] {
            let mut result = Message::tool(content, Some(call.to_string()));
            result.content_blocks = vec![
                ContentBlock::text(content),
                ContentBlock::RichReference {
                    kind: "tool_artifact".to_string(),
                    reference: artifact.to_string(),
                    mime_type: Some("text/plain".to_string()),
                    title: None,
                },
            ];
            history.push(result);
        }

        let context = ContextManager::with_max_history("system".to_string(), 10)
            .build_with_checkpoint("continue", &[], None, &history);
        let tools = context
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>();
        assert_eq!(tools[0], "old payload");
        assert_eq!(&tools[1..], &["current a", "current b"]);
    }

    #[test]
    fn goal_position_none_does_not_duplicate_goal() {
        let context = ContextManager::with_max_history("system".to_string(), 10);
        let window = TurnWindow::new(None, &[]);
        let history = vec![
            Message::user("resumed goal"),
            Message::assistant("working on it"),
        ];

        let built = context.build_turn(
            &window,
            Message::user("resumed goal"),
            &[],
            None,
            &history,
            &[],
        );

        let user_count = built
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .count();
        assert_eq!(user_count, 1);
        assert_eq!(
            built.messages,
            vec![
                Message::system("system"),
                Message::user("resumed goal"),
                Message::assistant("working on it"),
            ]
        );
    }

    #[test]
    fn compacted_past_goal_position_does_not_reinsert_goal() {
        let context = ContextManager::with_max_history("system".to_string(), 10);
        let mut window = TurnWindow::new(Some(1), &[]);
        window.compacted = 2;
        let history = vec![
            Message::user("prior turn"),
            Message::assistant("prior reply"),
            Message::assistant("current reply"),
        ];

        let built = context.build_turn(
            &window,
            Message::user("current goal"),
            &[],
            Some("compacted summary"),
            &history,
            &[],
        );

        assert!(
            !built
                .messages
                .iter()
                .any(|m| m.role == Role::User && m.content == "current goal")
        );
        assert_eq!(
            built.messages,
            vec![
                Message::system("system"),
                compact_summary_message("compacted summary"),
                Message::assistant("current reply"),
            ]
        );
    }

    #[test]
    fn high_window_ratio_tightens_retained_tail_selection() {
        let unit_a = Message::assistant("a".repeat(200));
        let unit_b = Message::assistant("b".repeat(200));
        let unit_c = Message::assistant("c".repeat(200));
        let history = vec![unit_a.clone(), unit_b, unit_c];
        let required_tokens =
            estimate_messages_tokens(&[Message::system("system"), Message::user("goal")]);
        let unit_tokens = estimate_message_tokens(&unit_a);
        // Three units exceed the budget so both windows enter tail selection:
        // ratio=100 retains 2 units, while ratio=200 doubles each unit's cost
        // and retains only 1.
        let budget = ContextBudget {
            soft_limit_tokens: required_tokens + unit_tokens * 2,
            hard_limit_tokens: required_tokens + unit_tokens * 2,
            reserved_tokens: 0,
        };
        let context = ContextManager::with_token_budget("system".to_string(), budget);

        let window_100 = TurnWindow::new(Some(history.len()), &[]);
        let built_100 =
            context.build_turn(&window_100, Message::user("goal"), &[], None, &history, &[]);
        assert_eq!(built_100.included_history_messages, 2);
        assert_eq!(built_100.dropped_history_messages, 1);

        let mut window_200 = TurnWindow::new(Some(history.len()), &[]);
        window_200.ratio = 200;
        let built_200 =
            context.build_turn(&window_200, Message::user("goal"), &[], None, &history, &[]);
        assert_eq!(built_200.included_history_messages, 1);
        assert_eq!(built_200.dropped_history_messages, 2);
    }
}
