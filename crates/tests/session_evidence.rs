//! Session evidence permission, dispatch, and Engine binding contracts.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures::StreamExt;
use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput, ToolRegistry};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::events::StreamEvent;
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, CallId, JobId, RunId, SessionId};
use rove_models::{FakeModelClient, FakeTurn, Message};
use rove_state::memory::paths::MemoryPaths;
use rove_state::memory::{permissions, store};
use rove_state::state::session_evidence::SessionEvidenceSource;
use rove_state::state::store::{RunHandle, StateStore};
use rove_state::task_state::RunRequest;
use rove_tools::executor::Executor;
use rove_tools::runtime_context;
use rove_tools::session_evidence::{SessionReadTool, SessionSearchTool};
use tokio_util::sync::CancellationToken;

struct Fixture {
    _temp: tempfile::TempDir,
    workspace: Workspace,
    run: RunHandle,
    registry: ToolRegistry,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let run = StateStore::new(&workspace.state_dir)
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        run.trace_writer
            .append_history(&rove_core::history::HistoryItem::Message(Message::user(
                "Aurora evidence from this session",
            )))
            .unwrap();
        store::migrate_memory(&workspace.state_dir.join("memory"), true).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(SessionSearchTool));
        registry.register(Box::new(SessionReadTool));
        Self {
            _temp: temp,
            workspace,
            run,
            registry,
        }
    }

    fn grant(&self, enabled: bool) {
        let directory = self.workspace.state_dir.join("memory");
        let revision = permissions::read_permissions(&directory)
            .unwrap()
            .unwrap()
            .revision;
        permissions::set_permissions(&directory, revision, false, false, false, Some(enabled))
            .unwrap();
    }

    fn context(&self, bound: bool) -> ToolContext<'_> {
        let context = runtime_context::runtime_tool_context(
            CallId::new(),
            &self.workspace,
            MemoryPaths::from_workspace(&self.workspace, 8),
            ApprovalPolicy::Never,
            None,
            CancellationToken::new(),
        );
        if bound {
            context.with_extension(Arc::new(SessionEvidenceSource::new(
                self.workspace.clone(),
                self.workspace.state_dir.join("memory"),
                self.run.session_id,
                self.run.run_id,
            )))
        } else {
            context
        }
    }
}

#[tokio::test]
async fn registry_executor_rechecks_revocation_and_rejects_model_supplied_scope_or_paths() {
    let fixture = Fixture::new();
    let executor = Executor::new(&fixture.registry);
    let ctx = fixture.context(true);
    let query = serde_json::json!({"query":"Aurora"});
    let denied = executor
        .run(&ctx, "session_search", query.clone(), CallId::new())
        .await
        .unwrap_err();
    assert_eq!(denied.error_code(), "permission_denied");
    fixture.grant(true);
    let found = executor
        .run(&ctx, "session_search", query.clone(), CallId::new())
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&found.output).unwrap();
    let reference = output["results"][0]["source_ref"].as_str().unwrap();
    let read = executor
        .run(
            &ctx,
            "session_read",
            serde_json::json!({"source_ref":reference}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(read.output.contains("Aurora evidence"));
    for extra in [
        "session_id",
        "workspace_id",
        "path",
        "include_parent",
        "grant",
        "source",
    ] {
        let mut args = query.clone();
        args[extra] = serde_json::json!("forged");
        assert!(
            executor
                .run(&ctx, "session_search", args, CallId::new())
                .await
                .is_err()
        );
    }
    for args in [
        serde_json::json!({"source_ref":"../trace.jsonl"}),
        serde_json::json!({"source_ref":reference,"offset":-1}),
        serde_json::json!({"source_ref":reference,"limit":16385}),
    ] {
        assert!(
            executor
                .run(&ctx, "session_read", args, CallId::new())
                .await
                .is_err()
        );
    }
    fixture.grant(false);
    assert_eq!(
        executor
            .run(
                &ctx,
                "session_read",
                serde_json::json!({"source_ref":reference}),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
}

#[tokio::test]
async fn embeddings_and_mismatched_workspaces_cannot_borrow_session_authority() {
    let fixture = Fixture::new();
    fixture.grant(true);
    let executor = Executor::new(&fixture.registry);
    assert_eq!(
        executor
            .run(
                &fixture.context(false),
                "session_search",
                serde_json::json!({"query":"Aurora"}),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    let other = tempfile::tempdir().unwrap();
    let other_workspace = Workspace::open_folder(other.path()).unwrap();
    let forged = fixture
        .context(false)
        .with_extension(Arc::new(SessionEvidenceSource::new(
            other_workspace,
            fixture.workspace.state_dir.join("memory"),
            fixture.run.session_id,
            fixture.run.run_id,
        )));
    assert_eq!(
        executor
            .run(
                &forged,
                "session_search",
                serde_json::json!({"query":"Aurora"}),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
}

#[tokio::test]
async fn actual_engine_binds_only_its_durable_current_session_and_keeps_fake_execution_offline() {
    let fixture = Fixture::new();
    fixture.grant(true);
    let model = FakeModelClient::with_turns(
        "done".into(),
        vec![
            FakeTurn::ToolUse {
                id: "search".into(),
                name: "session_search".into(),
                args: serde_json::json!({"query":"Aurora"}),
            },
            FakeTurn::Text("done".into()),
        ],
    );
    let engine = Engine::with_workspace(
        Box::new(model),
        fixture.registry,
        ContextManager::new("system".into()),
        EngineConfig::new(3, false),
        fixture.workspace.clone(),
        ApprovalPolicy::Never,
    );
    let request = RunRequest {
        session_id: fixture.run.session_id,
        job_id: fixture.run.job_id,
        run_id: fixture.run.run_id,
        user_message: "Find previous evidence".into(),
        content_blocks: Vec::new(),
        resume_state: None,
    };
    let events = engine
        .run(request, Some(fixture.run.trace_writer))
        .collect::<Vec<_>>()
        .await;
    let results = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ToolCallCompleted { result, .. } => Some(&result.output),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "{events:?}");
    assert!(results[0].contains("Aurora evidence"));
}

#[tokio::test]
async fn actual_engine_without_a_trace_cannot_search_an_ambient_session() {
    let fixture = Fixture::new();
    fixture.grant(true);
    let model = FakeModelClient::with_turns(
        "done".into(),
        vec![
            FakeTurn::ToolUse {
                id: "search".into(),
                name: "session_search".into(),
                args: serde_json::json!({"query":"Aurora"}),
            },
            FakeTurn::Text("done".into()),
        ],
    );
    let engine = Engine::with_workspace(
        Box::new(model),
        fixture.registry,
        ContextManager::new("system".into()),
        EngineConfig::new(3, false),
        fixture.workspace,
        ApprovalPolicy::Never,
    );
    let request = RunRequest {
        session_id: fixture.run.session_id,
        job_id: fixture.run.job_id,
        run_id: fixture.run.run_id,
        user_message: "Find evidence".into(),
        content_blocks: Vec::new(),
        resume_state: None,
    };
    let events = engine.run(request, None).collect::<Vec<_>>().await;
    assert!(events.iter().any(|event| matches!(event,StreamEvent::ToolCallFailed{error,..} if error.error_code()=="permission_denied")),"{events:?}");
}

#[tokio::test]
async fn inline_delegates_do_not_inherit_the_parents_session_evidence_authority() {
    let mut fixture = Fixture::new();
    fixture.grant(true);
    let refused = Arc::new(AtomicBool::new(false));
    fixture.registry = ToolRegistry::new();
    fixture
        .registry
        .register(Box::new(ObservedSearch(refused.clone())));
    fixture
        .registry
        .register(Box::new(rove_tools::delegate::DelegateTool::new()));
    let model = FakeModelClient::with_turns(
        "done".into(),
        vec![
            FakeTurn::ToolUse {
                id: "delegate".into(),
                name: "task".into(),
                args: serde_json::json!({"prompt":"Inspect session evidence"}),
            },
            FakeTurn::ToolUse {
                id: "child-search".into(),
                name: "session_search".into(),
                args: serde_json::json!({"query":"Aurora"}),
            },
            FakeTurn::Text("child completed".into()),
            FakeTurn::Text("parent completed".into()),
        ],
    );
    let engine = Engine::with_workspace(
        Box::new(model),
        fixture.registry,
        ContextManager::new("system".into()),
        EngineConfig::new(4, false),
        fixture.workspace,
        ApprovalPolicy::Auto,
    );
    let request = RunRequest {
        session_id: fixture.run.session_id,
        job_id: fixture.run.job_id,
        run_id: fixture.run.run_id,
        user_message: "Delegate a check".into(),
        content_blocks: Vec::new(),
        resume_state: None,
    };
    let events = engine
        .run(request, Some(fixture.run.trace_writer))
        .collect::<Vec<_>>()
        .await;
    assert!(refused.load(Ordering::SeqCst), "{events:?}");
}

struct ObservedSearch(Arc<AtomicBool>);

#[async_trait]
impl Tool for ObservedSearch {
    fn schema(&self) -> ToolDescriptor {
        SessionSearchTool.schema()
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput, ToolError> {
        let result = SessionSearchTool.execute(args, ctx).await;
        self.0.store(
            result
                .as_ref()
                .is_err_and(|error| error.error_code() == "permission_denied"),
            Ordering::SeqCst,
        );
        result
    }
}
