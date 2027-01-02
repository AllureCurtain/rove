//! Execution limits must stop delegated side effects before dispatch.

use futures::StreamExt;
use rove_core::ToolRegistry;
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::events::StreamEvent;
use rove_foundation::execution::{ExecutionBudgetUsage, ExecutionPolicy};
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, JobId, RunId, SessionId, TerminationReason};
use rove_models::{FakeModelClient, FakeTurn};
use rove_state::task_state::{RunRequest, TaskState};
use rove_tools::delegate::DelegateTool;
use rove_tools::fs::FsWriteTool;
use rove_tools::hooks::{CommandHook, CommandHookConfig, HookRegistry};
use rove_tools::shell::ShellTool;

fn call(name: &str, args: serde_json::Value) -> FakeTurn {
    FakeTurn::ToolUse {
        id: ulid::Ulid::new().to_string(),
        name: name.to_string(),
        args,
    }
}

fn delegate() -> FakeTurn {
    call("task", serde_json::json!({"prompt":"create child.txt"}))
}

fn write(path: &str) -> FakeTurn {
    call(
        "write_file",
        serde_json::json!({"path":path,"content":"created"}),
    )
}

fn fixture(
    workspace: &Workspace,
    planned: bool,
    limit: u32,
    per_step: Option<u32>,
    mut turns: Vec<FakeTurn>,
) -> Engine {
    if planned {
        turns.insert(
            0,
            FakeTurn::Text(
                r#"{"goal":"bounded work","steps":[{"id":"1","title":"create requested files"}]}"#
                    .to_string(),
            ),
        );
    }
    let mut policy = ExecutionPolicy::from_max_steps_and_plan_flag(12, planned);
    policy.budgets.max_tool_calls = Some(limit);
    policy.budgets.max_tool_calls_per_step = per_step;
    engine_with_policy(workspace, policy, turns)
}

fn engine_with_policy(
    workspace: &Workspace,
    policy: ExecutionPolicy,
    turns: Vec<FakeTurn>,
) -> Engine {
    let planned = policy.strategy.is_planned();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(DelegateTool::new()));
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    registry.register(Box::new(ShellTool::new(workspace.root.clone())));
    Engine::with_workspace(
        Box::new(FakeModelClient::with_turns(
            "Finished the requested work.".to_string(),
            turns,
        )),
        registry,
        ContextManager::new("Test agent".to_string()),
        EngineConfig {
            execution_policy: Some(policy),
            ..EngineConfig::new(12, planned)
        },
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
}

async fn run(engine: &Engine) -> Vec<StreamEvent> {
    engine
        .ask("create requested files".to_string(), None)
        .collect()
        .await
}

fn usage(events: &[StreamEvent]) -> ExecutionBudgetUsage {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            StreamEvent::ExecutionBudgetUpdated { snapshot, .. } => Some(snapshot.consumed.clone()),
            _ => None,
        })
        .expect("the run publishes its budget")
}

fn assert_budget_stop(events: &[StreamEvent]) {
    assert!(
        events.iter().any(|event| matches!(
            event,
            StreamEvent::RunCompleted {
                reason: TerminationReason::StepLimit,
                ..
            }
        )),
        "{events:#?}"
    );
}

#[tokio::test]
async fn delegated_budget_stops_child_then_parent_in_direct_and_planned_runs() {
    for (planned, limit, per_step) in [(false, 2, None), (true, 2, None), (true, 10, Some(2))] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let engine = fixture(
            &workspace,
            planned,
            limit,
            per_step,
            vec![
                delegate(),
                write("child.txt"),
                write("forbidden-child.txt"),
                write("forbidden-parent.txt"),
            ],
        );
        let events = run(&engine).await;
        assert_eq!(
            std::fs::read_to_string(workspace.root.join("child.txt")).unwrap(),
            "created"
        );
        assert!(!workspace.root.join("forbidden-child.txt").exists());
        assert!(!workspace.root.join("forbidden-parent.txt").exists());
        assert_eq!(usage(&events).tool_calls, 2);
        assert_budget_stop(&events);
    }
}

#[tokio::test]
async fn delegated_budget_charges_successful_child_once_before_parent_continues() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let engine = fixture(
            &workspace,
            planned,
            3,
            None,
            vec![
                delegate(),
                write("child.txt"),
                FakeTurn::Text("Child complete.".into()),
                write("parent.txt"),
                FakeTurn::Text("All files created.".into()),
            ],
        );
        let events = run(&engine).await;
        assert!(workspace.root.join("child.txt").exists());
        assert!(workspace.root.join("parent.txt").exists());
        assert_eq!(usage(&events).tool_calls, 3);
        assert!(
            events.iter().any(|event| matches!(
                event,
                StreamEvent::RunCompleted {
                    reason: TerminationReason::Final,
                    ..
                }
            )),
            "{events:#?}"
        );
    }
}

#[tokio::test]
async fn delegated_budget_refuses_whole_child_batch_before_first_write() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let batch = FakeTurn::ToolBatch(vec![
        (
            "write-a".into(),
            "write_file".into(),
            serde_json::json!({"path":"a.txt","content":"a"}),
        ),
        (
            "write-b".into(),
            "write_file".into(),
            serde_json::json!({"path":"b.txt","content":"b"}),
        ),
    ]);
    let engine = fixture(&workspace, false, 2, None, vec![delegate(), batch]);
    let events = run(&engine).await;
    assert!(!workspace.root.join("a.txt").exists());
    assert!(!workspace.root.join("b.txt").exists());
    assert_eq!(usage(&events).tool_calls, 1);
    assert_budget_stop(&events);
}

#[tokio::test]
async fn delegated_budget_reserves_child_hooks_before_any_command_or_write() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let hook = CommandHook {
            tools: vec!["write_file".into()],
            command: "echo forbidden > hook.txt".into(),
            timeout_ms: Some(1000),
        };
        let engine = fixture(
            &workspace,
            planned,
            3,
            None,
            vec![delegate(), write("child.txt")],
        )
        .with_hooks(
            HookRegistry::default()
                .with_commands(CommandHookConfig {
                    pre_tool: vec![hook.clone()],
                    post_tool: vec![hook],
                    stop: Vec::new(),
                })
                .unwrap(),
        );
        let events = run(&engine).await;
        assert!(!workspace.root.join("child.txt").exists());
        assert!(!workspace.root.join("hook.txt").exists());
        assert!(!events.iter().any(|event| matches!(event,
            StreamEvent::SubagentEvent { event, .. } if matches!(event.as_ref(), StreamEvent::ToolCallStarted { .. })
        )));
        assert_eq!(usage(&events).tool_calls, 1);
        assert_budget_stop(&events);
    }
}

#[tokio::test]
async fn delegated_budget_resume_restores_remaining_allowance() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let engine = fixture(
        &workspace,
        false,
        3,
        None,
        vec![delegate(), write("forbidden.txt")],
    );
    let session_id = SessionId::new();
    let job_id = JobId::new();
    let run_id = RunId::new();
    let request = RunRequest {
        session_id,
        job_id,
        run_id,
        user_message: "continue".into(),
        content_blocks: Vec::new(),
        resume_state: Some(TaskState {
            schema_version: 1,
            session_id,
            job_id,
            run_id,
            goal: "continue".into(),
            step: 0,
            history: Vec::new(),
            summary: None,
            checkpoint: None,
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: rove_foundation::execution::ExecutionLifecycleState {
                budget_usage: ExecutionBudgetUsage {
                    tool_calls: 2,
                    ..Default::default()
                },
                ..Default::default()
            },
        }),
        start_in_plan_mode: false,
    };
    let events: Vec<_> = engine.run(request, None).collect().await;
    assert!(!workspace.root.join("forbidden.txt").exists());
    assert_eq!(usage(&events).tool_calls, 3);
    assert_budget_stop(&events);
}

#[tokio::test]
async fn delegated_budget_cancellation_keeps_child_reservations() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let engine = fixture(
            &workspace,
            planned,
            2,
            None,
            vec![
                delegate(),
                write("child.txt"),
                FakeTurn::hold("child pending"),
            ],
        );
        let mut stream = engine.ask("create requested files".to_string(), None);
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            if matches!(&event, StreamEvent::SubagentEvent { event, .. }
                if matches!(event.as_ref(), StreamEvent::ToolCallCompleted { .. }))
            {
                stream.cancel();
            }
            events.push(event);
        }
        assert!(workspace.root.join("child.txt").exists());
        assert_eq!(usage(&events).tool_calls, 2);
        assert!(
            events.iter().any(|event| matches!(
                event,
                StreamEvent::RunCompleted {
                    reason: TerminationReason::Cancelled,
                    ..
                }
            )),
            "{events:#?}"
        );
    }
}

#[tokio::test]
async fn delegated_budget_blocks_parent_after_successful_child_uses_last_slot() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let engine = fixture(
            &workspace,
            planned,
            2,
            None,
            vec![
                delegate(),
                write("child.txt"),
                FakeTurn::Text("child done".into()),
                write("forbidden-parent.txt"),
            ],
        );
        let events = run(&engine).await;
        assert!(workspace.root.join("child.txt").exists());
        assert!(!workspace.root.join("forbidden-parent.txt").exists());
        assert_eq!(usage(&events).tool_calls, 2);
        assert_budget_stop(&events);
    }
}

#[tokio::test]
async fn delegated_budget_completed_children_survive_stream_drop_and_real_resume() {
    use rove_state::state::artifacts::RunArtifactRecorder;
    use rove_state::state::store::StateStore;
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let store = StateStore::new(&workspace.state_dir);
    let handle = store
        .start_run(SessionId::new(), JobId::new(), RunId::new())
        .unwrap();
    let engine = fixture(
        &workspace,
        false,
        2,
        None,
        vec![
            delegate(),
            write("child.txt"),
            FakeTurn::Text("Child complete.".into()),
            FakeTurn::Text("Parent complete.".into()),
        ],
    );
    let mut stream = engine.run(
        handle.request("create files".into(), vec![], None),
        Some(handle.trace_writer.clone()),
    );
    let mut recorder = RunArtifactRecorder::new(
        handle.session_id,
        handle.job_id,
        handle.run_id,
        "create files".into(),
        None,
        Some(stream.runtime_identity().clone()),
    );
    let mut parent_call = None;
    while let Some(event) = stream.next().await {
        recorder.record_event(&event, &store).await;
        if let StreamEvent::ToolCallStarted { name, call_id, .. } = &event
            && name == "task"
        {
            parent_call = Some(*call_id);
        }
        if matches!(&event, StreamEvent::ToolCallCompleted {call_id, ..} if Some(*call_id) == parent_call)
        {
            break;
        }
    }
    assert!(parent_call.is_some());
    assert!(workspace.root.join("child.txt").exists());
    drop(stream);
    let saved = store.load_task_state(handle.run_id).await.unwrap();
    assert_eq!(saved.execution_lifecycle.budget_usage.tool_calls, 2);
    let resumed_engine = fixture(
        &workspace,
        false,
        2,
        None,
        vec![
            write("forbidden-after-resume.txt"),
            FakeTurn::Text("Resumed complete.".into()),
        ],
    );
    let events: Vec<_> = resumed_engine
        .run(
            handle.request("continue".into(), vec![], Some(saved)),
            Some(handle.trace_writer.clone()),
        )
        .collect()
        .await;
    assert_eq!(usage(&events).tool_calls, 2);
    assert!(
        !workspace.root.join("forbidden-after-resume.txt").exists(),
        "The completed task+child exhausted max_tool_calls=2, but same-run recovery executed a third invocation"
    );
}

#[tokio::test]
async fn delegated_budget_snapshot_precedes_child_effects_even_when_the_stream_drops() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let engine = fixture(
            &workspace,
            planned,
            2,
            None,
            vec![delegate(), write("child.txt")],
        );
        let mut stream = engine.ask("create requested files".to_string(), None);
        let mut saw_reservation = false;
        while let Some(event) = stream.next().await {
            if matches!(event, StreamEvent::ExecutionBudgetUpdated { snapshot, .. } if snapshot.consumed.tool_calls == 2)
            {
                saw_reservation = true;
                break;
            }
        }
        assert!(saw_reservation);
        assert!(
            !workspace.root.join("child.txt").exists(),
            "the child must wait until its reservation is published"
        );
        drop(stream);
        assert!(!workspace.root.join("child.txt").exists());
    }
}

#[tokio::test]
async fn delegated_budget_child_stop_keeps_completed_model_usage() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let subagents = rove_tools::delegate::SubagentRegistry::default();
    let engine = fixture(
        &workspace,
        false,
        4,
        None,
        vec![
            delegate(),
            write("cancelled-child.txt"),
            FakeTurn::Text("Parent done.".into()),
        ],
    )
    .with_subagents(subagents.clone());
    let mut stream = engine.ask("go".into(), None);
    let mut events = Vec::new();
    let mut cancelled = false;
    while let Some(event) = stream.next().await {
        if let StreamEvent::SubagentEvent {
            parent_call_id,
            event,
        } = &event
            && matches!(event.as_ref(), StreamEvent::ToolCallStarted { .. })
        {
            assert!(subagents.cancel(parent_call_id));
            cancelled = true;
        }
        events.push(event);
    }
    assert!(cancelled);
    assert!(!workspace.root.join("cancelled-child.txt").exists());
    let billed = usage(&events);
    let completed_model_messages = events
        .iter()
        .filter(|event| match event {
            StreamEvent::LlmMessage { .. } => true,
            StreamEvent::SubagentEvent { event, .. } => {
                matches!(event.as_ref(), StreamEvent::LlmMessage { .. })
            }
            _ => false,
        })
        .count();
    assert_eq!(completed_model_messages, 3);
    assert_eq!(
        billed.model_turns, 3,
        "Stopping the child at its dispatch acknowledgement lost the child's already completed model turn"
    );
}

#[tokio::test]
async fn delegated_budget_completed_step_survives_drop_before_final_accounting() {
    use rove_state::state::artifacts::RunArtifactRecorder;
    use rove_state::state::store::StateStore;
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let store = StateStore::new(&workspace.state_dir);
    let handle = store
        .start_run(SessionId::new(), JobId::new(), RunId::new())
        .unwrap();
    let mut policy = ExecutionPolicy::from_max_steps_and_plan_flag(12, true);
    policy.budgets.max_tool_calls = Some(2);
    let engine = engine_with_policy(&workspace, policy, vec![
        FakeTurn::Text(r#"{"goal":"bounded work","steps":[{"id":"1","title":"create child file"},{"id":"2","title":"create parent file"}]}"#.into()),
        delegate(), write("child.txt"), FakeTurn::Text("Child complete.".into()),
        FakeTurn::Text("Step 1 complete.".into()), write("forbidden-after-resume.txt"),
        FakeTurn::Text("Step 2 complete.".into()),
    ]);
    let mut stream = engine.run(
        handle.request("create files".into(), vec![], None),
        Some(handle.trace_writer.clone()),
    );
    let mut recorder = RunArtifactRecorder::new(
        handle.session_id,
        handle.job_id,
        handle.run_id,
        "create files".into(),
        None,
        Some(stream.runtime_identity().clone()),
    );
    let mut step_ended = false;
    while let Some(event) = stream.next().await {
        recorder.record_event(&event, &store).await;
        if matches!(&event, StreamEvent::StepResult { record } if record.step_id == "1") {
            step_ended = true;
            break;
        }
    }
    assert!(step_ended);
    assert!(workspace.root.join("child.txt").exists());
    drop(stream);
    let saved = store.load_task_state(handle.run_id).await.unwrap();
    assert_eq!(saved.execution_lifecycle.budget_usage.tool_calls, 2);
    let events: Vec<_> = engine
        .run(
            handle.request("continue".into(), vec![], Some(saved)),
            Some(handle.trace_writer.clone()),
        )
        .collect()
        .await;
    assert!(
        !workspace.root.join("forbidden-after-resume.txt").exists(),
        "The completed step exhausted max_tool_calls=2, but same-run recovery executed a third invocation"
    );
    assert_eq!(usage(&events).tool_calls, 2);
}

#[tokio::test]
async fn trace_io_failure_stops_a_direct_write() {
    use rove_state::state::store::StateStore;

    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let store = StateStore::new(&workspace.state_dir);
    let handle = store
        .start_run(SessionId::new(), JobId::new(), RunId::new())
        .unwrap();
    let engine = fixture(&workspace, false, 3, None, vec![write("forbidden.txt")]);
    let mut stream = engine.run(
        handle.request("write a file".into(), vec![], None),
        Some(handle.trace_writer.clone()),
    );
    assert!(matches!(
        stream.next().await,
        Some(StreamEvent::RunStarted { .. })
    ));
    let trace = handle.trace_writer.path();
    std::fs::remove_file(trace).unwrap();
    std::fs::create_dir(trace).unwrap();
    let events: Vec<_> = stream.collect().await;
    assert!(handle.trace_writer.has_failed());
    assert!(!workspace.root.join("forbidden.txt").exists());
    assert!(matches!(
        events.last(),
        Some(StreamEvent::RunCompleted {
            reason: TerminationReason::Error,
            ..
        })
    ));
}

#[tokio::test]
async fn supervised_dispatch_requires_acknowledgement_for_child_writes_and_hooks() {
    use rove_state::state::store::StateStore;
    use tokio_util::sync::CancellationToken;

    for with_hook in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let store = StateStore::new(&workspace.state_dir);
        let handle = store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let mut engine = fixture(
            &workspace,
            false,
            4,
            None,
            vec![delegate(), write("child.txt")],
        );
        if with_hook {
            engine = engine.with_hooks(
                HookRegistry::default()
                    .with_commands(CommandHookConfig {
                        pre_tool: vec![CommandHook {
                            tools: vec!["write_file".into()],
                            command: "echo forbidden > hook.txt".into(),
                            timeout_ms: Some(1000),
                        }],
                        post_tool: vec![],
                        stop: Vec::new(),
                    })
                    .unwrap(),
            );
        }
        let cancel = CancellationToken::new();
        let mut stream = engine.run_with_supervised_trace(
            handle.request("write a file".into(), vec![], None),
            cancel.clone(),
            handle.trace_writer.clone(),
            false,
        );
        loop {
            let event = stream.next().await.expect("child reaches dispatch");
            if let StreamEvent::SubagentEvent { event, .. } = &event
                && let StreamEvent::ToolCallStarted { hook, .. } = event.as_ref()
                && hook.is_some() == with_hook
            {
                break;
            }
            handle.trace_writer.fence().append(&event).unwrap();
        }
        assert!(matches!(
            stream.next().await,
            Some(StreamEvent::RunCompleted {
                reason: TerminationReason::Error,
                ..
            })
        ));
        assert!(stream.next().await.is_none());
        assert!(cancel.is_cancelled());
        assert!(handle.trace_writer.has_failed());
        assert!(!workspace.root.join("child.txt").exists());
        assert!(!workspace.root.join("hook.txt").exists());
    }
}

// ---------------------------------------------------------------------------
// Phase 3 offline contract tests
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream::BoxStream;
use rove_foundation::events::{CommandHookPhase, ToolSkipStatus};
use rove_foundation::execution::{ExecutionBudgetDimension, FinalizationMode};
use rove_foundation::types::{ApprovalDecision, Role, RunMode};
use rove_models::{
    Message, ModelClient, ModelError, ModelEvent, ModelToolSchema, ModelTurnRequest,
    ProviderCapabilities, StopReason, Usage,
};

type ScriptedTurn = Vec<Result<ModelEvent, ModelError>>;

#[derive(Clone)]
struct ScriptedModel {
    turns: Arc<Mutex<Vec<ScriptedTurn>>>,
    requests: Arc<Mutex<Vec<ModelTurnRequest>>>,
}

impl ScriptedModel {
    fn new(mut turns: Vec<ScriptedTurn>) -> Self {
        turns.reverse();
        Self {
            turns: Arc::new(Mutex::new(turns)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<ModelTurnRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl ModelClient for ScriptedModel {
    fn stream(
        &self,
        messages: &[Message],
        tools: &[ModelToolSchema],
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        self.stream_request(&ModelTurnRequest::new(messages.to_vec(), tools.to_vec()))
    }

    fn stream_request(
        &self,
        request: &ModelTurnRequest,
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        self.requests.lock().unwrap().push(request.clone());
        let events = self.turns.lock().unwrap().pop().unwrap_or_else(|| {
            vec![
                Ok(ModelEvent::TextDelta {
                    text: "fallback".to_string(),
                }),
                Ok(ModelEvent::Usage {
                    usage: Usage::default(),
                }),
                Ok(ModelEvent::StopReason {
                    reason: StopReason::EndTurn,
                }),
                Ok(ModelEvent::Done),
            ]
        });
        Box::pin(futures::stream::iter(events))
    }

    fn model_id(&self) -> &str {
        "scripted-phase3"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            streaming: true,
            tool_calls: true,
            parallel_tool_calls: true,
            images: true,
        }
    }

    fn history_protocol(&self) -> String {
        "fake".to_string()
    }

    fn requires_terminal_event(&self) -> bool {
        true
    }
}

fn text_turn_events(
    text: &str,
    reason: StopReason,
    tokens: u32,
) -> Vec<Result<ModelEvent, ModelError>> {
    vec![
        Ok(ModelEvent::TextDelta {
            text: text.to_string(),
        }),
        Ok(ModelEvent::Usage {
            usage: Usage {
                prompt_tokens: tokens,
                completion_tokens: 0,
                total_tokens: tokens,
                cached_tokens: 0,
                cache_creation_tokens: 0,
            },
        }),
        Ok(ModelEvent::StopReason { reason }),
        Ok(ModelEvent::Done),
    ]
}

fn tool_turn_events(
    calls: Vec<(&str, &str, serde_json::Value)>,
    reason: StopReason,
    tokens: u32,
) -> Vec<Result<ModelEvent, ModelError>> {
    let mut events = Vec::new();
    for (id, name, args) in calls {
        events.push(Ok(ModelEvent::ToolUseStart {
            id: id.to_string(),
            name: name.to_string(),
        }));
        events.push(Ok(ModelEvent::ToolUseDone {
            id: id.to_string(),
            name: name.to_string(),
            args,
        }));
    }
    events.push(Ok(ModelEvent::Usage {
        usage: Usage {
            prompt_tokens: tokens,
            completion_tokens: 0,
            total_tokens: tokens,
            cached_tokens: 0,
            cache_creation_tokens: 0,
        },
    }));
    events.push(Ok(ModelEvent::StopReason { reason }));
    events.push(Ok(ModelEvent::Done));
    events
}

fn engine_with_custom_model(
    workspace: &Workspace,
    policy: ExecutionPolicy,
    model: Box<dyn ModelClient>,
) -> Engine {
    let planned = policy.strategy.is_planned();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(DelegateTool::new()));
    registry.register(Box::new(rove_tools::fs::FsReadTool::new(
        workspace.root.clone(),
    )));
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    registry.register(Box::new(ShellTool::new(workspace.root.clone())));
    Engine::with_workspace(
        model,
        registry,
        ContextManager::new("Test agent".to_string()),
        EngineConfig {
            execution_policy: Some(policy),
            ..EngineConfig::new(12, planned)
        },
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
}

#[tokio::test]
async fn max_tokens_truncated_tool_batch_is_hard_blocked_and_recovers_with_upgraded_limit() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let model = ScriptedModel::new(vec![
        tool_turn_events(
            vec![(
                "t1",
                "write_file",
                serde_json::json!({"path":"blocked.txt","content":"never"}),
            )],
            StopReason::MaxTokens,
            10,
        ),
        tool_turn_events(
            vec![(
                "t2",
                "write_file",
                serde_json::json!({"path":"recovered.txt","content":"ok"}),
            )],
            StopReason::ToolUse,
            10,
        ),
        text_turn_events("recovered tool batch", StopReason::EndTurn, 10),
    ]);
    let engine = engine_with_custom_model(
        &workspace,
        ExecutionPolicy::react_with_model_turns(8),
        Box::new(model.clone()),
    );

    let events = run(&engine).await;

    assert!(
        !workspace.root.join("blocked.txt").exists(),
        "truncated MaxTokens tool batch must produce zero side effects"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("recovered.txt")).unwrap(),
        "ok"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::ToolCallSkipped {
            name,
            status: ToolSkipStatus::Blocked,
            reason,
            ..
        } if name == "write_file" && reason.contains("truncated")
    )));
    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].max_output_tokens, None);
    assert_eq!(requests[1].max_output_tokens, Some(16_384));
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            output: Some(out),
        } if out == "recovered tool batch"
    )));
}

#[tokio::test]
async fn max_tokens_truncated_plain_text_triggers_up_to_two_continuations() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::detect(temp.path()).unwrap();
    let model = ScriptedModel::new(vec![
        text_turn_events("chunk 1", StopReason::MaxTokens, 10),
        text_turn_events("chunk 2", StopReason::MaxTokens, 10),
        text_turn_events("chunk 3", StopReason::MaxTokens, 10),
        text_turn_events("must never be reached", StopReason::EndTurn, 10),
    ]);
    let engine = engine_with_custom_model(
        &workspace,
        ExecutionPolicy::react_with_model_turns(8),
        Box::new(model.clone()),
    );

    let events = run(&engine).await;

    let requests = model.requests();
    assert_eq!(requests.len(), 3, "1 initial turn + max 2 continuations");
    assert_eq!(requests[1].max_output_tokens, Some(16_384));
    assert_eq!(requests[2].max_output_tokens, Some(16_384));
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|m| m.role == Role::User && m.content.contains("Continue the truncated answer"))
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        StreamEvent::LlmMessage { full, .. } if full.contains("must never be reached")
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            output: Some(out),
        } if out == "chunk 3"
    )));
}

#[tokio::test]
async fn stop_hooks_enforce_feedback_prevent_continuation_dedup_and_review_disable() {
    // 1. JSON blocking_feedback up to max 2 attempts.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let stop_script = if cfg!(windows) {
            "exit /b 0"
        } else {
            "c=$(cat .stop_cnt 2>/dev/null || echo 0); c=$((c+1)); echo $c > .stop_cnt; printf '{\"blocking_feedback\":\"issue %s\"}\\n' \"$c\""
        };
        let model = ScriptedModel::new(vec![
            text_turn_events("attempt 1", StopReason::EndTurn, 5),
            text_turn_events("attempt 2", StopReason::EndTurn, 5),
            text_turn_events("attempt 3", StopReason::EndTurn, 5),
            text_turn_events("must never run", StopReason::EndTurn, 5),
        ]);
        let engine = engine_with_custom_model(
            &workspace,
            ExecutionPolicy::react_with_model_turns(8),
            Box::new(model.clone()),
        )
        .with_hooks(
            HookRegistry::default()
                .with_commands(CommandHookConfig {
                    pre_tool: Vec::new(),
                    post_tool: Vec::new(),
                    stop: vec![CommandHook {
                        tools: Vec::new(),
                        command: stop_script.to_string(),
                        timeout_ms: Some(2_000),
                    }],
                })
                .unwrap(),
        );
        let events = run(&engine).await;
        if cfg!(unix) {
            assert_eq!(model.requests().len(), 3, "stop hook caps at 2 retries");
            assert!(
                model.requests()[1]
                    .messages
                    .iter()
                    .any(|m| m.role == Role::User && m.content.contains("issue 1"))
            );
            assert!(
                model.requests()[2]
                    .messages
                    .iter()
                    .any(|m| m.role == Role::User && m.content.contains("issue 2"))
            );
            assert!(events.iter().any(|event| matches!(
                event,
                StreamEvent::ToolCallStarted {
                    hook: Some(h),
                    ..
                } if h.phase == CommandHookPhase::Stop
            )));
        }
    }

    // 2. Non-zero plain-text fallback + dedup stops repeated identical feedback.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let model = ScriptedModel::new(vec![
            text_turn_events("draft 1", StopReason::EndTurn, 5),
            text_turn_events("draft 2", StopReason::EndTurn, 5),
            text_turn_events("must never run", StopReason::EndTurn, 5),
        ]);
        let engine = engine_with_custom_model(
            &workspace,
            ExecutionPolicy::react_with_model_turns(8),
            Box::new(model.clone()),
        )
        .with_hooks(
            HookRegistry::default()
                .with_commands(CommandHookConfig {
                    pre_tool: Vec::new(),
                    post_tool: Vec::new(),
                    stop: vec![CommandHook {
                        tools: Vec::new(),
                        command: "echo duplicate_stop_failure 1>&2 && exit 2".to_string(),
                        timeout_ms: Some(2_000),
                    }],
                })
                .unwrap(),
        );
        let _events = run(&engine).await;
        let requests = model.requests();
        assert_eq!(requests.len(), 2, "duplicate stop feedback must not loop");
        assert!(
            requests[1]
                .messages
                .iter()
                .any(|m| m.role == Role::User && m.content.contains("duplicate_stop_failure"))
        );
    }

    // 3. prevent_continuation stops cleanly even if a steer is queued.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let model = ScriptedModel::new(vec![
            text_turn_events("final answer", StopReason::EndTurn, 5),
            text_turn_events("must never run", StopReason::EndTurn, 5),
        ]);
        let engine = engine_with_custom_model(
            &workspace,
            ExecutionPolicy::react_with_model_turns(8),
            Box::new(model.clone()),
        )
        .with_hooks(
            HookRegistry::default()
                .with_commands(CommandHookConfig {
                    pre_tool: Vec::new(),
                    post_tool: Vec::new(),
                    stop: vec![CommandHook {
                        tools: Vec::new(),
                        command: "printf '{\"prevent_continuation\":true,\"reason\":\"halted by hook\"}\\n'".to_string(),
                        timeout_ms: Some(2_000),
                    }],
                })
                .unwrap(),
        );
        let events = run(&engine).await;
        assert_eq!(model.requests().len(), 1);
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::ModelStatus { status, message }
                if status == "prevent_continuation" && message == "halted by hook"
        )));
    }

    // 4. RunMode::Review disables stop hooks completely.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let model = ScriptedModel::new(vec![
            text_turn_events("review output", StopReason::EndTurn, 5),
            text_turn_events("must never run", StopReason::EndTurn, 5),
        ]);
        let engine = engine_with_custom_model(
            &workspace,
            ExecutionPolicy::react_with_model_turns(8),
            Box::new(model.clone()),
        )
        .with_run_mode(RunMode::Review)
        .with_hooks(
            HookRegistry::default()
                .with_commands(CommandHookConfig {
                    pre_tool: Vec::new(),
                    post_tool: Vec::new(),
                    stop: vec![CommandHook {
                        tools: Vec::new(),
                        command: "echo should_not_run 1>&2 && exit 3".to_string(),
                        timeout_ms: Some(2_000),
                    }],
                })
                .unwrap(),
        );
        let events = run(&engine).await;
        assert_eq!(model.requests().len(), 1);
        assert!(!events.iter().any(|event| matches!(
            event,
            StreamEvent::ToolCallStarted {
                hook: Some(h),
                ..
            } if h.phase == CommandHookPhase::Stop
        )));
    }
}

#[tokio::test]
async fn run_evidence_ledger_records_mutations_and_verification_fresh_stale_failed() {
    for planned in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut turns = vec![
            tool_turn_events(
                vec![(
                    "v1",
                    "run_shell",
                    serde_json::json!({"command":"true test"}),
                )],
                StopReason::ToolUse,
                5,
            ),
            tool_turn_events(
                vec![(
                    "w1",
                    "write_file",
                    serde_json::json!({"path":"a.txt","content":"hello"}),
                )],
                StopReason::ToolUse,
                5,
            ),
            tool_turn_events(
                vec![(
                    "v2",
                    "run_shell",
                    serde_json::json!({"command":"false test"}),
                )],
                StopReason::ToolUse,
                5,
            ),
            text_turn_events("finished", StopReason::EndTurn, 5),
        ];
        if planned {
            turns.insert(
                0,
                text_turn_events(
                    r#"{"goal":"verify evidence","steps":[{"id":"1","title":"run checks"}]}"#,
                    StopReason::EndTurn,
                    5,
                ),
            );
        }
        let policy = ExecutionPolicy::from_max_steps_and_plan_flag(8, planned);
        let model = ScriptedModel::new(turns);
        let engine = engine_with_custom_model(&workspace, policy, Box::new(model));
        let events = run(&engine).await;

        let finalized = events
            .iter()
            .find_map(|event| match event {
                StreamEvent::FinalizationCompleted { record } => Some(record),
                _ => None,
            })
            .expect("FinalizationCompleted emitted");
        assert_eq!(
            finalized.mode,
            if planned {
                FinalizationMode::Deterministic
            } else {
                FinalizationMode::Direct
            }
        );
        let evidence = finalized
            .evidence
            .as_ref()
            .expect("evidence ledger populated");
        assert!(evidence.changes.iter().any(|change| change.path == "a.txt"));
        if cfg!(unix) {
            assert_eq!(evidence.checks.len(), 2);
            assert_eq!(evidence.checks[0].exit_code, Some(0));
            assert_eq!(evidence.checks[0].status, "stale");
            assert_eq!(evidence.checks[1].exit_code, Some(1));
            assert_eq!(evidence.checks[1].status, "failed");
        }
    }
}

struct DelayedApprovalProvider {
    delay: std::time::Duration,
}

#[async_trait]
impl rove_foundation::types::ToolApprovalProvider for DelayedApprovalProvider {
    async fn begin_approval(
        &self,
        _request: rove_foundation::types::ToolApprovalRequest,
    ) -> Result<rove_foundation::types::PendingToolApproval, rove_core::ToolError> {
        let delay = self.delay;
        Ok(rove_foundation::types::PendingToolApproval::new(
            async move {
                tokio::time::sleep(delay).await;
                ApprovalDecision::Approve
            },
        ))
    }
}

#[tokio::test]
async fn shared_budget_pauses_active_time_during_approval_shares_child_and_runs_readonly_tasks() {
    // 1. max_active_time_ms pauses during user approval wait and then fires.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut policy = ExecutionPolicy::react_with_model_turns(8);
        policy.budgets.max_active_time_ms = Some(300);
        policy.budgets.max_wall_time_ms = Some(5_000);
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
        let engine = Engine::with_workspace(
            Box::new(FakeModelClient::with_turns(
                "done".into(),
                vec![
                    write("approved.txt"),
                    FakeTurn::hold("stalled after approval"),
                ],
            )),
            registry,
            ContextManager::new("Test agent".to_string()),
            EngineConfig {
                execution_policy: Some(policy),
                ..EngineConfig::new(8, false)
            },
            workspace.clone(),
            ApprovalPolicy::Ask,
        )
        .with_approval_provider(Arc::new(DelayedApprovalProvider {
            delay: std::time::Duration::from_millis(420),
        }));

        let events = run(&engine).await;
        assert!(
            workspace.root.join("approved.txt").exists(),
            "active time paused during the 420ms approval wait so the write succeeded: {events:#?}"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::RunCompleted {
                reason: TerminationReason::TimeLimit,
                ..
            }
        )));
        let final_budget = events
            .iter()
            .rev()
            .find_map(|event| match event {
                StreamEvent::ExecutionBudgetUpdated { snapshot, .. } => Some(snapshot),
                _ => None,
            })
            .unwrap();
        assert!(final_budget.consumed.user_wait_ms >= 300);
        assert_eq!(
            final_budget
                .exhausted
                .as_ref()
                .map(|exhausted| exhausted.dimension),
            Some(ExecutionBudgetDimension::ActiveTime)
        );
    }

    // 2. Parent + child share turns and tokens in real time.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut policy = ExecutionPolicy::react_with_model_turns(8);
        policy.budgets.max_total_tokens = Some(100);
        let model = ScriptedModel::new(vec![
            tool_turn_events(
                vec![("t1", "task", serde_json::json!({"prompt":"child work"}))],
                StopReason::ToolUse,
                40,
            ),
            text_turn_events("child done", StopReason::EndTurn, 60),
            text_turn_events("must never reach parent turn 2", StopReason::EndTurn, 10),
        ]);
        let engine = engine_with_custom_model(&workspace, policy, Box::new(model.clone()));
        let events = run(&engine).await;
        assert_eq!(
            model.requests().len(),
            2,
            "parent turn 1 (40) + child turn 1 (60) reached max_total_tokens=100; parent turn 2 must be blocked"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::RunCompleted {
                reason: TerminationReason::TokenLimit,
                ..
            }
        )));
    }

    // 3. Parallel read_only: true task calls run read-only and block writes inside child.
    {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        std::fs::write(workspace.root.join("alpha.txt"), "alpha-data").unwrap();
        std::fs::write(workspace.root.join("beta.txt"), "beta-data").unwrap();
        let model = ScriptedModel::new(vec![
            tool_turn_events(
                vec![
                    (
                        "c1",
                        "task",
                        serde_json::json!({"prompt":"read alpha","read_only":true}),
                    ),
                    (
                        "c2",
                        "task",
                        serde_json::json!({"prompt":"read beta","read_only":true}),
                    ),
                ],
                StopReason::ToolUse,
                10,
            ),
            tool_turn_events(
                vec![(
                    "cw1",
                    "write_file",
                    serde_json::json!({"path":"forbidden_ro.txt","content":"no"}),
                )],
                StopReason::ToolUse,
                10,
            ),
            tool_turn_events(
                vec![("cr2", "read_file", serde_json::json!({"path":"beta.txt"}))],
                StopReason::ToolUse,
                10,
            ),
            text_turn_events("child 1 finished", StopReason::EndTurn, 10),
            text_turn_events("child 2 finished", StopReason::EndTurn, 10),
            text_turn_events("both readonly tasks done", StopReason::EndTurn, 10),
        ]);
        let engine = engine_with_custom_model(
            &workspace,
            ExecutionPolicy::react_with_model_turns(10),
            Box::new(model),
        );
        let events = run(&engine).await;
        assert!(
            !workspace.root.join("forbidden_ro.txt").exists(),
            "read_only task must not execute write_file"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::SubagentEvent { event, .. }
                if matches!(event.as_ref(), StreamEvent::ToolCallSkipped { name, .. } if name == "write_file")
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some(out),
            } if out == "both readonly tasks done"
        )));
    }
}
