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
