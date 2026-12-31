//! Scope enforcement end to end: session- and agent-scoped memory bind at
//! write time to runtime identity the model never supplies, recall and tool
//! reads filter compositionally, foreign-bound memory never reaches a run,
//! and an operator narrowing mid-run projects out of the next prompt through
//! the same invalidation machinery deletion uses.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;

use rove_core::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, CallId, ToolDescriptor};
use rove_models::fake::{FakeModelClient, FakeTurn};
use rove_state::memory::durable::{MemoryScope, MemoryType, RecallOptions, ScopeVisibility};
use rove_state::memory::durable::{read_topic_for_model_sync, recall_with_scores_from_dir_sync};
use rove_state::memory::invalidation::{capture_memory_snapshot, probe_memory_backend};
use rove_state::memory::management::{
    ManagedMemoryTopicWrite, list_memory_topics_for_product_sync,
    update_memory_topic_for_product_sync,
};
use rove_state::memory::permissions;
use rove_state::memory::store::{MemoryStore, migrate_memory};
use rove_tools::executor::Executor;
use rove_tools::memory::{ReadMemoryTopicTool, SaveMemoryTool};
use rove_tools::runtime_context::runtime_tool_context;
use tokio_util::sync::CancellationToken;

fn product_write(slug: &str, content: &str) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: slug.into(),
        title: slug.into(),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.8,
        description: String::new(),
        content: content.into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
        scope_session: None,
        scope_agent: None,
    }
}

fn fixture() -> (tempfile::TempDir, Workspace, std::path::PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::open_folder(tmp.path()).unwrap();
    let directory = workspace.state_dir.join("memory");
    migrate_memory(&directory, true).unwrap();
    permissions::set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    (tmp, workspace, directory)
}

fn scoped_write(
    slug: &str,
    content: &str,
    scope: MemoryScope,
    scope_session: Option<&str>,
    scope_agent: Option<&str>,
) -> ManagedMemoryTopicWrite {
    let mut write = product_write(slug, content);
    write.scope = scope;
    write.scope_session = scope_session.map(str::to_string);
    write.scope_agent = scope_agent.map(str::to_string);
    write
}

// ── Write-time binding through the save_memory tool ─────────────────────

#[tokio::test]
async fn save_memory_binds_scope_identity_from_the_run_context_never_the_model() {
    let (_tmp, workspace, directory) = fixture();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let visibility = ScopeVisibility {
        session_id: Some("session-run-1".to_string()),
        agent: Some("builtin:legacy".to_string()),
        unrestricted: false,
    };
    let make_ctx = || {
        runtime_tool_context(
            CallId::new(),
            &workspace,
            rove_state::memory::paths::MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Never,
            None,
            CancellationToken::new(),
        )
        .with_extension(Arc::new(visibility.clone()))
    };

    // A foreign binding supplied as a tool argument is not even part of the
    // schema; what lands is the runtime identity regardless.
    executor
        .run(
            &make_ctx(),
            "save_memory",
            serde_json::json!({
                "topic": "own-note",
                "content": "zephyrine session detail",
                "type": "project",
                "scope": "session",
                "scope_session": "session-foreign-forgery",
            }),
            CallId::new(),
        )
        .await
        .unwrap();
    executor
        .run(
            &make_ctx(),
            "save_memory",
            serde_json::json!({
                "topic": "agent-note",
                "content": "zephyrine agent detail",
                "type": "feedback",
                "scope": "agent",
            }),
            CallId::new(),
        )
        .await
        .unwrap();

    let topics = list_memory_topics_for_product_sync(&directory).unwrap();
    let own = topics
        .iter()
        .find(|topic| topic.slug == "own-note")
        .unwrap();
    assert_eq!(
        own.scope_session.as_deref(),
        Some("session-run-1"),
        "the runtime binds the run's session, not the model's argument"
    );
    let agent = topics
        .iter()
        .find(|topic| topic.slug == "agent-note")
        .unwrap();
    assert_eq!(agent.scope_agent.as_deref(), Some("builtin:legacy"));
}

#[tokio::test]
async fn save_memory_refuses_a_bound_scope_when_the_identity_is_unavailable() {
    let (_tmp, workspace, _directory) = fixture();
    // No visibility extension at all: an identityless host. Session- and
    // agent-scoped writes must refuse rather than write a record that would
    // be fail-closed invisible everywhere.
    let ctx = runtime_tool_context(
        CallId::new(),
        &workspace,
        rove_state::memory::paths::MemoryPaths::from_workspace(&workspace, 8),
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    );
    for scope in ["session", "agent"] {
        let error = SaveMemoryTool::new()
            .execute(
                serde_json::json!({
                    "topic": format!("unbound-{scope}"),
                    "content": "content here",
                    "type": "project",
                    "scope": scope,
                }),
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.error_code(),
            "invalid_input",
            "a bound scope without runtime identity is refused: {error:?}"
        );
    }
    // Project scope needs no binding and still works.
    SaveMemoryTool::new()
        .execute(
            serde_json::json!({
                "topic": "plain-project",
                "content": "content here",
                "type": "project",
                "scope": "project",
            }),
            &ctx,
        )
        .await
        .unwrap();
}

// ── Direct-read enforcement ─────────────────────────────────────────────

#[test]
fn read_memory_treats_foreign_bound_records_as_absent() {
    let (_tmp, _workspace, directory) = fixture();
    {
        let mut store = MemoryStore::open(&directory).unwrap();
        store
            .write_user(
                scoped_write(
                    "foreign-note",
                    "zephyrine foreign body",
                    MemoryScope::Session,
                    Some("session-foreign"),
                    None,
                ),
                true,
                None,
            )
            .unwrap();
    }
    // The model-facing read path hides it from every other session exactly
    // like a tombstone — same outcome, no existence leak with a denial.
    let foreign = read_topic_for_model_sync(
        &directory,
        "foreign-note",
        &ScopeVisibility {
            session_id: Some("session-mine".to_string()),
            agent: None,
            unrestricted: false,
        },
    )
    .unwrap();
    assert!(foreign.is_none(), "foreign-bound memory reads as absent");
    let owner = read_topic_for_model_sync(
        &directory,
        "foreign-note",
        &ScopeVisibility {
            session_id: Some("session-foreign".to_string()),
            agent: None,
            unrestricted: false,
        },
    )
    .unwrap();
    assert!(owner.is_some(), "the owning session still reads it");
}

// ── End-to-end run-level enforcement ────────────────────────────────────

/// Test-only operator stand-in: confirms the run's own candidate mid-run and
/// narrows a project-scoped memory to a foreign session — the two actions a
/// concurrent Settings user would take between turns.
struct OperatorActTool {
    memory_dir: std::path::PathBuf,
}

#[async_trait]
impl Tool for OperatorActTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "operator_act".to_string(),
            description: "test fixture".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            destructive: false,
            parallel_safe: false,
            interactive: false,
            capability_id: None,
            capability: None,
        }
    }

    async fn execute(
        &self,
        _args: serde_json::Value,
        _ctx: &ToolContext<'_>,
    ) -> Result<ToolOutput, ToolError> {
        let memory_dir = self.memory_dir.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            // Confirm the candidate the run just saved, preserving its scope
            // and binding — exactly what the web confirmation does.
            let candidate = list_memory_topics_for_product_sync(&memory_dir)?
                .into_iter()
                .find(|topic| topic.slug == "own-note")
                .expect("the run saved own-note by now");
            let mut write = product_write("own-note", "zephyrine own session detail");
            write.scope = MemoryScope::Session;
            write.scope_session = candidate.scope_session.clone();
            update_memory_topic_for_product_sync(
                &memory_dir,
                write,
                candidate.updated_at.as_deref(),
            )?;
            // Narrow the established project memory to a foreign session.
            let narrowing = list_memory_topics_for_product_sync(&memory_dir)?
                .into_iter()
                .find(|topic| topic.slug == "shared-rules")
                .expect("shared-rules exists");
            let mut narrowed = product_write("shared-rules", "zephyrine shared conventions");
            narrowed.scope = MemoryScope::Session;
            narrowed.scope_session = Some("session-foreign".to_string());
            update_memory_topic_for_product_sync(
                &memory_dir,
                narrowed,
                narrowing.updated_at.as_deref(),
            )?;
            Ok(())
        })
        .await
        .map_err(|_| ToolError::ExecutionFailed {
            reason: "operator task failed".into(),
        })?
        .map_err(|error| ToolError::ExecutionFailed {
            reason: error.to_string(),
        })?;
        Ok(ToolOutput::text("acted"))
    }
}

struct RecordingModel {
    inner: FakeModelClient,
    prompts: Arc<Mutex<Vec<Vec<rove_models::Message>>>>,
}

impl rove_models::ModelClient for RecordingModel {
    fn stream(
        &self,
        messages: &[rove_models::Message],
        tools: &[rove_models::ModelToolSchema],
    ) -> futures::stream::BoxStream<'_, Result<rove_models::ModelEvent, rove_models::ModelError>>
    {
        self.prompts
            .lock()
            .expect("prompt recorder poisoned")
            .push(messages.to_vec());
        self.inner.stream(messages, tools)
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn capabilities(&self) -> rove_models::ProviderCapabilities {
        self.inner.capabilities()
    }

    fn requires_terminal_event(&self) -> bool {
        self.inner.requires_terminal_event()
    }
}

fn prompt_text(messages: &[rove_models::Message]) -> String {
    messages
        .iter()
        .map(|message| message.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn scope_enforcement_holds_across_a_live_run() {
    let (_tmp, workspace, memory_dir) = fixture();
    {
        let mut store = MemoryStore::open(&memory_dir).unwrap();
        // A project-scoped memory the run starts with…
        store
            .write_user(
                product_write("shared-rules", "zephyrine shared conventions"),
                true,
                None,
            )
            .unwrap();
        // …and one already bound to a foreign session, which must never
        // reach this run at all.
        store
            .write_user(
                scoped_write(
                    "foreign-note",
                    "zephyrine foreign session detail",
                    MemoryScope::Session,
                    Some("session-foreign"),
                    None,
                ),
                true,
                None,
            )
            .unwrap();
    }

    let prompts = Arc::new(Mutex::new(Vec::new()));
    let fake = FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            // Turn 1: save a session-scoped memory and trigger the operator.
            FakeTurn::ToolBatch(vec![
                (
                    "tc1".to_string(),
                    "save_memory".to_string(),
                    serde_json::json!({
                        "topic": "own-note",
                        "content": "zephyrine own session detail",
                        "type": "project",
                        "scope": "session",
                    }),
                ),
                (
                    "tc2".to_string(),
                    "operator_act".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            // Turn 2: finish; the assertions happen on the recorded prompts.
            FakeTurn::Text("done".to_string()),
        ],
    );
    let model = RecordingModel {
        inner: fake,
        prompts: Arc::clone(&prompts),
    };

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(OperatorActTool {
        memory_dir: memory_dir.clone(),
    }));
    let engine = Engine::with_workspace(
        Box::new(model),
        registry,
        ContextManager::new("You are a test agent.".to_string()),
        EngineConfig::new(6, false),
        workspace.clone(),
        ApprovalPolicy::Auto,
    );

    let stream = engine.ask("tell me about zephyrine".to_string(), None);
    futures::pin_mut!(stream);
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    drop(events);

    let prompts = prompts.lock().expect("prompt recorder poisoned");
    assert!(prompts.len() >= 2, "expected at least two model turns");

    // Turn 1: automatic recall carries the project memory but never the
    // foreign-bound one — scope filtering is compositional at selection.
    let first = prompt_text(&prompts[0]);
    assert!(
        first.contains("zephyrine shared conventions"),
        "project memory recalls at run start: {first}"
    );
    assert!(
        !first.contains("zephyrine foreign session detail"),
        "foreign-bound memory never reaches the run: {first}"
    );

    // Later turns: the operator narrowed shared-rules to a foreign session,
    // so the section repair must drop it; the run's own session memory —
    // bound to this run's session by the runtime, confirmed mid-run — is
    // exactly what the injection path adds.
    let later = prompts[1..]
        .iter()
        .map(|messages| prompt_text(messages))
        .collect::<Vec<_>>()
        .join("\n---\n");
    assert!(
        !later.contains("zephyrine shared conventions"),
        "narrowed-away memory leaves the prompt at the next turn: {later}"
    );
    assert!(
        later.contains("zephyrine own session detail"),
        "the run sees its own session memory once confirmed: {later}"
    );
    assert!(
        !later.contains("zephyrine foreign session detail"),
        "foreign memory stays out for the whole run: {later}"
    );
}

// ── Legacy file-mode parity ─────────────────────────────────────────────

#[test]
fn legacy_file_mode_enforces_scope_visibility_in_recall_and_reads() {
    // No SQLite migration: the plain Markdown backend. Scope enforcement is
    // access control, so it cannot be part of the documented legacy
    // degradation — the operator must not lose isolation by not migrating.
    let tmp = tempfile::TempDir::new().unwrap();
    let memory_dir = tmp.path().join("memory");
    let topics_dir = memory_dir.join("topics");
    std::fs::create_dir_all(&topics_dir).unwrap();
    std::fs::write(
        topics_dir.join("foreign-note.md"),
        "---\ntitle: foreign\nscope: session\nscope_session: session-foreign\nstatus: confirmed\nconfidence: 0.9\ndescription: x\ncreated_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n---\nzephyrine foreign body\n",
    )
    .unwrap();
    std::fs::write(
        topics_dir.join("shared-note.md"),
        "---\ntitle: shared\nscope: project\nstatus: confirmed\nconfidence: 0.9\ndescription: x\ncreated_at: 2026-01-01T00:00:00Z\nupdated_at: 2026-01-01T00:00:00Z\n---\nzephyrine shared body\n",
    )
    .unwrap();
    std::fs::write(
        memory_dir.join("MEMORY.md"),
        "# rove Memory\n\n- [foreign](topics/foreign-note.md) - x\n- [shared](topics/shared-note.md) - x\n",
    )
    .unwrap();

    let foreign_caller = ScopeVisibility {
        session_id: Some("session-mine".to_string()),
        agent: None,
        unrestricted: false,
    };
    let hits = recall_with_scores_from_dir_sync(
        &memory_dir,
        "zephyrine",
        RecallOptions {
            type_filter: None,
            limit: 8,
            visibility: foreign_caller.clone(),
            user_memory_dir: None,
        },
    )
    .unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].slug, "shared-note");
    assert!(
        read_topic_for_model_sync(&memory_dir, "foreign-note", &foreign_caller)
            .unwrap()
            .is_none(),
        "legacy reads hide foreign-bound topics as absent"
    );

    let owner = ScopeVisibility {
        session_id: Some("session-foreign".to_string()),
        agent: None,
        unrestricted: false,
    };
    let hits = recall_with_scores_from_dir_sync(
        &memory_dir,
        "zephyrine",
        RecallOptions {
            type_filter: None,
            limit: 8,
            visibility: owner.clone(),
            user_memory_dir: None,
        },
    )
    .unwrap();
    assert_eq!(hits.len(), 2, "the owning session sees both in legacy mode");
}

// ── User-level store composition ────────────────────────────────────────

fn user_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let directory = tmp.path().join("user-memory");
    migrate_memory(&directory, true).unwrap();
    permissions::set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    (tmp, directory)
}

fn write_confirmed(directory: &std::path::Path, slug: &str, content: &str) {
    MemoryStore::open(directory)
        .unwrap()
        .write_user(product_write(slug, content), true, None)
        .unwrap();
}

fn composed_recall(
    workspace_dir: &std::path::Path,
    user_dir: &std::path::Path,
    query: &str,
    limit: usize,
) -> Vec<String> {
    recall_with_scores_from_dir_sync(
        workspace_dir,
        query,
        RecallOptions {
            type_filter: None,
            limit,
            visibility: ScopeVisibility::anonymous(),
            user_memory_dir: Some(user_dir.to_path_buf()),
        },
    )
    .unwrap()
    .into_iter()
    .map(|hit| hit.slug)
    .collect()
}

#[test]
fn user_store_recall_composition_orders_shadows_and_shares_the_limit() {
    let (_tmp, _workspace, workspace_dir) = fixture();
    let (_user_tmp, user_dir) = user_fixture();
    write_confirmed(&workspace_dir, "ws-one", "zephyrine workspace one");
    write_confirmed(&workspace_dir, "ws-two", "zephyrine workspace two");
    write_confirmed(&user_dir, "user-fact", "zephyrine user generalization");

    // Workspace hits first, user hits after, never score-interleaved.
    let slugs = composed_recall(&workspace_dir, &user_dir, "zephyrine", 8);
    assert_eq!(slugs, vec!["ws-one", "ws-two", "user-fact"], "{slugs:?}");

    // The shared limit binds across both stores: the user hit never takes a
    // slot the workspace claimed.
    let slugs = composed_recall(&workspace_dir, &user_dir, "zephyrine", 2);
    assert_eq!(slugs, vec!["ws-one", "ws-two"], "{slugs:?}");
    let slugs = composed_recall(&workspace_dir, &user_dir, "zephyrine", 1);
    assert_eq!(slugs, vec!["ws-one"], "{slugs:?}");

    // Workspace shadows by slug: the same slug in both stores appears once,
    // as the workspace record.
    write_confirmed(&user_dir, "ws-one", "zephyrine user copy of the same slug");
    let hits = recall_with_scores_from_dir_sync(
        &workspace_dir,
        "zephyrine",
        RecallOptions {
            type_filter: None,
            limit: 8,
            visibility: ScopeVisibility::anonymous(),
            user_memory_dir: Some(user_dir.clone()),
        },
    )
    .unwrap();
    assert_eq!(
        hits.iter().filter(|hit| hit.slug == "ws-one").count(),
        1,
        "the shadowed slug appears exactly once"
    );
    let shadowing = hits.iter().find(|hit| hit.slug == "ws-one").unwrap();
    let snippet = shadowing.snippet.as_deref().unwrap_or_default();
    assert!(
        snippet.contains("workspace one"),
        "the workspace copy shadows the user copy: {snippet}"
    );
}

#[test]
fn user_store_recall_grant_revocation_silently_removes_user_hits_only() {
    let (_tmp, _workspace, workspace_dir) = fixture();
    let (_user_tmp, user_dir) = user_fixture();
    write_confirmed(&workspace_dir, "ws-fact", "zephyrine workspace fact");
    write_confirmed(&user_dir, "user-fact", "zephyrine user fact");

    // One switch retracts user memory from recall in every workspace at
    // once — the silence IS the revocation, not an error.
    permissions::set_permissions(&user_dir, 1, false, true, true, None, None).unwrap();
    let slugs = composed_recall(&workspace_dir, &user_dir, "zephyrine", 8);
    assert_eq!(
        slugs,
        vec!["ws-fact"],
        "the user grant revocation removes only user hits: {slugs:?}"
    );

    // A missing or uninitialized user store composes nothing rather than
    // failing workspace recall.
    let uninitialized = tempfile::TempDir::new().unwrap();
    let slugs = composed_recall(
        &workspace_dir,
        &uninitialized.path().join("never-created"),
        "zephyrine",
        8,
    );
    assert_eq!(slugs, vec!["ws-fact"], "{slugs:?}");
}

#[test]
fn user_store_reads_fall_back_only_when_the_workspace_store_lacks_the_slug() {
    let (_tmp, _workspace, workspace_dir) = fixture();
    let (_user_tmp, user_dir) = user_fixture();
    write_confirmed(&workspace_dir, "ws-only", "zephyrine workspace body");
    write_confirmed(&user_dir, "user-only", "zephyrine user body");
    write_confirmed(&user_dir, "both-stores", "zephyrine user version");
    write_confirmed(&workspace_dir, "both-stores", "zephyrine workspace version");

    let visibility = ScopeVisibility::anonymous();
    let hit = read_topic_for_model_sync(&workspace_dir, "user-only", &visibility).unwrap();
    assert!(
        hit.is_none(),
        "without the user dir the workspace read knows nothing of user-only"
    );

    // The compositional read helper resolves through both stores: absent in
    // the workspace falls back to the user copy, present in both reads the
    // workspace copy.
    let user_hit = rove_state::memory::durable::read_topic_with_user_fallback_sync(
        &workspace_dir,
        "user-only",
        &visibility,
        Some(&user_dir),
    )
    .unwrap()
    .expect("user-only resolves through the user store");
    assert!(user_hit.contains("user body"), "{user_hit}");

    let both = rove_state::memory::durable::read_topic_with_user_fallback_sync(
        &workspace_dir,
        "both-stores",
        &visibility,
        Some(&user_dir),
    )
    .unwrap()
    .expect("both-stores resolves");
    assert!(
        both.contains("workspace version"),
        "the workspace copy wins the read: {both}"
    );
}

#[test]
fn user_store_epoch_drives_the_invalidation_probe_and_snapshot() {
    let (_tmp, _workspace, workspace_dir) = fixture();
    let (_user_tmp, user_dir) = user_fixture();
    write_confirmed(&user_dir, "user-fact", "zephyrine user fact");

    let before = probe_memory_backend(&workspace_dir, Some(&user_dir)).unwrap();
    write_confirmed(&user_dir, "user-fact-two", "zephyrine second user fact");
    let after = probe_memory_backend(&workspace_dir, Some(&user_dir)).unwrap();
    assert_ne!(
        before, after,
        "a user-store write advances the probe exactly like a workspace write"
    );

    // Snapshot composition: the user hit joins the recall refresh, and
    // revoking the user store's recall grant retracts it mid-run through the
    // same machinery a workspace revocation uses.
    let visibility = ScopeVisibility::anonymous();
    let snapshot =
        capture_memory_snapshot(&workspace_dir, "zephyrine", 8, &visibility, Some(&user_dir))
            .unwrap();
    let slugs: Vec<_> = snapshot
        .recall_hits
        .iter()
        .map(|hit| hit.slug.clone())
        .collect();
    assert!(
        slugs.contains(&"user-fact".to_string()) && slugs.contains(&"user-fact-two".to_string()),
        "user hits participate in the prompt refresh: {slugs:?}"
    );
    assert!(
        snapshot.is_live("user-fact"),
        "liveness unions across stores"
    );

    permissions::set_permissions(&user_dir, 1, false, true, true, None, None).unwrap();
    let revoked =
        capture_memory_snapshot(&workspace_dir, "zephyrine", 8, &visibility, Some(&user_dir))
            .unwrap();
    assert!(
        revoked.recall_hits.is_empty(),
        "the user recall revocation empties composed recall in one switch"
    );
    assert!(
        revoked.tool_retrieval_allowed(),
        "retrieval is allowed in both stores, so the intersection stands"
    );

    // Retrieval grants DO intersect: revoking retrieval in the user store
    // redacts user-store reads even while the workspace grant stands — the
    // conservative over-redaction the projection cannot split per store.
    permissions::set_permissions(&user_dir, 2, false, false, true, None, None).unwrap();
    let intersected =
        capture_memory_snapshot(&workspace_dir, "zephyrine", 8, &visibility, Some(&user_dir))
            .unwrap();
    assert!(
        !intersected.tool_retrieval_allowed(),
        "the user-store retrieval revocation wins the intersection"
    );
}

// ── Review-response regressions (blind review of the scope stage) ───────

#[test]
fn legacy_product_writes_round_trip_scope_bindings_instead_of_destroying_them() {
    // Regression: the legacy renderer emitted no binding frontmatter at
    // all, so a session- or agent-scoped product write in a Markdown
    // workspace was born unbound — fail-closed invisible everywhere — and
    // the equality check ignored the fields, so even a manual fix could
    // never land.
    let tmp = tempfile::TempDir::new().unwrap();
    let memory_dir = tmp.path().join("memory");
    std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
    std::fs::write(memory_dir.join("MEMORY.md"), "# rove Memory\n").unwrap();

    let write = scoped_write(
        "session-fact",
        "the session arrangement",
        MemoryScope::Session,
        Some("session-alpha"),
        None,
    );
    rove_state::memory::management::create_memory_topic_for_product_sync(&memory_dir, write)
        .unwrap();
    let document = std::fs::read_to_string(memory_dir.join("topics/session-fact.md")).unwrap();
    assert!(
        document.contains("scope_session: session-alpha"),
        "the frontmatter carries the binding: {document}"
    );
    let listed = list_memory_topics_for_product_sync(&memory_dir).unwrap();
    let stored = listed
        .iter()
        .find(|topic| topic.slug == "session-fact")
        .expect("the topic lists");
    assert_eq!(stored.scope_session.as_deref(), Some("session-alpha"));

    // A binding-only edit — the operator remediation — must write a real
    // revision instead of collapsing into the silent no-op fast path.
    let rebound = scoped_write(
        "session-fact",
        "the session arrangement",
        MemoryScope::Session,
        Some("session-beta"),
        None,
    );
    update_memory_topic_for_product_sync(&memory_dir, rebound, stored.updated_at.as_deref())
        .unwrap();
    let relisted = list_memory_topics_for_product_sync(&memory_dir).unwrap();
    let updated = relisted
        .iter()
        .find(|topic| topic.slug == "session-fact")
        .unwrap();
    assert_eq!(
        updated.scope_session.as_deref(),
        Some("session-beta"),
        "the binding-only edit lands: {updated:?}"
    );
    assert_ne!(
        updated.updated_at, stored.updated_at,
        "a binding change is a real write, never a silent no-op"
    );
}

#[test]
fn user_store_recall_composes_even_in_a_workspace_without_entries() {
    // Regression: the legacy recall path early-returned before composition
    // whenever the workspace had no memory entries of its own — the default
    // state of every fresh, unmigrated workspace — so global memory was
    // invisible exactly where composition matters most.
    let user_tmp = tempfile::TempDir::new().unwrap();
    let user_dir = user_tmp.path().join("user-memory");
    migrate_memory(&user_dir, true).unwrap();
    permissions::set_permissions(&user_dir, 0, true, true, true, None, None).unwrap();
    write_confirmed(&user_dir, "fleet-wide-fact", "aurorasaurus fleet wisdom");

    // A legacy workspace with no memory entries at all — not even a
    // MEMORY.md worth parsing.
    let tmp = tempfile::TempDir::new().unwrap();
    let memory_dir = tmp.path().join("memory");
    std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
    std::fs::write(memory_dir.join("MEMORY.md"), "# rove Memory\n").unwrap();

    let hits = recall_with_scores_from_dir_sync(
        &memory_dir,
        "aurorasaurus",
        RecallOptions {
            type_filter: None,
            limit: 8,
            visibility: ScopeVisibility::default(),
            user_memory_dir: Some(user_dir.clone()),
        },
    )
    .unwrap();
    assert_eq!(
        hits.len(),
        1,
        "the user hit composes into an empty workspace: {hits:?}"
    );
    assert_eq!(hits[0].slug, "fleet-wide-fact");
}

#[tokio::test]
async fn save_memory_rejects_unknown_scope_strings_instead_of_widening() {
    // Regression: the input parse was total — "sesion" silently stored as
    // project scope, widening a memory the model meant to confine. Input
    // boundaries fail loudly instead.
    let (_tmp, workspace, _directory) = fixture();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let visibility = ScopeVisibility {
        session_id: Some("session-run-1".to_string()),
        agent: None,
        unrestricted: false,
    };
    let ctx = runtime_tool_context(
        CallId::new(),
        &workspace,
        rove_state::memory::paths::MemoryPaths::from_workspace(&workspace, 8),
        ApprovalPolicy::Never,
        None,
        CancellationToken::new(),
    )
    .with_extension(Arc::new(visibility));
    let result = executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "typo-scoped",
                "content": "zephyrine typo detail",
                "type": "project",
                "scope": "sesion",
            }),
            CallId::new(),
        )
        .await;
    // The failure is loud at whichever layer catches it — the schema enum
    // gate or the tool's strict parse — and never silently widens.
    assert!(result.is_err(), "the typo fails loudly: {result:?}");
}
