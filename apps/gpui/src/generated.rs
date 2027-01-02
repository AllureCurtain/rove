//! Generated from apps/api/openapi.json by apps/gpui/check-contracts.mjs --write.
use serde::{Deserialize, Deserializer};
fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
#[derive(Deserialize)]
#[serde(tag = "type")]
pub enum StreamEvent {
    #[serde(rename = "run_started")]
    RunStarted {
        #[serde(default, deserialize_with = "present")]
        r#content_blocks: Option<Vec<ContentBlock>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#job_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#run_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#user_message: String,
    },
    #[serde(rename = "agent_profile_activated")]
    AgentProfileActivated {
        #[serde(default, deserialize_with = "present")]
        r#diagnostics: Option<Vec<AgentDiagnostic>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#identity: AgentProfileIdentity,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#resumed_from_snapshot: bool,
    },
    #[serde(rename = "workspace_instructions_resolved")]
    WorkspaceInstructionsResolved {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#bundle_hash: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#layer_count: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#rejected_count: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#truncated: bool,
    },
    #[serde(rename = "execution_strategy_selected")]
    ExecutionStrategySelected {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#policy: ExecutionPolicy,
    },
    #[serde(rename = "instruction_overlay_applied")]
    InstructionOverlayApplied {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#boundary: String,
        #[serde(default, deserialize_with = "present")]
        r#call_id: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#content_hash: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#scope: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#source_path: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#target_path: String,
    },
    #[serde(rename = "procedures_selected")]
    ProceduresSelected {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#considered_count: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#excluded_count: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#profile_hash: String,
        #[serde(default, deserialize_with = "present")]
        r#selected: Option<Vec<ProcedureReference>>,
    },
    #[serde(rename = "procedure_hydrated")]
    ProcedureHydrated {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#dropped_bytes: u64,
        #[serde(default, deserialize_with = "present")]
        r#hydration_hash: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reference: ProcedureReference,
        #[serde(default, deserialize_with = "present")]
        r#step_id: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#truncated: bool,
    },
    #[serde(rename = "procedure_applied")]
    ProcedureApplied {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#application: ProcedureApplication,
    },
    #[serde(rename = "procedure_deviation")]
    ProcedureDeviation {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#deviation: ProcedureDeviation,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record_id: String,
    },
    #[serde(rename = "execution_budget_updated")]
    ExecutionBudgetUpdated {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#phase: ExecutionPhase,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#snapshot: ExecutionBudgetSnapshot,
    },
    #[serde(rename = "execution_degraded")]
    ExecutionDegraded {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record: ExecutionDegradation,
    },
    #[serde(rename = "llm_chunk")]
    LlmChunk {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#delta: String,
    },
    #[serde(rename = "thinking_delta")]
    ThinkingDelta {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#delta: String,
    },
    #[serde(rename = "model_status")]
    ModelStatus {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#message: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#status: String,
    },
    #[serde(rename = "provider_retry")]
    ProviderRetry {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#attempt: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#delay_ms: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#max_attempts: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#phase: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "llm_message")]
    LlmMessage {
        #[serde(default, deserialize_with = "present")]
        r#aborted: Option<bool>,
        #[serde(default, deserialize_with = "present")]
        r#assistant_turn: Option<Option<AssistantTurn>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#full: String,
        #[serde(default, deserialize_with = "present")]
        r#tool_calls: Option<Vec<ToolCallRef>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#usage: Usage,
    },
    #[serde(rename = "tool_call_started")]
    ToolCallStarted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#args: serde_json::Value,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(default, deserialize_with = "present")]
        r#hook: Option<Option<CommandHookInvocation>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#name: String,
        #[serde(default, deserialize_with = "present")]
        r#tool_use_id: Option<Option<String>>,
    },
    #[serde(rename = "tool_call_approval_needed")]
    ToolCallApprovalNeeded {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#args: serde_json::Value,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#name: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "tool_call_completed")]
    ToolCallCompleted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#result: ToolResult,
    },
    #[serde(rename = "tool_call_failed")]
    ToolCallFailed {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#error: ToolError,
        #[serde(default, deserialize_with = "present")]
        r#metadata: Option<ToolExecutionMetadata>,
    },
    #[serde(rename = "tool_call_skipped")]
    ToolCallSkipped {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(default, deserialize_with = "present")]
        r#hook: Option<Option<CommandHookInvocation>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#name: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#status: ToolSkipStatus,
        #[serde(default, deserialize_with = "present")]
        r#tool_use_id: Option<Option<String>>,
    },
    #[serde(rename = "tool_artifact_stored")]
    ToolArtifactStored {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#artifact: ToolArtifactRef,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
    },
    #[serde(rename = "tool_artifact_rejected")]
    ToolArtifactRejected {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#block_ordinal: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#call_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#observed_bytes: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "mcp_server_degraded")]
    McpServerDegraded {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#failure_code: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#required: bool,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#server_config_id: String,
    },
    #[serde(rename = "mcp_capabilities_refreshed")]
    McpCapabilitiesRefreshed {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#added: Vec<String>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#changed: Vec<String>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#removed: Vec<String>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#server_config_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#snapshot_id: String,
    },
    #[serde(rename = "input_needed")]
    InputNeeded {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#input_id: String,
        #[serde(default, deserialize_with = "present")]
        r#options: Option<Option<Vec<UserInputOption>>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#prompt: String,
    },
    #[serde(rename = "plan_approval_needed")]
    PlanApprovalNeeded {
        #[serde(default, deserialize_with = "present")]
        r#plan_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#plan_revision_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#revision: Option<u64>,
        #[serde(default, deserialize_with = "present")]
        r#actions: Option<Vec<PlanApprovalAction>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#approval_id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#offered_modes: Vec<String>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#plan: TaskPlan,
    },
    #[serde(rename = "plan_approval_resolved")]
    PlanApprovalResolved {
        #[serde(default, deserialize_with = "present")]
        r#action: Option<Option<PlanApprovalAction>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#approval_id: String,
        #[serde(default, deserialize_with = "present")]
        r#approved_policy: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        r#feedback: Option<Option<PlanApprovalFeedback>>,
    },
    #[serde(rename = "plan_mode_updated")]
    PlanModeUpdated {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#state: PlanSessionState,
    },
    #[serde(rename = "plan_created")]
    PlanCreated {
        #[serde(default, deserialize_with = "present")]
        r#plan_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#plan_revision_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#revision: Option<u64>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#plan: TaskPlan,
        #[serde(default, deserialize_with = "present")]
        r#plan_revision: Option<Option<PlanRevision>>,
    },
    #[serde(rename = "plan_step_started")]
    PlanStepStarted {
        #[serde(default, deserialize_with = "present")]
        r#attempt: Option<u64>,
        #[serde(default, deserialize_with = "present")]
        r#plan_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#plan_revision_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#started_at: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#step_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        r#budget: Option<ExecutionBudgetSnapshot>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#index: u64,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#step: PlanStep,
    },
    #[serde(rename = "step_result")]
    StepResult {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record: StepRecord,
    },
    #[serde(rename = "plan_decision")]
    PlanDecision {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record: PlanDecisionRecord,
    },
    #[serde(rename = "plan_revised")]
    PlanRevised {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#plan: TaskPlan,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#revision: PlanRevision,
    },
    #[serde(rename = "finalization_started")]
    FinalizationStarted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record: FinalizationRecord,
    },
    #[serde(rename = "finalization_completed")]
    FinalizationCompleted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#record: FinalizationRecord,
    },
    #[serde(rename = "prompt_compacted")]
    PromptCompacted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#state: PromptCompactionState,
        #[serde(default, deserialize_with = "present")]
        r#summary: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        r#usage: Option<Option<Usage>>,
    },
    #[serde(rename = "memory_flushed")]
    MemoryFlushed {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#notes: Vec<String>,
    },
    #[serde(rename = "prompt_built")]
    PromptBuilt {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#metadata: PromptBuildMetadata,
    },
    #[serde(rename = "run_completed")]
    RunCompleted {
        #[serde(default, deserialize_with = "present")]
        r#output: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: TerminationReason,
    },
    #[serde(rename = "steer_accepted")]
    SteerAccepted {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#content: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "steer_applied")]
    SteerApplied {
        #[serde(default, deserialize_with = "present")]
        r#content_blocks: Option<Vec<ContentBlock>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "steer_dropped")]
    SteerDropped {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "followup_queued")]
    FollowupQueued {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#content: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "followup_dequeued")]
    FollowupDequeued {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "followup_abandoned")]
    FollowupAbandoned {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "message_queued")]
    MessageQueued {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#content: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "message_intervention_requested")]
    MessageInterventionRequested {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "message_applied_current_run")]
    MessageAppliedCurrentRun {
        #[serde(default, deserialize_with = "present")]
        r#content_blocks: Option<Vec<ContentBlock>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "message_claimed_successor")]
    MessageClaimedSuccessor {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "message_needs_attention")]
    MessageNeedsAttention {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "message_revoked")]
    MessageRevoked {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#id: String,
    },
    #[serde(rename = "subagent_event")]
    SubagentEvent {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#event: Box<StreamEvent>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#parent_call_id: String,
    },
}
#[derive(Deserialize)]
pub struct JobStateResponse {
    #[serde(default, deserialize_with = "present")]
    pub r#answer_aborted: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#event_count: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#events: Vec<JobStreamEvent>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#job_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#pending_approvals: Vec<PendingApprovalResponse>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#pending_inputs: Vec<PendingInputResponse>,
    #[serde(default, deserialize_with = "present")]
    pub r#pending_plan_approvals: Option<Vec<PendingPlanApprovalResponse>>,
    #[serde(default, deserialize_with = "present")]
    pub r#resumed_from_run_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#run_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: String,
}
#[derive(Deserialize)]
pub struct ProductWorkspacesResponse {
    #[serde(default, deserialize_with = "present")]
    pub r#delivery_workspaces: Option<Vec<DeliveryWorkspaceBinding>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspaces: Vec<ProductWorkspace>,
}
#[derive(Deserialize)]
pub struct ProductSessionsResponse {
    #[serde(default, deserialize_with = "present")]
    pub r#next_cursor: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#sessions: Vec<ProductSession>,
}
#[derive(Deserialize)]
pub struct ProductEvent {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#seq: i64,
    #[serde(default, deserialize_with = "present")]
    pub r#session_id: Option<Option<ProductSessionId>>,
    #[serde(default, deserialize_with = "present")]
    pub r#summary: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#type: ProductEventKind,
    #[serde(default, deserialize_with = "present")]
    pub r#workspace_id: Option<Option<ProductWorkspaceId>>,
}
#[derive(Deserialize)]
pub struct ApiErrorResponse {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#code: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#error: String,
}
#[derive(Deserialize)]
pub struct ProductPreviewSession {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#entry: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#expires_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#preview_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#url: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_id: ProductWorkspaceId,
}
#[derive(Deserialize)]
pub struct ProductTranscriptResponse {
    #[serde(default, deserialize_with = "present")]
    pub r#has_more: Option<Option<bool>>,
    #[serde(default, deserialize_with = "present")]
    pub r#next_before_ordinal: Option<Option<u64>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#partial_reasons: Vec<ProductTranscriptPartialReason>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#product_session_id: ProductSessionId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#segments: Vec<ProductTranscriptRunSegment>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: ProductTranscriptStatus,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_id: ProductWorkspaceId,
}
#[derive(Deserialize)]
pub struct ProductMessagesResponse {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#messages: Vec<ProductMessage>,
    #[serde(default, deserialize_with = "present")]
    pub r#next_after_seq: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#next_before_seq: Option<Option<i64>>,
}
#[derive(Deserialize)]
pub struct ProductAttachmentUploadResponse {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#attachment_id: ProductAttachmentId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#content_type: String,
    #[serde(default, deserialize_with = "present")]
    pub r#expires_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#name: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#product_session_id: ProductSessionId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#sha256: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#size: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: ProductAttachmentStatus,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#warnings: Vec<String>,
}
#[derive(Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#text: String,
    },
    #[serde(rename = "rich_reference")]
    RichReference {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#kind: String,
        #[serde(default, deserialize_with = "present")]
        r#mime_type: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reference: String,
        #[serde(default, deserialize_with = "present")]
        r#title: Option<Option<String>>,
    },
    #[serde(rename = "image")]
    Image {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#data: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#mime_type: String,
    },
}
#[derive(Deserialize)]
pub struct AgentDiagnostic {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#code: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#message: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#subject: String,
}
#[derive(Deserialize)]
pub struct AgentProfileIdentity {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#agent_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#definition_version: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#display_name: String,
    #[serde(default, deserialize_with = "present")]
    pub r#instruction_bundle_hash: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#manifest_hash: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#package_hash: String,
    #[serde(default, deserialize_with = "present")]
    pub r#procedures: Option<Vec<ProcedureReference>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#profile_hash: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#selector: AgentSelector,
}
#[derive(Deserialize)]
pub struct ExecutionPolicy {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#budgets: ExecutionBudgetLimits,
    #[serde(default, deserialize_with = "present")]
    pub r#evaluator_mode: Option<EvaluatorMode>,
    #[serde(default, deserialize_with = "present")]
    pub r#finalizer_policy: Option<FinalizerPolicy>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#selection_source: StrategySelectionSource,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#strategy: ExecutionStrategy,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#version: u64,
}
#[derive(Deserialize)]
pub struct ProcedureReference {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#content_hash: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#source_path: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#trust: ProcedureTrust,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#version: String,
}
#[derive(Deserialize)]
pub struct ProcedureApplication {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#application_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#boundary: String,
    #[serde(default, deserialize_with = "present")]
    pub r#capability_bindings: Option<Vec<ProcedureCapabilityBinding>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#capability_snapshot_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#hydration_hash: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#reference: ProcedureReference,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#risk_level: RiskLevel,
    #[serde(default, deserialize_with = "present")]
    pub r#section_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#side_effects: Option<Vec<SideEffect>>,
    #[serde(default, deserialize_with = "present")]
    pub r#step_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#truncated: Option<bool>,
}
#[derive(Deserialize)]
pub struct ProcedureDeviation {
    #[serde(default, deserialize_with = "present")]
    pub r#application_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#deviation_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#evidence_refs: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#material: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#reason: ProcedureDeviationReason,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#reference: ProcedureReference,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#safe_summary: String,
}
#[derive(Deserialize)]
pub enum ExecutionPhase {
    #[serde(rename = "planner")]
    Planner,
    #[serde(rename = "step")]
    Step,
    #[serde(rename = "evaluator")]
    Evaluator,
    #[serde(rename = "replanner")]
    Replanner,
    #[serde(rename = "finalizer")]
    Finalizer,
    #[serde(rename = "run")]
    Run,
}
#[derive(Deserialize)]
pub struct ExecutionBudgetSnapshot {
    #[serde(default, deserialize_with = "present")]
    pub r#consumed: Option<ExecutionBudgetUsage>,
    #[serde(default, deserialize_with = "present")]
    pub r#cost_enforced: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#exhausted: Option<Option<ExecutionBudgetExhaustion>>,
    #[serde(default, deserialize_with = "present")]
    pub r#limits: Option<ExecutionBudgetLimits>,
    #[serde(default, deserialize_with = "present")]
    pub r#segment_baseline: Option<ExecutionBudgetUsage>,
}
#[derive(Deserialize)]
pub struct ExecutionDegradation {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#code: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#degradation_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#occurred_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#phase: ExecutionPhase,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#safe_summary: String,
}
#[derive(Deserialize)]
pub struct AssistantTurn {
    #[serde(default, deserialize_with = "present")]
    pub r#content: Option<Vec<ContentBlock>>,
    #[serde(default, deserialize_with = "present")]
    pub r#provenance: Option<Option<TurnProvenance>>,
    #[serde(default, deserialize_with = "present")]
    pub r#schema_version: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#stop_reason: Option<StopReason>,
    #[serde(default, deserialize_with = "present")]
    pub r#tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, deserialize_with = "present")]
    pub r#usage: Option<Usage>,
}
#[derive(Deserialize)]
pub struct ToolCallRef {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#args: serde_json::Value,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#name: String,
}
#[derive(Deserialize)]
pub struct Usage {
    #[serde(default, deserialize_with = "present")]
    pub r#cache_creation_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#cached_tokens: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#completion_tokens: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#prompt_tokens: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#total_tokens: u64,
}
#[derive(Deserialize)]
pub struct CommandHookInvocation {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#parent_call_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#phase: CommandHookPhase,
}
#[derive(Deserialize)]
pub struct ToolResult {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#call_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#envelope: Option<Option<ToolOutputEnvelope>>,
    #[serde(default, deserialize_with = "present")]
    pub r#metadata: Option<ToolExecutionMetadata>,
    #[serde(default, deserialize_with = "present")]
    pub r#mutations: Option<Vec<ToolMutation>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#output: String,
}
#[derive(Deserialize)]
#[serde(tag = "code")]
pub enum ToolError {
    #[serde(rename = "unknown_tool")]
    UnknownTool {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#name: String,
    },
    #[serde(rename = "invalid_args")]
    InvalidArgs {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "artifact_unavailable")]
    ArtifactUnavailable {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "invalid_input")]
    InvalidInput {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "precondition_required")]
    PreconditionRequired {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "hook_blocked")]
    HookBlocked {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "permission_denied")]
    PermissionDenied {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "execution_failed")]
    ExecutionFailed {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#reason: String,
    },
    #[serde(rename = "timeout")]
    Timeout {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#timeout_ms: u64,
    },
}
#[derive(Deserialize)]
pub struct ToolExecutionMetadata {
    #[serde(default, deserialize_with = "present")]
    pub r#affected_paths: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#diff_summary: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#error_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#observed_files: Option<Vec<FileObservationFact>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#read_only: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#risk_level: ToolRiskLevel,
    #[serde(default, deserialize_with = "present")]
    pub r#security_event_type: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: ToolExecutionStatus,
    #[serde(default, deserialize_with = "present")]
    pub r#verification_exit_code: Option<Option<i64>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_changed: bool,
}
#[derive(Deserialize)]
pub enum ToolSkipStatus {
    #[serde(rename = "skipped")]
    Skipped,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "blocked")]
    Blocked,
}
#[derive(Deserialize)]
pub struct ToolArtifactRef {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#artifact_id: ArtifactId,
    #[serde(default, deserialize_with = "present")]
    pub r#audience: Option<Option<Vec<String>>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#byte_length: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#kind: ToolArtifactKind,
    #[serde(default, deserialize_with = "present")]
    pub r#last_modified: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#mime_type: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#original_uri: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#priority: Option<Option<f64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#sensitivity: Option<Sensitivity>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#sha256: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#source: ToolArtifactSource,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#storage_ref: String,
    #[serde(default, deserialize_with = "present")]
    pub r#trust: Option<ArtifactTrust>,
    #[serde(default, deserialize_with = "present")]
    pub r#validation: Option<ArtifactValidation>,
    #[serde(default, deserialize_with = "present")]
    pub r#validation_detail: Option<Option<String>>,
}
#[derive(Deserialize)]
pub struct UserInputOption {
    #[serde(default, deserialize_with = "present")]
    pub r#description: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#label: String,
}
#[derive(Deserialize)]
pub enum PlanApprovalAction {
    #[serde(rename = "approve")]
    Approve,
    #[serde(rename = "revise")]
    Revise,
    #[serde(rename = "end_discussion")]
    EndDiscussion,
    #[serde(rename = "reject")]
    Reject,
}
#[derive(Deserialize)]
pub struct TaskPlan {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#current_step: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#goal: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#steps: Vec<PlanStep>,
}
#[derive(Deserialize)]
pub struct PlanApprovalFeedback {
    #[serde(default, deserialize_with = "present")]
    pub r#feedback: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#step_comments: Option<Vec<PlanStepComment>>,
}
#[derive(Deserialize)]
pub struct PlanSessionState {
    #[serde(default, deserialize_with = "present")]
    pub r#active: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#approval_feedback: Option<Option<PlanApprovalFeedback>>,
    #[serde(default, deserialize_with = "present")]
    pub r#approved_plan: Option<Option<TaskPlan>>,
    #[serde(default, deserialize_with = "present")]
    pub r#approved_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#draft: Option<Option<TaskPlan>>,
    #[serde(default, deserialize_with = "present")]
    pub r#pending_approval_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#plan_identity: Option<Option<PlanIdentity>>,
    #[serde(default, deserialize_with = "present")]
    pub r#previous_approval_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#submitted: Option<bool>,
}
#[derive(Deserialize)]
pub struct PlanRevision {
    #[serde(default, deserialize_with = "present")]
    pub r#budget_snapshot: Option<ExecutionBudgetUsage>,
    #[serde(default, deserialize_with = "present")]
    pub r#capability_snapshot_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#decision_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#parent_revision_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#plan_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#remaining_steps: Option<Vec<PlanStep>>,
    #[serde(default, deserialize_with = "present")]
    pub r#retained_step_ids: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#revision: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#revision_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#safe_reason_codes: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#superseded_remaining_step_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#trigger_step_record_id: Option<Option<String>>,
}
#[derive(Deserialize)]
pub struct PlanStep {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#done: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#title: String,
}
#[derive(Deserialize)]
pub struct StepRecord {
    #[serde(default, deserialize_with = "present")]
    pub r#ambiguity: Option<Option<PlanAmbiguity>>,
    #[serde(default, deserialize_with = "present")]
    pub r#artifact_refs: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#attempt: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#completion_basis: StepCompletionBasis,
    #[serde(default, deserialize_with = "present")]
    pub r#error_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#evidence_refs: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#finished_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#model_turns_used: u64,
    #[serde(default, deserialize_with = "present")]
    pub r#mutations: Option<Vec<ToolMutation>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#plan_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#plan_revision_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#procedure_applications: Option<Vec<ProcedureApplication>>,
    #[serde(default, deserialize_with = "present")]
    pub r#procedure_deviations: Option<Vec<ProcedureDeviation>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#record_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#safe_error_summary: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#started_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: StepRecordStatus,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#step_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#summary: String,
    #[serde(default, deserialize_with = "present")]
    pub r#supersedes_record_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#token_usage: Option<Usage>,
    #[serde(default, deserialize_with = "present")]
    pub r#tool_call_ids: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#tool_calls_used: u64,
}
#[derive(Deserialize)]
pub struct PlanDecisionRecord {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#decided_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#decision: PlanDecision,
    #[serde(default, deserialize_with = "present")]
    pub r#evaluation_key: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#model_turns_used: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#repairs_used: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#source: Option<PlanDecisionSource>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#trigger_step_record_id: String,
}
#[derive(Deserialize)]
pub struct FinalizationRecord {
    #[serde(default, deserialize_with = "present")]
    pub r#budget_after: Option<ExecutionBudgetUsage>,
    #[serde(default, deserialize_with = "present")]
    pub r#budget_before: Option<ExecutionBudgetUsage>,
    #[serde(default, deserialize_with = "present")]
    pub r#completed_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#evidence: Option<Option<RunEvidenceLedger>>,
    #[serde(default, deserialize_with = "present")]
    pub r#evidence_refs: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#finalization_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#finish_reason: PlanFinishReason,
    #[serde(default, deserialize_with = "present")]
    pub r#incomplete_step_ids: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#mode: FinalizationMode,
    #[serde(default, deserialize_with = "present")]
    pub r#outcome: Option<Option<FinalOutcomeStatus>>,
    #[serde(default, deserialize_with = "present")]
    pub r#output: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#phase: FinalizationPhase,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#started_at: String,
}
#[derive(Deserialize)]
pub struct PromptCompactionState {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#auto_triggered: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#circuit_open: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#consecutive_failures: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#degraded: bool,
    #[serde(default, deserialize_with = "present")]
    pub r#last_error: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#mode: PromptCompactionMode,
    #[serde(default, deserialize_with = "present")]
    pub r#model: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#next_attempt_after: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#prompt_version: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#retained_history_messages: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#source_message_count: Option<u64>,
}
#[derive(Deserialize)]
pub struct PromptBuildMetadata {
    #[serde(default, deserialize_with = "present")]
    pub r#cache_break_reason: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#cache_key_anchor: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#compact_boundary_seq: Option<Option<u64>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#dropped_history_messages: u64,
    #[serde(default, deserialize_with = "present")]
    pub r#history_bytes: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#included_history_messages: u64,
    #[serde(default, deserialize_with = "present")]
    pub r#prompt_cache_key: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#prompt_hash: String,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_excerpt_bytes: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_omitted_bytes: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_omitted_messages: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_payload_bytes: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_payload_digests: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruned_tool_results: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#pruning_policy: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#referenced_tool_results: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#stable_prefix_bytes: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#stable_prefix_hash: String,
    #[serde(default, deserialize_with = "present")]
    pub r#system_prompt_bytes: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#token_estimate: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#tool_signature: String,
    #[serde(default, deserialize_with = "present")]
    pub r#total_bytes: Option<u64>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_fingerprint: String,
}
#[derive(Deserialize)]
pub enum TerminationReason {
    #[serde(rename = "final")]
    Final,
    #[serde(rename = "step_limit")]
    StepLimit,
    #[serde(rename = "token_limit")]
    TokenLimit,
    #[serde(rename = "time_limit")]
    TimeLimit,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "cancelled")]
    Cancelled,
}
#[derive(Deserialize)]
pub struct JobStreamEvent {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#event: Box<StreamEvent>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#seq: u64,
}
#[derive(Deserialize)]
pub struct PendingApprovalResponse {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#args: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#call_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#name: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#reason: String,
    #[serde(default, deserialize_with = "present")]
    pub r#supports_rules: Option<bool>,
}
#[derive(Deserialize)]
pub struct PendingInputResponse {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#input_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#options: Option<Option<Vec<UserInputOption>>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#prompt: String,
}
#[derive(Deserialize)]
pub struct PendingPlanApprovalResponse {
    #[serde(default, deserialize_with = "present")]
    pub r#actions: Option<Vec<PlanApprovalAction>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#approval_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#offered_modes: Vec<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#plan: TaskPlan,
}
#[derive(Deserialize)]
pub struct DeliveryWorkspaceBinding {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#origin_workspace_id: ProductWorkspaceId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: DeliveryWorktreeStatus,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_id: ProductWorkspaceId,
}
#[derive(Deserialize)]
pub struct ProductWorkspace {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#canonical_root: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#display_name: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: ProductWorkspaceId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#kind: ProductWorkspaceKind,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#last_opened_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#pinned: bool,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#updated_at: String,
}
#[derive(Deserialize)]
pub struct ProductSession {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(default, deserialize_with = "present")]
    pub r#fork_point_run_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#fork_point_seq: Option<Option<u64>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: ProductSessionId,
    #[serde(default, deserialize_with = "present")]
    pub r#last_outcome: Option<Option<ProductSessionOutcome>>,
    #[serde(default, deserialize_with = "present")]
    pub r#last_outcome_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#parent_session_id: Option<Option<ProductSessionId>>,
    #[serde(default, deserialize_with = "present")]
    pub r#runtime_binding: Option<Option<ProductRuntimeBinding>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: ProductSessionStatus,
    #[serde(default, deserialize_with = "present")]
    pub r#tags: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#title: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#updated_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#workspace_id: ProductWorkspaceId,
}
pub type ProductSessionId = String;
#[derive(Deserialize)]
pub enum ProductEventKind {
    #[serde(rename = "session.created")]
    SessionCreated,
    #[serde(rename = "session.updated")]
    SessionUpdated,
    #[serde(rename = "session.deleted")]
    SessionDeleted,
    #[serde(rename = "session.status_changed")]
    SessionStatusChanged,
    #[serde(rename = "workspace.created")]
    WorkspaceCreated,
    #[serde(rename = "workspace.updated")]
    WorkspaceUpdated,
    #[serde(rename = "workspace.deleted")]
    WorkspaceDeleted,
    #[serde(rename = "preferences.changed")]
    PreferencesChanged,
    #[serde(rename = "control.queued")]
    ControlQueued,
    #[serde(rename = "control.promoted")]
    ControlPromoted,
    #[serde(rename = "control.revoked")]
    ControlRevoked,
    #[serde(rename = "workspace.file_op")]
    WorkspaceFileOp,
}
pub type ProductWorkspaceId = String;
#[derive(Deserialize)]
pub struct ProductTranscriptPartialReason {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#code: ProductTranscriptPartialReasonCode,
    #[serde(default, deserialize_with = "present")]
    pub r#expected_seq: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#observed_seq: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#run_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#run_ordinal: Option<Option<u64>>,
}
#[derive(Deserialize)]
pub struct ProductTranscriptRunSegment {
    #[serde(default, deserialize_with = "present")]
    pub r#answer_aborted: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#binding: ProductSessionRunBinding,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#events: Vec<JobStreamEvent>,
    #[serde(default, deserialize_with = "present")]
    pub r#fallback: Option<Option<ProductTranscriptFallback>>,
    #[serde(default, deserialize_with = "present")]
    pub r#inherited: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#last_event_seq: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#observed_through_seq: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#run_status: String,
    #[serde(default, deserialize_with = "present")]
    pub r#source_product_session_id: Option<Option<ProductSessionId>>,
}
#[derive(Deserialize)]
pub enum ProductTranscriptStatus {
    #[serde(rename = "complete")]
    Complete,
    #[serde(rename = "partial")]
    Partial,
}
#[derive(Deserialize)]
pub struct ProductMessage {
    #[serde(default, deserialize_with = "present")]
    pub r#actual_delivery: Option<Option<ProductMessageDelivery>>,
    #[serde(default, deserialize_with = "present")]
    pub r#applied_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#attachments: Option<Vec<ProductMessageAttachmentRef>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#content: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#created_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#id: ProductControlId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#product_session_id: ProductSessionId,
    #[serde(default, deserialize_with = "present")]
    pub r#queue_order: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#reason: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#requested_delivery: ProductMessageDelivery,
    #[serde(default, deserialize_with = "present")]
    pub r#run_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#seq: i64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: ProductMessageStatus,
    #[serde(default, deserialize_with = "present")]
    pub r#successor_run_id: Option<Option<String>>,
}
pub type ProductAttachmentId = String;
#[derive(Deserialize)]
pub enum ProductAttachmentStatus {
    #[serde(rename = "staged")]
    Staged,
    #[serde(rename = "referenced")]
    Referenced,
    #[serde(rename = "expired")]
    Expired,
}
#[derive(Deserialize)]
pub struct AgentSelector {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#agent_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#source: AgentSource,
}
#[derive(Deserialize)]
pub struct ExecutionBudgetLimits {
    #[serde(default, deserialize_with = "present")]
    pub r#max_active_time_ms: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_cost_microunits: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_finalization_turns: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_model_repairs: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_model_turns: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_model_turns_per_step: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_plan_revisions: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_plan_steps: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_step_attempts: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_tool_calls: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_tool_calls_per_step: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_total_tokens: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#max_wall_time_ms: Option<Option<u64>>,
}
#[derive(Deserialize)]
pub enum EvaluatorMode {
    #[serde(rename = "rule_only")]
    RuleOnly,
    #[serde(rename = "rule_first_model_on_ambiguity")]
    RuleFirstModelOnAmbiguity,
}
#[derive(Deserialize)]
pub enum FinalizerPolicy {
    #[serde(rename = "deterministic")]
    Deterministic,
    #[serde(rename = "model_preferred")]
    ModelPreferred,
}
#[derive(Deserialize)]
pub enum StrategySelectionSource {
    #[serde(rename = "request")]
    Request,
    #[serde(rename = "session")]
    Session,
    #[serde(rename = "config")]
    Config,
    #[serde(rename = "compatibility_default")]
    CompatibilityDefault,
    #[serde(rename = "max_steps_and_plan_flag")]
    MaxStepsAndPlanFlag,
}
#[derive(Deserialize)]
pub enum ExecutionStrategy {
    #[serde(rename = "react")]
    React,
    #[serde(rename = "plan_react")]
    PlanReact,
}
#[derive(Deserialize)]
pub enum ProcedureTrust {
    #[serde(rename = "builtin_trusted")]
    BuiltinTrusted,
    #[serde(rename = "workspace_trusted")]
    WorkspaceTrusted,
    #[serde(rename = "user_installed")]
    UserInstalled,
    #[serde(rename = "external_untrusted")]
    ExternalUntrusted,
}
#[derive(Deserialize)]
pub struct ProcedureCapabilityBinding {
    #[serde(default, deserialize_with = "present")]
    pub r#approval_required: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#available: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#capability_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#mutation_class: Option<Option<CapabilityMutationClass>>,
    #[serde(default, deserialize_with = "present")]
    pub r#required: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#tool_name: Option<Option<String>>,
}
#[derive(Deserialize)]
pub enum RiskLevel {
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "medium")]
    Medium,
    #[serde(rename = "high")]
    High,
}
#[derive(Deserialize)]
pub enum SideEffect {
    #[serde(rename = "read_only")]
    ReadOnly,
    #[serde(rename = "writes_workspace")]
    WritesWorkspace,
    #[serde(rename = "writes_external_state")]
    WritesExternalState,
    #[serde(rename = "deletes_data")]
    DeletesData,
    #[serde(rename = "restarts_service")]
    RestartsService,
    #[serde(rename = "sends_notification")]
    SendsNotification,
}
#[derive(Deserialize)]
pub enum ProcedureDeviationReason {
    #[serde(rename = "evidence_contradiction")]
    EvidenceContradiction,
    #[serde(rename = "capability_unavailable")]
    CapabilityUnavailable,
    #[serde(rename = "preconditions_unsatisfied")]
    PreconditionsUnsatisfied,
    #[serde(rename = "user_constraint")]
    UserConstraint,
    #[serde(rename = "procedure_stale")]
    ProcedureStale,
    #[serde(rename = "safer_alternative")]
    SaferAlternative,
    #[serde(rename = "runtime_failure")]
    RuntimeFailure,
}
#[derive(Deserialize)]
pub struct ExecutionBudgetUsage {
    #[serde(default, deserialize_with = "present")]
    pub r#active_execution_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#cache_creation_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#cached_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#compaction_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#completion_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#cost_microunits: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#cost_unknown: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#dispatched_tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#evaluator_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#failed_tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#finalization_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#model_attempts: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#model_repairs: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#model_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#offline_gap_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#plan_revisions: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#plan_steps: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#planner_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#prompt_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#replanner_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#requested_tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#skipped_tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#step_attempts: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#subagent_turns: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#succeeded_tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#tool_calls: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#total_tokens: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#usage_incomplete: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#user_wait_ms: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#wall_time_ms: Option<u64>,
}
#[derive(Deserialize)]
pub struct ExecutionBudgetExhaustion {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#consumed: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#dimension: ExecutionBudgetDimension,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#limit: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#phase: ExecutionPhase,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#safe_summary: String,
}
#[derive(Deserialize)]
pub struct TurnProvenance {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#model: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#protocol: String,
    #[serde(default, deserialize_with = "present")]
    pub r#response_id: Option<Option<String>>,
}
#[derive(Deserialize)]
pub enum StopReason {
    #[serde(rename = "end_turn")]
    EndTurn,
    #[serde(rename = "tool_use")]
    ToolUse,
    #[serde(rename = "max_tokens")]
    MaxTokens,
    #[serde(rename = "content_filter")]
    ContentFilter,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "incomplete")]
    Incomplete,
    #[serde(rename = "other")]
    Other(String),
}
#[derive(Deserialize)]
pub struct ToolCall {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#arguments: serde_json::Value,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#internal_call_id: InternalCallId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#name: String,
    #[serde(default, deserialize_with = "present")]
    pub r#wire_reference: Option<Option<WireCallReference>>,
}
#[derive(Deserialize)]
pub enum CommandHookPhase {
    #[serde(rename = "pre_tool")]
    PreTool,
    #[serde(rename = "post_tool")]
    PostTool,
    #[serde(rename = "stop")]
    Stop,
}
#[derive(Deserialize)]
pub struct ToolOutputEnvelope {
    #[serde(default, deserialize_with = "present")]
    pub r#artifacts: Option<Vec<ToolArtifactRef>>,
    #[serde(default, deserialize_with = "present")]
    pub r#content_blocks: Option<Vec<ToolContentBlock>>,
    #[serde(default, deserialize_with = "present")]
    pub r#diagnostics: Option<Vec<ToolDiagnostic>>,
    #[serde(default, deserialize_with = "present")]
    pub r#external_effects: Option<Vec<ExternalEffect>>,
    #[serde(default, deserialize_with = "present")]
    pub r#mutations: Option<Vec<ToolMutation>>,
    #[serde(default, deserialize_with = "present")]
    pub r#outcome: Option<ToolResultOutcome>,
    #[serde(default, deserialize_with = "present")]
    pub r#protocol_metadata: Option<ToolProtocolMetadata>,
    #[serde(default, deserialize_with = "present")]
    pub r#structured_content: Option<Option<StructuredToolContent>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#summary_text: String,
}
#[derive(Deserialize)]
pub struct ToolMutation {
    #[serde(default, deserialize_with = "present")]
    pub r#after_version: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#before_version: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#diff: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#operation: ToolMutationOperation,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#path: String,
}
#[derive(Deserialize)]
pub struct FileObservationFact {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#byte_end: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#byte_start: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#path: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#total_bytes: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#version: String,
}
#[derive(Deserialize)]
pub enum ToolRiskLevel {
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "high")]
    High,
}
#[derive(Deserialize)]
pub enum ToolExecutionStatus {
    #[serde(rename = "ok")]
    Ok,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "partial_success")]
    PartialSuccess,
}
pub type ArtifactId = String;
#[derive(Deserialize)]
pub enum ToolArtifactKind {
    #[serde(rename = "text")]
    Text,
    #[serde(rename = "image")]
    Image,
    #[serde(rename = "audio")]
    Audio,
    #[serde(rename = "resource")]
    Resource,
    #[serde(rename = "unknown")]
    Unknown,
}
#[derive(Deserialize)]
pub enum Sensitivity {
    #[serde(rename = "normal")]
    Normal,
    #[serde(rename = "sensitive")]
    Sensitive,
}
#[derive(Deserialize)]
pub struct ToolArtifactSource {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#block_ordinal: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#call_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#captured_at: String,
    #[serde(default, deserialize_with = "present")]
    pub r#remote_tool_name: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#run_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#server_config_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#server_identity_hash: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#session_hash: Option<Option<String>>,
}
#[derive(Deserialize)]
pub enum ArtifactTrust {
    #[serde(rename = "untrusted")]
    Untrusted,
    #[serde(rename = "local_tool")]
    LocalTool,
}
#[derive(Deserialize)]
pub enum ArtifactValidation {
    #[serde(rename = "validated")]
    Validated,
    #[serde(rename = "claim_rejected")]
    ClaimRejected,
    #[serde(rename = "quota_exceeded")]
    QuotaExceeded,
}
#[derive(Deserialize)]
pub struct PlanStepComment {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#comment: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#step_id: String,
}
#[derive(Deserialize)]
pub struct PlanIdentity {
    #[serde(default, deserialize_with = "present")]
    pub r#plan_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub r#plan_revision_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub r#revision: Option<u64>,
}
#[derive(Deserialize)]
pub struct PlanAmbiguity {
    #[serde(default, deserialize_with = "present")]
    pub r#evidence_refs: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#kind: PlanAmbiguityKind,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#safe_summary: String,
}
#[derive(Deserialize)]
pub enum StepCompletionBasis {
    #[serde(rename = "model_conclusion")]
    ModelConclusion,
    #[serde(rename = "deterministic_rule")]
    DeterministicRule,
    #[serde(rename = "user_decision")]
    UserDecision,
    #[serde(rename = "runtime_failure")]
    RuntimeFailure,
}
#[derive(Deserialize)]
pub enum StepRecordStatus {
    #[serde(rename = "succeeded")]
    Succeeded,
    #[serde(rename = "partial")]
    Partial,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "skipped")]
    Skipped,
    #[serde(rename = "budget_exhausted")]
    BudgetExhausted,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "interrupted")]
    Interrupted,
    #[serde(rename = "indeterminate")]
    Indeterminate,
}
#[derive(Deserialize)]
pub struct PlanDecision {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#decision_id: String,
    #[serde(default, deserialize_with = "present")]
    pub r#finish_reason: Option<Option<PlanFinishReason>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#kind: PlanDecisionKind,
    #[serde(default, deserialize_with = "present")]
    pub r#remaining_work_requirements: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#safe_reason_codes: Option<Vec<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#safe_summary: String,
}
#[derive(Deserialize)]
pub enum PlanDecisionSource {
    #[serde(rename = "rule")]
    Rule,
    #[serde(rename = "model")]
    Model,
    #[serde(rename = "safe_fallback")]
    SafeFallback,
}
#[derive(Deserialize)]
pub struct RunEvidenceLedger {
    #[serde(default, deserialize_with = "present")]
    pub r#changes: Option<Vec<ToolMutation>>,
    #[serde(default, deserialize_with = "present")]
    pub r#checks: Option<Vec<VerificationReceipt>>,
    #[serde(default, deserialize_with = "present")]
    pub r#degradations: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#failures: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#permission_denials: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#skipped: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#unknown_effects: Option<u64>,
}
#[derive(Deserialize)]
pub enum PlanFinishReason {
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "partial")]
    Partial,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "budget_exhausted")]
    BudgetExhausted,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "interrupted")]
    Interrupted,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "indeterminate")]
    Indeterminate,
}
#[derive(Deserialize)]
pub enum FinalizationMode {
    #[serde(rename = "direct")]
    Direct,
    #[serde(rename = "model")]
    Model,
    #[serde(rename = "deterministic")]
    Deterministic,
    #[serde(rename = "deterministic_fallback")]
    DeterministicFallback,
}
#[derive(Deserialize)]
pub enum FinalOutcomeStatus {
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "partial")]
    Partial,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "interrupted")]
    Interrupted,
    #[serde(rename = "exhausted")]
    Exhausted,
    #[serde(rename = "indeterminate")]
    Indeterminate,
    #[serde(rename = "failed")]
    Failed,
}
#[derive(Deserialize)]
pub enum FinalizationPhase {
    #[serde(rename = "started")]
    Started,
    #[serde(rename = "completed")]
    Completed,
}
#[derive(Deserialize)]
pub enum PromptCompactionMode {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "deterministic")]
    Deterministic,
    #[serde(rename = "model_generated")]
    ModelGenerated,
    #[serde(rename = "automatic")]
    Automatic,
    #[serde(rename = "degraded")]
    Degraded,
    #[serde(rename = "disabled")]
    Disabled,
}
#[derive(Deserialize)]
pub enum DeliveryWorktreeStatus {
    #[serde(rename = "creating")]
    Creating,
    #[serde(rename = "cleaning")]
    Cleaning,
    #[serde(rename = "synchronizing")]
    Synchronizing,
    #[serde(rename = "active")]
    Active,
    #[serde(rename = "conflicted")]
    Conflicted,
    #[serde(rename = "awaiting_review")]
    AwaitingReview,
    #[serde(rename = "merge_approved")]
    MergeApproved,
    #[serde(rename = "merging")]
    Merging,
    #[serde(rename = "delivered")]
    Delivered,
    #[serde(rename = "needs_review")]
    NeedsReview,
    #[serde(rename = "discarded")]
    Discarded,
    #[serde(rename = "cleaned")]
    Cleaned,
}
#[derive(Deserialize)]
pub enum ProductWorkspaceKind {
    #[serde(rename = "folder")]
    Folder,
    #[serde(rename = "repo")]
    Repo,
}
#[derive(Deserialize)]
pub enum ProductSessionOutcome {
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "cancelled")]
    Cancelled,
}
#[derive(Deserialize)]
pub struct ProductRuntimeBinding {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#latest_job_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#latest_run_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#ordinal: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#runtime_session_id: String,
}
#[derive(Deserialize)]
pub enum ProductSessionStatus {
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "needs_attention")]
    NeedsAttention,
    #[serde(rename = "archived")]
    Archived,
}
#[derive(Deserialize)]
pub enum ProductTranscriptPartialReasonCode {
    #[serde(rename = "missing_run_mapping")]
    MissingRunMapping,
    #[serde(rename = "runtime_run_missing")]
    RuntimeRunMissing,
    #[serde(rename = "runtime_state_unavailable")]
    RuntimeStateUnavailable,
    #[serde(rename = "runtime_identity_mismatch")]
    RuntimeIdentityMismatch,
    #[serde(rename = "missing_event_range")]
    MissingEventRange,
    #[serde(rename = "corrupt_event")]
    CorruptEvent,
    #[serde(rename = "corrupt_artifact")]
    CorruptArtifact,
    #[serde(rename = "cleaned_history")]
    CleanedHistory,
    #[serde(rename = "response_limit_reached")]
    ResponseLimitReached,
    #[serde(rename = "unknown_event_type")]
    UnknownEventType,
}
#[derive(Deserialize)]
pub struct ProductSessionRunBinding {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#bound_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#ordinal: u64,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#product_session_id: ProductSessionId,
    #[serde(default, deserialize_with = "present")]
    pub r#resumed_from_run_id: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#runtime_job_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#runtime_run_id: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#runtime_session_id: String,
}
#[derive(Deserialize)]
pub struct ProductTranscriptFallback {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#source: ProductTranscriptFallbackSource,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#status: String,
    #[serde(default, deserialize_with = "present")]
    pub r#summary: Option<Option<String>>,
}
#[derive(Deserialize)]
pub enum ProductMessageDelivery {
    #[serde(rename = "successor")]
    Successor,
    #[serde(rename = "current_run")]
    CurrentRun,
}
#[derive(Deserialize)]
pub struct ProductMessageAttachmentRef {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#attachment_id: ProductAttachmentId,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#availability: ProductAttachmentAvailability,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#content_type: String,
    #[serde(default, deserialize_with = "present")]
    pub r#degradation: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#name: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#sha256: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#size: u64,
}
pub type ProductControlId = String;
#[derive(Deserialize)]
pub enum ProductMessageStatus {
    #[serde(rename = "queued")]
    Queued,
    #[serde(rename = "intervention_requested")]
    InterventionRequested,
    #[serde(rename = "applied_current_run")]
    AppliedCurrentRun,
    #[serde(rename = "claimed_successor")]
    ClaimedSuccessor,
    #[serde(rename = "needs_attention")]
    NeedsAttention,
    #[serde(rename = "revoked")]
    Revoked,
}
#[derive(Deserialize)]
pub enum AgentSource {
    #[serde(rename = "builtin")]
    Builtin,
    #[serde(rename = "workspace")]
    Workspace,
}
#[derive(Deserialize)]
pub enum CapabilityMutationClass {
    #[serde(rename = "read_only")]
    ReadOnly,
    #[serde(rename = "mutating")]
    Mutating,
}
#[derive(Deserialize)]
pub enum ExecutionBudgetDimension {
    #[serde(rename = "plan_steps")]
    PlanSteps,
    #[serde(rename = "step_attempts")]
    StepAttempts,
    #[serde(rename = "model_turns")]
    ModelTurns,
    #[serde(rename = "model_turns_per_step")]
    ModelTurnsPerStep,
    #[serde(rename = "tool_calls")]
    ToolCalls,
    #[serde(rename = "tool_calls_per_step")]
    ToolCallsPerStep,
    #[serde(rename = "plan_revisions")]
    PlanRevisions,
    #[serde(rename = "model_repairs")]
    ModelRepairs,
    #[serde(rename = "finalization_turns")]
    FinalizationTurns,
    #[serde(rename = "wall_time")]
    WallTime,
    #[serde(rename = "active_time")]
    ActiveTime,
    #[serde(rename = "total_tokens")]
    TotalTokens,
    #[serde(rename = "cost")]
    Cost,
}
pub type InternalCallId = String;
#[derive(Deserialize)]
pub struct WireCallReference {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#protocol: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#value: String,
}
#[derive(Deserialize)]
#[serde(tag = "type")]
pub enum ToolContentBlock {
    #[serde(rename = "text")]
    Text {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#text: String,
    },
    #[serde(rename = "image")]
    Image {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#artifact: ToolArtifactRef,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
    },
    #[serde(rename = "audio")]
    Audio {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#artifact: ToolArtifactRef,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
    },
    #[serde(rename = "resource_link")]
    ResourceLink {
        #[serde(default, deserialize_with = "present")]
        r#description: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
        #[serde(default, deserialize_with = "present")]
        r#name: Option<Option<String>>,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#uri: String,
    },
    #[serde(rename = "embedded_resource")]
    EmbeddedResource {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#artifact: ToolArtifactRef,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
        #[serde(default, deserialize_with = "present")]
        r#preview: Option<Option<String>>,
        #[serde(default, deserialize_with = "present")]
        r#uri: Option<Option<String>>,
    },
    #[serde(rename = "unknown")]
    Unknown {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#declared_type: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        r#meta: ContentBlockMeta,
        #[serde(default, deserialize_with = "present")]
        r#retained: Option<Option<String>>,
    },
}
#[derive(Deserialize)]
pub struct ToolDiagnostic {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#code: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#domain: ToolErrorDomain,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#message: String,
}
#[derive(Deserialize)]
pub struct ExternalEffect {
    #[serde(default, deserialize_with = "present")]
    pub r#indeterminate: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#kind: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#target: String,
}
#[derive(Deserialize)]
pub enum ToolResultOutcome {
    #[serde(rename = "success")]
    Success,
    #[serde(rename = "partial")]
    Partial,
    #[serde(rename = "error")]
    Error,
    #[serde(rename = "rejected")]
    Rejected,
    #[serde(rename = "cancelled")]
    Cancelled,
    #[serde(rename = "timed_out_known_not_sent")]
    TimedOutKnownNotSent,
    #[serde(rename = "indeterminate")]
    Indeterminate,
}
#[derive(Deserialize)]
pub struct ToolProtocolMetadata {
    #[serde(default, deserialize_with = "present")]
    pub r#attempt_count: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    pub r#capability_snapshot_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#connection_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#duration_ms: Option<Option<u64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#protocol: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#protocol_version: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#remote_tool_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#request_id_hash: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#server_config_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#server_identity_hash: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#session_hash: Option<Option<String>>,
}
#[derive(Deserialize)]
pub struct StructuredToolContent {
    #[serde(default, deserialize_with = "present")]
    pub r#schema_error: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub r#schema_valid: Option<Option<bool>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#value: serde_json::Value,
}
#[derive(Deserialize)]
pub enum ToolMutationOperation {
    #[serde(rename = "create")]
    Create,
    #[serde(rename = "update")]
    Update,
    #[serde(rename = "delete")]
    Delete,
    #[serde(rename = "unknown")]
    Unknown,
}
#[derive(Deserialize)]
pub enum PlanAmbiguityKind {
    #[serde(rename = "remaining_work_may_be_unnecessary")]
    RemainingWorkMayBeUnnecessary,
    #[serde(rename = "plan_assumption_may_be_invalid")]
    PlanAssumptionMayBeInvalid,
    #[serde(rename = "recoverable_alternative_may_exist")]
    RecoverableAlternativeMayExist,
    #[serde(rename = "goal_may_be_partially_satisfied")]
    GoalMayBePartiallySatisfied,
    #[serde(rename = "remaining_dependencies_may_need_reordering")]
    RemainingDependenciesMayNeedReordering,
}
#[derive(Deserialize)]
pub enum PlanDecisionKind {
    #[serde(rename = "continue")]
    Continue,
    #[serde(rename = "replace_remaining")]
    ReplaceRemaining,
    #[serde(rename = "finish")]
    Finish,
}
#[derive(Deserialize)]
pub struct VerificationReceipt {
    #[serde(default, deserialize_with = "present")]
    pub r#call_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    pub r#exit_code: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#status: Option<String>,
}
#[derive(Deserialize)]
pub enum ProductTranscriptFallbackSource {
    #[serde(rename = "report")]
    Report,
}
#[derive(Deserialize)]
pub enum ProductAttachmentAvailability {
    #[serde(rename = "available")]
    Available,
    #[serde(rename = "missing")]
    Missing,
    #[serde(rename = "corrupt")]
    Corrupt,
    #[serde(rename = "expired")]
    Expired,
}
#[derive(Deserialize)]
pub struct ContentBlockMeta {
    #[serde(default, deserialize_with = "present")]
    pub r#audience: Option<Option<Vec<String>>>,
    #[serde(default, deserialize_with = "present")]
    pub r#mime_type: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub r#ordinal: u64,
    #[serde(default, deserialize_with = "present")]
    pub r#priority: Option<Option<f64>>,
    #[serde(default, deserialize_with = "present")]
    pub r#truncated: Option<bool>,
    #[serde(default, deserialize_with = "present")]
    pub r#validation: Option<ArtifactValidation>,
}
#[derive(Deserialize)]
pub enum ToolErrorDomain {
    #[serde(rename = "transport")]
    Transport,
    #[serde(rename = "http")]
    Http,
    #[serde(rename = "json_rpc")]
    JsonRpc,
    #[serde(rename = "protocol")]
    Protocol,
    #[serde(rename = "remote_tool")]
    RemoteTool,
    #[serde(rename = "input_schema")]
    InputSchema,
    #[serde(rename = "output_schema")]
    OutputSchema,
    #[serde(rename = "artifact")]
    Artifact,
    #[serde(rename = "policy")]
    Policy,
    #[serde(rename = "internal")]
    Internal,
}
