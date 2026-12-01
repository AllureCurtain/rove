//! Temporal memory facts end to end: model-proposed valid-time and
//! supersession claims land on candidates through the save_memory tool, stay
//! inert until operator confirmation, and drive current-fact exclusion once
//! confirmed — the exact chain a live session exercises.

use rove_core::{Tool, ToolRegistry};
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, CallId, ToolContext};
use rove_state::memory::durable::{MemoryScope, MemoryType};
use rove_state::memory::durable::{RecallOptions, recall_with_scores_sync};
use rove_state::memory::management::{
    ManagedMemoryTopicWrite, list_memory_topics_for_product_sync,
    update_memory_topic_for_product_sync,
};
use rove_state::memory::paths::MemoryPaths;
use rove_state::memory::store::MemoryStore;
use rove_tools::executor::Executor;
use rove_tools::memory::SaveMemoryTool;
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
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let directory = workspace.state_dir.join("memory");
    rove_state::memory::store::migrate_memory(&directory, true).unwrap();
    rove_state::memory::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    (tmp, workspace, directory)
}

#[tokio::test]
async fn save_memory_temporal_args_land_on_the_candidate_and_confirm_through() {
    let (_tmp, workspace, directory) = fixture();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SaveMemoryTool::new()));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    executor
        .run(
            &ctx,
            "save_memory",
            serde_json::json!({
                "topic": "Launch window",
                "content": "the launch window constraint applies",
                "type": "project",
                "valid_from": "2026-01-01T00:00:00+08:00",
                "valid_until": "2999-01-01T00:00:00Z",
            }),
            CallId::new(),
        )
        .await
        .unwrap();
    let candidate = list_memory_topics_for_product_sync(&directory)
        .unwrap()
        .remove(0);
    assert_eq!(candidate.slug, "launch-window");
    // The tool canonicalizes offsets into the fixed-width UTC form.
    assert_eq!(
        candidate.valid_from.as_deref(),
        Some("2025-12-31T16:00:00.000000Z"),
        "input boundaries canonicalize: {:?}",
        candidate.valid_from
    );
    assert_eq!(
        candidate.valid_until.as_deref(),
        Some("2999-01-01T00:00:00.000000Z")
    );
    // Candidates never recall regardless of their window.
    assert!(
        recall_with_scores_sync(&workspace, "launch window", RecallOptions::default())
            .unwrap()
            .is_empty()
    );
    // Operator confirmation carries the bounds: the write is in-window and
    // the fact recalls.
    let mut write = product_write("launch-window", "the launch window constraint applies");
    write.valid_from = candidate.valid_from.clone();
    write.valid_until = candidate.valid_until.clone();
    update_memory_topic_for_product_sync(&directory, write, candidate.updated_at.as_deref())
        .unwrap();
    assert_eq!(
        recall_with_scores_sync(&workspace, "launch window", RecallOptions::default())
            .unwrap()
            .len(),
        1,
        "the confirmed in-window fact recalls"
    );
}

#[tokio::test]
async fn save_memory_rejects_inverted_intervals_and_unparseable_bounds() {
    let (_tmp, workspace, _directory) = fixture();
    let ctx = tool_context(&workspace);
    for args in [
        serde_json::json!({
            "topic": "inverted",
            "content": "content here",
            "type": "project",
            "valid_from": "2027-01-01T00:00:00Z",
            "valid_until": "2026-01-01T00:00:00Z",
        }),
        serde_json::json!({
            "topic": "garbage",
            "content": "content here",
            "type": "project",
            "valid_from": "next Tuesday",
        }),
        serde_json::json!({
            "topic": "selfish",
            "content": "content here",
            "type": "project",
            "supersedes": "selfish",
        }),
    ] {
        let error = SaveMemoryTool::new().execute(args, &ctx).await.unwrap_err();
        assert_eq!(
            error.error_code(),
            "invalid_input",
            "temporal misuse is rejected before reaching the store: {error:?}"
        );
    }
}

#[test]
fn confirmation_supersession_flows_through_the_product_write_path() {
    let (_tmp, workspace, directory) = fixture();
    // The established fact exists confirmed.
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            product_write("established", "the established arrangement"),
            true,
            None,
        )
        .unwrap();
    // A candidate claims the supersession — through the SAME handle, because
    // MemoryStore::open holds a cross-process flock for the handle's lifetime.
    let mut claim = product_write("successor", "the successor arrangement");
    claim.supersedes = Some("established".into());
    store
        .propose(
            claim,
            format!("tool_call:{}", rove_foundation::CallId::new()),
        )
        .unwrap();
    assert!(
        store
            .read("established")
            .unwrap()
            .unwrap()
            .superseded_by
            .is_none(),
        "the claim alone does not retire the target"
    );
    drop(store);
    // The operator confirms through the product write path, carrying the
    // claim — exactly what the web confirmation now does.
    let candidate = list_memory_topics_for_product_sync(&directory)
        .unwrap()
        .into_iter()
        .find(|topic| topic.slug == "successor")
        .unwrap();
    assert_eq!(candidate.supersedes.as_deref(), Some("established"));
    let mut write = product_write("successor", "the successor arrangement");
    write.supersedes = candidate.supersedes.clone();
    update_memory_topic_for_product_sync(&directory, write, candidate.updated_at.as_deref())
        .unwrap();
    {
        let store = MemoryStore::open(&directory).unwrap();
        assert_eq!(
            store
                .read("established")
                .unwrap()
                .unwrap()
                .superseded_by
                .as_deref(),
            Some("successor"),
            "confirmation applies the supersession atomically"
        );
        // The recall helpers open their own store handles, so this one must
        // be gone before they run — the flock is held for the handle's life.
    }
    assert!(
        recall_with_scores_sync(&workspace, "established", RecallOptions::default())
            .unwrap()
            .is_empty(),
        "the superseded fact leaves current recall — the successor's body          never mentions the predecessor's distinctive term"
    );
    assert_eq!(
        recall_with_scores_sync(
            &workspace,
            "successor arrangement",
            RecallOptions::default()
        )
        .unwrap()
        .len(),
        1
    );
}

#[test]
fn legacy_product_writes_round_trip_temporal_claims_instead_of_destroying_them() {
    // Regression: the legacy product write path rendered no temporal
    // frontmatter at all, so confirming a candidate through Settings in a
    // Markdown workspace destroyed every temporal claim on the exact path
    // where it takes effect in SQLite — and temporal-only edits were silent
    // no-ops because the equality check ignored the fields.
    let tmp = tempfile::TempDir::new().unwrap();
    let memory_dir = tmp.path().join("memory");
    std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
    std::fs::write(memory_dir.join("MEMORY.md"), "# rove Memory\n").unwrap();

    let mut write = product_write("bounded-fact", "the bounded arrangement");
    write.valid_from = Some("2026-01-01T00:00:00.000000Z".to_string());
    write.valid_until = Some("2027-01-01T00:00:00.000000Z".to_string());
    write.supersedes = None;
    rove_state::memory::management::create_memory_topic_for_product_sync(&memory_dir, write)
        .unwrap();
    let listed = list_memory_topics_for_product_sync(&memory_dir).unwrap();
    let stored = listed
        .iter()
        .find(|topic| topic.slug == "bounded-fact")
        .expect("the topic lists");
    assert_eq!(
        stored.valid_from.as_deref(),
        Some("2026-01-01T00:00:00.000000Z"),
        "valid_from survives the legacy write: {stored:?}"
    );
    assert_eq!(
        stored.valid_until.as_deref(),
        Some("2027-01-01T00:00:00.000000Z")
    );
    let document = std::fs::read_to_string(memory_dir.join("topics/bounded-fact.md")).unwrap();
    assert!(
        document.contains("valid_from: 2026-01-01T00:00:00.000000Z"),
        "the frontmatter carries the bound: {document}"
    );

    // A temporal-only edit must write a new revision, not collapse into a
    // no-op: the equality check compares the temporal fields.
    let mut narrowed = product_write("bounded-fact", "the bounded arrangement");
    narrowed.valid_from = Some("2026-06-01T00:00:00.000000Z".to_string());
    narrowed.valid_until = Some("2027-01-01T00:00:00.000000Z".to_string());
    update_memory_topic_for_product_sync(&memory_dir, narrowed, stored.updated_at.as_deref())
        .unwrap();
    let relisted = list_memory_topics_for_product_sync(&memory_dir).unwrap();
    let updated = relisted
        .iter()
        .find(|topic| topic.slug == "bounded-fact")
        .unwrap();
    assert_eq!(
        updated.valid_from.as_deref(),
        Some("2026-06-01T00:00:00.000000Z"),
        "the temporal-only edit lands: {updated:?}"
    );
}
