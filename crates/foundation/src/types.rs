use std::future::Future;
use std::pin::Pin;

use async_trait::async_trait;
pub use rove_core::{
    Action, CallId, ToolCallAction, ToolCapability, ToolContext, ToolDescriptor, ToolError,
    ToolExecutionMetadata, ToolExecutionStatus, ToolMutation, ToolMutationOperation, ToolResult,
    ToolRiskLevel,
};
pub use rove_models::{Message, ModelToolSchema, Role, ToolCallRef, Usage};
use serde::{Deserialize, Serialize};

/// Identifiers and lifecycle vocabulary that cross the wire.
///
/// These are defined in `rove-protocol` — the workspace leaf crate, which
/// depends on nothing but serde and ulid — and re-exported here so that every
/// downstream `SessionId` imports resolve through `rove_foundation::types` unchanged.
pub use rove_protocol::{
    ApprovalDecision, ApprovalPolicy, JobId, RunId, RunMode, RunStatus, SessionId,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct PromptCompactionState {
    /// Size of the live suffix at the instant this prefix was summarized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_history_messages: Option<usize>,
    pub mode: PromptCompactionMode,
    pub auto_triggered: bool,
    pub degraded: bool,
    pub consecutive_failures: u32,
    pub circuit_open: bool,
    /// When the automatic path may next probe a tripped breaker, as an RFC 3339
    /// timestamp.
    ///
    /// The breaker is a session fact, so its cooldown has to be one too: the
    /// count is cleared only by a successful summary, and a count that survives
    /// a restart without a deadline would either retry a known-broken model on
    /// every turn or — once seeded — never compact again. `None` means no window
    /// is armed, which an older snapshot also decodes to: a missing deadline is
    /// read as expired, so the worst case of a legacy or corrupt value is one
    /// bounded probe, never a session that can no longer compact itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_attempt_after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_version: Option<String>,
    #[serde(default)]
    pub source_message_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl Default for PromptCompactionState {
    fn default() -> Self {
        Self {
            retained_history_messages: None,
            mode: PromptCompactionMode::Deterministic,
            auto_triggered: false,
            degraded: false,
            consecutive_failures: 0,
            circuit_open: false,
            next_attempt_after: None,
            model: None,
            prompt_version: None,
            source_message_count: 0,
            last_error: None,
        }
    }
}

impl PromptCompactionState {
    /// Copy the session-scoped breaker facts from `persisted` onto this state.
    ///
    /// The breaker is a session fact: the failure count is cleared only by a
    /// successful summary, and the cooldown it armed is what keeps that count
    /// from becoming a retry on every turn. A run that continues its session
    /// therefore has to carry all of it — the count, the reported breaker state,
    /// the deadline, and the two facts that explain them (`degraded` and
    /// `last_error`) — so a tripped breaker never ships without its cause.
    ///
    /// `mode`, `auto_triggered`, `model`, `prompt_version`, and
    /// `source_message_count` are deliberately *not* copied: they describe the
    /// compaction one run performed, and a run that compacted nothing must not
    /// claim another run's mode.
    pub fn inherit_session_breaker(&mut self, persisted: &PromptCompactionState) {
        self.consecutive_failures = persisted.consecutive_failures;
        self.circuit_open = persisted.circuit_open;
        self.next_attempt_after = persisted.next_attempt_after.clone();
        self.degraded = persisted.degraded;
        self.last_error = persisted.last_error.clone();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptCompactionMode {
    None,
    Deterministic,
    ModelGenerated,
    Automatic,
    Degraded,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct PlanStep {
    pub id: String,
    pub title: String,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct TaskPlan {
    pub goal: String,
    pub steps: Vec<PlanStep>,
    pub current_step: usize,
}

impl TaskPlan {
    pub fn current_step(&self) -> Option<&PlanStep> {
        self.steps.get(self.current_step)
    }

    pub fn mark_current_done(&mut self) {
        if let Some(step) = self.steps.get_mut(self.current_step) {
            step.done = true;
        }
        self.current_step = self
            .steps
            .iter()
            .position(|step| !step.done)
            .unwrap_or(self.steps.len());
    }

    pub fn is_complete(&self) -> bool {
        self.current_step >= self.steps.len() || self.steps.iter().all(|step| step.done)
    }
}

/// Why a run terminated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TerminationReason {
    /// LLM produced a final answer.
    Final,
    /// Hit the maximum step count.
    StepLimit,
    /// Hit the token budget.
    TokenLimit,
    /// Hit the time budget.
    TimeLimit,
    /// Unrecoverable error.
    Error,
    /// Cancelled by user or system.
    Cancelled,
}

/// Approval request sent from core to an interface before a destructive tool runs.
#[derive(Debug, Clone)]
pub struct ToolApprovalRequest {
    pub session_id: Option<SessionId>,
    pub rule_grant: Option<std::sync::Arc<dyn crate::approval_rules::ApprovalRuleGrant>>,
    pub call_id: CallId,
    pub name: String,
    pub args: serde_json::Value,
    pub reason: String,
}

pub struct ToolApprovalResolution {
    pub decision: ApprovalDecision,
    pub feedback: Option<String>,
}

impl From<ApprovalDecision> for ToolApprovalResolution {
    fn from(decision: ApprovalDecision) -> Self {
        Self {
            decision,
            feedback: None,
        }
    }
}

/// A registered approval request whose interface decision can be awaited
/// after Core publishes the canonical approval event.
pub struct PendingToolApproval {
    rule_id: Option<String>,
    response: Pin<Box<dyn Future<Output = ToolApprovalResolution> + Send + 'static>>,
}

impl PendingToolApproval {
    pub fn new<F>(response: F) -> Self
    where
        F: Future<Output = ApprovalDecision> + Send + 'static,
    {
        Self::with_feedback(async move { response.await.into() })
    }

    pub fn with_feedback(
        response: impl Future<Output = ToolApprovalResolution> + Send + 'static,
    ) -> Self {
        Self {
            rule_id: None,
            response: Box::pin(response),
        }
    }

    pub fn approved_by_rule(rule_id: String) -> Self {
        Self {
            rule_id: Some(rule_id),
            response: Box::pin(async { ApprovalDecision::Approve.into() }),
        }
    }

    pub fn rule_id(&self) -> Option<&str> {
        self.rule_id.as_deref()
    }

    pub async fn resolve(self) -> ApprovalDecision {
        self.response.await.decision
    }

    pub async fn resolution(self) -> ToolApprovalResolution {
        self.response.await
    }
}

impl std::fmt::Debug for PendingToolApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingToolApproval")
            .finish_non_exhaustive()
    }
}

/// Interface-provided approval channel.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait ToolApprovalProvider: Send + Sync {
    /// Legacy one-phase approval API for direct callers.
    async fn decide(&self, request: ToolApprovalRequest) -> ApprovalDecision {
        match self.begin_approval(request).await {
            Ok(pending) => pending.resolve().await,
            Err(_) => ApprovalDecision::Reject,
        }
    }

    /// Registers an approval request without waiting for its decision.
    ///
    /// Existing providers that only implement [`Self::decide`] remain
    /// source-compatible, but must migrate to this method before they can be
    /// used by the Engine's canonical approval lifecycle. The default rejects
    /// requests fail-closed.
    async fn begin_approval(
        &self,
        _request: ToolApprovalRequest,
    ) -> Result<PendingToolApproval, ToolError> {
        Err(ToolError::ExecutionFailed {
            reason:
                "approval provider must implement begin_approval for registered approval events"
                    .to_string(),
        })
    }
}

/// Explicit action accepted by a plan-approval gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanApprovalAction {
    Approve,
    Revise,
    EndDiscussion,
    Reject,
}

impl PlanApprovalAction {
    pub fn legacy_actions() -> Vec<Self> {
        vec![Self::Approve, Self::Reject]
    }

    pub fn shared_plan_actions() -> Vec<Self> {
        vec![Self::Approve, Self::Revise, Self::EndDiscussion]
    }
}

/// Plan-approval request sent from the engine to an interface after the
/// planner drafts a plan and before the first step runs.
///
/// The interface answers with the approval mode the user picked, which is
/// also the approval policy the engine should apply to the plan's steps —
/// the approve-mode split is what distinguishes a plan gate from a tool
/// gate: approving a plan is simultaneously a decision about how the rest of
/// the run may mutate the workspace.
#[derive(Debug, Clone)]
pub struct PlanApprovalRequest {
    /// Identifies this pending plan decision on the interface's side (the
    /// pending-approval id). Not the plan's ULID — a fresh CallId is minted so
    /// the plan gate can share the existing pending-approval channel.
    pub approval_id: CallId,
    pub plan: TaskPlan,
    /// Approval modes the interface may offer, in display order. Always
    /// non-empty; the engine derives it from the run's active policy.
    pub offered_modes: Vec<ApprovalPolicy>,
    /// Explicit actions accepted at this plan gate.
    pub actions: Vec<PlanApprovalAction>,
}

/// A per-step note the interface attached to a plan-gate answer.
///
/// `step_id` matches the drafted plan's `PlanStep.id` — the durable handle the
/// interface rendered, not a positional index — and `comment` is the reviewer's
/// free-text remark on that step. Carried verbatim on the resolved decision so
/// the trace and report record exactly what was sent back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PlanStepComment {
    pub step_id: String,
    pub comment: String,
}

/// Reviewer feedback carried on a rejected plan gate.
///
/// `feedback` is free text on the plan as a whole; `step_comments` are the
/// per-step notes the interface collected. Both optional because a bare reject
/// (no review) is still a valid answer — the fields exist so a rejection that
/// *did* carry review can land on the `PlanApprovalResolved` event instead of
/// being dropped at the gate.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PlanApprovalFeedback {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_comments: Vec<PlanStepComment>,
}

/// The interface's answer to a [`PlanApprovalRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanApprovalDecision {
    /// Approve the plan under the chosen policy, optionally carrying reviewer feedback.
    Approve(ApprovalPolicy, Option<PlanApprovalFeedback>),
    /// Keep Plan Mode active and ask the model to revise the plan with feedback.
    Revise(Option<PlanApprovalFeedback>),
    /// Exit Plan Mode, preserve the draft, and end the run cleanly.
    EndDiscussion(Option<PlanApprovalFeedback>),
    /// Legacy plan-loop rejection: terminate without executing any plan step.
    Reject(Option<PlanApprovalFeedback>),
}

impl PlanApprovalDecision {
    pub fn action(&self) -> PlanApprovalAction {
        match self {
            Self::Approve(_, _) => PlanApprovalAction::Approve,
            Self::Revise(_) => PlanApprovalAction::Revise,
            Self::EndDiscussion(_) => PlanApprovalAction::EndDiscussion,
            Self::Reject(_) => PlanApprovalAction::Reject,
        }
    }

    pub fn approved_policy(&self) -> Option<ApprovalPolicy> {
        match self {
            Self::Approve(policy, _) => Some(*policy),
            Self::Revise(_) | Self::EndDiscussion(_) | Self::Reject(_) => None,
        }
    }

    pub fn feedback(&self) -> Option<&PlanApprovalFeedback> {
        match self {
            Self::Approve(_, feedback)
            | Self::Revise(feedback)
            | Self::EndDiscussion(feedback)
            | Self::Reject(feedback) => feedback.as_ref(),
        }
    }

    pub fn into_feedback(self) -> Option<PlanApprovalFeedback> {
        match self {
            Self::Approve(_, feedback)
            | Self::Revise(feedback)
            | Self::EndDiscussion(feedback)
            | Self::Reject(feedback) => feedback,
        }
    }
}

/// A registered plan-approval request whose interface decision is awaited.
pub struct PendingPlanApproval {
    response: Pin<Box<dyn Future<Output = PlanApprovalDecision> + Send + 'static>>,
}

impl PendingPlanApproval {
    pub fn new<F>(response: F) -> Self
    where
        F: Future<Output = PlanApprovalDecision> + Send + 'static,
    {
        Self {
            response: Box::pin(response),
        }
    }

    pub async fn resolve(self) -> PlanApprovalDecision {
        self.response.await
    }
}

impl std::fmt::Debug for PendingPlanApproval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingPlanApproval")
            .finish_non_exhaustive()
    }
}

/// Interface-provided channel for approving a drafted plan before execution.
///
/// Engines without a provider keep the historical behavior: a drafted plan
/// runs immediately under the run's configured policy. A provider that fails
/// closed (default `begin_plan_approval`) rejects the plan rather than
/// silently bypassing the gate.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait PlanApprovalProvider: Send + Sync {
    /// Registers a pending plan approval and returns a future that resolves
    /// to the interface's decision. The default fails closed so a surface
    /// that cannot answer never lets a plan execute unreviewed.
    async fn begin_plan_approval(
        &self,
        _request: PlanApprovalRequest,
    ) -> Result<PendingPlanApproval, ToolError> {
        Err(ToolError::ExecutionFailed {
            reason: "plan approval provider must implement begin_plan_approval".to_string(),
        })
    }
}

/// One selectable answer offered alongside a user-input prompt.
///
/// Carried from the `request_input` tool args through the pending-input
/// contract so an interface can render a choice list instead of a bare text
/// field. `id` is the stable machine handle; `label` is what the interface
/// shows (and what a pick sends back as the answer string); `description`
/// adds optional per-option detail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct UserInputOption {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// User input request sent from a tool to an interface.
#[derive(Debug, Clone)]
pub struct UserInputRequest {
    pub prompt: String,
    /// Optional single-choice options. When absent the interface renders the
    /// historical free-text field; when present the answer is still the
    /// submitted string — an option pick fills it with the option's label.
    pub options: Option<Vec<UserInputOption>>,
}

/// A registered input request whose interface response can be awaited later.
pub struct PendingUserInput {
    response: Pin<Box<dyn Future<Output = Result<String, ToolError>> + Send + 'static>>,
}

impl PendingUserInput {
    pub fn new<F>(response: F) -> Self
    where
        F: Future<Output = Result<String, ToolError>> + Send + 'static,
    {
        Self {
            response: Box::pin(response),
        }
    }

    pub async fn resolve(self) -> Result<String, ToolError> {
        self.response.await
    }
}

impl std::fmt::Debug for PendingUserInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingUserInput").finish_non_exhaustive()
    }
}

/// Interface-provided channel for tools that need mid-task user input.
#[allow(clippy::double_must_use)]
#[async_trait]
pub trait UserInputProvider: Send + Sync {
    /// Legacy one-phase input API.
    ///
    /// New providers should implement [`Self::begin_input`] so Core can
    /// publish the canonical waiting event only after the request is
    /// answerable. This default keeps direct callers working with two-phase
    /// providers.
    async fn request_input(&self, request: UserInputRequest) -> Result<String, ToolError> {
        crate::user_input::request_input_with_options(self, request.prompt, request.options).await
    }

    /// Registers an answerable request without waiting for the answer itself.
    ///
    /// Legacy providers that only implement [`Self::request_input`] remain
    /// source-compatible, but must migrate to this method before they can be
    /// used by the Engine's canonical `InputNeeded` lifecycle.
    async fn begin_input(
        &self,
        _input_id: CallId,
        _request: UserInputRequest,
    ) -> Result<PendingUserInput, ToolError> {
        Err(ToolError::ExecutionFailed {
            reason: "input provider must implement begin_input for registered input events"
                .to_string(),
        })
    }
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_approval_actions_and_decision_helpers_cover_all_variants() {
        assert_eq!(
            PlanApprovalAction::legacy_actions(),
            vec![PlanApprovalAction::Approve, PlanApprovalAction::Reject]
        );
        assert_eq!(
            PlanApprovalAction::shared_plan_actions(),
            vec![
                PlanApprovalAction::Approve,
                PlanApprovalAction::Revise,
                PlanApprovalAction::EndDiscussion,
            ]
        );

        let fb = PlanApprovalFeedback {
            feedback: Some("tighten step 2".to_string()),
            step_comments: vec![PlanStepComment {
                step_id: "s2".to_string(),
                comment: "missing test".to_string(),
            }],
        };

        let approve = PlanApprovalDecision::Approve(ApprovalPolicy::Auto, Some(fb.clone()));
        assert_eq!(approve.action(), PlanApprovalAction::Approve);
        assert_eq!(approve.approved_policy(), Some(ApprovalPolicy::Auto));
        assert_eq!(approve.feedback(), Some(&fb));
        assert_eq!(approve.into_feedback(), Some(fb.clone()));

        let revise = PlanApprovalDecision::Revise(Some(fb.clone()));
        assert_eq!(revise.action(), PlanApprovalAction::Revise);
        assert_eq!(revise.approved_policy(), None);
        assert_eq!(revise.feedback(), Some(&fb));

        let end = PlanApprovalDecision::EndDiscussion(None);
        assert_eq!(end.action(), PlanApprovalAction::EndDiscussion);
        assert_eq!(end.approved_policy(), None);
        assert_eq!(end.feedback(), None);
        assert_eq!(end.into_feedback(), None);

        let reject = PlanApprovalDecision::Reject(Some(fb.clone()));
        assert_eq!(reject.action(), PlanApprovalAction::Reject);
        assert_eq!(reject.approved_policy(), None);
        assert_eq!(reject.into_feedback(), Some(fb));
    }
}
