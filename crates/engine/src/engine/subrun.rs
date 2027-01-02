//! Driver half of Fork-A subagent delegation.
//!
//! The request/outcome types, the [`SubRunSpawn`] trait, and the `task` tool
//! itself live in `rove-tools`; this module holds everything that must touch
//! the engine's turn primitives (`run_model_turn`, `run_tool_turn`,
//! `ToolTurnContext`, `append_tool_history`) to actually drive a child kernel.
//! `tool_turn.rs` attaches the spawner to each invocation's `ToolContext` as
//! `Arc<dyn SubRunSpawn>` so `DelegateTool` resolves it without naming this
//! type.

use std::sync::{Arc, Mutex};

use async_stream::stream;
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use rove_agents::AgentRuntimeProfile;
use rove_core::{
    AgentKernelHost, KernelBeforeModelTurnItem, KernelFinalAction, KernelHook, KernelItem,
    KernelLimits, KernelModelTurnItem, KernelState, KernelTermination, KernelToolAction,
    KernelToolTurnItem, ToolRegistry, run_agent_kernel,
};
use rove_models::{Message, ModelClient, ModelToolSchema, Usage};
use rove_tools::delegate::{
    DELEGATE_TOOL_NAME, SubRunApprovalParts, SubRunError, SubRunOutcome, SubRunRequest,
    SubRunSpawn, SubUsageLedger, SubagentRegistry,
};
use rove_tools::runtime_context::RuntimeToolServices;

use crate::context::window::{TurnWindow, shrink_rejected_prompt};
use crate::engine::budget::SharedRunBudget;
use crate::engine::recovery::ProviderRetryPolicy;
use crate::engine::tool_turn::{
    ToolAction, ToolTurnContext, ToolTurnItem, ToolTurnOutcome, append_tool_history, run_tool_turn,
};
use rove_foundation::events::StreamEvent;
use rove_foundation::execution::ExecutionBudgetDimension;
use rove_foundation::prompt_metadata::estimate_messages_tokens;

/// Internal transport acknowledgement, never a second lifecycle contract.
/// Tool starts cannot advance until the parent publishes their reservation
/// snapshot and canonical event to its durable consumer.
pub(crate) struct SubagentEventDelivery {
    pub event: StreamEvent,
    pub acknowledged: Option<oneshot::Sender<()>>,
}

/// Hard cap on delegation depth. The child is built without a model or event
/// sink on its tool context, so it can never spawn in this phase; the guard is
/// a second line of defence for embeddings that attach a spawner deeper
/// anyway. Named because stage 3 (per-subagent stop / observability) needs the
/// same bound.
const MAX_DELEGATION_DEPTH: u8 = 2;

/// Default cap on a sub-run's model turns when the caller does not ask for one.
const DEFAULT_MAX_TURNS: u32 = 16;
/// Ceiling for `max_turns` so a caller cannot hand the child an unbounded turn
/// count.
const MAX_TURNS_LIMIT: u32 = 64;
/// Bounded tool-call and repair budgets so a child cannot spin inside the
/// parent's tool call.
const MAX_TOOL_CALLS_LIMIT: u32 = 256;
const MAX_REPAIRS_LIMIT: u32 = 4;

/// Removes a sub-run's registry entry when dropped, so `SubRunSpawner::run`
/// cannot leak a dead token through any of its early-return paths.
struct SubagentRegistration {
    registry: SubagentRegistry,
    parent_call_id: rove_core::CallId,
}

impl Drop for SubagentRegistration {
    fn drop(&mut self) {
        self.registry.remove(&self.parent_call_id);
    }
}

/// Runs one delegation request to completion inside the current tool call.
///
/// Owned by the engine through `ToolContext::with_extension` (as
/// `Arc<dyn SubRunSpawn>`). Holds everything a child kernel needs that the
/// tool itself does not know: the live model client, a frozen registry
/// snapshot (with `task` already removed), runtime services for child tool
/// contexts, the side-channel into the parent event stream, the parent call
/// identity, and the depth guard.
pub(crate) struct SubRunSpawner {
    model: Arc<dyn ModelClient>,
    /// Frozen when the tool turn started, so a catalog refresh during the
    /// child run cannot swap tools underneath it. It still contains `task` —
    /// `ToolRegistry` has no remove API — but the child's model schemas filter
    /// it out and its tool context is built without a model or event sink, so
    /// a dispatched `task` there fails through `DelegateTool`'s absent-spawner
    /// error instead of recursing.
    registry: ToolRegistry,
    agent_profile: Option<Arc<AgentRuntimeProfile>>,
    services: RuntimeToolServices,
    /// Runtime-tool-context extras the child tool turn mirrors from the parent.
    approval: SubRunApprovalParts,
    /// Events pushed here are already `SubagentEvent`-wrapped; the tool turn
    /// drains them into the parent stream attributed to `parent_call_id`.
    events: mpsc::Sender<SubagentEventDelivery>,
    /// The parent `task` call this spawner serves — the attribution edge.
    parent_call_id: rove_core::CallId,
    /// `0` for a top-level run; each spawned child would get +1.
    depth: u8,
    /// Shared sink the child run's kernel counters land in; the parent run
    /// loop drains it when it charges its own budget.
    usage_ledger: Arc<std::sync::Mutex<SubUsageLedger>>,
    tool_budget: rove_core::SharedToolBudget,
    shared: SharedRunBudget,
    retry_policy: ProviderRetryPolicy,
    deadline_cancel: CancellationToken,
    /// Registry this sub-run publishes its child token under `parent_call_id`
    /// into while it runs, so an embedding's per-subagent stop can find and
    /// cancel exactly this child without touching the parent run.
    subagents: SubagentRegistry,
    /// The parent run's memory scope visibility. A delegate shares the
    /// parent's session and resolved agent profile, so bindings mean the
    /// same inside it; scoping memory to a sub-run's own identity would be
    /// meaningless since sub-runs have no session of their own.
    memory_visibility: rove_state::memory::durable::ScopeVisibility,
    plan_mode: Option<Arc<rove_tools::plan_mode::PlanModeRuntime>>,
}

impl SubRunSpawner {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        model: Arc<dyn ModelClient>,
        registry: ToolRegistry,
        services: RuntimeToolServices,
        approval: SubRunApprovalParts,
        events: mpsc::Sender<SubagentEventDelivery>,
        parent_call_id: rove_core::CallId,
        depth: u8,
        usage_ledger: Arc<std::sync::Mutex<SubUsageLedger>>,
        tool_budget: rove_core::SharedToolBudget,
        shared: SharedRunBudget,
        retry_policy: ProviderRetryPolicy,
        deadline_cancel: CancellationToken,
        subagents: SubagentRegistry,
        memory_visibility: rove_state::memory::durable::ScopeVisibility,
        plan_mode: Option<Arc<rove_tools::plan_mode::PlanModeRuntime>>,
    ) -> Self {
        Self {
            model,
            registry,
            agent_profile: None,
            services,
            approval,
            events,
            parent_call_id,
            depth,
            usage_ledger,
            tool_budget,
            shared,
            retry_policy,
            deadline_cancel,
            subagents,
            memory_visibility,
            plan_mode,
        }
    }

    fn restrict_registry(&self) {
        if let Some(profile) = &self.agent_profile {
            self.registry
                .retain_tools(|descriptor| match descriptor.capability_id.as_deref() {
                    Some(capability) => profile.effective_capabilities.contains(capability),
                    None => profile.is_legacy(),
                });
        }
    }

    pub(crate) fn with_agent_profile(mut self, profile: Option<Arc<AgentRuntimeProfile>>) -> Self {
        self.agent_profile = profile;
        self.restrict_registry();
        self
    }

    /// The token a stage-3 per-subagent stop can cancel for just this child.
    /// [`SubRunSpawner::run`] registers the token it actually drives under
    /// `parent_call_id`; this helper stays for callers that need a child token
    /// without running the kernel.
    fn child_token_for(&self, parent: &CancellationToken) -> CancellationToken {
        parent.child_token()
    }

    /// Drive one child kernel to completion.
    ///
    /// `parent_token` is the invoking tool context's cancel token; the child
    /// runs under a `child_token()` of it, so a parent cancel cascades but a
    /// future per-subagent stop can target just this child. Every
    /// `KernelItem::Event` is pushed into the side channel as
    /// `SubagentEvent { parent_call_id }`.
    async fn run(
        &self,
        request: SubRunRequest,
        parent_token: &CancellationToken,
    ) -> Result<SubRunOutcome, SubRunError> {
        if self.depth >= MAX_DELEGATION_DEPTH {
            return Err(SubRunError::DepthLimit);
        }
        let child_cancel = parent_token.child_token();
        // Publish the child token before the kernel starts so a per-subagent
        // stop issued while the run is being set up still lands. The guard
        // removes it on every exit from `run` — early error returns included —
        // so the registry never advertises a token nobody is polling.
        self.subagents
            .register(self.parent_call_id, child_cancel.clone());
        let _registration = SubagentRegistration {
            registry: self.subagents.clone(),
            parent_call_id: self.parent_call_id,
        };

        let role = request
            .agent
            .as_deref()
            .and_then(|raw| rove_tools::delegate::SubagentRole::parse(raw).ok());
        let max_turns = request
            .max_turns
            .unwrap_or_else(|| {
                role.map_or(
                    DEFAULT_MAX_TURNS,
                    rove_tools::delegate::SubagentRole::default_max_turns,
                )
            })
            .min(MAX_TURNS_LIMIT);
        let effective_read_only = request.read_only
            || role.is_some_and(rove_tools::delegate::SubagentRole::forces_read_only);
        let limits = KernelLimits {
            max_model_turns: Some(max_turns),
            max_tool_calls: Some(MAX_TOOL_CALLS_LIMIT),
            max_repairs: Some(MAX_REPAIRS_LIMIT),
        };

        // `task`, collaboration launchers, and hosted plan-mode tools are
        // excluded from every child snapshot so subagents cannot recurse or
        // hijack parent Plan Mode.
        let child_registry = self.registry.snapshot();
        child_registry.retain_tools(|descriptor| {
            !matches!(
                descriptor.name.as_str(),
                DELEGATE_TOOL_NAME
                    | rove_tools::acp_client::EXTERNAL_ACP_TOOL_NAME
                    | "create_subtask_group"
                    | "wait_subtasks"
                    | "get_subtask"
                    | "enter_plan_mode"
                    | "update_plan_draft"
                    | "update_plan_todos"
                    | "submit_plan"
            )
        });
        if effective_read_only {
            child_registry
                .retain_tools(|descriptor| !descriptor.destructive && !descriptor.interactive);
        } else if role == Some(rove_tools::delegate::SubagentRole::Verifier) {
            child_registry.retain_tools(|descriptor| {
                !descriptor.interactive
                    && !matches!(
                        descriptor.name.as_str(),
                        "write_file"
                            | "edit_file"
                            | "apply_patch"
                            | "delete_path"
                            | "move_path"
                            | "workspace_rewind"
                            | "git_stage"
                            | "git_commit"
                            | "git_branch"
                    )
            });
        }
        let tool_schemas: Vec<ModelToolSchema> = child_registry.model_schemas();
        let window = TurnWindow::new(Some(1), &tool_schemas);
        let host = SubagentKernelHost {
            file_reads: Default::default(),
            window,
            model: Arc::clone(&self.model),
            tool_schemas,
            registry: child_registry,
            agent_profile: self.agent_profile.clone(),
            services: self.services.clone(),
            approval: self.approval.clone(),
            depth: self.depth,
            subagents: self.subagents.clone(),
            tool_budget: self.tool_budget.clone(),
            shared: self.shared.clone(),
            retry_policy: self.retry_policy.clone(),
            deadline_cancel: self.deadline_cancel.clone(),
            accounting: SubRunAccounting {
                ledger: Arc::clone(&self.usage_ledger),
                prior_usage: Usage::default(),
                in_flight_usage: Arc::new(Mutex::new(Usage::default())),
                model_turns: 0,
                tool_calls: 0,
                repairs: 0,
            },
            memory_visibility: self.memory_visibility.clone(),
            // A child reads the same workspace memory through its tools, so a
            // deletion or revocation mid-child applies to it exactly like the
            // parent. The query is the child's own prompt — it never received
            // the parent's automatic recall.
            memory_guard: crate::context::memory_invalidation::ActiveMemoryGuard::new(
                self.services.memory_paths.durable_dir.clone(),
                &request.prompt,
                self.services.memory_paths.recall_limit,
                self.memory_visibility.clone(),
                self.services.memory_paths.user_durable_dir.clone(),
            ),
            plan_mode: self.plan_mode.clone(),
        };
        let state = KernelState::new(vec![
            Message::system(subagent_system_prompt(&self.services, role)),
            Message::user(request.prompt.clone()),
        ]);

        let mut kernel = run_agent_kernel(host, state, limits, child_cancel.clone());
        let parent_call_id = self.parent_call_id;
        let events = self.events.clone();
        let mut finished = None;
        while let Some(item) = kernel.next().await {
            match item {
                KernelItem::Event(event) => {
                    let (acknowledged, acknowledgement) =
                        if matches!(event, StreamEvent::ToolCallStarted { .. }) {
                            let (tx, rx) = oneshot::channel();
                            (Some(tx), Some(rx))
                        } else {
                            (None, None)
                        };
                    let delivery = SubagentEventDelivery {
                        event: StreamEvent::SubagentEvent {
                            parent_call_id,
                            event: Box::new(event),
                        },
                        acknowledged,
                    };
                    let sent = tokio::select! {
                        biased;
                        _ = child_cancel.cancelled() => false,
                        sent = events.send(delivery) => sent.is_ok(),
                    };
                    if !sent {
                        child_cancel.cancel();
                        continue;
                    }
                    if let Some(acknowledgement) = acknowledgement {
                        let received = tokio::select! {
                            biased;
                            _ = child_cancel.cancelled() => false,
                            received = acknowledgement => received.is_ok(),
                        };
                        if !received {
                            // Drive cancellation to a kernel result so known
                            // model usage still reaches the parent ledger.
                            child_cancel.cancel();
                        }
                    }
                }
                KernelItem::Finished(result) => {
                    finished = Some(result);
                    break;
                }
            }
        }

        let Some(result) = finished else {
            return Err(SubRunError::Incomplete);
        };
        let outcome = SubRunOutcome {
            output: match &result.termination {
                KernelTermination::Final { output } => Some(output.clone()),
                KernelTermination::Extension { output, .. } => output.clone(),
                _ => None,
            },
            usage: result.state.usage,
            model_turns: result.state.model_turns,
            tool_calls: result.state.tool_calls,
            repairs: result.state.repairs,
        };
        match result.termination {
            KernelTermination::Final { .. } => Ok(outcome),
            KernelTermination::Extension { reason, .. } => Err(reason),
            KernelTermination::Cancelled => Err(SubRunError::Cancelled),
            KernelTermination::ModelFailed(error) => {
                Err(SubRunError::ModelFailed(error.to_string()))
            }
            KernelTermination::ModelTurnLimit => Err(SubRunError::TurnLimit),
            KernelTermination::ToolCallLimit => Err(SubRunError::ToolCallLimit),
            KernelTermination::RepairLimit => Err(SubRunError::RepairLimit),
            KernelTermination::IncompleteBeforeModelTurn
            | KernelTermination::IncompleteModelTurn
            | KernelTermination::IncompleteToolTurn => Err(SubRunError::Incomplete),
        }
    }
}

impl SubRunSpawn for SubRunSpawner {
    fn run<'a>(
        &'a self,
        request: SubRunRequest,
        parent_token: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<SubRunOutcome, SubRunError>> {
        Box::pin(SubRunSpawner::run(self, request, parent_token))
    }

    fn child_token_for(&self, parent: &CancellationToken) -> CancellationToken {
        SubRunSpawner::child_token_for(self, parent)
    }
}

fn subagent_system_prompt(
    services: &RuntimeToolServices,
    role: Option<rove_tools::delegate::SubagentRole>,
) -> String {
    let guidance = match role {
        Some(rove_tools::delegate::SubagentRole::Explorer) => {
            "Role: explorer. Rapidly locate relevant files, symbols, and evidence using read-only tools. Do not attempt modifications; return concise paths, line numbers, and findings."
        }
        Some(rove_tools::delegate::SubagentRole::Architect) => {
            "Role: architect. Perform read-only root-cause analysis and design evaluation. Return clear trade-offs, affected files, and a minimal implementation plan without modifying files."
        }
        Some(rove_tools::delegate::SubagentRole::Coder) => {
            "Role: coder. Implement the assigned, bounded code change cleanly, follow repository conventions, run targeted checks, and report exact paths and verification outcomes."
        }
        Some(rove_tools::delegate::SubagentRole::Verifier) => {
            "Role: verifier. Independently run builds, tests, and read-only checks to validate the requested behavior. Do not modify source files; report exact commands, exit outcomes, and failures."
        }
        None => "Complete the task given as the user message and return a concise final answer.",
    };
    format!(
        "You are a delegated subagent inside one rove run. {guidance} \
        Workspace root: {}. You cannot delegate further.",
        services.workspace.root.display()
    )
}

/// Writes known usage even when parent cancellation drops the child stream.
struct SubRunAccounting {
    ledger: Arc<Mutex<SubUsageLedger>>,
    prior_usage: Usage,
    in_flight_usage: Arc<Mutex<Usage>>,
    model_turns: u32,
    tool_calls: u32,
    repairs: u32,
}

impl SubRunAccounting {
    fn checkpoint(&mut self, state: &KernelState) {
        self.prior_usage.clone_from(&state.usage);
        *self
            .in_flight_usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Usage::default();
        self.model_turns = state.model_turns;
        self.tool_calls = state.tool_calls;
        self.repairs = state.repairs;
    }
}

impl Drop for SubRunAccounting {
    fn drop(&mut self) {
        let in_flight = self
            .in_flight_usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.prior_usage.accumulate(&in_flight);
        self.ledger
            .lock()
            .expect("the subagent usage ledger lock is poisoned")
            .record(
                self.model_turns,
                self.tool_calls,
                self.repairs,
                self.prior_usage.clone(),
            );
    }
}

/// Minimal `AgentKernelHost` for a delegated run.
///
/// Far simpler than `UnplannedKernelHost`: no steers, no compaction, no
/// instruction overlays, no agent profile, no silent-turn recovery. It reuses
/// the parent's `Executor` through a borrowed `ToolTurnContext` built per tool
/// turn, so approval, boundary, and artifact rules match a top-level run.
struct SubagentKernelHost {
    file_reads: Arc<rove_tools::file_reads::FileReadState>,
    window: TurnWindow,
    model: Arc<dyn ModelClient>,
    tool_schemas: Vec<ModelToolSchema>,
    /// Owned snapshot the borrowed `ToolTurnContext` points into; the context
    /// is rebuilt per `tool_turn` call so the stream lifetime stays inside
    /// this host's borrow.
    registry: ToolRegistry,
    agent_profile: Option<Arc<AgentRuntimeProfile>>,
    services: RuntimeToolServices,
    approval: SubRunApprovalParts,
    /// Depth this child itself is at; its own tool context inherits it so a
    /// nested `task` spawner would be created at the right depth if one ever
    /// existed (it does not, because `model`/`events` are `None` there).
    depth: u8,
    /// The run's shared subagent registry, forwarded onto the child's own
    /// tool-turn context so the `ToolTurnContext` shape stays complete even
    /// though a child can never reach the spawn path.
    subagents: SubagentRegistry,
    tool_budget: rove_core::SharedToolBudget,
    shared: SharedRunBudget,
    retry_policy: ProviderRetryPolicy,
    deadline_cancel: CancellationToken,
    accounting: SubRunAccounting,
    /// Per-child invalidation state: children are short and bounded, but a
    /// deleted topic must leave their next prompt all the same.
    memory_guard: crate::context::memory_invalidation::ActiveMemoryGuard,
    /// Inherited parent visibility for the child's memory tools.
    memory_visibility: rove_state::memory::durable::ScopeVisibility,
    plan_mode: Option<Arc<rove_tools::plan_mode::PlanModeRuntime>>,
}

impl SubagentKernelHost {
    fn tool_turn_context(&self, cancel_token: CancellationToken) -> ToolTurnContext<'_> {
        ToolTurnContext {
            file_reads: self.file_reads.clone(),
            steer_rx: None,
            session_id: self.approval.session_id,
            registry: &self.registry,
            workspace: &self.services.workspace,
            environment: Arc::clone(&self.services.environment),
            memory_paths: &self.services.memory_paths,
            approval_policy: self.services.approval_policy,
            approval_decision: self.approval.approval_decision,
            approval_provider: self.approval.approval_provider.clone(),
            input_provider: self.services.input_provider.clone(),
            hooks: self.approval.hooks.clone(),
            cancel_token,
            tool_artifacts: self.services.tool_artifacts.clone(),
            agent_profile: self.agent_profile.clone(),
            session_evidence: None,
            memory_visibility: self.memory_visibility.clone(),
            run_mode: self.approval.run_mode,
            // No model on the child's own tool context: even if the child
            // model somehow emits a `task` call (e.g. via the compatibility
            // text path), `build_subrun_spawner` returns `None` and
            // `DelegateTool` errors cleanly instead of recursing.
            model: None,
            subagent_depth: self.depth,
            subagent_usage_ledger: Arc::new(std::sync::Mutex::new(SubUsageLedger::default())),
            tool_budget: self.tool_budget.clone(),
            shared: self.shared.clone(),
            retry_policy: self.retry_policy.clone(),
            deadline_cancel: self.deadline_cancel.clone(),
            subagents: self.subagents.clone(),
            plan_mode: self.plan_mode.clone(),
        }
    }
}

impl AgentKernelHost for SubagentKernelHost {
    type Event = StreamEvent;
    type Stop = SubRunError;
    type ToolOutcome = ToolTurnOutcome;
    type Output = ();

    fn before_model_turn<'a>(
        &'a mut self,
        state: &'a mut KernelState,
        _cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelBeforeModelTurnItem<Self::Event, Self::Stop>> {
        self.accounting.checkpoint(state);
        // The child history already carries its system guidance plus every
        // prior turn; there is no working-memory assembly to repair, but the
        // same invalidation projection applies to memory tool results quoted
        // into the child's history.
        Box::pin(stream! {
            if let Err(dim) = self.shared.reserve(true, false) {
                let stop = match dim {
                    ExecutionBudgetDimension::ActiveTime | ExecutionBudgetDimension::WallTime => {
                        SubRunError::Cancelled
                    }
                    ExecutionBudgetDimension::TotalTokens | ExecutionBudgetDimension::Cost => {
                        SubRunError::ModelFailed("shared token budget exhausted".to_string())
                    }
                    _ => SubRunError::TurnLimit,
                };
                yield KernelBeforeModelTurnItem::Stop {
                    reason: stop,
                    output: None,
                };
                return;
            }
            let application = crate::context::memory_invalidation::project_memory_invalidation(
                &mut self.memory_guard,
                &[&state.history],
            );
            if application.repaired {
                yield KernelBeforeModelTurnItem::Event(StreamEvent::ModelStatus {
                    status: "memory_invalidation".to_string(),
                    message: crate::run_loop::memory_invalidation_message(&application.report),
                });
            }
            let mut history = match application.projected_histories.into_iter().next().flatten() {
                Some(projected) => projected,
                None => state.history.clone(),
            };
            self.window.microcompact(&mut history, 0, 64_000);
            let mut shrinks = 0u8;
            while estimate_messages_tokens(&history) > 64_000
                && shrinks < 8
                && shrink_rejected_prompt(&mut history)
            {
                shrinks += 1;
            }
            yield KernelBeforeModelTurnItem::Ready(history);
        })
    }

    fn model_turn<'a>(
        &'a mut self,
        messages: Vec<Message>,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelModelTurnItem<Self::Event>> {
        let anchor = self.approval.session_id.map(|session| {
            let profile = self
                .agent_profile
                .as_ref()
                .map_or("", |profile| profile.profile_hash.as_str());
            let signature = rove_foundation::prompt_metadata::stable_hash(
                &serde_json::to_string(&self.tool_schemas).unwrap_or_default(),
            );
            rove_foundation::prompt_metadata::session_cache_anchor(session, profile, &signature)
        });
        self.accounting.model_turns = self.accounting.model_turns.saturating_add(1);
        let shared = self.shared.clone();
        let accounting_usage = Arc::clone(&self.accounting.in_flight_usage);
        let mut inner = crate::run_loop::run_kernel_model_turn(
            self.model.as_ref(),
            self.tool_schemas.clone(),
            messages,
            cancel_token,
            Vec::new(),
            None,
            crate::run_loop::ModelTurnOptions {
                cache_key_anchor: anchor,
                run_mode: self.approval.run_mode,
                retry_policy: self.retry_policy.clone(),
                deadline_cancel: self.deadline_cancel.clone(),
                ptl_trimmed: None,
                max_output_tokens: None,
                live_usage: Some(Arc::clone(&accounting_usage)),
            },
        );
        Box::pin(stream! {
            while let Some(item) = inner.next().await {
                match item {
                    KernelModelTurnItem::Event(event) => {
                        yield KernelModelTurnItem::Event(event);
                    }
                    KernelModelTurnItem::Finished(turn) => {
                        *accounting_usage
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            turn.usage.clone();
                        shared.charge(&turn.usage);
                        yield KernelModelTurnItem::Finished(turn);
                        return;
                    }
                    KernelModelTurnItem::Cancelled(usage) => {
                        *accounting_usage
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = usage.clone();
                        shared.charge(&usage);
                        yield KernelModelTurnItem::Cancelled(usage);
                        return;
                    }
                    KernelModelTurnItem::Failed(error, usage) => {
                        *accounting_usage
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = usage.clone();
                        shared.charge(&usage);
                        yield KernelModelTurnItem::Failed(error, usage);
                        return;
                    }
                }
            }
        })
    }

    fn after_model_turn<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        turn: &'a rove_core::model_turn::ModelTurn,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
        self.window.observe(turn.usage.prompt_tokens);
        match &turn.action {
            rove_core::Action::ToolCall { .. } => self.shared.record_requested_tools(1),
            rove_core::Action::ToolBatch { calls } => {
                self.shared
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
            KernelToolAction::Call(call) => self.approval.hooks.commands().call_cost(&call.name),
            KernelToolAction::Batch(calls) => calls.iter().fold(0u32, |total, call| {
                total.saturating_add(self.approval.hooks.commands().call_cost(&call.name))
            }),
        }
    }

    fn shared_tool_budget(&self) -> Option<&rove_core::SharedToolBudget> {
        Some(&self.tool_budget)
    }

    fn tool_turn<'a>(
        &'a mut self,
        action: KernelToolAction,
        cancel_token: CancellationToken,
    ) -> BoxStream<'a, KernelToolTurnItem<Self::Event, Self::ToolOutcome>> {
        self.accounting.tool_calls = self
            .accounting
            .tool_calls
            .saturating_add(self.tool_call_cost(&action));
        let action = match action {
            KernelToolAction::Call(call) => ToolAction::Call(call),
            KernelToolAction::Batch(calls) => ToolAction::Batch(calls),
        };
        Box::pin(stream! {
            // Built inside the stream so the borrowed `ToolTurnContext` lives
            // exactly as long as the tool-turn future borrowing it. The kernel
            // passes the child cancel token straight through, so the context
            // sees the same token the turn was invoked with.
            let ctx = self.tool_turn_context(cancel_token);
            let mut inner = run_tool_turn(ctx, action);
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
        _outcome: &'a Self::ToolOutcome,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<(), Self::Event, Self::Stop>> {
        Box::pin(async { KernelHook::continue_with(()) })
    }

    fn after_final<'a>(
        &'a mut self,
        _state: &'a mut KernelState,
        _output: &'a str,
        _cancel_token: CancellationToken,
    ) -> BoxFuture<'a, KernelHook<KernelFinalAction, Self::Event, Self::Stop>> {
        Box::pin(async { KernelHook::continue_with(KernelFinalAction::Complete) })
    }

    fn finish_output(&mut self, state: &KernelState) -> Self::Output {
        self.accounting.checkpoint(state);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio_util::sync::CancellationToken;

    use rove_core::{CallId, Tool, ToolContext, ToolRegistry};
    use rove_models::{FakeModelClient, FakeTurn};
    use rove_tools::delegate::{
        DelegateTool, SubRunApprovalParts, SubRunError, SubRunRequest, SubRunSpawn, SubUsageLedger,
        SubagentRegistry,
    };
    use rove_tools::echo::EchoTool;
    use rove_tools::runtime_context::RuntimeToolServices;

    use super::{MAX_DELEGATION_DEPTH, SubRunSpawner};
    use rove_foundation::environment::local_environment;
    use rove_foundation::events::StreamEvent;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{ApprovalDecision, ApprovalPolicy, RunMode};
    use rove_state::memory::paths::MemoryPaths;
    use rove_tools::hooks::HookRegistry;

    fn fixture_services(workspace: &Workspace) -> RuntimeToolServices {
        RuntimeToolServices {
            workspace: workspace.clone(),
            environment: local_environment(workspace),
            memory_paths: MemoryPaths::from_workspace(workspace, 8),
            approval_policy: ApprovalPolicy::Auto,
            input_provider: None,
            tool_artifacts: None,
            run_mode: RunMode::Normal,
            model_supports_images: true,
        }
    }

    fn fixture_spawner(
        model: Arc<dyn rove_models::ModelClient>,
        registry: ToolRegistry,
        workspace: &Workspace,
        events: tokio::sync::mpsc::Sender<StreamEvent>,
        parent_call_id: CallId,
        depth: u8,
    ) -> (SubRunSpawner, Arc<Mutex<SubUsageLedger>>, SubagentRegistry) {
        let ledger = Arc::new(Mutex::new(SubUsageLedger::default()));
        let subagents = SubagentRegistry::default();
        // Unit fixtures consume plain events. Acknowledge only after their
        // receiving channel has accepted the canonical event.
        let (child_events, mut child_rx) =
            tokio::sync::mpsc::channel::<super::SubagentEventDelivery>(64);
        tokio::spawn(async move {
            while let Some(delivery) = child_rx.recv().await {
                if events.send(delivery.event).await.is_err() {
                    break;
                }
                if let Some(acknowledged) = delivery.acknowledged {
                    let _ = acknowledged.send(());
                }
            }
        });
        let spawner = SubRunSpawner::new(
            model,
            registry,
            fixture_services(workspace),
            SubRunApprovalParts {
                session_id: None,
                approval_decision: ApprovalDecision::Approve,
                approval_provider: None,
                hooks: HookRegistry::default(),
                run_mode: RunMode::Normal,
            },
            child_events,
            parent_call_id,
            depth,
            Arc::clone(&ledger),
            rove_core::SharedToolBudget::default(),
            crate::engine::budget::SharedRunBudget::default(),
            crate::engine::recovery::ProviderRetryPolicy::default(),
            CancellationToken::new(),
            subagents.clone(),
            Default::default(),
            None,
        );
        (spawner, ledger, subagents)
    }

    #[tokio::test]
    async fn concurrent_children_share_the_parent_remaining_tool_budget() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let budget = rove_core::SharedToolBudget::new(Some(3));
        assert!(budget.try_reserve(2), "two parent task calls reserve first");
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(rove_tools::fs::FsWriteTool::new(
            workspace.root.clone(),
        )));
        let mut spawners = Vec::new();
        let mut receivers = Vec::new();
        for path in ["child-a.txt", "child-b.txt"] {
            let model = Arc::new(FakeModelClient::with_turns(
                "child done".into(),
                vec![FakeTurn::ToolUse {
                    id: path.into(),
                    name: "write_file".into(),
                    args: serde_json::json!({"path":path,"content":"created"}),
                }],
            ));
            let (events, receiver) = tokio::sync::mpsc::channel(64);
            let (mut spawner, _, _) = fixture_spawner(
                model,
                registry.snapshot(),
                &workspace,
                events,
                CallId::new(),
                0,
            );
            spawner.tool_budget = budget.clone();
            spawners.push(spawner);
            receivers.push(receiver);
        }
        let cancel = CancellationToken::new();
        let results = futures::future::join_all(spawners.iter().map(|spawner| {
            SubRunSpawn::run(
                spawner,
                SubRunRequest {
                    prompt: "write the child file".into(),
                    agent: None,
                    max_turns: None,
                    read_only: false,
                },
                &cancel,
            )
        }))
        .await;
        assert!(
            results
                .iter()
                .any(|result| matches!(result, Err(SubRunError::ToolCallLimit)))
        );
        assert_eq!(
            ["child-a.txt", "child-b.txt"]
                .into_iter()
                .filter(|path| workspace.root.join(path).exists())
                .count(),
            1
        );
        assert_eq!(budget.consumed(), 3);
        let mut completed = 0;
        drop(spawners);
        for receiver in &mut receivers {
            while let Some(event) = receiver.recv().await {
                if matches!(event, StreamEvent::SubagentEvent { event, .. } if matches!(*event, StreamEvent::ToolCallCompleted { .. }))
                {
                    completed += 1;
                }
            }
        }
        assert_eq!(completed, 1);
    }

    #[tokio::test]
    async fn depth_guard_refuses_nested_delegation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let (events, _rx) = tokio::sync::mpsc::channel(8);
        let model = Arc::new(FakeModelClient::new("unused".to_string()));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        let (spawner, _ledger, _subagents) = fixture_spawner(
            model,
            registry,
            &workspace,
            events,
            CallId::new(),
            MAX_DELEGATION_DEPTH,
        );

        let result = SubRunSpawn::run(
            &spawner,
            SubRunRequest {
                prompt: "go deeper".to_string(),
                agent: None,
                max_turns: None,
                read_only: false,
            },
            &CancellationToken::new(),
        )
        .await;
        assert!(matches!(result, Err(SubRunError::DepthLimit)));
    }

    /// The core Fork-A contract: a scripted child turn runs a real tool call,
    /// every child event reaches the parent channel already wrapped in
    /// `SubagentEvent` with the parent's call id, the child's counters land in
    /// the usage ledger, and the final text is the tool result.
    #[tokio::test]
    async fn sub_run_streams_wrapped_events_and_returns_final_text() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let parent_call_id = CallId::new();
        let (events, mut rx) = tokio::sync::mpsc::channel(64);

        // Turn 1: call `echo`; turn 2: final answer.
        let model = Arc::new(FakeModelClient::with_turns(
            "fallback".to_string(),
            vec![
                FakeTurn::ToolUse {
                    id: "call-1".to_string(),
                    name: "echo".to_string(),
                    args: serde_json::json!({"message": "child-tool-output"}),
                },
                FakeTurn::Text("the child answer".to_string()),
            ],
        ));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        let (spawner, ledger, _subagents) =
            fixture_spawner(model, registry, &workspace, events, parent_call_id, 0);

        let outcome = SubRunSpawn::run(
            &spawner,
            SubRunRequest {
                prompt: "say hi via echo".to_string(),
                agent: None,
                max_turns: Some(8),
                read_only: false,
            },
            &CancellationToken::new(),
        )
        .await
        .expect("the sub-run completes");

        assert_eq!(outcome.output.as_deref(), Some("the child answer"));
        assert_eq!(outcome.model_turns, 2);
        assert_eq!(outcome.tool_calls, 1);

        // Drain every wrapped event the child pushed while it ran.
        drop(spawner);
        let mut wrapped = Vec::new();
        while let Some(event) = rx.recv().await {
            wrapped.push(event);
        }
        assert!(!wrapped.is_empty());
        for event in &wrapped {
            match event {
                StreamEvent::SubagentEvent {
                    parent_call_id: id,
                    event,
                } => {
                    assert_eq!(*id, parent_call_id);
                    // A nested SubagentEvent must never occur.
                    assert!(!matches!(**event, StreamEvent::SubagentEvent { .. }));
                }
                other => panic!("expected wrapped SubagentEvent, got {other:?}"),
            }
        }
        // The child's echo lifecycle appears, attributed to the parent call.
        let inner_names: Vec<String> = wrapped
            .iter()
            .filter_map(|event| match event {
                StreamEvent::SubagentEvent { event, .. } => Some(event.event_name().to_string()),
                _ => None,
            })
            .collect();
        assert!(inner_names.iter().any(|name| name == "llm_message"));
        assert!(inner_names.iter().any(|name| name == "tool_call_started"));
        assert!(inner_names.iter().any(|name| name == "tool_call_completed"));

        // The parent budget's ledger charged the child's kernel counters once.
        let charged = ledger
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain();
        assert_eq!(charged.len(), 1);
        assert_eq!(charged[0].0, 2);
        assert_eq!(charged[0].1, 1);
        assert!(
            ledger
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain()
                .is_empty()
        );
    }

    /// A `task` call routed through the real `Tool` path end-to-end: the
    /// extension on `ToolContext` is what makes delegation available.
    #[tokio::test]
    async fn delegate_tool_runs_a_sub_run_through_the_extension() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let (events, _rx) = tokio::sync::mpsc::channel(32);
        let model = Arc::new(FakeModelClient::new("final from fake".to_string()));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        let (spawner, _ledger, _subagents) =
            fixture_spawner(model, registry, &workspace, events, CallId::new(), 0);

        let spawner: Arc<dyn SubRunSpawn> = Arc::new(spawner);
        let ctx = ToolContext::new(CallId::new(), CancellationToken::new())
            .with_extension(Arc::new(spawner));
        let output = DelegateTool::new()
            .execute(serde_json::json!({"prompt": "answer"}), &ctx)
            .await
            .unwrap();
        assert_eq!(output.content, "final from fake");
    }

    #[test]
    fn subagent_registry_register_cancel_remove_round_trip() {
        let registry = SubagentRegistry::default();
        let call_id = CallId::new();
        assert!(registry.active_ids().is_empty());
        assert!(!registry.cancel(&call_id), "unknown id is a miss");

        let token = CancellationToken::new();
        registry.register(call_id, token.clone());
        assert_eq!(registry.active_ids(), vec![call_id]);

        assert!(registry.cancel(&call_id));
        assert!(token.is_cancelled());
        // A second cancel on the dead token still reports a miss: the entry
        // stays until `run` removes it, but it names nothing live.
        assert!(!registry.cancel(&call_id));

        registry.remove(&call_id);
        assert!(registry.active_ids().is_empty());
    }

    /// The stage-3 contract: a live sub-run is visible in the registry under
    /// its parent call id, and cancelling through the registry terminates the
    /// child kernel — which the tool surfaces as `SubRunError::Cancelled` —
    /// while the parent token stays untouched.
    #[tokio::test]
    async fn sub_run_registers_then_cancels_through_the_registry() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let parent_call_id = CallId::new();
        let (events, _rx) = tokio::sync::mpsc::channel(64);
        // The child model turn holds forever; only a cancel ends it.
        let model = Arc::new(FakeModelClient::with_turns(
            "unused".to_string(),
            vec![FakeTurn::hold("held-open child turn")],
        ));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        let (spawner, _ledger, subagents) =
            fixture_spawner(model, registry, &workspace, events, parent_call_id, 0);

        let parent_token = CancellationToken::new();
        let run = tokio::spawn({
            let parent_token = parent_token.clone();
            async move {
                SubRunSpawn::run(
                    &spawner,
                    SubRunRequest {
                        prompt: "hold".to_string(),
                        agent: None,
                        max_turns: Some(4),
                        read_only: false,
                    },
                    &parent_token,
                )
                .await
            }
        });

        // Wait until the sub-run has published its child token.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !subagents.active_ids().contains(&parent_call_id) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the sub-run registers its child token while it runs");

        assert!(subagents.cancel(&parent_call_id));
        let result = run.await.expect("the sub-run task completes");
        assert!(matches!(result, Err(SubRunError::Cancelled)));
        assert!(
            !parent_token.is_cancelled(),
            "a child-scoped stop must not reach the parent token"
        );
        assert!(
            subagents.active_ids().is_empty(),
            "the ended sub-run removes its registry entry"
        );
    }

    /// The completion path also removes the entry: a finished sub-run must not
    /// leave a dead token behind for a later stop request to hit.
    #[tokio::test]
    async fn sub_run_removes_its_registration_on_completion() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let parent_call_id = CallId::new();
        let (events, _rx) = tokio::sync::mpsc::channel(64);
        let model = Arc::new(FakeModelClient::new("done".to_string()));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(EchoTool));
        let (spawner, _ledger, subagents) =
            fixture_spawner(model, registry, &workspace, events, parent_call_id, 0);

        SubRunSpawn::run(
            &spawner,
            SubRunRequest {
                prompt: "finish".to_string(),
                agent: None,
                max_turns: Some(4),
                read_only: false,
            },
            &CancellationToken::new(),
        )
        .await
        .expect("the sub-run completes");

        assert!(subagents.active_ids().is_empty());
        assert!(!subagents.cancel(&parent_call_id));
    }

    #[tokio::test]
    async fn verifier_keeps_shell_and_strips_file_and_git_writes_while_explorer_is_read_only() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(rove_tools::fs::FsReadTool::new(
            workspace.root.clone(),
        )));
        registry.register(Box::new(rove_tools::fs::FsWriteTool::new(
            workspace.root.clone(),
        )));
        registry.register(Box::new(rove_tools::git::GitStatusTool));
        registry.register(Box::new(rove_tools::git::GitStageTool));
        registry.register(Box::new(rove_tools::shell::ShellTool::new(
            workspace.root.clone(),
        )));
        registry.register(Box::new(DelegateTool::new()));
        registry.register(Box::new(rove_tools::acp_client::ExternalAcpTool::default()));

        let prompt_explorer = super::subagent_system_prompt(
            &fixture_services(&workspace),
            Some(rove_tools::delegate::SubagentRole::Explorer),
        );
        assert!(prompt_explorer.contains("Role: explorer"));
        let prompt_verifier = super::subagent_system_prompt(
            &fixture_services(&workspace),
            Some(rove_tools::delegate::SubagentRole::Verifier),
        );
        assert!(prompt_verifier.contains("Role: verifier"));

        // Ensure verifier role allows shell + git_status + read_file while stripping write_file/git_stage/task/delegate_external_acp.
        let model = Arc::new(FakeModelClient::with_turns(
            "verified".to_string(),
            vec![
                FakeTurn::ToolUse {
                    id: "v1".to_string(),
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path": "blocked.txt", "content": "nope"}),
                },
                FakeTurn::ToolUse {
                    id: "v2".to_string(),
                    name: "delegate_external_acp".to_string(),
                    args: serde_json::json!({"agent": "claude", "prompt": "hi"}),
                },
                FakeTurn::Text("verified".to_string()),
            ],
        ));
        let (events, mut rx) = tokio::sync::mpsc::channel(32);
        let (spawner, _ledger, _subagents) = fixture_spawner(
            model,
            registry.snapshot(),
            &workspace,
            events,
            CallId::new(),
            0,
        );
        let outcome = SubRunSpawn::run(
            &spawner,
            SubRunRequest {
                prompt: "verify".to_string(),
                agent: Some("verifier".to_string()),
                max_turns: None,
                read_only: false,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.output.as_deref(), Some("verified"));
        assert!(!workspace.root.join("blocked.txt").exists());
        let mut saw_external_acp_blocked = false;
        drop(spawner);
        while let Some(delivery) = rx.recv().await {
            if let StreamEvent::SubagentEvent { event, .. } = delivery {
                match *event {
                    StreamEvent::ToolCallSkipped { name, .. }
                        if name == "delegate_external_acp" =>
                    {
                        saw_external_acp_blocked = true;
                    }
                    StreamEvent::ToolCallFailed {
                        error: rove_core::ToolError::UnknownTool { name },
                        ..
                    } if name == "delegate_external_acp" => {
                        saw_external_acp_blocked = true;
                    }
                    _ => {}
                }
            }
        }
        assert!(
            saw_external_acp_blocked,
            "verifier must strip/block delegate_external_acp"
        );

        // Explorer forces read-only even when read_only=false, blocking run_shell.
        let model = Arc::new(FakeModelClient::with_turns(
            "explored".to_string(),
            vec![
                FakeTurn::ToolUse {
                    id: "e1".to_string(),
                    name: "run_shell".to_string(),
                    args: serde_json::json!({"command": "touch should-not-exist"}),
                },
                FakeTurn::Text("explored".to_string()),
            ],
        ));
        let (events, _rx) = tokio::sync::mpsc::channel(32);
        let (spawner, _ledger, _subagents) =
            fixture_spawner(model, registry, &workspace, events, CallId::new(), 0);
        let outcome = SubRunSpawn::run(
            &spawner,
            SubRunRequest {
                prompt: "explore".to_string(),
                agent: Some("explorer".to_string()),
                max_turns: None,
                read_only: false,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(outcome.output.as_deref(), Some("explored"));
        assert!(!workspace.root.join("should-not-exist").exists());
    }
}
