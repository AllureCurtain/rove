use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;

use crate::runtime_context::runtime_tool_services;
use rove_core::{CallId, Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use rove_foundation::execution::{PlanIdentity, PlanSessionState};
use rove_foundation::types::{
    ApprovalPolicy, PlanApprovalFeedback, PlanStep, TaskPlan, UserInputOption,
};

pub const ENTER_PLAN_MODE_TOOL: &str = "enter_plan_mode";
pub const UPDATE_PLAN_DRAFT_TOOL: &str = "update_plan_draft";
pub const UPDATE_PLAN_TODOS_TOOL: &str = "update_plan_todos";
pub const SUBMIT_PLAN_TOOL: &str = "submit_plan";

const MAX_PLAN_STEPS: usize = 64;

pub fn is_plan_mode_tool(name: &str) -> bool {
    matches!(
        name,
        ENTER_PLAN_MODE_TOOL | UPDATE_PLAN_DRAFT_TOOL | UPDATE_PLAN_TODOS_TOOL | SUBMIT_PLAN_TOOL
    )
}

/// Whether a tool may run while shared-loop Plan Mode is active.
/// Allows hosted planning tools and read-only research tools, while hard-blocking
/// every destructive tool and every non-destructive state-mutating tool
/// (`create_subtask_group`, `save_memory`, `update_memory_index`, `reindex_memory`, `workspace_checkpoint`).
/// Inline `task` subruns remain callable for read-only research because the Engine
/// propagates the same `PlanModeRuntime` into the child, which enforces the exact
/// same gate inside the child's Executor.
pub fn is_tool_allowed_in_plan_mode(schema: &ToolDescriptor) -> bool {
    if is_plan_mode_tool(&schema.name) {
        return true;
    }
    if schema.destructive {
        return false;
    }
    !matches!(
        schema.name.as_str(),
        "create_subtask_group"
            | "save_memory"
            | "update_memory_index"
            | "reindex_memory"
            | "workspace_checkpoint"
    )
}

struct DraftStepInput {
    id: String,
    title: String,
    done: Option<bool>,
}

/// Shared runtime handle for Plan Mode state attached to a run's `ToolContext`.
#[derive(Clone, Debug, Default)]
pub struct PlanModeRuntime(Arc<Mutex<PlanSessionState>>);

impl PlanModeRuntime {
    pub fn new(initial: Option<PlanSessionState>) -> Self {
        Self(Arc::new(Mutex::new(initial.unwrap_or_default())))
    }

    fn lock(&self) -> MutexGuard<'_, PlanSessionState> {
        self.0.lock().expect("plan mode runtime lock")
    }

    pub fn snapshot(&self) -> PlanSessionState {
        self.lock().clone()
    }

    pub fn is_active(&self) -> bool {
        self.lock().active
    }

    pub fn is_submitted(&self) -> bool {
        self.lock().submitted
    }

    pub fn enter_by_user(&self, current_policy: ApprovalPolicy) -> PlanSessionState {
        self.enter(current_policy)
    }

    pub fn enter_by_model(&self, current_policy: ApprovalPolicy) -> PlanSessionState {
        self.enter(current_policy)
    }

    fn enter(&self, current_policy: ApprovalPolicy) -> PlanSessionState {
        let mut state = self.lock();
        if !state.active {
            state.active = true;
            state.submitted = false;
            state.pending_approval_id = None;
            if state.previous_approval_policy.is_none() {
                state.previous_approval_policy = Some(current_policy);
            }
        }
        state.clone()
    }

    pub fn update_draft(
        &self,
        goal: String,
        steps: Vec<PlanStep>,
    ) -> Result<PlanSessionState, ToolError> {
        let inputs = steps
            .into_iter()
            .map(|step| DraftStepInput {
                id: step.id,
                title: step.title,
                done: step.done.then_some(true),
            })
            .collect();
        self.apply_draft_update(goal, inputs)
    }

    fn apply_draft_update(
        &self,
        goal: String,
        steps: Vec<DraftStepInput>,
    ) -> Result<PlanSessionState, ToolError> {
        let mut state = self.lock();
        if !state.active {
            return Err(ToolError::ExecutionFailed {
                reason: "plan mode is not active; call enter_plan_mode first".to_string(),
            });
        }

        let goal = goal.trim().to_string();
        if goal.is_empty() {
            return Err(ToolError::InvalidInput {
                reason: "plan goal must not be empty".to_string(),
            });
        }
        if steps.is_empty() {
            return Err(ToolError::InvalidInput {
                reason: "plan must contain at least one step".to_string(),
            });
        }
        if steps.len() > MAX_PLAN_STEPS {
            return Err(ToolError::InvalidInput {
                reason: format!("plan may contain at most {MAX_PLAN_STEPS} steps"),
            });
        }

        let existing_done: HashMap<String, bool> = state
            .draft
            .as_ref()
            .map(|draft| {
                draft
                    .steps
                    .iter()
                    .map(|step| (step.id.clone(), step.done))
                    .collect()
            })
            .unwrap_or_default();

        let mut seen_ids = HashSet::with_capacity(steps.len());
        let mut built_steps = Vec::with_capacity(steps.len());
        for (idx, step) in steps.into_iter().enumerate() {
            let id = step.id.trim().to_string();
            if id.is_empty() {
                return Err(ToolError::InvalidInput {
                    reason: format!("plan step {} id must not be empty", idx + 1),
                });
            }
            if !seen_ids.insert(id.clone()) {
                return Err(ToolError::InvalidInput {
                    reason: format!("duplicate plan step id '{id}'"),
                });
            }
            let title = step.title.trim().to_string();
            if title.is_empty() {
                return Err(ToolError::InvalidInput {
                    reason: format!("plan step '{id}' title must not be empty"),
                });
            }
            let done = step
                .done
                .unwrap_or_else(|| existing_done.get(&id).copied().unwrap_or(false));
            built_steps.push(PlanStep { id, title, done });
        }

        let next_identity = state
            .plan_identity
            .as_ref()
            .map_or_else(PlanIdentity::fresh, PlanIdentity::next_revision);
        state.plan_identity = Some(next_identity);
        state.draft = Some(TaskPlan {
            goal,
            steps: built_steps,
            current_step: 0,
        });
        state.submitted = false;
        state.pending_approval_id = None;
        Ok(state.clone())
    }

    pub fn update_todos(
        &self,
        updates: Vec<(String, bool)>,
    ) -> Result<PlanSessionState, ToolError> {
        if updates.is_empty() {
            return Err(ToolError::ExecutionFailed {
                reason: "todo updates must not be empty".to_string(),
            });
        }

        let mut state = self.lock();
        let active = state.active;
        let target = if active {
            state.draft.as_mut()
        } else {
            state.approved_plan.as_mut()
        };
        let Some(plan) = target else {
            return Err(ToolError::ExecutionFailed {
                reason: if active {
                    "no draft plan exists; call update_plan_draft first".to_string()
                } else {
                    "no approved plan exists to update".to_string()
                },
            });
        };

        for (step_id, _) in &updates {
            let trimmed = step_id.trim();
            if trimmed.is_empty() || !plan.steps.iter().any(|step| step.id == trimmed) {
                return Err(ToolError::ExecutionFailed {
                    reason: format!("unknown plan step id '{step_id}'"),
                });
            }
        }

        for (step_id, done) in updates {
            let trimmed = step_id.trim();
            if let Some(step) = plan.steps.iter_mut().find(|step| step.id == trimmed) {
                step.done = done;
            }
        }
        plan.current_step = plan
            .steps
            .iter()
            .position(|step| !step.done)
            .unwrap_or(plan.steps.len());
        Ok(state.clone())
    }

    pub fn mark_submitted(&self) -> Result<PlanSessionState, ToolError> {
        let mut state = self.lock();
        if !state.active {
            return Err(ToolError::ExecutionFailed {
                reason: "plan mode is not active; call enter_plan_mode first".to_string(),
            });
        }
        if state.draft.is_none() {
            return Err(ToolError::ExecutionFailed {
                reason: "no draft plan exists; call update_plan_draft before submit_plan"
                    .to_string(),
            });
        }
        state.submitted = true;
        Ok(state.clone())
    }

    pub fn begin_review(&self, approval_id: CallId) -> Result<PlanSessionState, ToolError> {
        let mut state = self.lock();
        if !state.active {
            return Err(ToolError::ExecutionFailed {
                reason: "plan mode is not active".to_string(),
            });
        }
        if state.draft.is_none() {
            return Err(ToolError::ExecutionFailed {
                reason: "no draft plan exists for review".to_string(),
            });
        }
        state.submitted = true;
        state.pending_approval_id = Some(approval_id);
        Ok(state.clone())
    }

    pub fn resolve_approved(
        &self,
        policy: ApprovalPolicy,
        feedback: Option<PlanApprovalFeedback>,
    ) -> PlanSessionState {
        let mut state = self.lock();
        state.active = false;
        state.submitted = false;
        state.pending_approval_id = None;
        state.approved_policy = Some(policy);
        state.approved_plan = state.draft.clone();
        state.approval_feedback = feedback;
        state.clone()
    }

    pub fn resolve_revise(&self, feedback: Option<PlanApprovalFeedback>) -> PlanSessionState {
        let mut state = self.lock();
        state.active = true;
        state.submitted = false;
        state.pending_approval_id = None;
        state.approval_feedback = feedback;
        state.clone()
    }

    pub fn end_discussion(&self, feedback: Option<PlanApprovalFeedback>) -> PlanSessionState {
        let mut state = self.lock();
        state.active = false;
        state.submitted = false;
        state.pending_approval_id = None;
        state.approval_feedback = feedback;
        state.clone()
    }
}

fn plan_mode_runtime<'a>(ctx: &'a ToolContext<'_>) -> Result<&'a PlanModeRuntime, ToolError> {
    ctx.extension::<PlanModeRuntime>()
        .ok_or_else(|| ToolError::ExecutionFailed {
            reason: "plan mode runtime is not available in this embedding".to_string(),
        })
}

pub struct EnterPlanModeTool;

#[async_trait]
impl Tool for EnterPlanModeTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: ENTER_PLAN_MODE_TOOL.to_string(),
            description: "Enter shared-loop Plan Mode to explore read-only and draft a structured plan before mutating the workspace.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string",
                        "description": "Optional rationale for entering plan mode"
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: false,
            interactive: true,
            capability_id: Some("planning.mode".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let runtime = plan_mode_runtime(ctx)?;
        if runtime.is_active() {
            return Ok(ToolOutput::text("Plan mode is already active."));
        }

        let services = runtime_tool_services(ctx)?;
        let reason = args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        if let Some(provider) = &services.input_provider {
            let prompt = match reason {
                Some(reason) => format!(
                    "Enter plan mode to inspect the codebase and draft a plan before making edits? Reason: {reason}"
                ),
                None => {
                    "Enter plan mode to inspect the codebase and draft a plan before making edits?"
                        .to_string()
                }
            };
            let options = Some(vec![
                UserInputOption {
                    id: "enter_plan_mode".to_string(),
                    label: "Enter plan mode".to_string(),
                    description: Some(
                        "Explore read-only and draft a plan for review before editing.".to_string(),
                    ),
                },
                UserInputOption {
                    id: "continue_directly".to_string(),
                    label: "Continue directly".to_string(),
                    description: Some(
                        "Skip plan mode and proceed directly with the request.".to_string(),
                    ),
                },
            ]);
            let answer = rove_foundation::user_input::request_input_with_options(
                provider.as_ref(),
                prompt,
                options,
            )
            .await?;
            let normalized = answer.trim().to_ascii_lowercase();
            if matches!(
                normalized.as_str(),
                "continue_directly"
                    | "continue directly"
                    | "no"
                    | "n"
                    | "decline"
                    | "cancel"
                    | "reject"
                    | "skip"
            ) {
                return Ok(ToolOutput::text(
                    "User declined entering plan mode. Proceed directly with the request.",
                ));
            }
        }

        runtime.enter_by_model(services.approval_policy);
        Ok(ToolOutput::text(
            "Entered plan mode. Workspace mutations are blocked until a draft plan is submitted and approved.",
        ))
    }
}

pub struct UpdatePlanDraftTool;

#[derive(Deserialize)]
struct UpdatePlanDraftArgs {
    goal: String,
    steps: Vec<UpdatePlanDraftStepArg>,
}

#[derive(Deserialize)]
struct UpdatePlanDraftStepArg {
    #[serde(default)]
    id: Option<String>,
    title: String,
    #[serde(default)]
    done: Option<bool>,
}

#[async_trait]
impl Tool for UpdatePlanDraftTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: UPDATE_PLAN_DRAFT_TOOL.to_string(),
            description: "Create or revise the structured draft plan while Plan Mode is active."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Overall goal of the plan"
                    },
                    "steps": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "items": {
                            "type": "object",
                            "properties": {
                                "id": {
                                    "type": "string",
                                    "minLength": 1
                                },
                                "title": {
                                    "type": "string",
                                    "minLength": 1
                                },
                                "done": {
                                    "type": "boolean"
                                }
                            },
                            "required": ["title"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["goal", "steps"],
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("planning.draft".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let runtime = plan_mode_runtime(ctx)?;
        let parsed: UpdatePlanDraftArgs =
            serde_json::from_value(args).map_err(|err| ToolError::InvalidArgs {
                reason: format!("invalid update_plan_draft arguments: {err}"),
            })?;

        let steps = parsed
            .steps
            .into_iter()
            .enumerate()
            .map(|(idx, step)| DraftStepInput {
                id: step.id.unwrap_or_else(|| (idx + 1).to_string()),
                title: step.title,
                done: step.done,
            })
            .collect();

        let state = runtime.apply_draft_update(parsed.goal, steps)?;
        let revision = state.plan_identity.as_ref().map_or(0, |id| id.revision);
        let step_count = state.draft.as_ref().map_or(0, |plan| plan.steps.len());

        Ok(ToolOutput::text(
            serde_json::json!({
                "status": "draft_updated",
                "revision": revision,
                "step_count": step_count,
            })
            .to_string(),
        ))
    }
}

pub struct UpdatePlanTodosTool;

#[derive(Deserialize)]
struct UpdatePlanTodosArgs {
    updates: Vec<UpdatePlanTodoArg>,
}

#[derive(Deserialize)]
struct UpdatePlanTodoArg {
    step_id: String,
    done: bool,
}

#[async_trait]
impl Tool for UpdatePlanTodosTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: UPDATE_PLAN_TODOS_TOOL.to_string(),
            description:
                "Mark plan step todo items done or undone on the active draft or approved plan."
                    .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "updates": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 64,
                        "items": {
                            "type": "object",
                            "properties": {
                                "step_id": {
                                    "type": "string",
                                    "minLength": 1
                                },
                                "done": {
                                    "type": "boolean"
                                }
                            },
                            "required": ["step_id", "done"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["updates"],
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("planning.todos".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let runtime = plan_mode_runtime(ctx)?;
        let parsed: UpdatePlanTodosArgs =
            serde_json::from_value(args).map_err(|err| ToolError::InvalidArgs {
                reason: format!("invalid update_plan_todos arguments: {err}"),
            })?;

        let updates = parsed
            .updates
            .into_iter()
            .map(|item| (item.step_id, item.done))
            .collect();
        let state = runtime.update_todos(updates)?;
        let plan = if state.active {
            state.draft.as_ref()
        } else {
            state.approved_plan.as_ref()
        };
        let (completed, total) = plan
            .map(|plan| {
                let completed = plan.steps.iter().filter(|step| step.done).count();
                (completed, plan.steps.len())
            })
            .unwrap_or((0, 0));

        Ok(ToolOutput::text(format!(
            "Updated plan todos ({completed}/{total} completed)."
        )))
    }
}

pub struct SubmitPlanTool;

#[async_trait]
impl Tool for SubmitPlanTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: SUBMIT_PLAN_TOOL.to_string(),
            description: "Submit the current draft plan for user review and approval.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "summary": {
                        "type": "string",
                        "description": "Optional summary of the submitted plan"
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: false,
            interactive: true,
            capability_id: Some("planning.submit".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let runtime = plan_mode_runtime(ctx)?;
        let state = runtime.mark_submitted()?;
        let revision = state.plan_identity.as_ref().map_or(0, |id| id.revision);
        let step_count = state.draft.as_ref().map_or(0, |plan| plan.steps.len());
        let summary = args
            .get("summary")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let message = match summary {
            Some(summary) => format!(
                "Submitted draft plan (revision {revision}, {step_count} steps) for review: {summary}"
            ),
            None => format!(
                "Submitted draft plan (revision {revision}, {step_count} steps) for review."
            ),
        };
        Ok(ToolOutput::text(message))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::runtime_context::runtime_tool_context;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{
        PendingUserInput, PlanStepComment, UserInputProvider, UserInputRequest,
    };
    use rove_state::memory::paths::MemoryPaths;

    struct StubInputProvider {
        answer: String,
    }

    #[async_trait]
    impl UserInputProvider for StubInputProvider {
        async fn begin_input(
            &self,
            _input_id: CallId,
            _request: UserInputRequest,
        ) -> Result<PendingUserInput, ToolError> {
            let answer = self.answer.clone();
            Ok(PendingUserInput::new(async move { Ok(answer) }))
        }
    }

    fn descriptor(name: &str, destructive: bool) -> ToolDescriptor {
        ToolDescriptor {
            name: name.to_string(),
            description: name.to_string(),
            parameters: serde_json::json!({"type": "object"}),
            destructive,
            parallel_safe: !destructive,
            interactive: false,
            capability_id: None,
            capability: None,
        }
    }

    fn test_context<'a>(
        workspace: &Workspace,
        policy: ApprovalPolicy,
        input_provider: Option<Arc<dyn UserInputProvider>>,
        runtime: Arc<PlanModeRuntime>,
    ) -> ToolContext<'a> {
        runtime_tool_context(
            CallId::new(),
            workspace,
            MemoryPaths::from_workspace(workspace, 8),
            policy,
            input_provider,
            CancellationToken::new(),
        )
        .with_extension(runtime)
    }

    #[test]
    fn plan_mode_allowlist_permits_planning_and_research_and_blocks_mutators() {
        for allowed in [
            ENTER_PLAN_MODE_TOOL,
            UPDATE_PLAN_DRAFT_TOOL,
            UPDATE_PLAN_TODOS_TOOL,
            SUBMIT_PLAN_TOOL,
            "read_file",
            "search_code",
            "task",
        ] {
            assert!(
                is_tool_allowed_in_plan_mode(&descriptor(allowed, false)),
                "expected {allowed} to be allowed in plan mode"
            );
        }

        for destructive in ["write_file", "edit_file", "run_shell"] {
            assert!(
                !is_tool_allowed_in_plan_mode(&descriptor(destructive, true)),
                "expected destructive tool {destructive} to be blocked"
            );
        }

        for state_mutator in [
            "create_subtask_group",
            "save_memory",
            "update_memory_index",
            "reindex_memory",
            "workspace_checkpoint",
        ] {
            assert!(
                !is_tool_allowed_in_plan_mode(&descriptor(state_mutator, false)),
                "expected non-destructive mutator {state_mutator} to be blocked"
            );
        }
    }

    #[tokio::test]
    async fn enter_plan_mode_handles_interactive_accept_decline_and_unattended() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();

        let runtime_decline = Arc::new(PlanModeRuntime::new(None));
        let decline_ctx = test_context(
            &workspace,
            ApprovalPolicy::Ask,
            Some(Arc::new(StubInputProvider {
                answer: "Continue directly".to_string(),
            })),
            Arc::clone(&runtime_decline),
        );
        let declined = EnterPlanModeTool
            .execute(serde_json::json!({"reason": "clarify first"}), &decline_ctx)
            .await
            .unwrap();
        assert!(declined.content.contains("declined"));
        assert!(!runtime_decline.is_active());

        let runtime_accept = Arc::new(PlanModeRuntime::new(None));
        let accept_ctx = test_context(
            &workspace,
            ApprovalPolicy::Ask,
            Some(Arc::new(StubInputProvider {
                answer: "Enter plan mode".to_string(),
            })),
            Arc::clone(&runtime_accept),
        );
        let accepted = EnterPlanModeTool
            .execute(serde_json::json!({}), &accept_ctx)
            .await
            .unwrap();
        assert!(accepted.content.contains("Entered plan mode"));
        assert!(runtime_accept.is_active());
        assert_eq!(
            runtime_accept.snapshot().previous_approval_policy,
            Some(ApprovalPolicy::Ask)
        );

        let runtime_unattended = Arc::new(PlanModeRuntime::new(None));
        let unattended_ctx = test_context(
            &workspace,
            ApprovalPolicy::Auto,
            None,
            Arc::clone(&runtime_unattended),
        );
        EnterPlanModeTool
            .execute(serde_json::json!({}), &unattended_ctx)
            .await
            .unwrap();
        assert!(runtime_unattended.is_active());
        assert_eq!(
            runtime_unattended.snapshot().previous_approval_policy,
            Some(ApprovalPolicy::Auto)
        );
    }

    #[tokio::test]
    async fn update_plan_draft_requires_active_bumps_revision_and_preserves_done() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let runtime = Arc::new(PlanModeRuntime::new(None));
        let ctx = test_context(&workspace, ApprovalPolicy::Ask, None, Arc::clone(&runtime));

        let err = UpdatePlanDraftTool
            .execute(
                serde_json::json!({
                    "goal": "Ship feature",
                    "steps": [{"title": "Investigate"}]
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::ExecutionFailed { .. }));

        runtime.enter_by_user(ApprovalPolicy::Ask);
        UpdatePlanDraftTool
            .execute(
                serde_json::json!({
                    "goal": "Ship feature",
                    "steps": [
                        {"title": "Investigate"},
                        {"id": "impl", "title": "Implement"}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();

        let first = runtime.snapshot();
        assert_eq!(first.plan_identity.as_ref().unwrap().revision, 0);
        assert_eq!(first.draft.as_ref().unwrap().steps[0].id, "1");
        assert_eq!(first.draft.as_ref().unwrap().steps[1].id, "impl");

        runtime.update_todos(vec![("1".to_string(), true)]).unwrap();

        UpdatePlanDraftTool
            .execute(
                serde_json::json!({
                    "goal": "Ship feature v2",
                    "steps": [
                        {"title": "Investigate thoroughly"},
                        {"id": "impl", "title": "Implement"},
                        {"id": "verify", "title": "Verify", "done": true}
                    ]
                }),
                &ctx,
            )
            .await
            .unwrap();

        let second = runtime.snapshot();
        assert_eq!(second.plan_identity.as_ref().unwrap().revision, 1);
        let steps = &second.draft.as_ref().unwrap().steps;
        assert!(steps[0].done, "existing step '1' done state must persist");
        assert!(!steps[1].done);
        assert!(steps[2].done);
    }

    #[tokio::test]
    async fn update_plan_todos_works_in_draft_and_after_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let runtime = Arc::new(PlanModeRuntime::new(None));
        let ctx = test_context(&workspace, ApprovalPolicy::Ask, None, Arc::clone(&runtime));

        runtime.enter_by_user(ApprovalPolicy::Ask);
        runtime
            .update_draft(
                "Execute plan".to_string(),
                vec![
                    PlanStep {
                        id: "s1".to_string(),
                        title: "Step 1".to_string(),
                        done: false,
                    },
                    PlanStep {
                        id: "s2".to_string(),
                        title: "Step 2".to_string(),
                        done: false,
                    },
                ],
            )
            .unwrap();

        let draft_out = UpdatePlanTodosTool
            .execute(
                serde_json::json!({"updates": [{"step_id": "s1", "done": true}]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(draft_out.content.contains("1/2"));
        let draft_snap = runtime.snapshot();
        assert!(draft_snap.draft.as_ref().unwrap().steps[0].done);
        assert_eq!(draft_snap.draft.as_ref().unwrap().current_step, 1);

        let feedback = PlanApprovalFeedback {
            feedback: Some("looks good".to_string()),
            step_comments: vec![PlanStepComment {
                step_id: "s2".to_string(),
                comment: "run tests".to_string(),
            }],
        };
        let approved = runtime.resolve_approved(ApprovalPolicy::Auto, Some(feedback.clone()));
        assert!(!approved.active);
        assert_eq!(approved.previous_approval_policy, Some(ApprovalPolicy::Ask));
        assert_eq!(approved.approved_policy, Some(ApprovalPolicy::Auto));
        assert_eq!(approved.approval_feedback, Some(feedback));
        assert_eq!(approved.approved_plan, approved.draft);

        let exec_out = UpdatePlanTodosTool
            .execute(
                serde_json::json!({"updates": [{"step_id": "s2", "done": true}]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(exec_out.content.contains("2/2"));
        let exec_snap = runtime.snapshot();
        let approved_plan = exec_snap.approved_plan.as_ref().unwrap();
        assert!(approved_plan.steps.iter().all(|step| step.done));
        assert_eq!(approved_plan.current_step, 2);
    }

    #[test]
    fn resolve_approved_and_end_discussion_preserve_expected_fields() {
        let runtime = PlanModeRuntime::new(None);
        runtime.enter_by_user(ApprovalPolicy::Never);
        runtime
            .update_draft(
                "Plan".to_string(),
                vec![PlanStep {
                    id: "1".to_string(),
                    title: "Read".to_string(),
                    done: false,
                }],
            )
            .unwrap();
        let submitted = runtime.mark_submitted().unwrap();
        assert!(submitted.submitted);

        let revised = runtime.resolve_revise(Some(PlanApprovalFeedback {
            feedback: Some("add tests".to_string()),
            step_comments: Vec::new(),
        }));
        assert!(revised.active);
        assert!(!revised.submitted);
        assert_eq!(
            revised.previous_approval_policy,
            Some(ApprovalPolicy::Never)
        );

        let approval_id = CallId::new();
        let reviewing = runtime.begin_review(approval_id).unwrap();
        assert_eq!(reviewing.pending_approval_id, Some(approval_id));

        let ended = runtime.end_discussion(Some(PlanApprovalFeedback {
            feedback: Some("stop here".to_string()),
            step_comments: Vec::new(),
        }));
        assert!(!ended.active);
        assert!(!ended.submitted);
        assert!(ended.pending_approval_id.is_none());
        assert!(ended.draft.is_some(), "end_discussion must preserve draft");

        // Re-enter after end_discussion and approve: previous_approval_policy stays Never.
        runtime.enter_by_user(ApprovalPolicy::Auto);
        let approved = runtime.resolve_approved(ApprovalPolicy::Auto, None);
        assert_eq!(
            approved.previous_approval_policy,
            Some(ApprovalPolicy::Never)
        );
        assert_eq!(approved.approved_policy, Some(ApprovalPolicy::Auto));
        assert_eq!(approved.approved_plan, approved.draft);
    }
}
