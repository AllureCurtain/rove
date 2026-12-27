//! Bounded planned-step execution through the shared conversation kernel.

use async_stream::stream;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use crate::context::compaction::{CompactionTrigger, PruningFacts, maybe_compact_history};
use crate::engine::control::{AcceptedSteer, steer_accepted_event};
use crate::run_loop::{
    ActiveInstructionTarget, LoopContext, ModelTurnOptions, active_target_covers,
    enrich_prompt_metadata, extract_session_memory_notes, run_kernel_model_turn, runtime_guidance,
    scoped_paths_for_action, scoped_prompt_events, scoped_prompt_for_target,
    shell_path_declaration_missing,
};
use crate::tool_turn::{
    ToolAction, ToolTurnItem, ToolTurnOutcome, append_tool_history, defer_tool_turn, run_tool_turn,
};
use rove_core::{
    AgentKernelHost, KernelBeforeModelTurnItem, KernelFinalAction, KernelHook, KernelItem,
    KernelLimits, KernelModelTurnItem, KernelState, KernelTermination, KernelToolAction,
    KernelToolTurnItem, SharedToolBudget, run_agent_kernel,
};
use rove_foundation::events::StreamEvent;
use rove_foundation::execution::{
    ExecutionBudgetDimension, ExecutionBudgetSnapshot, ExecutionPhase,
};
use rove_foundation::types::{CallId, Message, PlanStep, ToolMutation, Usage};
use rove_state::memory::session::append_session_notes_to_dir_sync;

/// Inputs owned by one bounded planned-step attempt.
///
/// The step history is kept separate while the attempt is running. It is
/// injected as working-memory prefix material on every model turn, so a small
/// global history window or an in-progress compaction cannot drop the tool
/// result that the next turn must read.
pub(crate) struct StepRunnerInput {
    pub goal: String,
    pub step: PlanStep,
    pub working_memory: Vec<Message>,
    pub compact_summary: Option<String>,
    /// Pristine session-summary text, forwarded unchanged from the run's
    /// state — the invalidation projection re-derives from it every turn.
    pub session_summary: Option<String>,
    pub history: Vec<Message>,
    pub procedure_messages: Vec<Message>,
    pub compaction: crate::context::compaction::CompactionRuntime,
    /// Steers accepted before this runner started. Steers arriving while the
    /// step is running are accepted at its internal model-turn safe points.
    pub accepted_steer_ids: Vec<AcceptedSteer>,
    pub max_model_turns: u32,
    pub max_tool_calls: u32,
    pub max_repairs: u32,
    pub max_total_tokens: Option<u64>,
    pub budget: ExecutionBudgetSnapshot,
}

#[derive(Debug)]
pub(crate) enum StepRunnerOutcome {
    Succeeded {
        output: String,
    },
    Failed {
        reason: String,
        replan: bool,
    },
    BudgetExhausted {
        dimension: ExecutionBudgetDimension,
        reason: String,
    },
    TokenLimit {
        reason: String,
    },
    Indeterminate {
        reason: String,
    },
    Cancelled,
}

/// Metrics collected from the canonical model/tool events emitted while one
/// planned step is running. These are deliberately event-derived so the
/// ledger cannot drift from the trace.
#[derive(Debug, Clone, Default)]
pub(crate) struct StepRunMetrics {
    pub model_turns_used: u32,
    pub tool_call_ids: Vec<CallId>,
    pub mutations: Vec<ToolMutation>,
    pub token_usage: Usage,
    pub repairs_used: u32,
}

#[derive(Debug)]
pub(crate) struct StepRunnerResult {
    pub outcome: StepRunnerOutcome,
    pub history: Vec<Message>,
    pub compact_summary: Option<String>,
    pub compaction: crate::context::compaction::CompactionRuntime,
    pub metrics: StepRunMetrics,
    /// Conservative reservations across the parent and all inline children;
    /// separate from the event-derived tool IDs in the step's evidence.
    pub reserved_tool_calls: u32,
}

#[derive(Debug)]
pub(crate) enum StepRunnerItem {
    Event(StreamEvent),
    Finished(StepRunnerResult),
}

/// Run one plan step through the same Runtime-neutral kernel used by the
/// embedded Agent and the unplanned Runtime path.
pub(crate) fn run_step<'a>(
    mut ctx: LoopContext<'a>,
    input: StepRunnerInput,
    cancel_token: CancellationToken,
) -> BoxStream<'a, StepRunnerItem> {
    Box::pin(stream! {
        let max_model_turns = input.max_model_turns;
        let max_tool_calls = input.max_tool_calls;
        let tool_budget = SharedToolBudget::new(Some(max_tool_calls));
        ctx.tool_budget = tool_budget.clone();
        let mut budget_snapshot = input.budget;
        let initial_tool_calls = budget_snapshot.consumed.tool_calls;
        let mut published_tool_reservations = 0;
        let max_repairs = input.max_repairs;
        let step_prompt = format!(
            "Goal: {}\nCurrent step {}: {}\nComplete this step and report the result. A tool result is evidence, not step completion; continue this step until you can state its conclusion. If evidence, unavailable capability, unmet preconditions, a user constraint, staleness, or a safer path requires departing from supplied procedure guidance, return a structured conclusion with summary and procedure_deviations; a deviation never grants permission.",
            input.goal, input.step.id, input.step.title
        );
        let active_instruction_target =
            ActiveInstructionTarget::from_text(&ctx, &step_prompt, "plan_step");
        let host = StepKernelHost {
            ctx,
            step_prompt,
            working_memory: input
                .working_memory
                .into_iter()
                .chain(input.procedure_messages)
                .collect(),
            compact_summary: input.compact_summary,
            session_summary: input.session_summary,
            history: input.history,
            compaction: Some(input.compaction),
            pending_steer_ids: input.accepted_steer_ids,
            max_total_tokens: input.max_total_tokens,
            active_instruction_target,
        };
        let mut metrics = StepRunMetrics::default();
        let mut kernel = run_agent_kernel(
            host,
            KernelState::default(),
            KernelLimits {
                max_model_turns: Some(max_model_turns),
                max_tool_calls: Some(max_tool_calls),
                max_repairs: Some(max_repairs),
            },
            cancel_token,
        );

        while let Some(item) = kernel.next().await {
            match item {
                KernelItem::Event(event) => {
                    let reserved = tool_budget.consumed();
                    if reserved != published_tool_reservations {
                        budget_snapshot.consumed.tool_calls = initial_tool_calls.saturating_add(reserved);
                        yield StepRunnerItem::Event(StreamEvent::ExecutionBudgetUpdated {
                            phase: ExecutionPhase::Step,
                            snapshot: Box::new(budget_snapshot.clone()),
                        });
                        published_tool_reservations = reserved;
                    }
                    record_step_event(&mut metrics, &event);
                    yield StepRunnerItem::Event(event);
                }
                KernelItem::Finished(result) => {
                    metrics.model_turns_used = result.state.model_turns;
                    let outcome = match result.termination {
                        KernelTermination::Final { output } => {
                            StepRunnerOutcome::Succeeded { output }
                        }
                        KernelTermination::ModelTurnLimit => {
                            StepRunnerOutcome::BudgetExhausted {
                                dimension: ExecutionBudgetDimension::ModelTurnsPerStep,
                                reason: format!(
                                    "step model-turn budget exhausted (max_model_turns_per_step={max_model_turns})"
                                ),
                            }
                        }
                        KernelTermination::ToolCallLimit => {
                            StepRunnerOutcome::BudgetExhausted {
                                dimension: ExecutionBudgetDimension::ToolCallsPerStep,
                                reason: "step tool-call budget exhausted".to_string(),
                            }
                        }
                        KernelTermination::RepairLimit => StepRunnerOutcome::BudgetExhausted {
                            dimension: ExecutionBudgetDimension::ModelRepairs,
                            reason: "step structured-output repair budget exhausted".to_string(),
                        },
                        KernelTermination::Cancelled => StepRunnerOutcome::Cancelled,
                        KernelTermination::ModelFailed(error) => StepRunnerOutcome::Failed {
                            reason: format!("Model error: {error}"),
                            replan: true,
                        },
                        KernelTermination::IncompleteBeforeModelTurn => {
                            StepRunnerOutcome::Failed {
                                reason: "before-model extension ended without a request".to_string(),
                                replan: true,
                            }
                        }
                        KernelTermination::IncompleteModelTurn => StepRunnerOutcome::Failed {
                            reason: "model turn ended without a response".to_string(),
                            replan: true,
                        },
                        KernelTermination::IncompleteToolTurn => StepRunnerOutcome::Indeterminate {
                            reason: "tool turn ended without a result; external effect is unknown"
                                .to_string(),
                        },
                        KernelTermination::Extension {
                            reason: StepKernelStop::TokenLimit,
                            output,
                        } => StepRunnerOutcome::TokenLimit {
                            reason: output.unwrap_or_else(|| {
                                "context exceeds configured hard token budget".to_string()
                            }),
                        },
                        KernelTermination::Extension {
                            reason: StepKernelStop::GlobalTokenBudget,
                            output,
                        } => StepRunnerOutcome::BudgetExhausted {
                            dimension: ExecutionBudgetDimension::TotalTokens,
                            reason: output.unwrap_or_else(|| {
                                "global model token budget exhausted".to_string()
                            }),
                        },
                        KernelTermination::Extension {
                            reason: StepKernelStop::ToolFailure { replan },
                            output,
                        } => StepRunnerOutcome::Failed {
                            reason: output.unwrap_or_else(|| "tool execution failed".to_string()),
                            replan,
                        },
                    };
                    metrics.repairs_used = result.state.repairs;
                    let extension = result.extension;
                    yield StepRunnerItem::Finished(StepRunnerResult {
                        outcome,
                        history: extension.history,
                        compact_summary: extension.compact_summary,
                        compaction: extension.compaction,
                        metrics,
                        reserved_tool_calls: tool_budget.consumed(),
                    });
                    return;
                }
            }
        }
    })
}

#[derive(Debug)]
enum StepKernelStop {
    TokenLimit,
    GlobalTokenBudget,
    ToolFailure { replan: bool },
}

struct StepKernelOutput {
    history: Vec<Message>,
    compact_summary: Option<String>,
    compaction: crate::context::compaction::CompactionRuntime,
}

struct StepKernelHost<'a> {
    ctx: LoopContext<'a>,
    step_prompt: String,
    working_memory: Vec<Message>,
    compact_summary: Option<String>,
    session_summary: Option<String>,
    history: Vec<Message>,
    compaction: Option<crate::context::compaction::CompactionRuntime>,
    pending_steer_ids: Vec<AcceptedSteer>,
    max_total_tokens: Option<u64>,
    active_instruction_target: ActiveInstructionTarget,
}

impl AgentKernelHost for StepKernelHost<'_> {
    type Event = StreamEvent;
    type Stop = StepKernelStop;
    type ToolOutcome = ToolTurnOutcome;
    type Output = StepKernelOutput;

    fn before_model_turn<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelBeforeModelTurnItem<Self::Event, Self::Stop>> {
        Box::pin(stream! {
            if self
                .max_total_tokens
                .is_some_and(|limit| u64::from(state.usage.total_tokens) >= limit)
            {
                yield KernelBeforeModelTurnItem::Stop {
                    reason: StepKernelStop::GlobalTokenBudget,
                    output: Some("global model token budget exhausted".to_string()),
                };
                return;
            }
            if let Some(rx) = self.ctx.steer_rx.as_ref() {
                let mut receiver = rx.lock().await;
                while let Ok(steer) = receiver.try_recv() {
                    let accepted = AcceptedSteer {
                        id: steer.id.0.clone(),
                        unified_message: steer.unified_message,
                    };
                    self.working_memory
                        .push(Message::user(steer.content.clone()));
                    if let Some(lifecycle) = self.ctx.steer_lifecycle.as_ref() {
                        lifecycle.accepted(accepted.clone()).await;
                    }
                    yield KernelBeforeModelTurnItem::Event(steer_accepted_event(steer));
                    self.pending_steer_ids.push(accepted);
                }
            }

            let scoped = scoped_prompt_for_target(&self.ctx, &self.active_instruction_target);
            for event in scoped_prompt_events(
                &self.ctx,
                &self.active_instruction_target,
                &scoped,
            ) {
                yield KernelBeforeModelTurnItem::Event(event);
            }
            // Active memory invalidation before prompt assembly; see the
            // unplanned loop for the contract. Both the durable step history
            // and the kernel's turn-local history project through the same
            // redaction lens — redaction replaces in place, so slice indices
            // stay aligned for compaction.
            let invalidation = self.ctx.memory_guard.as_ref().map(|guard| {
                let mut guard = guard.lock().unwrap_or_else(|error| error.into_inner());
                crate::context::memory_invalidation::apply_memory_invalidation(
                    &mut guard,
                    &mut self.working_memory,
                    &[&self.history, &state.history],
                    self.compact_summary.as_deref(),
                    self.session_summary.as_deref(),
                )
            });
            let mut projected = None;
            let mut projected_summary = None;
            if let Some(application) = invalidation {
                if application.repaired {
                    yield KernelBeforeModelTurnItem::Event(StreamEvent::ModelStatus {
                        status: "memory_invalidation".to_string(),
                        message: crate::run_loop::memory_invalidation_message(&application.report),
                    });
                }
                projected_summary = application.projected_compact_summary;
                projected = Some(application.projected_histories);
            }
            let mut projected_iter = projected.into_iter().flat_map(|entries| entries.into_iter());
            let projected_step_history = projected_iter.next().flatten();
            let step_history: &[Message] = projected_step_history.as_deref().unwrap_or(&self.history);
            let projected_kernel_history = projected_iter.next().flatten();
            let kernel_history: &[Message] =
                projected_kernel_history.as_deref().unwrap_or(&state.history);
            // Assemble the per-turn copy only after the repair so the
            // refreshed (or removed) memory section and the correction notice
            // reach the prompt on this same turn. The injected summary is the
            // projection, never the stored bytes, exactly as in the unplanned
            // loop.
            let mut turn_working_memory = self.working_memory.clone();
            turn_working_memory.push(runtime_guidance(&self.ctx));
            turn_working_memory.extend(scoped.messages);
            let tool_schemas = self.ctx.descriptors();
            let mut pruning = PruningFacts::default();
            let mut context = self.ctx.context_manager.build_with_required_history_and_tools(
                &self.step_prompt,
                &turn_working_memory,
                projected_summary.as_deref().or(self.compact_summary.as_deref()),
                step_history,
                kernel_history,
                &tool_schemas,
            );

            if context.over_hard_limit {
                yield KernelBeforeModelTurnItem::Stop {
                    reason: StepKernelStop::TokenLimit,
                    output: Some("context exceeds configured hard token budget".to_string()),
                };
                return;
            }

            if context.auto_compaction_needed && context.dropped_history_messages > 0 {
                let compacted_count = context.dropped_history_messages.min(step_history.len());
                // The compaction input projects through the erasure-shingle
                // lens exactly like the unplanned loop's: prose copies of
                // deleted memory must never reach the summary model, or every
                // compaction re-copies them into fresh prose. With no shingles
                // outstanding the projection returns the input unchanged.
                let compaction_input = self.ctx.memory_guard.as_ref().map_or_else(
                    || step_history[..compacted_count].to_vec(),
                    |guard| {
                        let mut guard = guard.lock().unwrap_or_else(|error| error.into_inner());
                        guard.project_compaction_input(&step_history[..compacted_count])
                    },
                );
                let mut flush_notes = Vec::new();
                if compacted_count > 0 {
                    // Notes extract from the PROJECTED compaction input, never
                    // the raw history — the unplanned loop's doctrine applies
                    // identically here: the session-notes file is a persistent
                    // copy no scan re-visits, so verbatim deleted-memory prose
                    // must never reach it.
                    let candidate_notes = extract_session_memory_notes(&compaction_input);
                    if !candidate_notes.is_empty()
                        && append_session_notes_to_dir_sync(
                            &self.ctx.memory_paths.session_dir,
                            self.ctx.session_id,
                            &candidate_notes,
                        )
                        .is_ok()
                    {
                        flush_notes = candidate_notes;
                        yield KernelBeforeModelTurnItem::Event(StreamEvent::MemoryFlushed {
                            notes: flush_notes.clone(),
                        });
                    }
                }

                if let Ok(update) = maybe_compact_history(
                    self.compaction
                        .as_mut()
                        .expect("step compaction state should be present"),
                    self.ctx.model,
                    &compaction_input,
                    flush_notes,
                    CompactionTrigger::Automatic,
                    chrono::Utc::now(),
                    cancel_token,
                )
                .await
                {
                    pruning = update.pruning.clone();
                    let summary_for_event = update.summary.clone();
                    if let Some(summary) = update.summary {
                        self.compact_summary = Some(summary);
                    }
                    yield KernelBeforeModelTurnItem::Event(StreamEvent::PromptCompacted {
                        summary: summary_for_event,
                        state: update.state,
                    });
                }

                // The summary may be brand new this turn; it re-projects
                // through the guard like the unplanned loop's rebuild.
                let rebuilt_summary = self.ctx.memory_guard.as_ref().and_then(|guard| {
                    let mut guard = guard.lock().unwrap_or_else(|error| error.into_inner());
                    self.compact_summary
                        .as_deref()
                        .map(|summary| guard.project_erasure_text(summary))
                });
                context = self.ctx.context_manager.build_with_required_history_and_tools(
                    &self.step_prompt,
                    &turn_working_memory,
                    rebuilt_summary.as_deref().or(self.compact_summary.as_deref()),
                    step_history,
                    kernel_history,
                    &tool_schemas,
                );
                if context.over_hard_limit {
                    yield KernelBeforeModelTurnItem::Stop {
                        reason: StepKernelStop::TokenLimit,
                        output: Some(
                            "context exceeds configured hard token budget after compaction"
                                .to_string(),
                        ),
                    };
                    return;
                }
            }
            let mut metadata = context.metadata.clone();
            metadata.apply_pruning(&pruning);
            yield KernelBeforeModelTurnItem::Event(StreamEvent::PromptBuilt {
                metadata: Box::new(enrich_prompt_metadata(&self.ctx, metadata, &tool_schemas)),
            });
            yield KernelBeforeModelTurnItem::Ready(context.messages);
        })
    }

    fn model_turn<'a>(
        &'a mut self,
        messages: Vec<Message>,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelModelTurnItem<Self::Event>> {
        run_kernel_model_turn(
            self.ctx.model,
            self.ctx.model_schemas(),
            messages,
            cancel_token,
            std::mem::take(&mut self.pending_steer_ids),
            self.ctx.steer_lifecycle.clone(),
            ModelTurnOptions {
                run_mode: self.ctx.run_mode,
                retry_policy: self.ctx.provider_retry.clone(),
            },
        )
    }

    fn after_model_turn<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        _turn: &'a crate::model_turn::ModelTurn,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
        Box::pin(async { KernelHook::continue_with(()) })
    }

    fn tool_call_cost(&self, action: &KernelToolAction) -> u32 {
        match action {
            KernelToolAction::Call(call) => self.ctx.hooks.commands().call_cost(&call.name),
            KernelToolAction::Batch(calls) => calls.iter().fold(0u32, |total, call| {
                total.saturating_add(self.ctx.hooks.commands().call_cost(&call.name))
            }),
        }
    }

    fn shared_tool_budget(&self) -> Option<&SharedToolBudget> {
        Some(&self.ctx.tool_budget)
    }

    fn tool_turn<'a>(
        &'a mut self,
        action: KernelToolAction,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, Self::ToolOutcome>> {
        let action = match action {
            KernelToolAction::Call(call) => ToolAction::Call(call),
            KernelToolAction::Batch(calls) => ToolAction::Batch(calls),
        };
        let paths = scoped_paths_for_action(&self.ctx, &action);
        let call_id = action.calls().first().map(|call| call.call_id);
        let missing_shell_paths = shell_path_declaration_missing(&self.ctx, &action);
        let needs_scoped_context = !paths.is_empty()
            && !active_target_covers(&self.ctx, &self.active_instruction_target, &paths);
        let inner: BoxStream<'a, ToolTurnItem> = if missing_shell_paths {
            defer_tool_turn(
                action,
                "run_shell must declare bounded workspace-relative paths when nested AGENTS.md scopes exist"
                    .to_string(),
            )
        } else if needs_scoped_context {
            self.active_instruction_target = ActiveInstructionTarget::for_tool(paths, call_id);
            defer_tool_turn(
                action,
                "path-scoped workspace instructions were activated; reconsider the call and retry if it remains appropriate"
                    .to_string(),
            )
        } else {
            if !paths.is_empty() {
                self.active_instruction_target = ActiveInstructionTarget::for_tool(paths, call_id);
            }
            run_tool_turn(self.ctx.tool_turn_context(cancel_token), action)
        };
        Box::pin(stream! {
            let mut inner = inner;
            while let Some(item) = inner.next().await {
                match item {
                    ToolTurnItem::Event(event) => yield KernelToolTurnItem::Event(event),
                    ToolTurnItem::Finished(outcome) => {
                        yield KernelToolTurnItem::Finished(outcome);
                        return;
                    }
                    ToolTurnItem::Cancelled => {
                        yield KernelToolTurnItem::Cancelled;
                        return;
                    }
                }
            }
        })
    }

    fn tool_history(&mut self, full_response: &str, outcome: &Self::ToolOutcome) -> Vec<Message> {
        let mut history = Vec::new();
        append_tool_history(&mut history, full_response, outcome);
        history
    }

    fn after_tool_turn<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        outcome: &'a Self::ToolOutcome,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
        let blocking_denial = blocking_permission_denied(outcome, self.ctx.registry);
        Box::pin(async move {
            if let Some(reason) = blocking_denial {
                KernelHook::Stop {
                    reason: StepKernelStop::ToolFailure { replan: false },
                    output: Some(reason),
                    events: Vec::new(),
                }
            } else {
                KernelHook::continue_with(())
            }
        })
    }

    fn after_final<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        _output: &'a str,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<KernelFinalAction, Self::Event, Self::Stop>> {
        Box::pin(async { KernelHook::continue_with(KernelFinalAction::Complete) })
    }

    fn malformed_retry_message(&self, reason: &str) -> String {
        format!(
            "Your previous output could not be parsed: {reason}. Please try again for the current plan step and return a valid tool call or a step conclusion."
        )
    }

    fn finish_output(&mut self, state: &KernelState) -> Self::Output {
        let mut history = std::mem::take(&mut self.history);
        history.extend(state.history.iter().cloned());
        StepKernelOutput {
            history,
            compact_summary: self.compact_summary.take(),
            compaction: self
                .compaction
                .take()
                .expect("step compaction state should be present"),
        }
    }
}

fn record_step_event(metrics: &mut StepRunMetrics, event: &StreamEvent) {
    match event {
        StreamEvent::LlmMessage { usage, .. } => {
            metrics.token_usage.prompt_tokens = metrics
                .token_usage
                .prompt_tokens
                .saturating_add(usage.prompt_tokens);
            metrics.token_usage.completion_tokens = metrics
                .token_usage
                .completion_tokens
                .saturating_add(usage.completion_tokens);
            metrics.token_usage.total_tokens = metrics
                .token_usage
                .total_tokens
                .saturating_add(usage.total_tokens);
            metrics.token_usage.cached_tokens = metrics
                .token_usage
                .cached_tokens
                .saturating_add(usage.cached_tokens);
        }
        StreamEvent::ToolCallStarted { call_id, .. }
            if !metrics.tool_call_ids.contains(call_id) =>
        {
            metrics.tool_call_ids.push(*call_id);
        }
        StreamEvent::ToolCallCompleted { result, .. } => {
            metrics.mutations.extend(result.mutations.clone());
        }
        _ => {}
    }
}

fn blocking_permission_denied(
    outcome: &ToolTurnOutcome,
    registry: &rove_core::ToolRegistry,
) -> Option<String> {
    outcome.records.iter().find_map(|record| {
        let reason = record.error_reason.as_deref()?;
        if !is_permission_denied(reason) {
            return None;
        }
        let is_destructive = registry
            .descriptor(&record.call.name)
            .map(|descriptor| descriptor.destructive)
            .unwrap_or(true);
        if is_destructive || is_hard_boundary_denial(reason) {
            Some(reason.to_string())
        } else {
            None
        }
    })
}

fn is_permission_denied(reason: &str) -> bool {
    reason.starts_with("Permission denied:")
}

fn is_hard_boundary_denial(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("escapes workspace")
        || lower.contains("workspace root")
        || lower.contains("active agent profile")
        || lower.contains("requires approval")
        || lower.contains("approval")
        || lower.contains("rejected")
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use rove_core::{
        Tool, ToolCallAction, ToolContext, ToolDescriptor, ToolError, ToolOutput, ToolRegistry,
    };
    use serde_json::json;

    use crate::tool_turn::ToolExecutionRecord;

    struct DummyTool {
        name: &'static str,
        destructive: bool,
    }

    #[async_trait]
    impl Tool for DummyTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: self.name.to_string(),
                description: "dummy test tool".to_string(),
                parameters: json!({ "type": "object", "properties": {} }),
                destructive: self.destructive,
                parallel_safe: !self.destructive,
                capability_id: None,
                capability: None,
            }
        }

        async fn execute(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext<'_>,
        ) -> Result<ToolOutput, ToolError> {
            unreachable!("unit test only inspects descriptors")
        }
    }

    fn outcome_with_error(tool_name: &str, reason: &str) -> ToolTurnOutcome {
        ToolTurnOutcome {
            records: vec![ToolExecutionRecord {
                call: ToolCallAction {
                    call_id: CallId::new(),
                    tool_use_id: None,
                    name: tool_name.to_string(),
                    args: json!({}),
                },
                history_output: format!("Error: {reason}"),
                error_reason: Some(reason.to_string()),
                artifacts: Vec::new(),
            }],
        }
    }

    #[test]
    fn non_destructive_ssrf_permission_denial_is_recoverable() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DummyTool {
            name: "web_fetch",
            destructive: false,
        }));
        let outcome = outcome_with_error(
            "web_fetch",
            "Permission denied: DNS must resolve exclusively to bounded public addresses",
        );

        assert_eq!(blocking_permission_denied(&outcome, &registry), None);
    }

    #[test]
    fn destructive_permission_denial_blocks_step() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DummyTool {
            name: "run_shell",
            destructive: true,
        }));
        let reason = "Permission denied: destructive tool rejected";
        let outcome = outcome_with_error("run_shell", reason);

        assert_eq!(
            blocking_permission_denied(&outcome, &registry).as_deref(),
            Some(reason)
        );
    }

    #[test]
    fn workspace_escape_and_profile_denials_still_block_non_destructive_tools() {
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(DummyTool {
            name: "read_file",
            destructive: false,
        }));

        let escape_reason = "Permission denied: path escapes workspace";
        let escape_outcome = outcome_with_error("read_file", escape_reason);
        assert_eq!(
            blocking_permission_denied(&escape_outcome, &registry).as_deref(),
            Some(escape_reason)
        );

        let profile_reason =
            "Permission denied: active Agent profile does not permit capability 'fs.read'";
        let profile_outcome = outcome_with_error("read_file", profile_reason);
        assert_eq!(
            blocking_permission_denied(&profile_outcome, &registry).as_deref(),
            Some(profile_reason)
        );
    }
}
