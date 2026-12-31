use async_trait::async_trait;
use futures::StreamExt;
use rove_core::{CallId, ToolRegistry};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig, EngineEnvironmentOptions};
use rove_foundation::environment::{ExecutionEnvironment, local_environment};
use rove_foundation::events::StreamEvent;
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalDecision, ApprovalPolicy, RunId, TerminationReason};
use rove_models::fake::{FakeModelClient, FakeTurn};
use rove_state::memory::paths::MemoryPaths;
use rove_state::state::workspace_checkpoints::WorkspaceCheckpointStore;
use rove_tools::apply_patch::ApplyPatchTool;
use rove_tools::coding::{DeletePathTool, MovePathTool};
use rove_tools::fs::FsReadTool;
use rove_tools::hooks::{HookRegistry, PostRunHook, PostRunHookContext};
use rove_tools::runtime_context::runtime_tool_context_with_environment;
use rove_tools::shell::ShellTool;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn fixture() -> (tempfile::TempDir, Workspace, WorkspaceCheckpointStore) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    std::fs::create_dir(&root).unwrap();
    let workspace = Workspace::open_folder(&root).unwrap();
    let store = WorkspaceCheckpointStore::new(
        &workspace,
        temp.path().canonicalize().unwrap().join("checkpoints"),
    );
    (temp, workspace, store)
}
fn engine(
    workspace: &Workspace,
    store: &WorkspaceCheckpointStore,
    environment: Arc<dyn ExecutionEnvironment>,
    registry: ToolRegistry,
    turns: Vec<FakeTurn>,
) -> Engine {
    Engine::with_workspace_and_approval_decision_and_environment(
        Box::new(FakeModelClient::with_turns("done".into(), turns)),
        registry,
        ContextManager::new("test".into()),
        EngineConfig::new(12, false),
        workspace.clone(),
        EngineEnvironmentOptions {
            approval_policy: ApprovalPolicy::Auto,
            approval_decision: ApprovalDecision::Approve,
            environment,
        },
    )
    .with_hooks(HookRegistry::default())
    .with_workspace_checkpoints(store.clone())
}
async fn observation(
    registry: &ToolRegistry,
    workspace: &Workspace,
    environment: Arc<dyn ExecutionEnvironment>,
    path: &str,
) -> Value {
    let ctx = runtime_tool_context_with_environment(
        CallId::new(),
        workspace,
        MemoryPaths::from_workspace(workspace, 8),
        ApprovalPolicy::Auto,
        None,
        CancellationToken::new(),
        environment,
    );
    let out = registry
        .execute(
            "read_file",
            json!({"path":path,"offset":0,"limit":262144}),
            &ctx,
        )
        .await
        .unwrap();
    serde_json::from_str(&out.content).unwrap()
}
fn call(name: &str, args: Value) -> FakeTurn {
    FakeTurn::ToolUse {
        id: name.into(),
        name: name.into(),
        args,
    }
}

#[tokio::test]
async fn engine_snapshots_builtin_delete_move_patch_and_shell_without_model_checkpoint_calls() {
    let (_temp, workspace, store) = fixture();
    std::fs::write(workspace.root.join("delete.txt"), "delete-before").unwrap();
    std::fs::write(workspace.root.join("move.txt"), "move-before").unwrap();
    std::fs::write(workspace.root.join("shell.txt"), "shell-before").unwrap();
    let environment = local_environment(&workspace);
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    registry.register(Box::new(DeletePathTool));
    registry.register(Box::new(MovePathTool));
    registry.register(Box::new(ApplyPatchTool));
    registry.register(Box::new(ShellTool::with_policy(
        workspace.root.clone(),
        rove_tools::shell::ShellPolicy {
            timeout_ms: 120_000,
            ..Default::default()
        },
    )));
    let delete = observation(&registry, &workspace, environment.clone(), "delete.txt").await;
    let moved = observation(&registry, &workspace, environment.clone(), "move.txt").await;
    let engine = engine(
        &workspace,
        &store,
        environment,
        registry,
        vec![
            call("read_file", json!({"path":"delete.txt"})),
            FakeTurn::ToolUse {
                id: "read-move".into(),
                name: "read_file".into(),
                args: json!({"path":"move.txt"}),
            },
            call(
                "delete_path",
                json!({"path":"delete.txt", "observation_id":delete["observation_id"], "version":delete["version"]}),
            ),
            call(
                "move_path",
                json!({"from":"move.txt", "to":"moved.txt", "observation_id":moved["observation_id"], "version":moved["version"]}),
            ),
            call(
                "apply_patch",
                json!({"patch":"*** Begin Patch\n*** Add File: patch.txt\n+patch-created\n*** End Patch", "observations":[]}),
            ),
            call(
                "run_shell",
                json!({"command": if cfg!(windows) { "Set-Content -Path shell.txt -Value shell-after -Encoding ascii" } else { "echo shell-after > shell.txt" }}),
            ),
            FakeTurn::Text("done".into()),
        ],
    );
    let stream = engine.ask("edit files".into(), None);
    let run = stream.run_id();
    let events: Vec<_> = stream.collect().await;
    assert!(
        matches!(
            events.last(),
            Some(StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                ..
            })
        ),
        "{events:?}"
    );
    assert!(events.iter().any(|event| matches!(event, StreamEvent::ModelStatus {status,..} if status == "workspace_checkpoint_ready")), "{events:?}");
    assert!(!workspace.root.join("delete.txt").exists());
    assert!(!workspace.root.join("move.txt").exists());
    assert!(workspace.root.join("moved.txt").exists());
    assert!(workspace.root.join("patch.txt").exists());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, StreamEvent::ToolCallFailed { .. })),
        "{events:?}"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("shell.txt"))
            .unwrap()
            .trim(),
        "shell-after"
    );
    let restarted = WorkspaceCheckpointStore::new(&workspace, store_directory(&_temp));
    let preview = restarted.preview(run).unwrap();
    restarted.revert(run, &preview.fingerprint).unwrap();
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("shell.txt")).unwrap(),
        "shell-before"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("delete.txt")).unwrap(),
        "delete-before"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("move.txt")).unwrap(),
        "move-before"
    );
    assert!(!workspace.root.join("moved.txt").exists());
    assert!(!workspace.root.join("patch.txt").exists());
}
fn store_directory(temp: &tempfile::TempDir) -> std::path::PathBuf {
    temp.path().canonicalize().unwrap().join("checkpoints")
}

struct ChangeAfterRun;
#[async_trait]
impl PostRunHook for ChangeAfterRun {
    async fn after_run(&self, ctx: &PostRunHookContext<'_>) -> anyhow::Result<()> {
        std::fs::write(ctx.workspace.root.join("hook.txt"), "hook effect")?;
        Ok(())
    }
}
#[tokio::test]
async fn post_run_hook_is_inside_checkpoint_and_ready_precedes_terminal_event() {
    let (_temp, workspace, store) = fixture();
    let engine = engine(
        &workspace,
        &store,
        local_environment(&workspace),
        ToolRegistry::new(),
        vec![FakeTurn::Text("done".into())],
    )
    .with_hooks(HookRegistry::default().with_post_run(Box::new(ChangeAfterRun)));
    let mut stream = engine.ask("answer".into(), None);
    let run = stream.run_id();
    while let Some(event) = stream.next().await {
        if matches!(event, StreamEvent::RunCompleted { .. }) {
            break;
        }
    }
    let preview = store.preview(run).unwrap();
    assert_eq!(preview.changes.len(), 1);
    store.revert(run, &preview.fingerprint).unwrap();
    assert!(!workspace.root.join("hook.txt").exists());
}

#[tokio::test]
async fn dropped_stream_never_seals_or_replays_an_unfinished_turn() {
    let (_temp, workspace, store) = fixture();
    let engine = engine(
        &workspace,
        &store,
        local_environment(&workspace),
        ToolRegistry::new(),
        vec![FakeTurn::hold("held")],
    );
    let mut stream = engine.ask("wait".into(), None);
    let run: RunId = stream.run_id();
    while let Some(event) = stream.next().await {
        if matches!(event, StreamEvent::LlmChunk { .. }) {
            break;
        }
    }
    std::fs::write(workspace.root.join("external.txt"), "during turn").unwrap();
    drop(stream);
    assert!(store.preview(run).is_err());
    assert_eq!(
        std::fs::read_to_string(workspace.root.join("external.txt")).unwrap(),
        "during turn"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn active_background_process_leaves_checkpoint_unavailable_after_terminal_event() {
    use rove_foundation::environment::ProcessRequest;
    use std::collections::BTreeMap;

    let (_temp, workspace, store) = fixture();
    let environment = local_environment(&workspace);
    let process = environment
        .processes()
        .spawn_background(
            ProcessRequest {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "sleep 30".into()],
                cwd: workspace.root.clone(),
                environment: BTreeMap::new(),
                clear_environment: true,
                environment_allowlist: vec!["PATH".into()],
                workspace_sandbox: false,
                timeout_ms: 30_000,
                max_output_bytes: 1024,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let engine = engine(
        &workspace,
        &store,
        environment.clone(),
        ToolRegistry::new(),
        vec![FakeTurn::Text("done".into())],
    );
    let stream = engine.ask("answer".into(), None);
    let run = stream.run_id();
    let events: Vec<_> = stream.collect().await;
    environment
        .processes()
        .terminate_background(&process.process_id)
        .await
        .unwrap();
    assert!(events.iter().any(|event| matches!(event, StreamEvent::ModelStatus {status,..} if status == "workspace_checkpoint_unavailable")), "{events:?}");
    assert!(!events.iter().any(|event| matches!(event, StreamEvent::ModelStatus {status,..} if status == "workspace_checkpoint_ready")));
    assert!(matches!(
        events.last(),
        Some(StreamEvent::RunCompleted { .. })
    ));
    assert!(store.preview(run).is_err());
}
