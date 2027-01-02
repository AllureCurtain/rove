//! Canonical runtime events shared by persistence and every product surface.

use serde::{Deserialize, Serialize};

use crate::agents_leaves::ProcedureReference;
use crate::agents_leaves::{AgentDiagnostic, AgentProfileIdentity};
use crate::execution::{
    ExecutionBudgetSnapshot, ExecutionDegradation, ExecutionPhase, ExecutionPolicy,
    FinalizationRecord, PlanDecisionRecord, PlanIdentity, PlanRevision, PlanSessionState,
    ProcedureApplication, ProcedureDeviation, StepAttempt, StepRecord,
};
use crate::prompt_metadata::PromptBuildMetadata;
use crate::types::{
    ApprovalPolicy, JobId, PlanApprovalAction, PlanApprovalFeedback, PlanStep,
    PromptCompactionState, RunId, SessionId, TaskPlan, TerminationReason, UserInputOption,
};
use rove_core::{CallId, ToolArtifactRef, ToolError, ToolExecutionMetadata, ToolResult};
use rove_models::{AssistantTurn, ToolCallRef, Usage};

/// Runtime-owned command hook attribution; never a provider tool-call identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct CommandHookInvocation {
    #[schema(value_type = String, format = "ulid")]
    pub parent_call_id: CallId,
    pub phase: CommandHookPhase,
}

/// Position of a command hook relative to its target tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CommandHookPhase {
    PreTool,
    PostTool,
    Stop,
}

/// A request closed before dispatch, with its original provider identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolSkipStatus {
    Skipped,
    Rejected,
    Blocked,
}

/// All events emitted by the engine's streaming main loop.
///
/// Consumers (CLI, API/SSE, Web) pattern-match on these to render output.
/// Adding a new variant forces all consumers to handle it (exhaustive match).
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    /// A new run has started.
    ///
    /// `content_blocks` carries the image content the run's user message
    /// projects (additive, omitted when empty, so every pre-image trace line,
    /// API frame, and snapshot parses unchanged). It rides on the event —
    /// not only in the request — because the trace is what a resume replays:
    /// blocks that live only in the request would silently vanish on resume.
    RunStarted {
        #[schema(value_type = String, format = "ulid")]
        run_id: RunId,
        #[schema(value_type = String, format = "ulid")]
        job_id: JobId,
        user_message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        content_blocks: Vec<rove_models::ContentBlock>,
    },

    /// Immutable Agent profile selected before planner/model work begins.
    AgentProfileActivated {
        identity: Box<AgentProfileIdentity>,
        resumed_from_snapshot: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<AgentDiagnostic>,
    },

    /// Trusted workspace instruction bundle admitted for this run.
    WorkspaceInstructionsResolved {
        bundle_hash: String,
        layer_count: usize,
        rejected_count: usize,
        truncated: bool,
    },

    /// Resolved execution policy selected before planner/model work begins.
    ExecutionStrategySelected { policy: ExecutionPolicy },

    /// A nested workspace instruction became active for a concrete model-turn
    /// target. The body is intentionally absent from the event/trace.
    InstructionOverlayApplied {
        target_path: String,
        scope: String,
        source_path: String,
        content_hash: String,
        boundary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(value_type = Option<String>, format = "ulid")]
        call_id: Option<CallId>,
    },

    /// Deterministic procedure selection, by identity only.
    ProceduresSelected {
        profile_hash: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        selected: Vec<ProcedureReference>,
        considered_count: usize,
        excluded_count: usize,
    },

    /// A selected procedure body was admitted into the bounded prompt prefix.
    ProcedureHydrated {
        reference: ProcedureReference,
        truncated: bool,
        dropped_bytes: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hydration_hash: Option<String>,
    },

    /// A bounded procedure projection was supplied to a concrete execution
    /// boundary. The body is never included; the application fact is enough
    /// for resume, diagnostics, and evidence correlation.
    ProcedureApplied {
        application: Box<ProcedureApplication>,
    },

    /// A step explicitly departed from selected procedure guidance. This is a
    /// fact for evaluation, not a permission or approval signal.
    ProcedureDeviation {
        record_id: String,
        deviation: Box<ProcedureDeviation>,
    },

    /// Monotonic multidimensional budget projection after a lifecycle phase or
    /// at an exhaustion boundary.
    ExecutionBudgetUpdated {
        phase: ExecutionPhase,
        /// Boxed to keep the canonical event small; the wire shape is unchanged.
        snapshot: Box<ExecutionBudgetSnapshot>,
    },

    /// Explicit fallback/degradation fact. Safe summaries never contain hidden
    /// reasoning or provider payloads.
    ExecutionDegraded { record: ExecutionDegradation },

    /// A chunk of streaming text from the LLM.
    LlmChunk { delta: String },

    /// A chunk of provider chain-of-thought streamed beside the answer.
    ///
    /// Reasoning deltas are a distinct durable stream: they are replayed to
    /// consumers like `llm_chunk` but are never folded into `LlmMessage.full`
    /// or the persisted assistant content, so the answer text stays exactly
    /// what the model wrote as its reply.
    ThinkingDelta { delta: String },

    /// A safe runtime progress note. This must not contain hidden reasoning text.
    ModelStatus { status: String, message: String },

    /// A model call is being retried under the run loop's recovery budget.
    ///
    /// `attempt` is the 1-based index of the attempt that is about to run, so
    /// the first retry is attempt 2, and `max_attempts` is that failure class'
    /// total budget including the first call. `reason` is a whitelisted summary
    /// (`rate_limited` or `transient:<error code>`) and never carries provider
    /// payloads, messages, or secrets.
    ProviderRetry {
        attempt: u32,
        max_attempts: u32,
        delay_ms: u64,
        reason: String,
        phase: String,
    },

    /// The LLM finished producing a complete message.
    ///
    /// The same variant also carries a salvaged cancelled turn: text the user
    /// had already seen, persisted instead of dropped when a cancel cut the
    /// model turn short. `aborted` is the marker that separates the two facts.
    LlmMessage {
        full: String,
        usage: Usage,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCallRef>,
        /// Canonical assistant turn. Older traces omit this additive field
        /// and are reconstructed through the legacy message projection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assistant_turn: Option<Box<AssistantTurn>>,
        /// Set when this message was salvaged from a cancelled turn rather than
        /// delivered as a complete model response. The run's terminal state
        /// stays `cancelled`; a complete message and a cancelled run are
        /// separate facts. Traces written before this field existed are
        /// `false`, which is exactly the pre-salvage meaning.
        #[serde(default)]
        aborted: bool,
    },

    /// A model tool call or an explicitly attributed runtime hook has started.
    ToolCallStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hook: Option<CommandHookInvocation>,
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        name: String,
        args: serde_json::Value,
    },

    /// A destructive tool call requires explicit approval before it may run.
    ToolCallApprovalNeeded {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        name: String,
        args: serde_json::Value,
        reason: String,
    },

    /// A tool call completed successfully.
    ToolCallCompleted {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        result: ToolResult,
    },

    /// A tool call failed.
    ToolCallFailed {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        error: ToolError,
        #[serde(default)]
        metadata: ToolExecutionMetadata,
    },

    /// The executor never received this request.
    ToolCallSkipped {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        name: String,
        reason: String,
        status: ToolSkipStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hook: Option<CommandHookInvocation>,
    },

    /// A tool payload became a durable artifact.
    ///
    /// Carries only the reference. The payload never travels on the event
    /// stream, so a large artifact cannot bloat a trace or an SSE frame.
    ToolArtifactStored {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        artifact: Box<ToolArtifactRef>,
    },

    /// A tool payload was refused by an artifact quota.
    ///
    /// Emitted so a quota event stays visible in the trace and in
    /// diagnostics even though no payload was retained.
    ToolArtifactRejected {
        #[schema(value_type = String, format = "ulid")]
        call_id: CallId,
        /// Position of the originating content block.
        block_ordinal: u32,
        /// Stable machine-readable rejection code.
        reason: String,
        /// Bytes observed before the read was stopped.
        observed_bytes: u64,
    },

    /// A configured MCP server is unavailable or retained its last catalog
    /// after a failed refresh. Fields are bounded codes/identities only.
    McpServerDegraded {
        server_config_id: String,
        required: bool,
        failure_code: String,
    },

    /// A complete MCP catalog replaced the namespace used by future runs.
    McpCapabilitiesRefreshed {
        server_config_id: String,
        snapshot_id: String,
        added: Vec<String>,
        removed: Vec<String>,
        changed: Vec<String>,
    },

    /// The `request_input` tool is waiting for user input.
    InputNeeded {
        #[schema(value_type = String, format = "ulid")]
        input_id: CallId,
        prompt: String,
        /// Optional single-choice options offered by the tool call. Additive:
        /// older traces decode to `None` and an options-carrying event still
        /// reads as a plain input request to a consumer that ignores the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        options: Option<Vec<UserInputOption>>,
    },

    /// A drafted plan is waiting for interface approval before its first
    /// step runs.
    ///
    /// Carries the plan again (the projection should not have to correlate
    /// back to `PlanCreated`) plus the pending-approval id the interface
    /// answers against, and the approval modes it may offer. Only emitted
    /// when a `PlanApprovalProvider` is attached to the engine; a run
    /// without the provider never produces this event.
    PlanApprovalNeeded {
        #[schema(value_type = String, format = "ulid")]
        approval_id: CallId,
        plan: TaskPlan,
        /// Stable identity of the plan being gated, flattened for the same
        /// reason as `PlanCreated`.
        #[serde(flatten)]
        identity: PlanIdentity,
        #[schema(value_type = Vec<String>)]
        offered_modes: Vec<ApprovalPolicy>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        actions: Vec<PlanApprovalAction>,
    },

    /// The interface answered a `PlanApprovalNeeded`. Recorded so the trace
    /// carries the chosen approval mode, not just the fact the run
    /// proceeded; a rejection is followed by `RunCompleted`.
    PlanApprovalResolved {
        #[schema(value_type = String, format = "ulid")]
        approval_id: CallId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<PlanApprovalAction>,
        /// The approval mode the run continues under, or `null` on reject.
        #[schema(value_type = Option<String>)]
        approved_policy: Option<ApprovalPolicy>,
        /// Reviewer feedback attached to a rejection — free text plus any
        /// per-step comments the interface collected. Absent on approves and on
        /// bare rejects, so older traces decode to `None` and a consumer that
        /// ignores the field still reads the decision. Boxed to keep the
        /// canonical event small; the wire shape is unchanged.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback: Option<Box<PlanApprovalFeedback>>,
    },

    /// Durable snapshot of shared-loop Plan Mode state transitions.
    PlanModeUpdated { state: Box<PlanSessionState> },

    /// A plan has been drafted for this run.
    PlanCreated {
        plan: TaskPlan,
        /// Stable identity for the logical plan/revision. Flattening keeps
        /// the wire shape readable and lets older events deserialize with
        /// default metadata.
        #[serde(flatten)]
        identity: PlanIdentity,
        /// Full immutable initial revision. Older events omit this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_revision: Option<Box<PlanRevision>>,
    },

    /// A persisted plan step is about to run.
    PlanStepStarted {
        step: PlanStep,
        index: usize,
        /// Stable identity of the in-flight attempt.
        #[serde(flatten)]
        attempt: StepAttempt,
        /// Boxed to keep the canonical event small; the wire shape is unchanged.
        #[serde(default)]
        budget: Box<ExecutionBudgetSnapshot>,
    },

    /// Canonical terminal result for one planned step attempt.
    ///
    /// This is the append-only lifecycle fact used by resume, UI projection,
    /// and stream consumers. Compatibility `plan_step_completed` /
    /// `plan_step_failed` dual-fire events are intentionally not emitted.
    StepResult { record: Box<StepRecord> },

    /// Rule-first lifecycle decision for one terminal step record.
    PlanDecision { record: Box<PlanDecisionRecord> },

    /// Immutable replacement of only the remaining plan work.
    PlanRevised {
        plan: TaskPlan,
        revision: Box<PlanRevision>,
    },

    /// Independent finalizer boundary. The started record contains no output.
    FinalizationStarted { record: Box<FinalizationRecord> },

    /// Finalizer terminal fact with a typed outcome and bounded output.
    FinalizationCompleted { record: Box<FinalizationRecord> },

    /// Prompt history was compacted for future resume.
    PromptCompacted {
        summary: Option<String>,
        state: PromptCompactionState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
    },

    /// Durable-worthy notes were flushed from the soon-to-be-compacted history
    /// to session memory before compaction collapsed the detail away.
    MemoryFlushed { notes: Vec<String> },

    /// Prompt context has been assembled for a model turn.
    ///
    /// The metadata is boxed for the same reason `ToolArtifactStored` boxes its
    /// artifact: this event travels through per-item kernel streams, and the
    /// payload is large enough that holding it inline would make `StreamEvent`
    /// the outlier variant of every small enum that wraps one. The wire shape is
    /// unchanged — `serde` is transparent over the indirection.
    PromptBuilt { metadata: Box<PromptBuildMetadata> },

    /// The run has completed.
    RunCompleted {
        reason: TerminationReason,
        output: Option<String>,
    },

    /// A steer message was accepted at a declared safe point and will shape
    /// the next model turn. Emitted at the safe point, not at submission.
    SteerAccepted {
        /// Stable steer id (matches the control record idempotency key).
        id: String,
        /// The steer text supplied by the user. Not secret; persisted to trace.
        content: String,
    },

    /// A previously accepted steer has been incorporated into a model request
    /// whose stream has been successfully polled. This is deliberately
    /// distinct from acceptance: a cancellation, token limit, or runtime
    /// failure can still intervene after the safe point and before a model
    /// turn begins.
    SteerApplied {
        id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        content_blocks: Vec<rove_models::ContentBlock>,
    },

    /// A previously-queued steer was dropped without being applied, typically
    /// because the run reached a terminal state (cancel/error) before the
    /// next safe point.
    SteerDropped { id: String, reason: String },

    /// A follow-up message has been durably queued and will execute after the
    /// current assistant final. If the run ends with `Final`, the follow-up's
    /// content immediately starts the next turn; otherwise it remains in the
    /// durable queue for explicit confirmation.
    FollowupQueued { id: String, content: String },

    /// A queued follow-up has been dequeued and is about to drive a new turn
    /// (continuation of an existing job, or — on crash/restart — a freshly
    /// claimed product turn).
    FollowupDequeued { id: String },

    /// A queued follow-up was abandoned because the run ended with a
    /// non-final, potentially-indeterminate outcome. The control stays in
    /// the ProductStore with status `abandoned` until the user revokes or
    /// explicitly restarts.
    FollowupAbandoned { id: String, reason: String },

    /// One unified product message was durably accepted for FIFO delivery.
    MessageQueued { id: String, content: String },
    /// The same queued identity won the CAS race for current-run delivery.
    MessageInterventionRequested { id: String },
    /// Harness included the intervention in a successfully-polled model turn.
    MessageAppliedCurrentRun {
        id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        content_blocks: Vec<rove_models::ContentBlock>,
    },
    /// The terminal transition claimed this message for one successor turn.
    MessageClaimedSuccessor { id: String },
    /// Delivery stopped at an ambiguous or failed boundary and needs recovery.
    MessageNeedsAttention { id: String, reason: String },
    /// The still-eligible message was revoked through the durable authority.
    MessageRevoked { id: String },

    /// A single event from a delegated subagent run, wrapped so the parent's
    /// stream stays flat while attribution survives.
    ///
    /// The subagent runs inline inside the parent run/trace (Fork A): its
    /// kernel re-yields every `KernelItem::Event` and the engine wraps each in
    /// this envelope, so a consumer that knows nothing about delegation sees a
    /// single unknown top-level variant and wildcard-ignores it — the wrapped
    /// event is never misattributed to the parent, and model-history
    /// projection and recovery, which only match top-level kinds, drop it
    /// automatically.
    ///
    /// `parent_call_id` is the tool `call_id` of the parent `delegate`/`task`
    /// call that spawned the subagent; it is the only edge a consumer needs to
    /// group the child's events under that call. `event` is the subagent's own
    /// event, unchanged — a nested `SubagentEvent` never occurs because a
    /// delegated run may not itself delegate in this phase. Boxed so this
    /// recursive variant does not make `StreamEvent` the large outlier of
    /// every enum that wraps one.
    SubagentEvent {
        #[schema(value_type = String, format = "ulid")]
        parent_call_id: CallId,
        /// The schema is a `$ref` to `StreamEvent` rather than an inline
        /// resolution: resolving `Box<StreamEvent>`'s `ToSchema` here would
        /// re-enter `StreamEvent` while it is still being constructed, which
        /// recurses without bound. `schema_with` substitutes a bare component
        /// reference and breaks that recursion.
        #[schema(schema_with = subagent_event_schema)]
        event: Box<StreamEvent>,
    },
}

/// One durable trace line's payload, split along the model-visibility
/// boundary: model-visible history items are stored explicitly so resume can
/// rebuild model context without heuristics, while every presentation/audit
/// event stays in the existing [`StreamEvent`] shape.
///
/// Serde is untagged by design: [`HistoryItem`] serializes with a `kind` tag
/// and [`StreamEvent`] with a `type` tag, so both generations are
/// self-describing on disk and old envelope lines (Phase 1: bare events)
/// remain readable.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TraceEntry {
    /// A model-visible, replayable conversation item.
    History(rove_core::history::HistoryItem),
    /// A UI/audit event. Wire format is unchanged.
    Ui(StreamEvent),
    /// Provenance: this run continues an earlier one.
    ///
    /// Last in the untagged order because its `link` tag is the narrowest of
    /// the three, so the two established generations are always tried first.
    Link(TraceLink),
    /// Run identity, written once as the trace's first line.
    ///
    /// Ordered after the three established generations so no existing line can
    /// be captured by it; its `meta` tag is disjoint from `kind`/`type`/`link`.
    Meta(RunMeta),
}

/// The identity a run directory needs to describe itself.
///
/// `StreamEvent::RunStarted` carries only `run_id` and `job_id`, and nothing
/// else on disk records the owning session — so a run whose process died
/// before its first `task_state.json` was unrecoverable from the filesystem
/// alone: rebuilding the index could not satisfy the `runs.session_id` foreign
/// key. Writing identity as the trace's first line closes that gap and makes
/// the file, not SQLite, the place a run's identity lives.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "meta", rename_all = "snake_case")]
pub enum RunMeta {
    /// Opening line: which run this file belongs to, and who owns it.
    RunIdentity {
        session_id: SessionId,
        job_id: JobId,
        run_id: RunId,
        /// RFC3339 UTC time the run directory was opened.
        started_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_link: Option<TraceLink>,
    },
}

/// Records that a run's history begins where another run's history ended.
///
/// rove keeps one trace file per run (a run also owns its report, artifacts and
/// event index), so a resumed run cannot simply append to its predecessor's
/// file the way a single-file rollout would. This marker is what makes the
/// chain walkable from the files alone: the resumed run's trace opens with the
/// run it continues, and following the links backwards reconstructs the whole
/// conversation without consulting SQLite.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "link", rename_all = "snake_case")]
pub enum TraceLink {
    /// History continues from `from_run`, which keeps running its own lifecycle.
    ResumedFrom {
        from_run: RunId,
        /// Sequence reached in `from_run` when this run took over. Lets a
        /// replay stop at the exact hand-off point.
        through_seq: u64,
    },
}

/// Canonical event kind and the client-contract version that introduced it.
///
/// A client that declares contract version `N` can decode exactly the kinds
/// whose version is at or below `N`. The product transcript projection is the
/// consumer: it may send a durable row only when the requesting client declared
/// a version at or above the row's kind.
///
/// Version 1 is the set of kinds a client bundle predating `provider_retry`
/// already knew — every kind in `crates/foundation/src/events.rs` except that
/// one. A kind added later gets its own version here and must bump
/// [`STREAM_EVENT_CONTRACT_VERSION`]: version 2 is `provider_retry`, and
/// version 3 is `thinking_delta`.
///
/// `tests/event_contract.rs` asserts this table against the `event_name` match
/// arms and the Web `STREAM_EVENT_NAMES` array, so a new variant cannot enter
/// the enum without a declared version.
pub const STREAM_EVENT_KINDS: &[(&str, u32)] = &[
    ("run_started", 1),
    ("agent_profile_activated", 1),
    ("workspace_instructions_resolved", 1),
    ("execution_strategy_selected", 1),
    ("instruction_overlay_applied", 1),
    ("procedures_selected", 1),
    ("procedure_hydrated", 1),
    ("procedure_applied", 1),
    ("procedure_deviation", 1),
    ("execution_budget_updated", 1),
    ("execution_degraded", 1),
    ("llm_chunk", 1),
    ("thinking_delta", 3),
    ("model_status", 1),
    ("provider_retry", 2),
    ("llm_message", 1),
    ("tool_call_started", 1),
    ("tool_call_approval_needed", 1),
    ("tool_call_completed", 1),
    ("tool_call_failed", 1),
    ("tool_call_skipped", 1),
    ("tool_artifact_stored", 1),
    ("tool_artifact_rejected", 1),
    ("mcp_server_degraded", 1),
    ("mcp_capabilities_refreshed", 1),
    ("input_needed", 1),
    ("plan_approval_needed", 1),
    ("plan_approval_resolved", 1),
    ("plan_mode_updated", 5),
    ("plan_created", 1),
    ("plan_step_started", 1),
    ("step_result", 1),
    ("plan_decision", 1),
    ("plan_revised", 1),
    ("finalization_started", 1),
    ("finalization_completed", 1),
    ("prompt_compacted", 1),
    ("memory_flushed", 1),
    ("prompt_built", 1),
    ("run_completed", 1),
    ("steer_accepted", 1),
    ("steer_applied", 1),
    ("steer_dropped", 1),
    ("followup_queued", 1),
    ("followup_dequeued", 1),
    ("followup_abandoned", 1),
    ("message_queued", 1),
    ("message_intervention_requested", 1),
    ("message_applied_current_run", 1),
    ("message_claimed_successor", 1),
    ("message_needs_attention", 1),
    ("message_revoked", 1),
    ("subagent_event", 4),
];

/// Newest canonical-event client contract version this runtime defines.
pub const STREAM_EVENT_CONTRACT_VERSION: u32 = 5;

impl StreamEvent {
    /// Return the durable/public projection for a hard read-only Review run.
    ///
    /// Review tools intentionally return source text to the in-process model,
    /// but that text must not be copied into trace, resumable history, reports,
    /// or SSE/API event replay.  Keep identity, status, and bounded artifact
    /// references while replacing untrusted payloads with typed placeholders.
    pub fn redacted_for_review_persistence(&self) -> Self {
        match self {
            Self::RunStarted { run_id, job_id, .. } => Self::RunStarted {
                run_id: *run_id,
                job_id: *job_id,
                user_message: "[review request omitted]".to_string(),
                content_blocks: Vec::new(),
            },
            Self::AgentProfileActivated {
                identity,
                resumed_from_snapshot,
                diagnostics,
            } => Self::AgentProfileActivated {
                identity: identity.clone(),
                resumed_from_snapshot: *resumed_from_snapshot,
                diagnostics: diagnostics
                    .iter()
                    .map(|diagnostic| AgentDiagnostic {
                        code: diagnostic.code.clone(),
                        subject: "[review diagnostic omitted]".to_string(),
                        message: "[review diagnostic omitted]".to_string(),
                    })
                    .collect(),
            },
            Self::InstructionOverlayApplied {
                scope,
                content_hash,
                boundary,
                call_id,
                ..
            } => Self::InstructionOverlayApplied {
                target_path: "[review path omitted]".to_string(),
                scope: scope.clone(),
                source_path: "[review path omitted]".to_string(),
                content_hash: content_hash.clone(),
                boundary: boundary.clone(),
                call_id: *call_id,
            },
            Self::ProceduresSelected {
                profile_hash,
                selected,
                considered_count,
                excluded_count,
            } => Self::ProceduresSelected {
                profile_hash: profile_hash.clone(),
                selected: selected
                    .iter()
                    .cloned()
                    .map(redact_procedure_reference)
                    .collect(),
                considered_count: *considered_count,
                excluded_count: *excluded_count,
            },
            Self::ProcedureHydrated {
                reference,
                truncated,
                dropped_bytes,
                step_id,
                hydration_hash,
            } => Self::ProcedureHydrated {
                reference: redact_procedure_reference(reference.clone()),
                truncated: *truncated,
                dropped_bytes: *dropped_bytes,
                step_id: step_id.clone(),
                hydration_hash: hydration_hash.clone(),
            },
            Self::ProcedureApplied { application } => Self::ProcedureApplied {
                application: Box::new(redact_procedure_application(application)),
            },
            Self::ProcedureDeviation {
                record_id,
                deviation,
            } => Self::ProcedureDeviation {
                record_id: record_id.clone(),
                deviation: Box::new(redact_procedure_deviation(deviation)),
            },
            Self::ModelStatus { status, .. } => Self::ModelStatus {
                status: status.clone(),
                message: "[review model status omitted]".to_string(),
            },
            Self::ExecutionDegraded { record } => {
                let mut record = record.clone();
                record.safe_summary = "[review degradation details omitted]".to_string();
                Self::ExecutionDegraded { record }
            }
            Self::LlmChunk { .. } => Self::LlmChunk {
                delta: "[review model output omitted]".to_string(),
            },
            Self::ThinkingDelta { .. } => Self::ThinkingDelta {
                delta: "[review model output omitted]".to_string(),
            },
            Self::LlmMessage {
                usage,
                tool_calls,
                assistant_turn,
                aborted,
                ..
            } => {
                let mut assistant_turn = assistant_turn.as_deref().cloned().unwrap_or_default();
                assistant_turn.content = vec![rove_models::ContentBlock::text(
                    "[review model output omitted]",
                )];
                for call in &mut assistant_turn.tool_calls {
                    call.arguments = serde_json::json!({"redacted": true});
                }
                Self::LlmMessage {
                    full: "[review model output omitted]".to_string(),
                    usage: usage.clone(),
                    tool_calls: tool_calls
                        .iter()
                        .cloned()
                        .map(|mut call| {
                            call.args = serde_json::json!({"redacted": true});
                            call
                        })
                        .collect(),
                    assistant_turn: Some(Box::new(assistant_turn)),
                    aborted: *aborted,
                }
            }
            Self::ToolCallStarted {
                hook,
                call_id,
                tool_use_id,
                name,
                ..
            } => Self::ToolCallStarted {
                hook: hook.clone(),
                call_id: *call_id,
                tool_use_id: tool_use_id.clone(),
                name: name.clone(),
                args: serde_json::json!({"redacted": true}),
            },
            Self::ToolCallApprovalNeeded {
                call_id,
                name,
                reason,
                ..
            } => Self::ToolCallApprovalNeeded {
                call_id: *call_id,
                name: name.clone(),
                args: serde_json::json!({"redacted": true}),
                reason: reason.clone(),
            },
            Self::ToolCallCompleted { call_id, result } => {
                let mut result = result.clone();
                result.output = "[review tool output omitted]".to_string();
                result.mutations.clear();
                if let Some(envelope) = result.envelope.as_mut() {
                    envelope.summary_text = "[review tool output omitted]".to_string();
                    envelope.content_blocks.clear();
                    envelope.structured_content = None;
                    envelope.mutations.clear();
                    envelope.external_effects.clear();
                    envelope.diagnostics.clear();
                }
                Self::ToolCallCompleted {
                    call_id: *call_id,
                    result,
                }
            }
            Self::ToolCallSkipped {
                call_id,
                tool_use_id,
                name,
                status,
                hook,
                ..
            } => Self::ToolCallSkipped {
                call_id: *call_id,
                tool_use_id: tool_use_id.clone(),
                name: name.clone(),
                status: *status,
                reason: "review tool skipped".into(),
                hook: hook.clone(),
            },
            Self::ToolCallFailed {
                call_id, metadata, ..
            } => Self::ToolCallFailed {
                call_id: *call_id,
                error: ToolError::ExecutionFailed {
                    reason: "review tool failure details omitted".to_string(),
                },
                metadata: ToolExecutionMetadata {
                    affected_paths: Vec::new(),
                    diff_summary: Vec::new(),
                    ..metadata.clone()
                },
            },
            Self::InputNeeded { input_id, .. } => Self::InputNeeded {
                input_id: *input_id,
                prompt: "[review input request omitted]".to_string(),
                options: None,
            },
            Self::PlanApprovalNeeded {
                approval_id,
                plan,
                identity,
                offered_modes,
                actions,
            } => Self::PlanApprovalNeeded {
                approval_id: *approval_id,
                plan: redact_task_plan(plan),
                identity: identity.clone(),
                offered_modes: offered_modes.clone(),
                actions: actions.clone(),
            },
            Self::PlanApprovalResolved {
                approval_id,
                action,
                approved_policy,
                ..
            } => Self::PlanApprovalResolved {
                approval_id: *approval_id,
                action: *action,
                approved_policy: *approved_policy,
                // Reviewer feedback is user-authored text, so a review-persisted
                // copy drops it the same way `user_message` and input prompts are
                // redacted — the decision itself is still recorded.
                feedback: None,
            },
            Self::PlanModeUpdated { state } => Self::PlanModeUpdated {
                state: Box::new(PlanSessionState {
                    active: state.active,
                    submitted: state.submitted,
                    pending_approval_id: state.pending_approval_id,
                    previous_approval_policy: state.previous_approval_policy,
                    approved_policy: state.approved_policy,
                    plan_identity: state.plan_identity.clone(),
                    draft: None,
                    approved_plan: None,
                    approval_feedback: None,
                }),
            },
            Self::PlanCreated {
                plan,
                identity,
                plan_revision,
            } => Self::PlanCreated {
                plan: redact_task_plan(plan),
                identity: identity.clone(),
                plan_revision: plan_revision
                    .as_deref()
                    .map(redact_plan_revision)
                    .map(Box::new),
            },
            Self::PlanStepStarted {
                step,
                index,
                attempt,
                budget,
            } => Self::PlanStepStarted {
                step: redact_plan_step(step),
                index: *index,
                attempt: attempt.clone(),
                budget: budget.clone(),
            },
            Self::StepResult { record } => Self::StepResult {
                record: Box::new(redact_step_record(record)),
            },
            Self::PlanDecision { record } => Self::PlanDecision {
                record: Box::new(redact_plan_decision_record(record)),
            },
            Self::PlanRevised { plan, revision } => Self::PlanRevised {
                plan: redact_task_plan(plan),
                revision: Box::new(redact_plan_revision(revision)),
            },
            Self::FinalizationCompleted { record } => Self::FinalizationCompleted {
                record: Box::new(redact_finalization_record(record)),
            },
            Self::PromptCompacted {
                summary,
                state,
                usage,
            } => {
                let mut state = state.clone();
                state.last_error = state
                    .last_error
                    .as_ref()
                    .map(|_| "[review compaction details omitted]".to_string());
                Self::PromptCompacted {
                    summary: summary
                        .as_ref()
                        .map(|_| "[review compaction summary omitted]".to_string()),
                    state,
                    usage: usage.clone(),
                }
            }
            Self::MemoryFlushed { notes } => Self::MemoryFlushed {
                notes: notes
                    .iter()
                    .map(|_| "[review memory note omitted]".to_string())
                    .collect(),
            },
            Self::RunCompleted { reason, output } => Self::RunCompleted {
                reason: reason.clone(),
                output: output
                    .as_ref()
                    .map(|_| "[review run output omitted]".to_string()),
            },
            Self::SteerAccepted { id, .. } => Self::SteerAccepted {
                id: id.clone(),
                content: "[review control content omitted]".to_string(),
            },
            Self::FollowupQueued { id, .. } => Self::FollowupQueued {
                id: id.clone(),
                content: "[review control content omitted]".to_string(),
            },
            Self::FollowupAbandoned { id, .. } => Self::FollowupAbandoned {
                id: id.clone(),
                reason: "[review control details omitted]".to_string(),
            },
            Self::SteerApplied { id, .. } => Self::SteerApplied {
                id: id.clone(),
                content_blocks: Vec::new(),
            },
            Self::MessageAppliedCurrentRun { id, .. } => Self::MessageAppliedCurrentRun {
                id: id.clone(),
                content_blocks: Vec::new(),
            },
            Self::MessageQueued { id, .. } => Self::MessageQueued {
                id: id.clone(),
                content: "[review control content omitted]".to_string(),
            },
            Self::MessageNeedsAttention { id, .. } => Self::MessageNeedsAttention {
                id: id.clone(),
                reason: "[review control details omitted]".to_string(),
            },
            // A delegated event keeps only its attribution edge; the wrapped
            // payload is redacted by the same per-variant rules as a top-level
            // event, so a subagent's tool output cannot leak into a Review
            // projection through the envelope.
            Self::SubagentEvent {
                parent_call_id,
                event,
            } => Self::SubagentEvent {
                parent_call_id: *parent_call_id,
                event: Box::new(event.redacted_for_review_persistence()),
            },
            _ => self.clone(),
        }
    }

    /// True when `name` is one of the canonical event kinds this build defines.
    ///
    /// A durable row can carry a kind a newer build wrote and this one does not
    /// know. The reader that hits such a row needs to tell "a kind outside my
    /// contract" from "a corrupt row", and this is the registry that answers it.
    pub fn is_known_event_name(name: &str) -> bool {
        STREAM_EVENT_KINDS.iter().any(|(known, _)| *known == name)
    }

    /// The client-contract version that introduced `name`, or `None` when this
    /// build does not define that kind at all.
    pub fn event_contract_version_of(name: &str) -> Option<u32> {
        STREAM_EVENT_KINDS
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, version)| *version)
    }

    /// Returns the event name string (for SSE `event:` field).
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::RunStarted { .. } => "run_started",
            Self::AgentProfileActivated { .. } => "agent_profile_activated",
            Self::WorkspaceInstructionsResolved { .. } => "workspace_instructions_resolved",
            Self::ExecutionStrategySelected { .. } => "execution_strategy_selected",
            Self::InstructionOverlayApplied { .. } => "instruction_overlay_applied",
            Self::ProceduresSelected { .. } => "procedures_selected",
            Self::ProcedureHydrated { .. } => "procedure_hydrated",
            Self::ProcedureApplied { .. } => "procedure_applied",
            Self::ProcedureDeviation { .. } => "procedure_deviation",
            Self::ExecutionBudgetUpdated { .. } => "execution_budget_updated",
            Self::ExecutionDegraded { .. } => "execution_degraded",
            Self::LlmChunk { .. } => "llm_chunk",
            Self::ThinkingDelta { .. } => "thinking_delta",
            Self::ModelStatus { .. } => "model_status",
            Self::ProviderRetry { .. } => "provider_retry",
            Self::LlmMessage { .. } => "llm_message",
            Self::ToolCallStarted { .. } => "tool_call_started",
            Self::ToolCallApprovalNeeded { .. } => "tool_call_approval_needed",
            Self::ToolCallCompleted { .. } => "tool_call_completed",
            Self::ToolCallFailed { .. } => "tool_call_failed",
            Self::ToolCallSkipped { .. } => "tool_call_skipped",
            Self::ToolArtifactStored { .. } => "tool_artifact_stored",
            Self::ToolArtifactRejected { .. } => "tool_artifact_rejected",
            Self::McpServerDegraded { .. } => "mcp_server_degraded",
            Self::McpCapabilitiesRefreshed { .. } => "mcp_capabilities_refreshed",
            Self::InputNeeded { .. } => "input_needed",
            Self::PlanApprovalNeeded { .. } => "plan_approval_needed",
            Self::PlanApprovalResolved { .. } => "plan_approval_resolved",
            Self::PlanModeUpdated { .. } => "plan_mode_updated",
            Self::PlanCreated { .. } => "plan_created",
            Self::PlanStepStarted { .. } => "plan_step_started",
            Self::StepResult { .. } => "step_result",
            Self::PlanDecision { .. } => "plan_decision",
            Self::PlanRevised { .. } => "plan_revised",
            Self::FinalizationStarted { .. } => "finalization_started",
            Self::FinalizationCompleted { .. } => "finalization_completed",
            Self::PromptCompacted { .. } => "prompt_compacted",
            Self::MemoryFlushed { .. } => "memory_flushed",
            Self::PromptBuilt { .. } => "prompt_built",
            Self::RunCompleted { .. } => "run_completed",
            Self::SteerAccepted { .. } => "steer_accepted",
            Self::SteerApplied { .. } => "steer_applied",
            Self::SteerDropped { .. } => "steer_dropped",
            Self::FollowupQueued { .. } => "followup_queued",
            Self::FollowupDequeued { .. } => "followup_dequeued",
            Self::FollowupAbandoned { .. } => "followup_abandoned",
            Self::MessageQueued { .. } => "message_queued",
            Self::MessageInterventionRequested { .. } => "message_intervention_requested",
            Self::MessageAppliedCurrentRun { .. } => "message_applied_current_run",
            Self::MessageClaimedSuccessor { .. } => "message_claimed_successor",
            Self::MessageNeedsAttention { .. } => "message_needs_attention",
            Self::MessageRevoked { .. } => "message_revoked",
            Self::SubagentEvent { .. } => "subagent_event",
        }
    }
}

/// Component reference used for `SubagentEvent::event`.
///
/// A self-referential field cannot be resolved inline: doing so re-enters
/// `StreamEvent`'s schema while it is still under construction and recurses
/// without bound. Returning a bare `$ref` points the property at the
/// already-registered `StreamEvent` component instead, which is exactly what
/// the wire JSON (a nested, untagged `StreamEvent`) describes.
fn subagent_event_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    utoipa::openapi::RefOr::Ref(utoipa::openapi::Ref::from_schema_name("StreamEvent"))
}

fn redact_procedure_reference(mut reference: ProcedureReference) -> ProcedureReference {
    reference.source_path = "[review procedure source omitted]".to_string();
    reference
}

fn redact_procedure_application(application: &ProcedureApplication) -> ProcedureApplication {
    let mut application = application.clone();
    application.reference = redact_procedure_reference(application.reference);
    application.boundary = "[review procedure boundary omitted]".to_string();
    application
}

fn redact_procedure_deviation(deviation: &ProcedureDeviation) -> ProcedureDeviation {
    let mut deviation = deviation.clone();
    deviation.reference = redact_procedure_reference(deviation.reference);
    deviation.safe_summary = "[review procedure deviation omitted]".to_string();
    deviation.evidence_refs.clear();
    deviation
}

fn redact_plan_step(step: &PlanStep) -> PlanStep {
    PlanStep {
        id: step.id.clone(),
        title: "[review plan step omitted]".to_string(),
        done: step.done,
    }
}

fn redact_task_plan(plan: &TaskPlan) -> TaskPlan {
    TaskPlan {
        goal: "[review plan omitted]".to_string(),
        steps: plan.steps.iter().map(redact_plan_step).collect(),
        current_step: plan.current_step,
    }
}

fn redact_plan_revision(revision: &PlanRevision) -> PlanRevision {
    let mut revision = revision.clone();
    revision.remaining_steps = revision
        .remaining_steps
        .iter()
        .map(redact_plan_step)
        .collect();
    revision
}

fn redact_step_record(record: &StepRecord) -> StepRecord {
    let mut record = record.clone();
    record.summary = "[review step summary omitted]".to_string();
    record.safe_error_summary = record
        .safe_error_summary
        .as_ref()
        .map(|_| "[review step error omitted]".to_string());
    record.evidence_refs.clear();
    record.mutations.clear();
    record.procedure_applications = record
        .procedure_applications
        .iter()
        .map(redact_procedure_application)
        .collect();
    record.procedure_deviations = record
        .procedure_deviations
        .iter()
        .map(redact_procedure_deviation)
        .collect();
    if let Some(ambiguity) = record.ambiguity.as_mut() {
        ambiguity.safe_summary = "[review ambiguity omitted]".to_string();
        ambiguity.evidence_refs.clear();
    }
    record
}

fn redact_plan_decision_record(record: &PlanDecisionRecord) -> PlanDecisionRecord {
    let mut record = record.clone();
    record.decision.safe_summary = "[review plan decision omitted]".to_string();
    record.decision.remaining_work_requirements = record
        .decision
        .remaining_work_requirements
        .iter()
        .map(|_| "[review remaining work omitted]".to_string())
        .collect();
    record
}

fn redact_finalization_record(record: &FinalizationRecord) -> FinalizationRecord {
    let mut record = record.clone();
    record.output = record
        .output
        .as_ref()
        .map(|_| "[review finalization output omitted]".to_string());
    record.evidence_refs.clear();
    record.evidence = None;
    record
}

#[cfg(test)]
mod tests {
    use super::StreamEvent;
    use crate::execution::{
        ExecutionBudgetUsage, FinalOutcomeStatus, FinalizationMode, FinalizationPhase,
        FinalizationRecord,
    };
    use crate::types::{PlanStep, PromptCompactionState, TaskPlan};
    use rove_core::{CallId, ToolOutputEnvelope, ToolResult};

    #[test]
    fn legacy_plan_events_without_lifecycle_identity_still_deserialize() {
        let created: StreamEvent = serde_json::from_value(serde_json::json!({
            "type": "plan_created",
            "plan": {
                "goal": "legacy",
                "steps": [{"id": "1", "title": "inspect", "done": false}],
                "current_step": 0
            }
        }))
        .unwrap();
        let started: StreamEvent = serde_json::from_value(serde_json::json!({
            "type": "plan_step_started",
            "step": {"id": "1", "title": "inspect", "done": false},
            "index": 0
        }))
        .unwrap();

        assert!(matches!(
            created,
            StreamEvent::PlanCreated { identity, .. } if !identity.is_complete()
        ));
        assert!(matches!(
            started,
            StreamEvent::PlanStepStarted { attempt, .. } if !attempt.is_complete()
        ));
    }

    #[test]
    fn review_persistence_projection_omits_tool_arguments_and_output() {
        let call_id = CallId::new();
        let secret = "token=do-not-persist";
        let started = StreamEvent::ToolCallStarted {
            hook: None,
            call_id,
            tool_use_id: Some("wire-review".to_string()),
            name: "review_submit_findings".to_string(),
            args: serde_json::json!({"findings": [{"explanation": secret}]}),
        }
        .redacted_for_review_persistence();
        let completed = StreamEvent::ToolCallCompleted {
            call_id,
            result: ToolResult {
                call_id,
                output: secret.to_string(),
                mutations: Vec::new(),
                metadata: Default::default(),
                envelope: Some(Box::new(ToolOutputEnvelope::text(secret))),
            },
        }
        .redacted_for_review_persistence();

        let persisted = format!(
            "{}\n{}",
            serde_json::to_string(&started).unwrap(),
            serde_json::to_string(&completed).unwrap()
        );
        assert!(!persisted.contains(secret));
        assert!(persisted.contains("review tool output omitted"));
        assert!(persisted.contains("redacted"));
    }

    #[test]
    fn review_persistence_projection_omits_terminal_model_output() {
        let secret = "REVIEW_TERMINAL_SOURCE_SECRET";
        let event = StreamEvent::RunCompleted {
            reason: crate::types::TerminationReason::Final,
            output: Some(secret.to_string()),
        }
        .redacted_for_review_persistence();
        let persisted = serde_json::to_string(&event).unwrap();
        assert!(!persisted.contains(secret));
        assert!(persisted.contains("review run output omitted"));
    }

    #[test]
    fn review_persistence_projection_omits_lifecycle_text_payloads() {
        let secret = "REVIEW_LIFECYCLE_SOURCE_SECRET";
        let events = [
            StreamEvent::PlanCreated {
                plan: TaskPlan {
                    goal: secret.to_string(),
                    steps: vec![PlanStep {
                        id: "step-1".to_string(),
                        title: secret.to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                identity: Default::default(),
                plan_revision: None,
            },
            StreamEvent::PromptCompacted {
                usage: None,
                summary: Some(secret.to_string()),
                state: PromptCompactionState {
                    last_error: Some(secret.to_string()),
                    ..Default::default()
                },
            },
            StreamEvent::MemoryFlushed {
                notes: vec![secret.to_string()],
            },
            StreamEvent::FinalizationCompleted {
                record: Box::new(FinalizationRecord {
                    finalization_id: "finalization".to_string(),
                    phase: FinalizationPhase::Completed,
                    finish_reason: crate::execution::PlanFinishReason::Completed,
                    outcome: Some(FinalOutcomeStatus::Success),
                    mode: FinalizationMode::Direct,
                    started_at: "now".to_string(),
                    completed_at: Some("now".to_string()),
                    output: Some(secret.to_string()),
                    evidence_refs: vec![secret.to_string()],
                    incomplete_step_ids: Vec::new(),
                    budget_before: ExecutionBudgetUsage::default(),
                    budget_after: ExecutionBudgetUsage::default(),
                    evidence: None,
                }),
            },
        ];
        let persisted = events
            .iter()
            .map(|event| serde_json::to_string(&event.redacted_for_review_persistence()).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!persisted.contains(secret));
        assert!(persisted.contains("review finalization output omitted"));
    }

    /// A delegated event keeps its `type` discriminant, the attribution edge,
    /// and the wrapped event verbatim on the wire, and round-trips back into
    /// the same variant so trace replay can re-derive the nested stream.
    #[test]
    fn subagent_event_round_trips_with_attribution_edge() {
        let parent_call_id = CallId::new();
        let inner_call_id = CallId::new();
        let event = StreamEvent::SubagentEvent {
            parent_call_id,
            event: Box::new(StreamEvent::ToolCallStarted {
                hook: None,
                call_id: inner_call_id,
                tool_use_id: None,
                name: "fs_read".to_string(),
                args: serde_json::json!({"path": "a.rs"}),
            }),
        };

        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["type"], "subagent_event");
        assert_eq!(wire["parent_call_id"], parent_call_id.to_string());
        // The wrapped event is untagged within the envelope's `event` field
        // but still carries its own `type` discriminant.
        assert_eq!(wire["event"]["type"], "tool_call_started");
        assert_eq!(wire["event"]["name"], "fs_read");

        let decoded: StreamEvent = serde_json::from_value(wire).unwrap();
        match decoded {
            StreamEvent::SubagentEvent {
                parent_call_id: decoded_parent,
                event,
            } => {
                assert_eq!(decoded_parent, parent_call_id);
                assert!(matches!(
                    *event,
                    StreamEvent::ToolCallStarted { call_id, .. } if call_id == inner_call_id
                ));
            }
            other => panic!("expected SubagentEvent, decoded {other:?}"),
        }
    }

    /// A subagent's tool output inside the envelope must be redacted by the
    /// same rule as a top-level one — the attribution edge is the only thing
    /// a Review projection may keep.
    #[test]
    fn review_persistence_redacts_inside_the_subagent_envelope() {
        let secret = "SUBAGENT_TOOL_OUTPUT_SECRET";
        let call_id = CallId::new();
        let event = StreamEvent::SubagentEvent {
            parent_call_id: CallId::new(),
            event: Box::new(StreamEvent::ToolCallCompleted {
                call_id,
                result: ToolResult {
                    call_id,
                    output: secret.to_string(),
                    mutations: Vec::new(),
                    metadata: Default::default(),
                    envelope: None,
                },
            }),
        }
        .redacted_for_review_persistence();

        let persisted = serde_json::to_string(&event).unwrap();
        assert!(!persisted.contains(secret));
        assert!(persisted.contains("review tool output omitted"));
        assert!(persisted.contains("\"type\":\"subagent_event\""));
    }

    #[test]
    fn plan_mode_updated_and_approval_actions_round_trip_and_redact() {
        use crate::execution::{PlanIdentity, PlanSessionState};
        use crate::types::{ApprovalPolicy, PlanApprovalAction, PlanApprovalFeedback};

        let approval_id = CallId::new();
        let secret_goal = "SECRET_DRAFT_GOAL";
        let secret_feedback = "SECRET_REVIEW_FEEDBACK";
        let plan = TaskPlan {
            goal: secret_goal.to_string(),
            steps: vec![PlanStep {
                id: "1".to_string(),
                title: "step one".to_string(),
                done: false,
            }],
            current_step: 0,
        };
        let identity = PlanIdentity::fresh();

        let needed = StreamEvent::PlanApprovalNeeded {
            approval_id,
            plan: plan.clone(),
            identity: identity.clone(),
            offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
            actions: PlanApprovalAction::shared_plan_actions(),
        };
        let needed_wire = serde_json::to_value(&needed).unwrap();
        assert_eq!(
            needed_wire["actions"],
            serde_json::json!(["approve", "revise", "end_discussion"])
        );
        let decoded_needed: StreamEvent = serde_json::from_value(needed_wire).unwrap();
        assert!(matches!(
            decoded_needed,
            StreamEvent::PlanApprovalNeeded { actions, .. }
                if actions == PlanApprovalAction::shared_plan_actions()
        ));
        let redacted_needed = needed.redacted_for_review_persistence();
        assert!(matches!(
            redacted_needed,
            StreamEvent::PlanApprovalNeeded { actions, .. }
                if actions == PlanApprovalAction::shared_plan_actions()
        ));

        let resolved = StreamEvent::PlanApprovalResolved {
            approval_id,
            action: Some(PlanApprovalAction::Revise),
            approved_policy: None,
            feedback: Some(Box::new(PlanApprovalFeedback {
                feedback: Some(secret_feedback.to_string()),
                step_comments: Vec::new(),
            })),
        };
        let resolved_wire = serde_json::to_value(&resolved).unwrap();
        assert_eq!(resolved_wire["action"], "revise");
        let decoded_resolved: StreamEvent = serde_json::from_value(resolved_wire).unwrap();
        assert!(matches!(
            decoded_resolved,
            StreamEvent::PlanApprovalResolved {
                action: Some(PlanApprovalAction::Revise),
                ..
            }
        ));
        let redacted_resolved = resolved.redacted_for_review_persistence();
        assert!(matches!(
            redacted_resolved,
            StreamEvent::PlanApprovalResolved {
                action: Some(PlanApprovalAction::Revise),
                feedback: None,
                ..
            }
        ));

        let legacy_needed: StreamEvent = serde_json::from_value(serde_json::json!({
            "type": "plan_approval_needed",
            "approval_id": approval_id,
            "plan": {"goal": "legacy", "steps": [], "current_step": 0},
            "offered_modes": ["ask"]
        }))
        .unwrap();
        assert!(matches!(
            legacy_needed,
            StreamEvent::PlanApprovalNeeded { actions, .. } if actions.is_empty()
        ));

        let legacy_resolved: StreamEvent = serde_json::from_value(serde_json::json!({
            "type": "plan_approval_resolved",
            "approval_id": approval_id,
            "approved_policy": "auto"
        }))
        .unwrap();
        assert!(matches!(
            legacy_resolved,
            StreamEvent::PlanApprovalResolved {
                action: None,
                approved_policy: Some(ApprovalPolicy::Auto),
                ..
            }
        ));

        let mode_updated = StreamEvent::PlanModeUpdated {
            state: Box::new(PlanSessionState {
                active: true,
                submitted: true,
                pending_approval_id: Some(approval_id),
                previous_approval_policy: Some(ApprovalPolicy::Ask),
                approved_policy: Some(ApprovalPolicy::Auto),
                plan_identity: Some(identity.clone()),
                draft: Some(plan.clone()),
                approved_plan: Some(plan),
                approval_feedback: Some(PlanApprovalFeedback {
                    feedback: Some(secret_feedback.to_string()),
                    step_comments: Vec::new(),
                }),
            }),
        };
        assert_eq!(mode_updated.event_name(), "plan_mode_updated");
        let mode_wire = serde_json::to_value(&mode_updated).unwrap();
        assert_eq!(mode_wire["type"], "plan_mode_updated");
        let decoded_mode: StreamEvent = serde_json::from_value(mode_wire).unwrap();
        assert!(matches!(
            decoded_mode,
            StreamEvent::PlanModeUpdated { state }
                if state.active && state.submitted && state.draft.is_some()
        ));

        let redacted_mode = mode_updated.redacted_for_review_persistence();
        let redacted_json = serde_json::to_string(&redacted_mode).unwrap();
        assert!(!redacted_json.contains(secret_goal));
        assert!(!redacted_json.contains(secret_feedback));
        assert!(matches!(
            redacted_mode,
            StreamEvent::PlanModeUpdated { state }
                if state.active
                    && state.submitted
                    && state.pending_approval_id == Some(approval_id)
                    && state.previous_approval_policy == Some(ApprovalPolicy::Ask)
                    && state.approved_policy == Some(ApprovalPolicy::Auto)
                    && state.plan_identity == Some(identity)
                    && state.draft.is_none()
                    && state.approved_plan.is_none()
                    && state.approval_feedback.is_none()
        ));
    }
}
