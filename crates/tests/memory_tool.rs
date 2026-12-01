use std::path::Path;

use rove_core::{Tool, ToolError, ToolRegistry};
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, CallId, ToolContext};
use rove_state::memory::durable::{MemoryScope, MemoryType};
use rove_state::memory::durable::{RecallOptions, recall_with_scores_sync};
use rove_state::memory::management::{
    ManagedMemoryTopicWrite, create_memory_topic_for_product_sync,
    delete_memory_topic_for_product_sync, update_memory_topic_for_product_sync,
};
use rove_state::memory::paths::MemoryPaths;
use rove_tools::executor::Executor;
use rove_tools::memory::{
    ReadMemoryTopicTool, SaveMemoryTool, SearchMemoryTool, UpdateMemoryIndexTool,
};
use rove_tools::runtime_context::runtime_tool_context;
use tokio_util::sync::CancellationToken;

fn tool_context(workspace: &Workspace) -> ToolContext<'_> {
    runtime_tool_context(
        CallId::new(),
        workspace,
        MemoryPaths::from_workspace(workspace, 8),
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn sqlite_memory_tools_obey_separate_proposal_and_retrieval_permissions() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let directory = workspace.state_dir.join("memory");
    rove_state::memory::store::migrate_memory(&directory, true).unwrap();
    let ctx = tool_context(&workspace);
    let proposal =
        serde_json::json!({"topic":"Database", "content":"Use Aurora database", "type":"project"});

    let denied = SaveMemoryTool::new()
        .execute(proposal.clone(), &ctx)
        .await
        .unwrap_err();
    assert_eq!(denied.error_code(), "permission_denied");
    rove_state::memory::permissions::set_permissions(&directory, 0, false, false, true, None, None)
        .unwrap();
    SaveMemoryTool::new().execute(proposal, &ctx).await.unwrap();

    let query = serde_json::json!({"query":"Aurora"});
    let denied = SearchMemoryTool::new()
        .execute(query.clone(), &ctx)
        .await
        .unwrap_err();
    assert_eq!(denied.error_code(), "permission_denied");
    let denied = ReadMemoryTopicTool::new()
        .execute(serde_json::json!({"name":"database"}), &ctx)
        .await
        .unwrap_err();
    assert_eq!(denied.error_code(), "permission_denied");

    rove_state::memory::permissions::set_permissions(&directory, 1, false, true, false, None, None)
        .unwrap();
    let search = SearchMemoryTool::new()
        .execute(query.clone(), &ctx)
        .await
        .unwrap();
    assert!(search.content.contains("candidate"));
    assert!(
        ReadMemoryTopicTool::new()
            .execute(serde_json::json!({"name":"database"}), &ctx)
            .await
            .is_ok()
    );
    rove_state::memory::permissions::set_permissions(
        &directory, 2, false, false, false, None, None,
    )
    .unwrap();
    let denied = SearchMemoryTool::new()
        .execute(query, &ctx)
        .await
        .unwrap_err();
    assert_eq!(denied.error_code(), "permission_denied");
    assert!(
        rove_state::memory::management::read_memory_topic_for_product_sync(&directory, "database")
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn sqlite_tools_and_product_reads_share_confirmation_deletion_and_repair() {
    use rove_state::memory::management;
    use rove_state::memory::store;
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let directory = workspace.state_dir.join("memory");
    store::migrate_memory(&directory, true).unwrap();
    rove_state::memory::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    registry.register(Box::new(SearchMemoryTool::new()));
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    let args =
        serde_json::json!({"topic":"Database", "content":"Use Aurora database", "type":"project"});
    executor
        .run(&ctx, "save_memory", args.clone(), CallId::new())
        .await
        .unwrap();
    let result = executor
        .run(
            &ctx,
            "memory_search",
            serde_json::json!({"query":"Aurora"}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(result.output.contains("candidate"));
    assert!(
        recall_with_scores_sync(&workspace, "Aurora", RecallOptions::default())
            .unwrap()
            .is_empty()
    );
    let candidate = management::list_memory_topics_for_product_sync(&directory)
        .unwrap()
        .remove(0);
    let confirmed = management::update_memory_topic_for_product_sync(
        &directory,
        ManagedMemoryTopicWrite {
            slug: "database".into(),
            title: "Database".into(),
            memory_type: MemoryType::Project,
            scope: MemoryScope::Project,
            confidence: 0.7,
            description: String::new(),
            content: "Use Aurora database\n".into(),
            supersedes: None,
            valid_from: None,
            valid_until: None,
            scope_session: None,
            scope_agent: None,
        },
        candidate.updated_at.as_deref(),
    )
    .unwrap();
    assert_eq!(candidate.source_ref, confirmed.source_ref);
    assert_eq!(
        recall_with_scores_sync(&workspace, "Aurora", RecallOptions::default())
            .unwrap()
            .len(),
        1
    );
    assert!(
        executor
            .run(
                &tool_context(&workspace),
                "save_memory",
                args.clone(),
                CallId::new()
            )
            .await
            .is_err()
    );
    // Damaged derived files never replace authoritative content during reads/reindex.
    std::fs::write(directory.join("topics/database.md"), "poisoned view").unwrap();
    let read = executor
        .run(
            &ctx,
            "read_memory",
            serde_json::json!({"name":"database"}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(read.output.contains("Aurora"));
    executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap();
    assert!(
        !std::fs::read_to_string(directory.join("topics/database.md"))
            .unwrap()
            .contains("poisoned")
    );
    management::delete_memory_topic_for_product_sync(&directory, "database").unwrap();
    executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap();
    assert!(
        management::read_memory_topic_for_product_sync(&directory, "database")
            .unwrap()
            .is_none()
    );
    assert!(
        recall_with_scores_sync(&workspace, "Aurora", RecallOptions::default())
            .unwrap()
            .is_empty()
    );
    // Exact excluded evidence cannot reappear under a fresh slug.
    let mut replay = args;
    replay["topic"] = serde_json::json!("Reintroduced");
    assert!(
        executor
            .run(
                &tool_context(&workspace),
                "save_memory",
                replay,
                CallId::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn save_memory_writes_topic_and_index_inside_workspace() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Project Conventions",
                "content": "Run cargo fmt before committing.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.output, "saved memory: project-conventions");

    let topic_path = workspace
        .root
        .join(".rove")
        .join("memory")
        .join("topics")
        .join("project-conventions.md");
    let index_path = workspace
        .root
        .join(".rove")
        .join("memory")
        .join("MEMORY.md");

    let topic = std::fs::read_to_string(topic_path).unwrap();
    assert!(topic.starts_with("---\n"));
    assert!(topic.contains("title: Project Conventions\n"));
    assert!(topic.contains("type: project\n"));
    assert!(topic.contains("source_kind: model_inference\n"));
    assert!(topic.contains("status: candidate\n"));
    assert!(topic.contains("source_ref: tool_call:"));
    assert!(topic.ends_with("Run cargo fmt before committing.\n"));

    let index = std::fs::read_to_string(index_path).unwrap();
    assert!(index.starts_with("# rove Memory\n"));
    assert!(index.contains("[Project Conventions](topics/project-conventions.md)"));
    assert!(index.contains("project memory"));
}

#[tokio::test]
async fn memory_search_surfaces_candidates_without_adding_them_to_prompt_recall() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    registry.register(Box::new(SearchMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Database Adapter",
                "content": "Prefer the Aurora database adapter for integration tests.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap();

    let recall = recall_with_scores_sync(
        &workspace,
        "Aurora database adapter",
        RecallOptions {
            limit: 8,
            type_filter: None,
            visibility: Default::default(),
            user_memory_dir: None,
        },
    )
    .unwrap();
    assert!(recall.is_empty());

    let search = executor
        .run(
            &ctx,
            "memory_search",
            serde_json::json!({ "query": "Aurora database adapter" }),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(search.output.contains("database-adapter"));
    assert!(search.output.contains("status=candidate"));
    assert!(search.output.contains("source=model_inference"));
}

#[tokio::test]
async fn confirmation_preserves_provenance_and_models_cannot_overwrite_or_resurrect() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let memory_dir = workspace.state_dir.join("memory");
    let topic_path = memory_dir.join("topics/database-adapter.md");
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(SearchMemoryTool::new()));
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    let args = serde_json::json!({
        "topic": "Database Adapter", "content": "Prefer the Aurora database adapter.", "type": "project"
    });
    executor
        .run(&ctx, "save_memory", args.clone(), CallId::new())
        .await
        .unwrap();
    let original = std::fs::read_to_string(&topic_path).unwrap();
    let metadata = rove_state::memory::durable::parse_frontmatter(&original);
    let user_write = ManagedMemoryTopicWrite {
        slug: "database-adapter".into(),
        title: "Database Adapter".into(),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.7,
        description: String::new(),
        content: "Prefer the Aurora database adapter.".into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
        scope_session: None,
        scope_agent: None,
    };
    let stale =
        update_memory_topic_for_product_sync(&memory_dir, user_write.clone(), Some("stale"));
    assert!(stale.is_err());
    assert_eq!(std::fs::read_to_string(&topic_path).unwrap(), original);
    let confirmed = update_memory_topic_for_product_sync(
        &memory_dir,
        user_write.clone(),
        metadata.get("updated_at").map(String::as_str),
    )
    .unwrap();
    assert_eq!(
        confirmed.status,
        rove_state::memory::admission::MemoryStatus::Confirmed
    );
    assert_eq!(confirmed.source_ref.as_ref(), metadata.get("source_ref"));
    assert_eq!(
        recall_with_scores_sync(&workspace, "Aurora database", RecallOptions::default())
            .unwrap()
            .len(),
        1
    );
    let before_denial = std::fs::read(&topic_path).unwrap();
    assert!(
        executor
            .run(&ctx, "save_memory", args.clone(), CallId::new())
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&topic_path).unwrap(), before_denial);

    delete_memory_topic_for_product_sync(&memory_dir, "database-adapter").unwrap();
    let tombstone = std::fs::read(&topic_path).unwrap();
    assert!(
        executor
            .run(&ctx, "save_memory", args, CallId::new())
            .await
            .is_err()
    );
    assert!(create_memory_topic_for_product_sync(&memory_dir, user_write).is_err());
    assert_eq!(std::fs::read(&topic_path).unwrap(), tombstone);
    executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap();
    assert!(
        !std::fs::read_to_string(memory_dir.join("MEMORY.md"))
            .unwrap()
            .contains("database-adapter")
    );
    assert!(
        executor
            .run(
                &ctx,
                "read_memory",
                serde_json::json!({"name": "database-adapter"}),
                CallId::new()
            )
            .await
            .is_err()
    );
    let search = executor
        .run(
            &ctx,
            "memory_search",
            serde_json::json!({"query": "Aurora database"}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(!search.output.contains("database-adapter"));
    assert!(
        recall_with_scores_sync(&workspace, "Aurora database", RecallOptions::default())
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn memory_search_and_save_reject_inputs_outside_the_budget() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SearchMemoryTool::new()));
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    for args in [
        serde_json::json!({"query": ""}),
        serde_json::json!({"query": "a".repeat(4097)}),
        serde_json::json!({"query": "database", "limit": 0}),
        serde_json::json!({"query": "database", "limit": 21}),
        serde_json::json!({"query": "database", "limit": "all"}),
        serde_json::json!({"query": "data\nbase"}),
    ] {
        assert!(
            executor
                .run(&ctx, "memory_search", args, CallId::new())
                .await
                .is_err()
        );
    }
    assert!(
        executor
            .run(
                &ctx,
                "save_memory",
                serde_json::json!({
                    "topic": "Oversized", "content": "a".repeat(65537), "type": "project"
                }),
                CallId::new()
            )
            .await
            .is_err()
    );
    assert!(!workspace.state_dir.join("memory").exists());
}

#[tokio::test]
async fn memory_read_and_search_reject_symlinked_evidence() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let memory_dir = workspace.state_dir.join("memory");
    std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
    let outside = workspace.root.join("outside.md");
    std::fs::write(
        &outside,
        "---\nsource: private-provenance\n---\nAurora private body",
    )
    .unwrap();
    if !create_test_file_symlink(&outside, &memory_dir.join("topics/linked.md")) {
        return;
    }
    std::fs::write(
        memory_dir.join("MEMORY.md"),
        "- [Aurora private](topics/linked.md) - reference memory\n",
    )
    .unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(SearchMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    assert!(
        executor
            .run(
                &ctx,
                "read_memory",
                serde_json::json!({"name": "linked"}),
                CallId::new()
            )
            .await
            .is_err()
    );
    let result = executor
        .run(
            &ctx,
            "memory_search",
            serde_json::json!({"query": "Aurora private"}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert!(!result.output.contains("Aurora private"));
    assert!(!result.output.contains("private-provenance"));
}

#[tokio::test]
async fn save_memory_writes_to_configured_workspace_state_dir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mut workspace = Workspace::detect(tmp.path()).unwrap();
    let custom_state_dir = workspace.root.join("custom-state");
    workspace.state_dir = custom_state_dir.clone();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Project Conventions",
                "content": "Run cargo fmt before committing.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.output, "saved memory: project-conventions");
    assert!(
        custom_state_dir
            .join("memory")
            .join("topics")
            .join("project-conventions.md")
            .exists()
    );
    assert!(custom_state_dir.join("memory").join("MEMORY.md").exists());
    assert!(!workspace.root.join(".rove").join("memory").exists());
}

#[tokio::test]
async fn save_memory_writes_to_configured_durable_memory_dir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let durable_dir = workspace.root.join("configured-durable-memory");
    let memory_paths = MemoryPaths {
        session_dir: workspace.state_dir.join("memory").join("sessions"),
        durable_dir: durable_dir.clone(),
        user_durable_dir: None,
        recall_limit: 8,
    };

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = runtime_tool_context(
        CallId::new(),
        &workspace,
        memory_paths,
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    );

    let result = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Project Conventions",
                "content": "Run cargo fmt before committing.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.output, "saved memory: project-conventions");
    assert!(
        durable_dir
            .join("topics")
            .join("project-conventions.md")
            .exists()
    );
    assert!(durable_dir.join("MEMORY.md").exists());
    assert!(!workspace.state_dir.join("memory").exists());
}

#[tokio::test]
async fn save_memory_rejects_unsafe_topic_without_writing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "../outside",
                "content": "must not escape",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidInput { reason } if reason.contains("safe topic")
    ));
    assert!(!workspace.root.join("outside.md").exists());
    assert!(!workspace.root.join(".rove").join("memory").exists());
}

#[tokio::test]
async fn save_memory_rejects_a_symlinked_topic_without_writing_outside() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let memory_dir = workspace.root.join(".rove").join("memory");
    let topics_dir = memory_dir.join("topics");
    std::fs::create_dir_all(&topics_dir).unwrap();
    let outside = workspace.root.join("outside-topic.md");
    std::fs::write(&outside, "outside must stay unchanged").unwrap();
    if !create_test_file_symlink(&outside, &topics_dir.join("project-conventions.md")) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let error = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Project Conventions",
                "content": "Run cargo fmt before committing.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        ToolError::ExecutionFailed { reason } if reason.contains("regular file")
    ));
    assert_eq!(
        std::fs::read_to_string(outside).unwrap(),
        "outside must stay unchanged"
    );
    assert!(!memory_dir.join("MEMORY.md").exists());
}

#[tokio::test]
async fn save_memory_rejects_secret_content_without_writing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Deployment Token",
                "content": "API key sk-test-secret should never be stored.",
                "type": "project"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidInput { reason } if reason.contains("must not contain secrets")
    ));
    assert!(!workspace.root.join(".rove").join("memory").exists());
}

#[tokio::test]
async fn save_memory_rejects_transient_content_without_writing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Temporary Debug Output",
                "content": "Short-term log output from /tmp/current-run.log",
                "type": "reference"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidInput { reason } if reason.contains("stable long-term facts")
    ));
    assert!(!workspace.root.join(".rove").join("memory").exists());
}

#[tokio::test]
async fn save_memory_keeps_index_within_hard_limits() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    for topic in 0..205 {
        executor
            .run(
                &ctx,
                "save_memory",
                serde_json::json!({
                    "topic": format!("topic {topic:03}"),
                    "content": "short durable memory",
                    "type": "reference"
                }),
                CallId::new(),
            )
            .await
            .unwrap();
    }

    let index_path = workspace
        .root
        .join(".rove")
        .join("memory")
        .join("MEMORY.md");
    let index = std::fs::read_to_string(index_path).unwrap();

    assert!(index.lines().count() <= 200);
    assert!(index.len() <= 25_000);
}

#[tokio::test]
async fn reindex_memory_rebuilds_index_from_existing_topics() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let topics_dir = workspace.root.join(".rove").join("memory").join("topics");
    std::fs::create_dir_all(&topics_dir).unwrap();
    std::fs::write(
        topics_dir.join("manual-topic.md"),
        "---\ntitle: Manual Topic\ntype: user\ncreated_at: 2026-05-23T00:00:00Z\nupdated_at: 2026-05-23T00:00:00Z\n---\n\nManual durable fact.\n",
    )
    .unwrap();
    std::fs::write(
        workspace
            .root
            .join(".rove")
            .join("memory")
            .join("MEMORY.md"),
        "# stale\n",
    )
    .unwrap();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap();

    assert_eq!(result.output, "updated memory index");
    let index = std::fs::read_to_string(
        workspace
            .root
            .join(".rove")
            .join("memory")
            .join("MEMORY.md"),
    )
    .unwrap();
    assert!(index.starts_with("# rove Memory\n"));
    assert!(index.contains("[Manual Topic](topics/manual-topic.md)"));
    assert!(index.contains("user memory"));
}

#[tokio::test]
async fn reindex_memory_rejects_symlinked_topics_without_replacing_the_index() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let memory_dir = workspace.root.join(".rove").join("memory");
    let topics_dir = memory_dir.join("topics");
    std::fs::create_dir_all(&topics_dir).unwrap();
    let original_index = "# original index\n";
    std::fs::write(memory_dir.join("MEMORY.md"), original_index).unwrap();
    let outside = workspace.root.join("outside-topic.md");
    std::fs::write(&outside, "outside must stay unchanged").unwrap();
    if !create_test_file_symlink(&outside, &topics_dir.join("linked.md")) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let error = executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        ToolError::ExecutionFailed { reason } if reason.contains("regular file")
    ));
    assert_eq!(
        std::fs::read_to_string(memory_dir.join("MEMORY.md")).unwrap(),
        original_index
    );
    assert_eq!(
        std::fs::read_to_string(outside).unwrap(),
        "outside must stay unchanged"
    );
}

#[tokio::test]
async fn reindex_memory_rejects_a_symlinked_index_without_writing_outside() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let memory_dir = workspace.root.join(".rove").join("memory");
    std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
    let outside = workspace.root.join("outside-index.md");
    std::fs::write(&outside, "outside index must stay unchanged").unwrap();
    if !create_test_file_symlink(&outside, &memory_dir.join("MEMORY.md")) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let error = executor
        .run(&ctx, "reindex_memory", serde_json::json!({}), CallId::new())
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        ToolError::ExecutionFailed { reason } if reason.contains("regular file")
    ));
    assert_eq!(
        std::fs::read_to_string(outside).unwrap(),
        "outside index must stay unchanged"
    );
}

#[tokio::test]
async fn read_memory_reads_only_named_topic() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let topics_dir = workspace.root.join(".rove").join("memory").join("topics");
    std::fs::create_dir_all(&topics_dir).unwrap();
    std::fs::write(
        topics_dir.join("project-conventions.md"),
        "---\ntitle: Project Conventions\ntype: project\ncreated_at: 2026-05-23T00:00:00Z\nupdated_at: 2026-05-23T00:00:00Z\n---\n\nRead this durable topic.\n",
    )
    .unwrap();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "read_memory",
            serde_json::json!({"name": "Project Conventions"}),
            CallId::new(),
        )
        .await
        .unwrap();

    assert!(result.output.starts_with("---\n"));
    assert!(result.output.contains("title: Project Conventions\n"));
    assert!(result.output.contains("Read this durable topic."));
}

#[tokio::test]
async fn read_memory_rejects_unsafe_name() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "read_memory",
            serde_json::json!({"name": "../outside"}),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidInput { reason } if reason.contains("safe topic")
    ));
}

#[cfg(unix)]
fn create_test_file_symlink(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(windows)]
fn create_test_file_symlink(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
}
