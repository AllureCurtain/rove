//! Deterministic offline contract tests for shared-loop Plan Mode.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio_util::sync::CancellationToken;

use rove_core::{CallId, ToolError, ToolRegistry};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig, SteerMessage};
use rove_foundation::events::{StreamEvent, ToolSkipStatus};
use rove_foundation::execution::{ExecutionLifecycleState, PlanIdentity, PlanSessionState};
use rove_foundation::prompt_metadata::stable_hash;
use rove_foundation::root::Workspace;
use rove_foundation::types::{
    ApprovalPolicy, JobId, Message, PendingPlanApproval, PendingUserInput, PlanApprovalAction,
    PlanApprovalDecision, PlanApprovalFeedback, PlanApprovalProvider, PlanApprovalRequest,
    PlanStep, PlanStepComment, Role, RunId, SessionId, TaskPlan, TerminationReason,
    UserInputProvider, UserInputRequest,
};
use rove_models::{
    FakeModelClient, FakeTurn, ModelClient, ModelClientId, ModelError, ModelEvent, ModelToolSchema,
    ModelTurnRequest, ProviderCapabilities,
};
use rove_state::task_state::{RunRequest, TaskState};
use rove_tools::delegate::DelegateTool;
use rove_tools::fs::{FsReadTool, FsWriteTool};
use rove_tools::hooks::{CommandHook, CommandHookConfig, HookRegistry};
use rove_tools::plan_mode::{
    EnterPlanModeTool, SubmitPlanTool, UpdatePlanDraftTool, UpdatePlanTodosTool,
};
use rove_tools::shell::ShellTool;

#[derive(Debug, Clone)]
struct RecordedTurn {
    messages: Vec<Message>,
    tools_json: String,
    tools_hash: String,
}

struct RecordingModelClient {
    inner: FakeModelClient,
    recorded: Arc<Mutex<Vec<RecordedTurn>>>,
}

impl RecordingModelClient {
    fn with_turns(fallback: &str, turns: Vec<FakeTurn>) -> (Self, Arc<Mutex<Vec<RecordedTurn>>>) {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                inner: FakeModelClient::with_turns(fallback.to_string(), turns),
                recorded: Arc::clone(&recorded),
            },
            recorded,
        )
    }
}

impl ModelClient for RecordingModelClient {
    fn stream(
        &self,
        messages: &[Message],
        tools: &[ModelToolSchema],
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        let tools_json = serde_json::to_string(tools).expect("serialize model tools");
        let tools_hash = stable_hash(&tools_json);
        self.recorded.lock().unwrap().push(RecordedTurn {
            messages: messages.to_vec(),
            tools_json,
            tools_hash,
        });
        self.inner.stream(messages, tools)
    }

    fn stream_request(
        &self,
        request: &ModelTurnRequest,
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        let tools_json = serde_json::to_string(&request.tools).expect("serialize model tools");
        let tools_hash = stable_hash(&tools_json);
        self.recorded.lock().unwrap().push(RecordedTurn {
            messages: request.messages.clone(),
            tools_json,
            tools_hash,
        });
        self.inner.stream_request(request)
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    fn requires_terminal_event(&self) -> bool {
        self.inner.requires_terminal_event()
    }

    fn history_protocol(&self) -> String {
        self.inner.history_protocol()
    }

    fn compatibility_text_tool_calls(&self) -> bool {
        self.inner.compatibility_text_tool_calls()
    }

    fn client_id(&self) -> ModelClientId {
        self.inner.client_id()
    }
}

struct ScriptedPlanApprovalProvider {
    decisions: Mutex<VecDeque<Result<PlanApprovalDecision, ToolError>>>,
    seen_requests: Arc<Mutex<Vec<PlanApprovalRequest>>>,
}

impl ScriptedPlanApprovalProvider {
    fn new(
        decisions: Vec<Result<PlanApprovalDecision, ToolError>>,
    ) -> (Self, Arc<Mutex<Vec<PlanApprovalRequest>>>) {
        let seen_requests = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                decisions: Mutex::new(decisions.into()),
                seen_requests: Arc::clone(&seen_requests),
            },
            seen_requests,
        )
    }
}

#[async_trait]
impl PlanApprovalProvider for ScriptedPlanApprovalProvider {
    async fn begin_plan_approval(
        &self,
        request: PlanApprovalRequest,
    ) -> Result<PendingPlanApproval, ToolError> {
        self.seen_requests.lock().unwrap().push(request);
        let next = self
            .decisions
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted plan approval decision available");
        match next {
            Ok(decision) => Ok(PendingPlanApproval::new(async move { decision })),
            Err(err) => Err(err),
        }
    }
}

struct StubUserInputProvider {
    answer: String,
}

#[async_trait]
impl UserInputProvider for StubUserInputProvider {
    async fn begin_input(
        &self,
        _input_id: CallId,
        _request: UserInputRequest,
    ) -> Result<PendingUserInput, ToolError> {
        let answer = self.answer.clone();
        Ok(PendingUserInput::new(async move { Ok(answer) }))
    }
}

fn plan_registry(workspace: &Workspace) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    registry.register(Box::new(ShellTool::new(workspace.root.clone())));
    registry.register(Box::new(DelegateTool::new()));
    registry.register(Box::new(EnterPlanModeTool));
    registry.register(Box::new(UpdatePlanDraftTool));
    registry.register(Box::new(UpdatePlanTodosTool));
    registry.register(Box::new(SubmitPlanTool));
    registry
}

fn tool_call(name: &str, args: serde_json::Value) -> FakeTurn {
    FakeTurn::ToolUse {
        id: ulid::Ulid::new().to_string(),
        name: name.to_string(),
        args,
    }
}

fn run_request(user_message: &str, start_in_plan_mode: bool) -> RunRequest {
    RunRequest {
        session_id: SessionId::new(),
        job_id: JobId::new(),
        run_id: RunId::new(),
        user_message: user_message.to_string(),
        content_blocks: Vec::new(),
        resume_state: None,
        start_in_plan_mode,
    }
}

#[tokio::test]
async fn plan_mode_works_under_ask_auto_and_never_keeps_tool_schema_static_and_blocks_parent_and_child_writes()
 {
    for initial_policy in [
        ApprovalPolicy::Ask,
        ApprovalPolicy::Auto,
        ApprovalPolicy::Never,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        std::fs::write(workspace.root.join("notes.txt"), "existing context\n").unwrap();

        let (model, recorded) = RecordingModelClient::with_turns(
            "unexpected fallback",
            vec![
                // Turn 1 (parent): read_file works in Plan Mode.
                tool_call("read_file", serde_json::json!({"path": "notes.txt"})),
                // Turn 2 (parent): mutating write_file is blocked even under Auto.
                tool_call(
                    "write_file",
                    serde_json::json!({"path": "blocked-parent.txt", "content": "nope"}),
                ),
                // Turn 3 (parent): delegate child task which tries to write_file.
                tool_call(
                    "task",
                    serde_json::json!({"prompt": "write child file", "read_only": false}),
                ),
                // Turn 4 (child): read_file works inside child.
                tool_call("read_file", serde_json::json!({"path": "notes.txt"})),
                // Turn 5 (child): write_file is blocked inside child even under Auto.
                tool_call(
                    "write_file",
                    serde_json::json!({"path": "blocked-child.txt", "content": "nope"}),
                ),
                // Turn 6 (child): finish child cleanly.
                FakeTurn::Text("Child read notes.txt; write was blocked.".to_string()),
                // Turn 7 (parent): draft initial plan and submit it.
                tool_call(
                    "update_plan_draft",
                    serde_json::json!({
                        "goal": "Update workspace safely",
                        "steps": [{"id": "1", "title": "Write output file"}]
                    }),
                ),
                tool_call("submit_plan", serde_json::json!({"summary": "v1"})),
                // Gate 1 returns Revise with feedback -> Turn 9 (parent): revise and resubmit.
                tool_call(
                    "update_plan_draft",
                    serde_json::json!({
                        "goal": "Update workspace safely with test",
                        "steps": [
                            {"id": "1", "title": "Write output file"},
                            {"id": "2", "title": "Verify output"}
                        ]
                    }),
                ),
                tool_call("submit_plan", serde_json::json!({"summary": "v2"})),
                // Gate 2 returns Approve(Auto, Some(feedback)) -> Turn 11 (parent): write & mark todo.
                tool_call(
                    "write_file",
                    serde_json::json!({"path": "approved.txt", "content": "done"}),
                ),
                tool_call(
                    "update_plan_todos",
                    serde_json::json!({"updates": [{"step_id": "1", "done": true}]}),
                ),
                FakeTurn::Text("Executed approved plan.".to_string()),
            ],
        );

        let (approval_provider, seen_requests) = ScriptedPlanApprovalProvider::new(vec![
            Ok(PlanApprovalDecision::Revise(Some(PlanApprovalFeedback {
                feedback: Some("Add a verification step".to_string()),
                step_comments: vec![],
            }))),
            Ok(PlanApprovalDecision::Approve(
                ApprovalPolicy::Auto,
                Some(PlanApprovalFeedback {
                    feedback: Some("Keep changes minimal".to_string()),
                    step_comments: vec![PlanStepComment {
                        step_id: "1".to_string(),
                        comment: "Write approved.txt cleanly".to_string(),
                    }],
                }),
            )),
        ]);

        let engine = Engine::with_workspace(
            Box::new(model),
            plan_registry(&workspace),
            ContextManager::with_max_history("System prompt".to_string(), 64),
            EngineConfig::new(20, false).with_max_model_turns(20),
            workspace.clone(),
            initial_policy,
        )
        .with_plan_approval_provider(Arc::new(approval_provider));

        let mut stream = engine.run(run_request("/plan refactor target", false), None);
        let control = stream.control().clone();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            if matches!(
                &event,
                StreamEvent::PlanApprovalResolved {
                    action: Some(PlanApprovalAction::Approve),
                    ..
                }
            ) {
                // steer_rx must remain open after plan approval!
                assert!(
                    control.try_send_steer(SteerMessage::new("also check formatting")),
                    "steer channel closed prematurely on Approve under {initial_policy:?}"
                );
            }
            events.push(event);
        }

        // Neither blocked write happened.
        assert!(!workspace.root.join("blocked-parent.txt").exists());
        assert!(!workspace.root.join("blocked-child.txt").exists());
        assert_eq!(
            std::fs::read_to_string(workspace.root.join("approved.txt")).unwrap(),
            "done"
        );

        // Parent & child tool schemas stay static across every turn of each kernel.
        let turns = recorded.lock().unwrap().clone();
        let parent_turns: Vec<_> = turns
            .iter()
            .filter(|turn| {
                turn.messages
                    .iter()
                    .any(|m| m.role == Role::User && m.content == "refactor target")
            })
            .collect();
        assert!(parent_turns.len() >= 6);
        let baseline_hash = &parent_turns[0].tools_hash;
        for turn in &parent_turns {
            assert_eq!(
                &turn.tools_hash, baseline_hash,
                "parent tool schema mutated across Plan Mode boundary"
            );
            assert_eq!(turn.tools_json, parent_turns[0].tools_json);
        }

        // /plan was stripped from user prompt and enter notice injected once on Turn 1.
        for (idx, turn) in parent_turns.iter().enumerate() {
            let enter_notice_count = turn
                .messages
                .iter()
                .filter(|m| m.role == Role::User && m.content.contains("Plan mode is active"))
                .count();
            assert_eq!(
                enter_notice_count, 1,
                "enter notice must appear exactly once on turn {idx}, not be re-injected per turn"
            );
        }

        // Revise feedback and Approve feedback reached model cleanly.
        let all_user_texts: Vec<&str> = parent_turns
            .last()
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| m.content.as_str())
            .collect();
        assert!(all_user_texts.iter().any(
            |t| t.contains("Plan revision requested") && t.contains("Add a verification step")
        ));
        let approval_msg = all_user_texts
            .iter()
            .find(|t| t.contains("Plan approved (execution policy: auto)"))
            .expect("approval feedback message delivered");
        assert!(approval_msg.contains("Keep changes minimal"));
        assert!(approval_msg.contains("Step 1: Write approved.txt cleanly"));
        assert!(
            !approval_msg.contains("update_plan_draft") && !approval_msg.contains("submit_plan"),
            "approved feedback must never instruct the model to revise or resubmit: {approval_msg}"
        );

        // Blocked parent and child writes emitted ToolCallSkipped / child error.
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::ToolCallSkipped {
                name,
                status: ToolSkipStatus::Blocked,
                ..
            } if name == "write_file"
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            StreamEvent::SubagentEvent { event, .. }
                if matches!(
                    event.as_ref(),
                    StreamEvent::ToolCallSkipped {
                        name,
                        status: ToolSkipStatus::Blocked,
                        ..
                    } if name == "write_file"
                )
        )));

        // Requests offered shared_plan_actions and preserved initial_policy as previous_approval_policy.
        let requests = seen_requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].actions,
            PlanApprovalAction::shared_plan_actions()
        );
        assert_eq!(requests[0].offered_modes[0], initial_policy);

        // Final PlanModeUpdated shows active=false, approved_policy=Auto, step 1 done.
        let final_plan_state = events
            .iter()
            .rev()
            .find_map(|e| match e {
                StreamEvent::PlanModeUpdated { state } => Some(state.as_ref()),
                _ => None,
            })
            .expect("PlanModeUpdated emitted");
        assert!(!final_plan_state.active);
        assert_eq!(
            final_plan_state.previous_approval_policy,
            Some(initial_policy)
        );
        assert_eq!(final_plan_state.approved_policy, Some(ApprovalPolicy::Auto));
        assert!(final_plan_state.approved_plan.as_ref().unwrap().steps[0].done);

        assert!(matches!(
            events.last(),
            Some(StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                ..
            })
        ));
    }
}

#[tokio::test]
async fn submit_plan_and_write_file_in_same_batch_skips_write_until_approved() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();

    let model = FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            tool_call(
                "update_plan_draft",
                serde_json::json!({
                    "goal": "Create file",
                    "steps": [{"id": "1", "title": "Write target.txt"}]
                }),
            ),
            FakeTurn::ToolBatch(vec![
                (
                    "call-submit".to_string(),
                    "submit_plan".to_string(),
                    serde_json::json!({"summary": "ready"}),
                ),
                (
                    "call-write".to_string(),
                    "write_file".to_string(),
                    serde_json::json!({"path": "target.txt", "content": "hello"}),
                ),
            ]),
            // After approval, model retries write_file and succeeds.
            tool_call(
                "write_file",
                serde_json::json!({"path": "target.txt", "content": "hello"}),
            ),
            FakeTurn::Text("Created target.txt after approval.".to_string()),
        ],
    );

    let (provider, _) = ScriptedPlanApprovalProvider::new(vec![Ok(PlanApprovalDecision::Approve(
        ApprovalPolicy::Auto,
        None,
    ))]);
    let engine = Engine::with_workspace(
        Box::new(model),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(12, false).with_max_model_turns(12),
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
    .with_plan_approval_provider(Arc::new(provider));

    let events: Vec<_> = engine
        .run(run_request("create target", true), None)
        .collect()
        .await;

    assert_eq!(
        std::fs::read_to_string(workspace.root.join("target.txt")).unwrap(),
        "hello"
    );

    let skipped_idx = events
        .iter()
        .position(|e| {
            matches!(
                e,
                StreamEvent::ToolCallSkipped {
                    name,
                    status: ToolSkipStatus::Blocked,
                    reason,
                    ..
                } if name == "write_file" && reason.contains("awaiting user review")
            )
        })
        .expect("write_file in same batch after submit_plan must be skipped");
    let approved_idx = events
        .iter()
        .position(|e| {
            matches!(
                e,
                StreamEvent::PlanApprovalResolved {
                    action: Some(PlanApprovalAction::Approve),
                    ..
                }
            )
        })
        .expect("plan approved");
    let write_completed_idx = events
        .iter()
        .rposition(|e| matches!(e, StreamEvent::ToolCallCompleted { .. }))
        .expect("retried write completed");

    assert!(skipped_idx < approved_idx && approved_idx < write_completed_idx);
}

#[tokio::test]
async fn end_discussion_preserves_draft_and_completes_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();

    let model = FakeModelClient::with_turns(
        "unreachable".to_string(),
        vec![
            tool_call(
                "update_plan_draft",
                serde_json::json!({
                    "goal": "Draft only",
                    "steps": [{"id": "1", "title": "Inspect code"}]
                }),
            ),
            tool_call("submit_plan", serde_json::json!({})),
        ],
    );

    let (provider, _) = ScriptedPlanApprovalProvider::new(vec![Ok(
        PlanApprovalDecision::EndDiscussion(Some(PlanApprovalFeedback {
            feedback: Some("We'll do this later".to_string()),
            step_comments: vec![],
        })),
    )]);
    let engine = Engine::with_workspace(
        Box::new(model),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Ask,
    )
    .with_plan_approval_provider(Arc::new(provider));

    let events: Vec<_> = engine
        .run(run_request("/plan inspect", false), None)
        .collect()
        .await;

    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::PlanApprovalResolved {
            action: Some(PlanApprovalAction::EndDiscussion),
            approved_policy: None,
            ..
        }
    )));
    let last_plan = events
        .iter()
        .rev()
        .find_map(|e| match e {
            StreamEvent::PlanModeUpdated { state } => Some(state.as_ref()),
            _ => None,
        })
        .expect("PlanModeUpdated emitted");
    assert!(!last_plan.active);
    assert!(!last_plan.submitted);
    assert_eq!(
        last_plan.draft.as_ref().map(|d| d.goal.as_str()),
        Some("Draft only")
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        })
    ));
}

#[tokio::test]
async fn unattended_plan_mode_saves_draft_and_stops_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();

    let model = FakeModelClient::with_turns(
        "unreachable".to_string(),
        vec![
            tool_call(
                "update_plan_draft",
                serde_json::json!({
                    "goal": "Unattended draft",
                    "steps": [{"id": "1", "title": "Step one"}]
                }),
            ),
            tool_call("submit_plan", serde_json::json!({})),
        ],
    );

    let engine = Engine::with_workspace(
        Box::new(model),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Auto,
    );

    let events: Vec<_> = engine
        .run(run_request("plan work", true), None)
        .collect()
        .await;

    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::ModelStatus { status, .. } if status == "plan_waiting"
    )));
    let last_plan = events
        .iter()
        .rev()
        .find_map(|e| match e {
            StreamEvent::PlanModeUpdated { state } => Some(state.as_ref()),
            _ => None,
        })
        .expect("PlanModeUpdated emitted");
    assert!(last_plan.active);
    assert!(last_plan.submitted);
    assert!(last_plan.draft.is_some());
    assert!(matches!(
        events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        })
    ));
}

#[tokio::test]
async fn enter_plan_mode_tool_respects_user_decline_and_confirm() {
    // 1. User declines -> Plan Mode stays off, subsequent write succeeds.
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let model_decline = FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            tool_call(
                "enter_plan_mode",
                serde_json::json!({"reason": "clarify first"}),
            ),
            tool_call(
                "write_file",
                serde_json::json!({"path": "direct.txt", "content": "ok"}),
            ),
            FakeTurn::Text("Wrote directly.".to_string()),
        ],
    );
    let engine_decline = Engine::with_workspace(
        Box::new(model_decline),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
    .with_input_provider(Arc::new(StubUserInputProvider {
        answer: "continue_directly".to_string(),
    }));
    let decline_events: Vec<_> = engine_decline
        .run(run_request("edit direct.txt", false), None)
        .collect()
        .await;
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("direct.txt")).unwrap(),
        "ok"
    );
    assert!(
        decline_events
            .iter()
            .all(|e| !matches!(e, StreamEvent::PlanModeUpdated { .. }))
    );

    // 2. User confirms -> Plan Mode activates, subsequent write is blocked.
    let tmp2 = tempfile::tempdir().unwrap();
    let workspace2 = Workspace::detect(tmp2.path()).unwrap();
    let model_confirm = FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            tool_call(
                "enter_plan_mode",
                serde_json::json!({"reason": "complex edit"}),
            ),
            tool_call(
                "write_file",
                serde_json::json!({"path": "blocked.txt", "content": "nope"}),
            ),
            tool_call(
                "update_plan_draft",
                serde_json::json!({
                    "goal": "Complex edit",
                    "steps": [{"id": "1", "title": "Write blocked.txt"}]
                }),
            ),
            tool_call("submit_plan", serde_json::json!({})),
        ],
    );
    let (provider, _) =
        ScriptedPlanApprovalProvider::new(vec![Ok(PlanApprovalDecision::EndDiscussion(None))]);
    let engine_confirm = Engine::with_workspace(
        Box::new(model_confirm),
        plan_registry(&workspace2),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace2.clone(),
        ApprovalPolicy::Auto,
    )
    .with_input_provider(Arc::new(StubUserInputProvider {
        answer: "enter_plan_mode".to_string(),
    }))
    .with_plan_approval_provider(Arc::new(provider));
    let confirm_events: Vec<_> = engine_confirm
        .run(run_request("complex edit", false), None)
        .collect()
        .await;
    assert!(!workspace2.root.join("blocked.txt").exists());
    assert!(confirm_events.iter().any(|e| matches!(
        e,
        StreamEvent::PlanModeUpdated { state } if state.active
    )));
    assert!(confirm_events.iter().any(|e| matches!(
        e,
        StreamEvent::ToolCallSkipped {
            name,
            status: ToolSkipStatus::Blocked,
            ..
        } if name == "write_file"
    )));
}

#[tokio::test]
async fn crash_recovery_re_gates_submitted_plan_with_fresh_approval_id_and_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();

    let session_id = SessionId::new();
    let job_id = JobId::new();
    let run_id = RunId::new();
    let old_approval_id = CallId::new();
    let saved_plan = TaskPlan {
        goal: "Recover submitted plan".to_string(),
        steps: vec![PlanStep {
            id: "1".to_string(),
            title: "Write recovered.txt".to_string(),
            done: false,
        }],
        current_step: 0,
    };
    let resumed_task_state = TaskState {
        schema_version: 1,
        session_id,
        job_id,
        run_id,
        goal: "Recover submitted plan".to_string(),
        step: 1,
        history: vec![
            Message::user("Recover submitted plan"),
            Message::assistant("Drafted and submitted plan."),
        ],
        summary: None,
        checkpoint: None,
        plan: None,
        runtime_identity: None,
        agent_profile: None,
        step_ledger: Default::default(),
        execution_lifecycle: ExecutionLifecycleState {
            plan_session: Some(PlanSessionState {
                active: true,
                submitted: true,
                pending_approval_id: Some(old_approval_id),
                previous_approval_policy: Some(ApprovalPolicy::Ask),
                approved_policy: None,
                plan_identity: Some(PlanIdentity::fresh()),
                draft: Some(saved_plan),
                approved_plan: None,
                approval_feedback: None,
            }),
            ..Default::default()
        },
    };

    // 1. Failing provider -> fails closed with TerminationReason::Error without running model or write.
    let (failing_provider, failing_seen) =
        ScriptedPlanApprovalProvider::new(vec![Err(ToolError::ExecutionFailed {
            reason: "ui disconnected".to_string(),
        })]);
    let failing_engine = Engine::with_workspace(
        Box::new(FakeModelClient::with_turns(
            "unreachable".to_string(),
            vec![tool_call(
                "write_file",
                serde_json::json!({"path": "recovered.txt", "content": "ok"}),
            )],
        )),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Ask,
    )
    .with_plan_approval_provider(Arc::new(failing_provider));

    let failed_events: Vec<_> = failing_engine
        .resume_with_cancel(
            RunRequest {
                session_id,
                job_id,
                run_id,
                user_message: "Recover submitted plan".to_string(),
                content_blocks: Vec::new(),
                resume_state: Some(resumed_task_state.clone()),
                start_in_plan_mode: false,
            },
            None,
            CancellationToken::new(),
        )
        .collect()
        .await;
    assert!(!workspace.root.join("recovered.txt").exists());
    assert_ne!(failing_seen.lock().unwrap()[0].approval_id, old_approval_id);
    assert!(failed_events.iter().any(|e| matches!(
        e,
        StreamEvent::PlanApprovalResolved {
            action: Some(PlanApprovalAction::Reject),
            approved_policy: None,
            ..
        }
    )));
    assert!(matches!(
        failed_events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Error,
            ..
        })
    ));

    // 2. Approving provider -> mints fresh approval_id != old_approval_id, adopts Auto policy, writes file.
    let (approving_provider, approved_seen) = ScriptedPlanApprovalProvider::new(vec![Ok(
        PlanApprovalDecision::Approve(ApprovalPolicy::Auto, None),
    )]);
    let approving_engine = Engine::with_workspace(
        Box::new(FakeModelClient::with_turns(
            "done".to_string(),
            vec![
                tool_call(
                    "write_file",
                    serde_json::json!({"path": "recovered.txt", "content": "ok"}),
                ),
                tool_call(
                    "update_plan_todos",
                    serde_json::json!({"updates": [{"step_id": "1", "done": true}]}),
                ),
                FakeTurn::Text("Recovered and executed.".to_string()),
            ],
        )),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Ask,
    )
    .with_plan_approval_provider(Arc::new(approving_provider));

    let ok_events: Vec<_> = approving_engine
        .resume_with_cancel(
            RunRequest {
                session_id,
                job_id,
                run_id,
                user_message: "Recover submitted plan".to_string(),
                content_blocks: Vec::new(),
                resume_state: Some(resumed_task_state),
                start_in_plan_mode: false,
            },
            None,
            CancellationToken::new(),
        )
        .collect()
        .await;

    let seen_req = &approved_seen.lock().unwrap()[0];
    assert_ne!(seen_req.approval_id, old_approval_id);
    assert_eq!(seen_req.offered_modes[0], ApprovalPolicy::Ask);
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("recovered.txt")).unwrap(),
        "ok"
    );
    assert!(matches!(
        ok_events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        })
    ));
}

#[tokio::test]
async fn plan_mode_disables_stop_hooks_and_nudges_unsubmitted_final_once() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();

    let (model, recorded) = RecordingModelClient::with_turns(
        "fallback",
        vec![
            FakeTurn::Text("I looked around.".to_string()),
            FakeTurn::Text("Still no plan needed.".to_string()),
        ],
    );
    let hooks = HookRegistry::default()
        .with_commands(CommandHookConfig {
            pre_tool: Vec::new(),
            post_tool: Vec::new(),
            stop: vec![CommandHook {
                tools: Vec::new(),
                command: "echo '{\"decision\":\"block\",\"reason\":\"stop hook ran\"}'".to_string(),
                timeout_ms: Some(1_000),
            }],
        })
        .unwrap();

    let engine = Engine::with_workspace(
        Box::new(model),
        plan_registry(&workspace),
        ContextManager::new("System".to_string()),
        EngineConfig::new(10, false).with_max_model_turns(10),
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
    .with_hooks(hooks);

    let events: Vec<_> = engine
        .run(run_request("/plan check status", false), None)
        .collect()
        .await;

    // Nudged exactly once -> 2 model turns total.
    let turns = recorded.lock().unwrap();
    assert_eq!(turns.len(), 2);
    assert!(turns[1].messages.iter().any(|m| {
        m.role == Role::User
            && m.content
                .contains("Plan mode is still active with no submitted plan")
    }));

    // Stop hook never ran while Plan Mode was active.
    assert!(
        events
            .iter()
            .all(|e| !matches!(e, StreamEvent::ToolCallStarted { hook: Some(_), .. }))
    );
    assert!(matches!(
        events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        })
    ));
}
