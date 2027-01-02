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
use rove_tools::memory::{ReadMemoryTopicTool, SaveMemoryTool};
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
        registry.register(Box::new(SaveMemoryTool::new()));
        registry.register(Box::new(ReadMemoryTopicTool::new()));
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
        permissions::set_permissions(
            &directory,
            revision,
            false,
            false,
            false,
            Some(enabled),
            None,
        )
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

fn proposal_args(hit: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "topic":"Database", "content":"Prefer Aurora database", "type":"project",
        "evidence":[{
            "source_ref":hit["source_ref"], "offset":hit["offset"],
            "length":hit["end"].as_u64().unwrap()-hit["offset"].as_u64().unwrap(),
            "text_sha256":hit["text_sha256"]
        }]
    })
}

fn grant_linked(fixture: &Fixture) {
    permissions::set_permissions(
        &fixture.workspace.state_dir.join("memory"),
        0,
        true,
        true,
        true,
        Some(true),
        None,
    )
    .unwrap();
}

async fn search_hit(fixture: &Fixture) -> serde_json::Value {
    let found = Executor::new(&fixture.registry)
        .run(
            &fixture.context(true),
            "session_search",
            serde_json::json!({"query":"Aurora"}),
            CallId::new(),
        )
        .await
        .unwrap();
    serde_json::from_str::<serde_json::Value>(&found.output).unwrap()["results"][0].clone()
}

#[tokio::test]
async fn linked_memory_admission_read_confirmation_and_delete_use_the_real_executor() {
    use rove_state::memory::admission::MemoryStatus;
    use rove_state::memory::durable::{MemoryScope, MemoryType};
    use rove_state::memory::management::{self, ManagedMemoryTopicWrite};

    let fixture = Fixture::new();
    grant_linked(&fixture);
    let hit = search_hit(&fixture).await;
    let executor = Executor::new(&fixture.registry);
    let ctx = fixture.context(true);
    executor
        .run(&ctx, "save_memory", proposal_args(&hit), CallId::new())
        .await
        .unwrap();
    let directory = fixture.workspace.state_dir.join("memory");
    let record = store::MemoryStore::open(&directory)
        .unwrap()
        .read("database")
        .unwrap()
        .unwrap();
    assert_eq!(record.status, MemoryStatus::Candidate);
    assert_eq!(record.evidence_links.len(), 1);
    let read = executor
        .run(
            &ctx,
            "read_memory",
            serde_json::json!({"name":"database"}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(read.output.contains("evidence_links: [{"));
    let confirmed = management::update_memory_topic_for_product_sync(
        &directory,
        ManagedMemoryTopicWrite {
            slug: record.slug,
            title: record.title,
            memory_type: MemoryType::Project,
            scope: MemoryScope::Project,
            confidence: record.confidence,
            description: record.description,
            content: record.content,
            supersedes: None,
            valid_from: None,
            valid_until: None,
            scope_session: None,
            scope_agent: None,
        },
        Some(&record.updated_at),
    )
    .unwrap();
    assert_eq!(confirmed.status, MemoryStatus::Confirmed);
    assert_eq!(
        store::MemoryStore::open(&directory)
            .unwrap()
            .read("database")
            .unwrap()
            .unwrap()
            .evidence_links,
        record.evidence_links
    );
    management::delete_memory_topic_for_product_sync(&directory, "database").unwrap();
    let mut rewritten = proposal_args(&hit);
    rewritten["topic"] = serde_json::json!("Another identity");
    rewritten["content"] = serde_json::json!("A paraphrase from the same deleted source");
    assert_eq!(
        executor
            .run(&ctx, "save_memory", rewritten, CallId::new())
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    assert!(
        store::MemoryStore::open(&directory)
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn evidence_schema_rejects_forged_authority_and_direct_calls_also_validate_hashes_and_budgets()
 {
    let fixture = Fixture::new();
    grant_linked(&fixture);
    let args = proposal_args(&search_hit(&fixture).await);
    let ctx = fixture.context(true);
    let executor = Executor::new(&fixture.registry);
    for name in [
        "session_id",
        "path",
        "role",
        "grant",
        "status",
        "workspace_id",
    ] {
        let mut forged = args.clone();
        forged["evidence"][0][name] = serde_json::json!("forged");
        assert!(
            executor
                .run(&ctx, "save_memory", forged.clone(), CallId::new())
                .await
                .is_err()
        );
        assert!(SaveMemoryTool::new().execute(forged, &ctx).await.is_err());
    }
    let mut variants = Vec::new();
    for (field, value) in [
        ("length", serde_json::json!(0)),
        ("length", serde_json::json!(4097)),
        ("offset", serde_json::json!(65537)),
        ("offset", serde_json::json!(-1)),
        ("text_sha256", serde_json::json!("0".repeat(64))),
        ("source_ref", serde_json::json!("../trace.jsonl")),
    ] {
        let mut invalid = args.clone();
        invalid["evidence"][0][field] = value;
        variants.push(invalid);
    }
    for value in [
        serde_json::json!([]),
        serde_json::json!(null),
        serde_json::json!(vec![args["evidence"][0].clone(); 9]),
    ] {
        let mut invalid = args.clone();
        invalid["evidence"] = value;
        variants.push(invalid);
    }
    for invalid in variants {
        assert!(SaveMemoryTool::new().execute(invalid, &ctx).await.is_err());
    }
    assert_eq!(
        store::MemoryStore::open(&fixture.workspace.state_dir.join("memory"))
            .unwrap()
            .status()
            .unwrap()
            .topics,
        0
    );
}

#[tokio::test]
async fn linked_saves_refuse_missing_authority_revocation_and_a_different_memory_store_binding() {
    let fixture = Fixture::new();
    grant_linked(&fixture);
    let args = proposal_args(&search_hit(&fixture).await);
    let executor = Executor::new(&fixture.registry);
    assert_eq!(
        executor
            .run(
                &fixture.context(false),
                "save_memory",
                args.clone(),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    let directory = fixture.workspace.state_dir.join("memory");
    permissions::set_permissions(&directory, 1, true, true, true, Some(false), None).unwrap();
    assert_eq!(
        executor
            .run(
                &fixture.context(true),
                "save_memory",
                args.clone(),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    permissions::set_permissions(&directory, 2, true, true, false, Some(true), None).unwrap();
    assert_eq!(
        executor
            .run(
                &fixture.context(true),
                "save_memory",
                args.clone(),
                CallId::new()
            )
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    let mut paths = MemoryPaths::from_workspace(&fixture.workspace, 8);
    paths.durable_dir = fixture.workspace.state_dir.join("other-memory");
    let mismatched = runtime_context::runtime_tool_context(
        CallId::new(),
        &fixture.workspace,
        paths,
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    )
    .with_extension(Arc::new(SessionEvidenceSource::new(
        fixture.workspace.clone(),
        directory.clone(),
        fixture.run.session_id,
        fixture.run.run_id,
    )));
    assert_eq!(
        executor
            .run(&mismatched, "save_memory", args, CallId::new())
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    assert_eq!(
        store::MemoryStore::open(&directory)
            .unwrap()
            .status()
            .unwrap()
            .topics,
        0
    );
}

#[tokio::test]
async fn fake_engine_dispatches_linked_memory_without_network_and_trace_less_runs_refuse_it() {
    for durable in [true, false] {
        let fixture = Fixture::new();
        grant_linked(&fixture);
        let args = proposal_args(&search_hit(&fixture).await);
        let model = FakeModelClient::with_turns(
            "done".into(),
            vec![
                FakeTurn::ToolUse {
                    id: "save".into(),
                    name: "save_memory".into(),
                    args,
                },
                FakeTurn::Text("done".into()),
            ],
        );
        let directory = fixture.workspace.state_dir.join("memory");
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
            user_message: "Propose a source-linked memory".into(),
            content_blocks: Vec::new(),
            resume_state: None,
            start_in_plan_mode: false,
        };
        let events = engine
            .run(request, durable.then_some(fixture.run.trace_writer))
            .collect::<Vec<_>>()
            .await;
        if durable {
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, StreamEvent::ToolCallCompleted { .. })),
                "{events:?}"
            );
            assert_eq!(
                store::MemoryStore::open(&directory)
                    .unwrap()
                    .read("database")
                    .unwrap()
                    .unwrap()
                    .evidence_links
                    .len(),
                1
            );
        } else {
            assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCallFailed { error, .. } if error.error_code() == "permission_denied")), "{events:?}");
            assert_eq!(
                store::MemoryStore::open(&directory)
                    .unwrap()
                    .status()
                    .unwrap()
                    .topics,
                0
            );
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
        start_in_plan_mode: false,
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
        start_in_plan_mode: false,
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
        start_in_plan_mode: false,
    };
    let events = engine
        .run(request, Some(fixture.run.trace_writer))
        .collect::<Vec<_>>()
        .await;
    assert!(refused.load(Ordering::SeqCst), "{events:?}");
}

struct ObservedSearch(Arc<AtomicBool>);

struct ObservedSave(Arc<AtomicBool>);

#[async_trait]
impl Tool for ObservedSave {
    fn schema(&self) -> ToolDescriptor {
        SaveMemoryTool::new().schema()
    }

    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput, ToolError> {
        let result = SaveMemoryTool::new().execute(args, ctx).await;
        self.0.store(
            result
                .as_ref()
                .is_err_and(|error| error.error_code() == "permission_denied"),
            Ordering::SeqCst,
        );
        result
    }
}

#[tokio::test]
async fn inline_delegate_cannot_attach_the_parents_evidence_to_a_memory() {
    let mut fixture = Fixture::new();
    grant_linked(&fixture);
    let args = proposal_args(&search_hit(&fixture).await);
    let refused = Arc::new(AtomicBool::new(false));
    fixture.registry = ToolRegistry::new();
    fixture
        .registry
        .register(Box::new(ObservedSave(refused.clone())));
    fixture
        .registry
        .register(Box::new(rove_tools::delegate::DelegateTool::new()));
    let model = FakeModelClient::with_turns(
        "done".into(),
        vec![
            FakeTurn::ToolUse {
                id: "delegate".into(),
                name: "task".into(),
                args: serde_json::json!({"prompt":"Propose a memory"}),
            },
            FakeTurn::ToolUse {
                id: "child-save".into(),
                name: "save_memory".into(),
                args,
            },
            FakeTurn::Text("child completed".into()),
            FakeTurn::Text("parent completed".into()),
        ],
    );
    let directory = fixture.workspace.state_dir.join("memory");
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
        user_message: "Delegate a memory check".into(),
        content_blocks: Vec::new(),
        resume_state: None,
        start_in_plan_mode: false,
    };
    let events = engine
        .run(request, Some(fixture.run.trace_writer))
        .collect::<Vec<_>>()
        .await;
    assert!(refused.load(Ordering::SeqCst), "{events:?}");
    assert_eq!(
        store::MemoryStore::open(&directory)
            .unwrap()
            .status()
            .unwrap()
            .topics,
        0
    );
}

#[tokio::test]
async fn legacy_memory_refuses_links_without_activating_sqlite_or_changing_unlinked_behavior() {
    let fixture = Fixture::new();
    grant_linked(&fixture);
    let args = proposal_args(&search_hit(&fixture).await);
    let directory = fixture.workspace.state_dir.join("memory");
    std::fs::remove_file(directory.join("memory.sqlite")).unwrap();
    std::fs::remove_file(directory.join("SQLITE_AUTHORITY")).unwrap();
    let ctx = fixture.context(true);
    let executor = Executor::new(&fixture.registry);
    assert_eq!(
        executor
            .run(&ctx, "save_memory", args.clone(), CallId::new())
            .await
            .unwrap_err()
            .error_code(),
        "permission_denied"
    );
    assert!(!directory.join("memory.sqlite").exists());
    assert!(!directory.join("topics/database.md").exists());
    let mut unlinked = args;
    unlinked.as_object_mut().unwrap().remove("evidence");
    executor
        .run(&ctx, "save_memory", unlinked, CallId::new())
        .await
        .unwrap();
    assert!(
        std::fs::read_to_string(directory.join("topics/database.md"))
            .unwrap()
            .contains("status: candidate")
    );
    assert!(!directory.join("memory.sqlite").exists());
}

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
