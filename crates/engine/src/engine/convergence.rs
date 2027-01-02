//! Deterministic loop convergence guards: stall/oscillation/reread detection,
//! budget approaching nudges, and bounded `stop` command hook verification.

use std::collections::{HashMap, HashSet};

use async_stream::stream;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::engine::run_loop::LoopContext;
use crate::engine::tool_turn::{
    ToolAction, ToolExecutionRecord, ToolTurnItem, ToolTurnOutcome, run_tool_turn,
    workspace_target_paths,
};
use rove_core::{CallId, KernelFinalAction, KernelState, KernelToolTurnItem};
use rove_foundation::events::{CommandHookInvocation, CommandHookPhase, StreamEvent};
use rove_foundation::execution::{ExecutionBudgetLimits, ExecutionBudgetUsage};
use rove_foundation::hashing::structured_hash;
use rove_foundation::prompt_metadata::stable_hash;
use rove_foundation::types::{Message, RunMode, ToolCallAction};

const MAX_STALL_WARNINGS: u8 = 2;
const MAX_STOP_ATTEMPTS: u8 = 2;
const MAX_STOP_FEEDBACK_CHARS: usize = 4_096;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StopHookDecision {
    pub prevent_continuation: Option<String>,
    pub blocking_feedback: Option<String>,
}

/// Deterministic post-tool and pre-finalization convergence state for one run.
#[derive(Debug, Default)]
pub(super) struct Convergence {
    pub truncated: bool,
    pub continuations: u8,
    versions: HashMap<String, HashSet<String>>,
    last_reads: HashMap<String, (String, usize, usize)>,
    oscillation_detected: bool,
    useless_reread_detected: bool,
    last_verification_exit_code: Option<i32>,
    last_failure_signature: Option<Vec<(String, String, String)>>,
    failure_streak: u32,
    warnings: u8,
    progress_counter: u64,
    progress_at_warning: u64,
    closing: bool,
    stop_attempts: u8,
    stop_feedback: HashSet<String>,
}

impl Convergence {
    pub(super) fn observe(&mut self, event: &StreamEvent) {
        let StreamEvent::ToolCallCompleted { result, .. } = event else {
            return;
        };

        if let Some(code) = result.metadata.verification_exit_code {
            self.versions.clear();
            self.last_verification_exit_code = Some(code);
        }

        if !result.mutations.is_empty() {
            for change in &result.mutations {
                self.last_reads.remove(&change.path);
                let seen = self.versions.entry(change.path.clone()).or_default();
                if let Some(before) = &change.before_version {
                    seen.insert(before.clone());
                }
                let is_new_version = match &change.after_version {
                    Some(after) => {
                        if seen.contains(after) {
                            self.oscillation_detected = true;
                            false
                        } else {
                            seen.insert(after.clone());
                            true
                        }
                    }
                    None => true,
                };
                if is_new_version {
                    self.progress_counter = self.progress_counter.saturating_add(1);
                }
            }
            return;
        }

        for obs in &result.metadata.observed_files {
            let key = (obs.version.clone(), obs.byte_start, obs.byte_end);
            if self.last_reads.get(&obs.path) == Some(&key) {
                self.useless_reread_detected = true;
            } else {
                self.last_reads.insert(obs.path.clone(), key);
                self.progress_counter = self.progress_counter.saturating_add(1);
            }
        }
    }

    pub(super) fn after_tools(
        &mut self,
        state: &mut KernelState,
        outcome: &ToolTurnOutcome,
        usage: &ExecutionBudgetUsage,
        limits: &ExecutionBudgetLimits,
    ) {
        let failed_sigs: Vec<(String, String, String)> = outcome
            .records
            .iter()
            .filter_map(normalized_failure_signature)
            .collect();

        if failed_sigs.is_empty() {
            self.last_failure_signature = None;
            self.failure_streak = 0;
        } else if self.last_failure_signature.as_ref() == Some(&failed_sigs) {
            self.failure_streak = self.failure_streak.saturating_add(1);
        } else {
            self.last_failure_signature = Some(failed_sigs);
            self.failure_streak = 1;
        }

        let oscillation = std::mem::take(&mut self.oscillation_detected);
        let useless_reread = std::mem::take(&mut self.useless_reread_detected);
        let repeated_failure = self.failure_streak >= 3;

        if (repeated_failure || oscillation || useless_reread) && self.warnings < MAX_STALL_WARNINGS
        {
            if self.warnings == 0 {
                let mut reasons = Vec::new();
                if repeated_failure {
                    reasons.push("identical tool failure repeated 3+ times");
                }
                if useless_reread {
                    reasons.push("identical unmodified file byte range re-read");
                }
                if oscillation {
                    reasons.push("file reverted to an earlier unverified version");
                }
                let verification_note = self
                    .last_verification_exit_code
                    .map_or_else(String::new, |code| {
                        format!(" (latest verification exit_code={code})")
                    });
                state.history.push(Message::user(format!(
                    "Observed stall ({}){}: change your approach, inspect different evidence or edit differently, or explain the concrete blocker.",
                    reasons.join("; "),
                    verification_note
                )));
                self.warnings = 1;
                self.progress_at_warning = self.progress_counter;
            } else if self.warnings == 1 && self.progress_counter == self.progress_at_warning {
                state.history.push(Message::user(
                    "No new file mutation version or new observation occurred since the previous stall warning. Summarize your completed progress and remaining blockers and finish.".to_string(),
                ));
                self.warnings = 2;
            }
        }

        if !self.closing && budget_approaching(usage, limits) {
            self.closing = true;
            state.history.push(Message::user(
                "Budget is running low. Stop starting new investigations, finish current work, and summarize completed changes, verification status, and remaining blockers.".to_string(),
            ));
        }
    }

    pub(super) fn stop_checks<'a>(
        &'a mut self,
        ctx: &'a LoopContext<'a>,
        state: &'a mut KernelState,
        plan_mode_active: bool,
        cancel: CancellationToken,
    ) -> BoxStream<'a, KernelToolTurnItem<StreamEvent, KernelFinalAction>> {
        Box::pin(stream! {
            let hooks = ctx.hooks.commands().stop.clone();
            if ctx.run_mode == RunMode::Review
                || plan_mode_active
                || hooks.is_empty()
                || self.stop_attempts >= MAX_STOP_ATTEMPTS
            {
                return;
            }
            self.stop_attempts = self.stop_attempts.saturating_add(1);

            for hook in hooks {
                if !ctx.tool_budget.try_reserve(1) {
                    return;
                }
                let mut tool_ctx = ctx.tool_turn_context(cancel.clone());
                tool_ctx.hooks = ctx.hooks.without_commands();
                let call_id = CallId::new();
                let call = ToolCallAction {
                    call_id,
                    tool_use_id: None,
                    name: "run_shell".to_string(),
                    args: hook.args(),
                };
                let mut turn = run_tool_turn(tool_ctx, ToolAction::Call(call));
                let mut decision = None;
                let mut released = false;

                while let Some(item) = turn.next().await {
                    match item {
                        ToolTurnItem::Event(mut event) => {
                            match &mut event {
                                StreamEvent::ToolCallStarted { hook, .. } => {
                                    *hook = Some(CommandHookInvocation {
                                        parent_call_id: call_id,
                                        phase: CommandHookPhase::Stop,
                                    });
                                }
                                StreamEvent::ToolCallSkipped { hook, .. } => {
                                    *hook = Some(CommandHookInvocation {
                                        parent_call_id: call_id,
                                        phase: CommandHookPhase::Stop,
                                    });
                                    if !released {
                                        ctx.tool_budget.release_unexecuted(1);
                                        released = true;
                                    }
                                }
                                StreamEvent::ToolCallCompleted { result, .. } => {
                                    decision = Some(parse_stop_hook_receipt(&result.output));
                                }
                                _ => {}
                            }
                            yield KernelToolTurnItem::Event(event);
                        }
                        ToolTurnItem::Cancelled => {
                            if !released {
                                ctx.tool_budget.release_unexecuted(1);
                            }
                            yield KernelToolTurnItem::Cancelled;
                            return;
                        }
                        ToolTurnItem::Finished(_) => {}
                    }
                }

                let Some(decision) = decision else {
                    continue;
                };
                if let Some(message) = decision.prevent_continuation {
                    yield KernelToolTurnItem::Event(StreamEvent::ModelStatus {
                        status: "prevent_continuation".into(),
                        message,
                    });
                    yield KernelToolTurnItem::Finished(KernelFinalAction::Complete);
                    return;
                }
                if let Some(text) = decision.blocking_feedback
                    && ctx.shared.available()
                    && self.stop_feedback.insert(stable_hash(&text))
                {
                    state.history.push(Message::user(format!(
                        "Stop hook verification failed (stop_hook_active = true). Fix the reported issue before finishing:\n{text}"
                    )));
                    yield KernelToolTurnItem::Finished(KernelFinalAction::Continue);
                    return;
                }
            }

            yield KernelToolTurnItem::Finished(KernelFinalAction::Complete);
        })
    }
}

fn normalized_failure_signature(record: &ToolExecutionRecord) -> Option<(String, String, String)> {
    if let Some(reason) = &record.error_reason {
        let target = normalized_target_or_cmd_hash(&record.call);
        let kind = normalized_error_kind(reason);
        return Some((record.call.name.clone(), target, kind));
    }

    if record.call.name == "run_shell"
        && let Ok(receipt) = serde_json::from_str::<Value>(&record.history_output)
    {
        let exit_code = receipt.get("exit_code").and_then(Value::as_i64);
        let success = receipt.get("success").and_then(Value::as_bool);
        let failed =
            success == Some(false) || (receipt.get("exit_code").is_some() && exit_code != Some(0));
        if failed {
            let target = normalized_target_or_cmd_hash(&record.call);
            let status = format!(
                "exit:{}",
                exit_code.map_or_else(|| "none".to_string(), |code| code.to_string())
            );
            return Some((record.call.name.clone(), target, status));
        }
    }

    None
}

fn normalized_target_or_cmd_hash(call: &ToolCallAction) -> String {
    if call.name == "run_shell"
        && let Some(command) = call.args.get("command").and_then(Value::as_str)
    {
        return stable_hash(&format!("cmd:{}", command.trim()));
    }
    let targets = workspace_target_paths(&ToolAction::Call(call.clone()));
    if !targets.is_empty() {
        return stable_hash(&format!("targets:{}", targets.join("\u{1f}")));
    }
    structured_hash("tool_args", &call.args)
}

fn normalized_error_kind(reason: &str) -> String {
    let trimmed = reason.trim();
    if trimmed.starts_with("Tool timed out") {
        return "timeout".to_string();
    }
    trimmed
        .split(':')
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_lowercase()
}

fn budget_approaching(usage: &ExecutionBudgetUsage, limits: &ExecutionBudgetLimits) -> bool {
    limits
        .max_model_turns
        .is_some_and(|n| n > 2 && usage.model_turns.saturating_add(2) >= n)
        || limits
            .max_total_tokens
            .is_some_and(|n| n > 0 && usage.total_tokens >= n.saturating_sub(n / 10))
        || limits
            .max_active_time_ms
            .is_some_and(|n| n > 0 && usage.active_execution_ms >= n.saturating_sub(n / 10))
        || limits
            .max_wall_time_ms
            .is_some_and(|n| n > 0 && usage.wall_time_ms >= n.saturating_sub(n / 10))
}

pub(super) fn parse_stop_hook_receipt(output: &str) -> StopHookDecision {
    let Ok(receipt) = serde_json::from_str::<Value>(output) else {
        return StopHookDecision::default();
    };
    let stdout = receipt.get("stdout").and_then(Value::as_str).unwrap_or("");
    let stderr = receipt.get("stderr").and_then(Value::as_str).unwrap_or("");
    let exit_code = receipt.get("exit_code").and_then(Value::as_i64);
    let success = receipt.get("success").and_then(Value::as_bool);

    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(stdout.trim()) {
        let prevent_continuation =
            (obj.get("prevent_continuation").and_then(Value::as_bool) == Some(true)).then(|| {
                obj.get("reason")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| "stop hook prevented continuation".to_string())
            });
        let blocking_feedback = obj
            .get("blocking_feedback")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| bounded_chars(s, MAX_STOP_FEEDBACK_CHARS));
        return StopHookDecision {
            prevent_continuation,
            blocking_feedback,
        };
    }

    let failed =
        (receipt.get("exit_code").is_some() && exit_code != Some(0)) || success == Some(false);
    if !failed {
        return StopHookDecision::default();
    }

    let stderr = stderr.trim();
    let stdout = stdout.trim();
    let combined = match (stderr.is_empty(), stdout.is_empty()) {
        (false, false) => format!("{stderr}\n{stdout}"),
        (false, true) => stderr.to_string(),
        (true, false) => stdout.to_string(),
        (true, true) => format!(
            "stop hook exited with status {}",
            exit_code.map_or_else(|| "unknown".to_string(), |code| code.to_string())
        ),
    };
    StopHookDecision {
        prevent_continuation: None,
        blocking_feedback: Some(bounded_chars(&combined, MAX_STOP_FEEDBACK_CHARS)),
    }
}

fn bounded_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::{Convergence, StopHookDecision, parse_stop_hook_receipt};
    use crate::engine::tool_turn::{ToolExecutionRecord, ToolTurnOutcome};
    use rove_core::{
        CallId, FileObservationFact, KernelState, ToolExecutionMetadata, ToolExecutionStatus,
        ToolMutation, ToolMutationOperation, ToolResult,
    };
    use rove_foundation::events::StreamEvent;
    use rove_foundation::execution::{ExecutionBudgetLimits, ExecutionBudgetUsage};
    use rove_foundation::types::ToolCallAction;

    fn shell_fail_record(command: &str, exit_code: i32, timestamp: &str) -> ToolExecutionRecord {
        ToolExecutionRecord {
            call: ToolCallAction {
                call_id: CallId::new(),
                tool_use_id: None,
                name: "run_shell".to_string(),
                args: serde_json::json!({"command": command}),
            },
            history_output: serde_json::json!({
                "command": command,
                "mode": "foreground",
                "success": false,
                "exit_code": exit_code,
                "stdout": format!("[{timestamp}] running tests"),
                "stderr": format!("pid={timestamp} failed"),
            })
            .to_string(),
            error_reason: None,
            rejected: false,
            artifacts: Vec::new(),
            model_media: Vec::new(),
        }
    }

    fn read_event(path: &str, version: &str, byte_start: usize, byte_end: usize) -> StreamEvent {
        let call_id = CallId::new();
        StreamEvent::ToolCallCompleted {
            call_id,
            result: ToolResult {
                call_id,
                output: "read".to_string(),
                mutations: Vec::new(),
                metadata: ToolExecutionMetadata {
                    status: ToolExecutionStatus::Ok,
                    observed_files: vec![FileObservationFact {
                        path: path.to_string(),
                        version: version.to_string(),
                        byte_start,
                        byte_end,
                        total_bytes: 1000,
                    }],
                    ..ToolExecutionMetadata::default()
                },
                envelope: None,
            },
        }
    }

    fn edit_event(path: &str, before: &str, after: &str) -> StreamEvent {
        let call_id = CallId::new();
        StreamEvent::ToolCallCompleted {
            call_id,
            result: ToolResult {
                call_id,
                output: "edited".to_string(),
                mutations: vec![ToolMutation {
                    path: path.to_string(),
                    operation: ToolMutationOperation::Update,
                    diff: None,
                    before_version: Some(before.to_string()),
                    after_version: Some(after.to_string()),
                }],
                metadata: ToolExecutionMetadata {
                    status: ToolExecutionStatus::Ok,
                    workspace_changed: true,
                    ..ToolExecutionMetadata::default()
                },
                envelope: None,
            },
        }
    }

    fn verify_event(exit_code: i32) -> StreamEvent {
        let call_id = CallId::new();
        StreamEvent::ToolCallCompleted {
            call_id,
            result: ToolResult {
                call_id,
                output: "checked".to_string(),
                mutations: Vec::new(),
                metadata: ToolExecutionMetadata {
                    status: ToolExecutionStatus::Ok,
                    verification_exit_code: Some(exit_code),
                    ..ToolExecutionMetadata::default()
                },
                envelope: None,
            },
        }
    }

    fn ok_outcome() -> ToolTurnOutcome {
        ToolTurnOutcome {
            records: vec![ToolExecutionRecord {
                call: ToolCallAction {
                    call_id: CallId::new(),
                    tool_use_id: None,
                    name: "read_file".to_string(),
                    args: serde_json::json!({"path": "a.rs"}),
                },
                history_output: "ok".to_string(),
                error_reason: None,
                rejected: false,
                artifacts: Vec::new(),
                model_media: Vec::new(),
            }],
        }
    }

    #[test]
    fn repeated_failure_with_changing_timestamps_triggers_stage1_stage2_and_caps_at_2() {
        let mut convergence = Convergence::default();
        let mut state = KernelState::default();
        let usage = ExecutionBudgetUsage::default();
        let limits = ExecutionBudgetLimits::default();

        for ts in ["t1", "t2"] {
            let outcome = ToolTurnOutcome {
                records: vec![shell_fail_record("cargo test", 101, ts)],
            };
            convergence.after_tools(&mut state, &outcome, &usage, &limits);
            assert!(state.history.is_empty());
        }

        let outcome3 = ToolTurnOutcome {
            records: vec![shell_fail_record("cargo test", 101, "t3")],
        };
        convergence.after_tools(&mut state, &outcome3, &usage, &limits);
        assert_eq!(state.history.len(), 1, "3rd failure triggers Stage 1");
        assert!(state.history[0].content.contains("Observed stall"));

        let outcome4 = ToolTurnOutcome {
            records: vec![shell_fail_record("cargo test", 101, "t4")],
        };
        convergence.after_tools(&mut state, &outcome4, &usage, &limits);
        assert_eq!(state.history.len(), 2, "4th failure triggers Stage 2");
        assert!(state.history[1].content.contains("Summarize"));

        let outcome5 = ToolTurnOutcome {
            records: vec![shell_fail_record("cargo test", 101, "t5")],
        };
        convergence.after_tools(&mut state, &outcome5, &usage, &limits);
        assert_eq!(state.history.len(), 2, "warnings are capped at 2");
    }

    #[test]
    fn useless_reread_triggers_nudge_but_new_range_or_post_mutation_read_does_not() {
        let mut convergence = Convergence::default();
        let mut state = KernelState::default();
        let usage = ExecutionBudgetUsage::default();
        let limits = ExecutionBudgetLimits::default();
        let ok = ok_outcome();

        // Read range [0, 100), then different range [100, 200): no nudge.
        convergence.observe(&read_event("src/lib.rs", "v1", 0, 100));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        convergence.observe(&read_event("src/lib.rs", "v1", 100, 200));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert!(state.history.is_empty());

        // Mutate file, then re-read same [100, 200) (even before version bump): no nudge.
        convergence.observe(&edit_event("src/lib.rs", "v1", "v2"));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        convergence.observe(&read_event("src/lib.rs", "v2", 100, 200));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert!(state.history.is_empty());

        // Read exact same (src/lib.rs, v2, 100, 200) again without mutation: triggers nudge.
        convergence.observe(&read_event("src/lib.rs", "v2", 100, 200));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert_eq!(state.history.len(), 1);
        assert!(state.history[0].content.contains("re-read"));
    }

    #[test]
    fn edit_oscillation_triggers_nudge_and_verification_clears_history() {
        let mut convergence = Convergence::default();
        let mut state = KernelState::default();
        let usage = ExecutionBudgetUsage::default();
        let limits = ExecutionBudgetLimits::default();
        let ok = ok_outcome();

        // H1 -> H2, then verification run, then H2 -> H1: cleared by verification, so no nudge.
        convergence.observe(&edit_event("src/lib.rs", "H1", "H2"));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        convergence.observe(&verify_event(1));
        assert_eq!(convergence.last_verification_exit_code, Some(1));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        convergence.observe(&edit_event("src/lib.rs", "H2", "H1"));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert!(state.history.is_empty());

        // Without verification: H1 -> H2 -> H1 triggers oscillation nudge.
        convergence.observe(&edit_event("src/other.rs", "H1", "H2"));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert!(state.history.is_empty());
        convergence.observe(&edit_event("src/other.rs", "H2", "H1"));
        convergence.after_tools(&mut state, &ok, &usage, &limits);
        assert_eq!(state.history.len(), 1);
        assert!(
            state.history[0]
                .content
                .contains("earlier unverified version")
        );
    }

    #[test]
    fn budget_approaching_nudge_fires_at_most_once_across_dimensions() {
        let ok = ok_outcome();

        // Turns threshold.
        let mut conv = Convergence::default();
        let mut state = KernelState::default();
        let limits = ExecutionBudgetLimits {
            max_model_turns: Some(10),
            max_total_tokens: Some(1_000),
            max_active_time_ms: Some(1_000),
            ..ExecutionBudgetLimits::default()
        };
        conv.after_tools(
            &mut state,
            &ok,
            &ExecutionBudgetUsage {
                model_turns: 8,
                ..ExecutionBudgetUsage::default()
            },
            &limits,
        );
        assert_eq!(state.history.len(), 1);
        assert!(state.history[0].content.contains("Budget is running low"));

        // Crossing tokens and active time afterwards must not emit a second nudge.
        conv.after_tools(
            &mut state,
            &ok,
            &ExecutionBudgetUsage {
                model_turns: 9,
                total_tokens: 950,
                active_execution_ms: 950,
                ..ExecutionBudgetUsage::default()
            },
            &limits,
        );
        assert_eq!(state.history.len(), 1);

        // Tokens threshold alone.
        let mut token_conv = Convergence::default();
        let mut token_state = KernelState::default();
        token_conv.after_tools(
            &mut token_state,
            &ok,
            &ExecutionBudgetUsage {
                total_tokens: 900,
                ..ExecutionBudgetUsage::default()
            },
            &ExecutionBudgetLimits {
                max_total_tokens: Some(1_000),
                ..ExecutionBudgetLimits::default()
            },
        );
        assert_eq!(token_state.history.len(), 1);

        // Active time threshold alone.
        let mut time_conv = Convergence::default();
        let mut time_state = KernelState::default();
        time_conv.after_tools(
            &mut time_state,
            &ok,
            &ExecutionBudgetUsage {
                active_execution_ms: 900,
                ..ExecutionBudgetUsage::default()
            },
            &ExecutionBudgetLimits {
                max_active_time_ms: Some(1_000),
                ..ExecutionBudgetLimits::default()
            },
        );
        assert_eq!(time_state.history.len(), 1);
    }

    #[test]
    fn stop_hook_receipt_parser_handles_json_and_plain_text_cases() {
        let prevent = serde_json::json!({
            "success": true,
            "exit_code": 0,
            "stdout": r#"{"prevent_continuation": true, "reason": "operator paused"}"#,
            "stderr": ""
        })
        .to_string();
        assert_eq!(
            parse_stop_hook_receipt(&prevent),
            StopHookDecision {
                prevent_continuation: Some("operator paused".to_string()),
                blocking_feedback: None,
            }
        );

        let json_feedback = serde_json::json!({
            "success": false,
            "exit_code": 1,
            "stdout": r#"{"blocking_feedback": "missing unit test"}"#,
            "stderr": ""
        })
        .to_string();
        assert_eq!(
            parse_stop_hook_receipt(&json_feedback),
            StopHookDecision {
                prevent_continuation: None,
                blocking_feedback: Some("missing unit test".to_string()),
            }
        );

        let long_err = "x".repeat(5_000);
        let plain_fail = serde_json::json!({
            "success": false,
            "exit_code": 2,
            "stdout": "hint on stdout",
            "stderr": long_err,
        })
        .to_string();
        let parsed_fail = parse_stop_hook_receipt(&plain_fail);
        assert!(parsed_fail.prevent_continuation.is_none());
        let feedback = parsed_fail.blocking_feedback.unwrap();
        assert_eq!(feedback.chars().count(), 4_096);
        assert!(feedback.starts_with("xxxx"));

        let clean_pass = serde_json::json!({
            "success": true,
            "exit_code": 0,
            "stdout": "all checks passed\n",
            "stderr": ""
        })
        .to_string();
        assert_eq!(
            parse_stop_hook_receipt(&clean_pass),
            StopHookDecision::default()
        );
    }
}
