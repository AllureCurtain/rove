//! Bounded planned-step execution through the shared conversation kernel.

use crate::context::window::TurnWindow;
use async_stream::stream;
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use crate::context::compaction::{
    CompactionDecline, CompactionTrigger, PruningFacts, maybe_compact_history,
};
use crate::engine::control::{AcceptedSteer, steer_accepted_event};
use crate::run_loop::{
    ActiveInstructionTarget, LoopContext, ModelTurnOptions, enrich_prompt_metadata,
    extract_session_memory_notes, run_kernel_model_turn, runtime_guidance, scoped_prompt_events,
    scoped_prompt_for_target,
};
use crate::tool_turn::{ToolAction, ToolTurnItem, ToolTurnOutcome, append_tool_history};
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
    deadline_cancel: CancellationToken,
) -> BoxStream<'a, StepRunnerItem> {
    Box::pin(stream! {
        let max_model_turns = input.max_model_turns;
        let max_tool_calls = input.max_tool_calls;
        ctx.deadline_cancel = deadline_cancel.clone();
        // Enforce the per-step tool ceiling across parent + inline children;
        // `max_tool_calls` already accounts for the remaining run-wide cap.
        let run_tool_budget = SharedToolBudget::new(Some(max_tool_calls));
        ctx.tool_budget = run_tool_budget.clone();
        let shared_run_budget = ctx.shared.clone();
        let start_tool_calls = 0;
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
        let window = TurnWindow::new(Some(input.history.len()), &ctx.model_schemas());
        let mut working_memory: Vec<Message> = input
            .working_memory
            .into_iter()
            .chain(input.procedure_messages)
            .collect();
        working_memory.push(runtime_guidance(&ctx));
        let host = StepKernelHost {
            window,
            ctx,
            step_prompt,
            working_memory,
            compact_summary: input.compact_summary,
            session_summary: input.session_summary,
            history: input.history,
            compaction: Some(input.compaction),
            pending_steer_ids: input.accepted_steer_ids,
            max_total_tokens: input.max_total_tokens,
            active_instruction_target,
            deadline_cancel,
            pending_cache_break_reason: None,
            next_max_output_tokens: None,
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
                    budget_snapshot.consumed.observe_model_usage(&event);
                    let reserved = run_tool_budget.consumed().saturating_sub(start_tool_calls);
                    if reserved != published_tool_reservations {
                        let shared_usage = shared_run_budget.snapshot();
                        budget_snapshot.consumed.tool_calls =
                            initial_tool_calls.saturating_add(reserved);
                        budget_snapshot.consumed.active_execution_ms =
                            shared_usage.active_execution_ms;
                        budget_snapshot.consumed.user_wait_ms = shared_usage.user_wait_ms;
                        budget_snapshot.consumed.offline_gap_ms = shared_usage.offline_gap_ms;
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
                    metrics.token_usage = result.state.usage;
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
                            reason: StepKernelStop::TimeLimit(dimension),
                            output,
                        } => StepRunnerOutcome::BudgetExhausted {
                            dimension,
                            reason: output.unwrap_or_else(|| {
                                "execution time budget exhausted".to_string()
                            }),
                        },
                        KernelTermination::Extension {
                            reason: StepKernelStop::TurnLimit,
                            output,
                        } => StepRunnerOutcome::BudgetExhausted {
                            dimension: ExecutionBudgetDimension::ModelTurns,
                            reason: output.unwrap_or_else(|| {
                                "global model-turn budget exhausted".to_string()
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
                        reserved_tool_calls: extension
                            .total_reserved_tools
                            .saturating_sub(start_tool_calls),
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
    TimeLimit(ExecutionBudgetDimension),
    TurnLimit,
    ToolFailure { replan: bool },
}

fn map_step_budget_stop(dimension: ExecutionBudgetDimension) -> (StepKernelStop, String) {
    match dimension {
        ExecutionBudgetDimension::TotalTokens | ExecutionBudgetDimension::Cost => (
            StepKernelStop::GlobalTokenBudget,
            "global model token budget exhausted".to_string(),
        ),
        ExecutionBudgetDimension::ActiveTime | ExecutionBudgetDimension::WallTime => (
            StepKernelStop::TimeLimit(dimension),
            "execution time budget exhausted".to_string(),
        ),
        _ => (
            StepKernelStop::TurnLimit,
            "global model-turn budget exhausted".to_string(),
        ),
    }
}

struct StepKernelOutput {
    history: Vec<Message>,
    compact_summary: Option<String>,
    compaction: crate::context::compaction::CompactionRuntime,
    total_reserved_tools: u32,
}

struct StepKernelHost<'a> {
    window: TurnWindow,
    deadline_cancel: CancellationToken,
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
    pending_cache_break_reason: Option<String>,
    next_max_output_tokens: Option<u32>,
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
            if let Err(dim) = self.ctx.shared.check_available() {
                let (reason, output) = map_step_budget_stop(dim);
                yield KernelBeforeModelTurnItem::Stop {
                    reason,
                    output: Some(output),
                };
                return;
            }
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
                        content_blocks: steer.content_blocks.clone(),
                    };
                    let mut message = Message::user(steer.user_message());
                    message.content_blocks.clone_from(&steer.content_blocks);
                    state.history.push(message);
                    if let Some(lifecycle) = self.ctx.steer_lifecycle.as_ref() {
                        lifecycle.accepted(accepted.clone()).await;
                    }
                    yield KernelBeforeModelTurnItem::Event(steer_accepted_event(steer));
                    self.pending_steer_ids.push(accepted);
                }
            }

            if let Some(soft) = self.ctx.context_manager.soft_limit() {
                let mut prefix_messages =
                    vec![Message::system(self.ctx.context_manager.system_prompt())];
                prefix_messages.extend_from_slice(&self.working_memory);
                if let Some(summary) = self.compact_summary.as_deref() {
                    prefix_messages.push(crate::context::compact_summary_message(summary));
                }
                if self
                    .window
                    .goal_position
                    .is_some_and(|pos| self.window.compacted <= pos)
                {
                    prefix_messages.push(Message::user(&self.step_prompt));
                }
                let prefix_tokens = crate::context::estimate_messages_tokens(&prefix_messages)
                    + crate::context::estimate_messages_tokens(&state.history);
                if let Some(mode) = self.window.microcompact(&mut self.history, prefix_tokens, soft) {
                    self.pending_cache_break_reason = Some(mode.to_string());
                    yield KernelBeforeModelTurnItem::Event(StreamEvent::ModelStatus {
                        status: mode.into(),
                        message: "Older tool output folded into durable artifact references".into(),
                    });
                }
            }

            let scoped = scoped_prompt_for_target(&self.ctx, &self.active_instruction_target);
            let overlays = scoped_prompt_events(&self.ctx, &self.active_instruction_target, &scoped);
            if !overlays.is_empty() {
                state.history.extend(scoped.messages.into_iter().map(|message| Message::user(message.content)));
            }
            for event in overlays {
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
                    self.pending_cache_break_reason = Some("memory_invalidation".to_string());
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
            let mut pruning = PruningFacts::default();
            let mut context = self.ctx.context_manager.build_turn(
                &self.window,
                Message::user(&self.step_prompt),
                &self.working_memory,
                projected_summary.as_deref().or(self.compact_summary.as_deref()),
                step_history,
                kernel_history,
            );

            if context.over_hard_limit {
                yield KernelBeforeModelTurnItem::Stop {
                    reason: StepKernelStop::TokenLimit,
                    output: Some("context exceeds configured hard token budget".to_string()),
                };
                return;
            }

            if context.auto_compaction_needed && context.dropped_history_messages > 0 {
                let compacted_count = context
                    .dropped_history_messages
                    .min(step_history.len().saturating_sub(self.window.compacted));
                // The compaction input projects through the erasure-shingle
                // lens exactly like the unplanned loop's: prose copies of
                // deleted memory must never reach the summary model, or every
                // compaction re-copies them into fresh prose. With no shingles
                // outstanding the projection returns the input unchanged.
                let mut compaction_input = self.ctx.memory_guard.as_ref().map_or_else(
                    || step_history[self.window.compacted..self.window.compacted + compacted_count].to_vec(),
                    |guard| {
                        let mut guard = guard.lock().unwrap_or_else(|error| error.into_inner());
                        guard.project_compaction_input(&step_history[self.window.compacted..self.window.compacted + compacted_count])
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

                let compaction = self
                    .compaction
                    .as_mut()
                    .expect("step compaction state should be present");
                let summary_count = usize::from(
                    projected_summary
                        .as_deref()
                        .or(self.compact_summary.as_deref())
                        .is_some(),
                );
                if let Some(previous) = projected_summary.as_deref().or(self.compact_summary.as_deref()) {
                    compaction_input.insert(0, crate::context::compact_summary_message(previous));
                }
                if compaction.enabled
                    && compaction.cache_key_anchor.is_some()
                    && self.ctx.context_manager.soft_limit().is_some()
                    && self.ctx.model.capabilities().tool_calls
                    && self.ctx.model.history_protocol() != "legacy"
                {
                    let mut prefix = vec![Message::system(self.ctx.context_manager.system_prompt())];
                    prefix.extend_from_slice(&self.working_memory);
                    if let Some(goal_pos) = self.window.goal_position {
                        let position = goal_pos.saturating_sub(self.window.compacted);
                        if self.window.compacted <= goal_pos && position < compacted_count {
                            compaction_input
                                .insert(summary_count + position, Message::user(&self.step_prompt));
                        }
                    }
                    prefix.extend_from_slice(&compaction_input);
                    compaction.fork = Some(
                        rove_models::ModelTurnRequest::new(prefix, self.ctx.model_schemas())
                            .with_cache_anchor(compaction.cache_key_anchor.clone()),
                    );
                }
                if compaction.enabled && compaction.automatic_probe_allowed(chrono::Utc::now())
                    && let Err(dim) = self.ctx.shared.reserve(false, true)
                {
                    let (reason, output) = map_step_budget_stop(dim);
                    yield KernelBeforeModelTurnItem::Stop {
                        reason,
                        output: Some(output),
                    };
                    return;
                }
                let update = match maybe_compact_history(
                    compaction,
                    self.ctx.model,
                    &compaction_input,
                    flush_notes,
                    CompactionTrigger::Automatic,
                    chrono::Utc::now(),
                    cancel_token,
                )
                .await
                {
                    Ok(update) => {
                        self.ctx.shared.charge(&update.usage);
                        Some(update)
                    }
                    Err(CompactionDecline::Cancelled(usage)) => {
                        state.usage.accumulate(&usage);
                        self.ctx.shared.charge(&usage);
                        return;
                    }
                    Err(_) => None,
                };
                if let Some(mut update) = update {
                    state.usage.accumulate(&update.usage);
                    let usage = (update.usage != rove_models::Usage::default()).then_some(update.usage);
                    pruning = update.pruning.clone();
                    let summary_for_event = update.summary.clone();
                    if let Some(summary) = update.summary {
                        self.window.compacted += compacted_count;
                        let tail = (step_history.len() + kernel_history.len()).saturating_sub(self.window.compacted);
                        let keep_goal = usize::from(
                            self.window
                                .goal_position
                                .is_some_and(|pos| self.window.compacted <= pos),
                        );
                        update.state.retained_history_messages = Some((tail + keep_goal).saturating_sub(self.pending_steer_ids.len()));
                        self.compact_summary = Some(summary);
                        self.pending_cache_break_reason = Some("compaction".to_string());
                    }
                    yield KernelBeforeModelTurnItem::Event(StreamEvent::PromptCompacted {
                        usage,
                        summary: summary_for_event,
                        state: update.state,
                    });
                    if let Err(dim) = self.ctx.shared.check_available() {
                        let (reason, output) = map_step_budget_stop(dim);
                        yield KernelBeforeModelTurnItem::Stop {
                            reason,
                            output: Some(output),
                        };
                        return;
                    }
                }

                // The summary may be brand new this turn; it re-projects
                // through the guard like the unplanned loop's rebuild.
                let rebuilt_summary = self.ctx.memory_guard.as_ref().and_then(|guard| {
                    let mut guard = guard.lock().unwrap_or_else(|error| error.into_inner());
                    self.compact_summary
                        .as_deref()
                        .map(|summary| guard.project_erasure_text(summary))
                });
                context = self.ctx.context_manager.build_turn(
                    &self.window,
                    Message::user(&self.step_prompt),
                    &self.working_memory,
                    rebuilt_summary.as_deref().or(self.compact_summary.as_deref()),
                    step_history,
                    kernel_history,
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

            if let Err(dim) = self.ctx.shared.reserve(false, false) {
                let (reason, output) = map_step_budget_stop(dim);
                yield KernelBeforeModelTurnItem::Stop {
                    reason,
                    output: Some(output),
                };
                return;
            }
            let tool_schemas = self.ctx.descriptors();
            self.window.sent(&context.messages, &context.metadata.prompt_hash);
            let mut metadata = enrich_prompt_metadata(&self.ctx, context.metadata.clone(), &tool_schemas);
            metadata.apply_pruning(&pruning);
            metadata.cache_break_reason = self.pending_cache_break_reason.take();
            metadata.compact_boundary_seq =
                (self.window.compacted > 0).then_some(self.window.compacted as u64);
            yield KernelBeforeModelTurnItem::Event(StreamEvent::PromptBuilt {
                metadata: Box::new(metadata),
            });
            yield KernelBeforeModelTurnItem::Ready(context.messages);
        })
    }

    fn model_turn<'a>(
        &'a mut self,
        messages: Vec<Message>,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelModelTurnItem<Self::Event>> {
        let shared = self.ctx.shared.clone();
        let mut inner = run_kernel_model_turn(
            self.ctx.model,
            self.ctx.model_schemas(),
            messages,
            cancel_token,
            std::mem::take(&mut self.pending_steer_ids),
            self.ctx.steer_lifecycle.clone(),
            ModelTurnOptions {
                cache_key_anchor: self.ctx.compaction.cache_key_anchor.clone(),
                run_mode: self.ctx.run_mode,
                retry_policy: self.ctx.provider_retry.clone(),
                deadline_cancel: self.deadline_cancel.clone(),
                ptl_trimmed: None,
                max_output_tokens: self.next_max_output_tokens.take(),
                live_usage: None,
            },
        );
        Box::pin(stream! {
            while let Some(item) = inner.next().await {
                match &item {
                    KernelModelTurnItem::Finished(turn) => shared.charge(&turn.usage),
                    KernelModelTurnItem::Cancelled(usage)
                    | KernelModelTurnItem::Failed(_, usage) => shared.charge(usage),
                    KernelModelTurnItem::Event(_) => {}
                }
                yield item;
            }
        })
    }

    fn after_model_turn<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        turn: &'a crate::model_turn::ModelTurn,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
        self.window.observe(turn.usage.prompt_tokens);
        if turn.stop_reason == rove_models::StopReason::MaxTokens {
            self.next_max_output_tokens = Some(16_384);
        }
        match &turn.action {
            rove_core::Action::ToolCall { .. } => self.ctx.shared.record_requested_tools(1),
            rove_core::Action::ToolBatch { calls } => {
                self.ctx
                    .shared
                    .record_requested_tools(u32::try_from(calls.len()).unwrap_or(u32::MAX));
            }
            rove_core::Action::Final { .. } | rove_core::Action::Malformed { .. } => {}
        }
        Box::pin(async { KernelHook::continue_with(()) })
    }

    fn skipped_tool_event(call: &rove_core::ToolCallAction, reason: &str) -> Option<StreamEvent> {
        Some(
            crate::tool_turn::skip_call(
                call.clone(),
                reason.into(),
                rove_foundation::events::ToolSkipStatus::Blocked,
            )
            .0,
        )
    }

    fn tool_dispatch(event: &StreamEvent) -> Option<bool> {
        Some(matches!(event, StreamEvent::ToolCallStarted { .. }))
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
        let inner = crate::run_loop::scoped_tool_turn(
            &self.ctx,
            &mut self.active_instruction_target,
            action,
            cancel_token,
        );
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
        Box::pin(async move {
            if let Some(reason) = outcome.first_error_reason()
                && is_permission_denied(&reason)
            {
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
        let mut history = self
            .history
            .split_off(self.window.compacted.min(self.history.len()));
        history.extend(state.history.iter().cloned());
        StepKernelOutput {
            history,
            compact_summary: self.compact_summary.take(),
            compaction: self
                .compaction
                .take()
                .expect("step compaction state should be present"),
            total_reserved_tools: self.ctx.tool_budget.consumed(),
        }
    }
}

fn record_step_event(metrics: &mut StepRunMetrics, event: &StreamEvent) {
    match event {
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

fn is_permission_denied(reason: &str) -> bool {
    reason.starts_with("Permission denied:")
}
