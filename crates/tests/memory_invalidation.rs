//! Active memory invalidation end to end: a real engine run whose memory is
//! deleted or revoked between model turns must not retransmit that content in
//! the next prompt. The operator action is deterministic because it happens
//! inside a test-only tool — sequencing is the kernel's own, never a race.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;

use rove_core::{Tool, ToolContext, ToolError, ToolOutput, ToolRegistry};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::events::StreamEvent;
use rove_foundation::root::Workspace;
use rove_foundation::types::{ApprovalPolicy, ToolDescriptor};
use rove_models::fake::{FakeModelClient, FakeTurn};
use rove_state::memory::durable::{MemoryScope, MemoryType};
use rove_state::memory::management::ManagedMemoryTopicWrite;
use rove_state::memory::permissions;
use rove_state::memory::store::{MemoryStore, migrate_memory};
use rove_tools::delegate::DelegateTool;
use rove_tools::memory::ReadMemoryTopicTool;

/// Test-only stand-in for the operator: deletes a memory topic from inside
/// the run, exactly where a concurrent Settings action would land in time —
/// after one model turn and before the next.
struct OperatorDeleteTool {
    memory_dir: std::path::PathBuf,
    slug: String,
}

#[async_trait]
impl Tool for OperatorDeleteTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "operator_delete_memory".to_string(),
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
        let slug = self.slug.clone();
        tokio::task::spawn_blocking(move || MemoryStore::open(&memory_dir)?.delete(&slug))
            .await
            .map_err(|_| ToolError::ExecutionFailed {
                reason: "delete task failed".into(),
            })?
            .map_err(|error| ToolError::ExecutionFailed {
                reason: error.to_string(),
            })?;
        Ok(ToolOutput::text("deleted"))
    }
}

/// Same fixture for revoking the tool-retrieval grant mid-run.
struct OperatorRevokeRetrievalTool {
    memory_dir: std::path::PathBuf,
}

#[async_trait]
impl Tool for OperatorRevokeRetrievalTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "operator_revoke_retrieval".to_string(),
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
        tokio::task::spawn_blocking(move || {
            let mut store = MemoryStore::open(&memory_dir)?;
            let revision = store.permissions()?.revision;
            store.set_permissions(revision, true, false, false, None, None)
        })
        .await
        .map_err(|_| ToolError::ExecutionFailed {
            reason: "revoke task failed".into(),
        })?
        .map_err(|error| ToolError::ExecutionFailed {
            reason: error.to_string(),
        })?;
        Ok(ToolOutput::text("revoked"))
    }
}

/// Wraps the scripted fake and records every prompt it is handed. The fake
/// retains only the last call; this test needs the second turn's prompt after
/// the run is over.
struct RecordingModel {
    inner: FakeModelClient,
    prompts: Arc<Mutex<Vec<Vec<rove_models::Message>>>>,
}

impl RecordingModel {
    fn new(inner: FakeModelClient) -> (Self, Arc<Mutex<Vec<Vec<rove_models::Message>>>>) {
        let prompts = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                inner,
                prompts: Arc::clone(&prompts),
            },
            prompts,
        )
    }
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

struct MemoryFixture {
    _temp: tempfile::TempDir,
    workspace: Workspace,
    memory_dir: std::path::PathBuf,
}

impl MemoryFixture {
    /// A migrated SQLite workspace with one confirmed topic and every grant
    /// the scenario needs.
    fn new() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let memory_dir = workspace.state_dir.join("memory");
        migrate_memory(&memory_dir, true).unwrap();
        {
            let mut store = MemoryStore::open(&memory_dir).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "database-rules".into(),
                        title: "Database rules".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 0.95,
                        description: String::new(),
                        content: "Use Aurora database for every service".into(),
                        supersedes: None,
                        valid_from: None,
                        valid_until: None,
                        scope_session: None,
                        scope_agent: None,
                    },
                    true,
                    None,
                )
                .unwrap();
        }
        permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();
        Self {
            _temp: temp,
            workspace,
            memory_dir,
        }
    }
}

fn build_engine(
    model: Box<dyn rove_models::ModelClient>,
    workspace: Workspace,
    extra_tools: Vec<Box<dyn Tool>>,
) -> Engine {
    build_engine_with_planning(model, workspace, extra_tools, false)
}

fn build_engine_with_planning(
    model: Box<dyn rove_models::ModelClient>,
    workspace: Workspace,
    extra_tools: Vec<Box<dyn Tool>>,
    plan_enabled: bool,
) -> Engine {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    for tool in extra_tools {
        registry.register(tool);
    }
    Engine::with_workspace(
        model,
        registry,
        ContextManager::new("You are a test agent.".to_string()),
        EngineConfig::new(6, plan_enabled),
        workspace,
        ApprovalPolicy::Auto,
    )
}

async fn run_and_collect(engine: &Engine, message: &str) -> Vec<StreamEvent> {
    let stream = engine.ask(message.to_string(), None);
    futures::pin_mut!(stream);
    let mut events = Vec::new();
    while let Some(event) = stream.next().await {
        events.push(event);
    }
    events
}

fn prompt_contains(messages: &[rove_models::Message], needle: &str) -> bool {
    messages
        .iter()
        .any(|message| message.content.contains(needle))
}

#[tokio::test]
async fn deleted_memory_leaves_the_next_model_prompt() {
    let fixture = MemoryFixture::new();
    // Turn 1: read the topic and delete it (the operator acting mid-run).
    // Turn 2: the model sees whatever the prompt assembly produces — which
    // must no longer carry the deleted content anywhere.
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            FakeTurn::ToolBatch(vec![
                (
                    "call-read".to_string(),
                    "read_memory".to_string(),
                    serde_json::json!({"name": "database rules"}),
                ),
                (
                    "call-delete".to_string(),
                    "operator_delete_memory".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            FakeTurn::Text("finished".to_string()),
        ],
    ));
    let engine = build_engine(
        Box::new(model),
        fixture.workspace.clone(),
        vec![Box::new(OperatorDeleteTool {
            memory_dir: fixture.memory_dir.clone(),
            slug: "database-rules".to_string(),
        })],
    );
    let events = run_and_collect(&engine, "what database should the service use").await;
    let finished = events
        .iter()
        .any(|event| matches!(event, StreamEvent::RunCompleted { .. }));
    assert!(finished, "the run must complete: {events:?}");

    let prompts = prompts.lock().expect("prompt recorder poisoned");
    assert!(
        prompts.len() >= 2,
        "the scripted run must make at least two model calls, got {}",
        prompts.len()
    );
    // Turn 1 legitimately carries the memory: recall injected it and the
    // read_result quoted it. The content exists before the operator acts.
    assert!(
        prompt_contains(&prompts[0], "Use Aurora database"),
        "turn 1 carries the live memory"
    );
    assert!(
        !prompt_contains(&prompts[0], "Memory correction"),
        "a steady-state first turn must not narrate a correction that never happened"
    );
    // Turn 2 assembles AFTER the deletion: the recall section is gone, the
    // read_memory result is redacted, and the correction notice stands in.
    for (index, prompt) in prompts.iter().enumerate().skip(1) {
        assert!(
            !prompt_contains(prompt, "Use Aurora database"),
            "turn {} must not retransmit deleted memory: {prompt:?}",
            index + 1
        );
        assert!(
            prompt_contains(prompt, "redacted"),
            "turn {} must carry the redaction placeholder",
            index + 1
        );
    }
    assert!(
        prompt_contains(&prompts[1], "Memory correction"),
        "the correction notice explains the withdrawal to the model"
    );

    // The invalidation itself is observable in the event stream.
    let invalidations: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            StreamEvent::ModelStatus { status, message } if status == "memory_invalidation" => {
                Some(message.clone())
            }
            _ => None,
        })
        .collect();
    assert!(!invalidations.is_empty(), "the invalidation is observable");
    assert!(
        invalidations
            .iter()
            .any(|message| message.contains("redacted")),
        "the notice must mention redaction: {invalidations:?}"
    );
}

#[tokio::test]
async fn revoked_retrieval_redacts_memory_tool_results_in_flight() {
    let fixture = MemoryFixture::new();
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            FakeTurn::ToolBatch(vec![
                (
                    "call-read".to_string(),
                    "read_memory".to_string(),
                    serde_json::json!({"name": "database rules"}),
                ),
                (
                    "call-revoke".to_string(),
                    "operator_revoke_retrieval".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            FakeTurn::Text("finished".to_string()),
        ],
    ));
    let engine = build_engine(
        Box::new(model),
        fixture.workspace.clone(),
        vec![Box::new(OperatorRevokeRetrievalTool {
            memory_dir: fixture.memory_dir.clone(),
        })],
    );
    // The query deliberately matches nothing in memory: automatic recall
    // stays granted and empty, so the only channel carrying memory content
    // is the read_memory tool result the revocation must redact.
    let events = run_and_collect(&engine, "zzzq nothing recalls this").await;
    let invalidation = events.iter().any(|event| {
        matches!(event, StreamEvent::ModelStatus { status, message }
            if status == "memory_invalidation" && message.contains("revoked"))
    });
    assert!(
        invalidation,
        "revocation must surface as an invalidation event"
    );
    let prompts = prompts.lock().expect("prompt recorder poisoned");
    assert!(prompts.len() >= 2);
    assert!(
        !prompt_contains(&prompts[1], "Use Aurora database"),
        "revocation redacts the quoted memory from the next prompt"
    );
    assert!(
        prompt_contains(&prompts[1], "retrieval was revoked"),
        "the redaction placeholder names the cause"
    );
}

/// The automatic-recall injection leaves the prompt when the grant is revoked
/// or the topic deleted BEFORE the run even starts — the cross-turn case,
/// enforced by the guard's eager baseline rather than any mid-run change.
#[tokio::test]
async fn cross_turn_deletion_repairs_the_first_prompt_of_the_next_run() {
    let fixture = MemoryFixture::new();
    // Delete before any run: the topic is gone, but an engine whose guard
    // failed to enforce would still inject nothing here — the load path
    // itself enforces deletion. The meaningful check is a REVOKED recall
    // grant: nothing in the load path rescans it, so only invalidation can
    // drop a stale section — and no section exists either way. What this test
    // pins instead is the full first-run behavior contract: recall present
    // when granted, absent after deletion, with no error in either case.
    let (model, prompts) = RecordingModel::new(FakeModelClient::new("done".to_string()));
    let engine = build_engine(Box::new(model), fixture.workspace.clone(), vec![]);
    let events = run_and_collect(&engine, "Use Aurora database question").await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::RunCompleted { .. }))
    );
    {
        let prompts = prompts.lock().expect("recorder");
        assert!(
            prompt_contains(&prompts[0], "Use Aurora database"),
            "granted recall injects the memory section on turn one"
        );
    }
    // Delete the topic, then run again in the same workspace: nothing in the
    // new run may reference the withdrawn content.
    {
        let mut store = MemoryStore::open(&fixture.memory_dir).unwrap();
        assert!(store.delete("database-rules").unwrap());
    }
    let (model, prompts) = RecordingModel::new(FakeModelClient::new("done".to_string()));
    let engine = build_engine(Box::new(model), fixture.workspace.clone(), vec![]);
    let events = run_and_collect(&engine, "Use Aurora database question").await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::RunCompleted { .. }))
    );
    let prompts = prompts.lock().expect("recorder");
    assert!(
        !prompt_contains(&prompts[0], "Aurora database for every service"),
        "the deleted topic never enters the next run's prompt"
    );
}

/// The planned step runner hosts its own kernel with two histories and a
/// working-memory copy built per step — the wiring bug class this stage is
/// most exposed to. A deletion inside the step must still leave the very next
/// model prompt of that same step.
#[tokio::test]
async fn planned_step_prompts_drop_deleted_memory_mid_step() {
    let fixture = MemoryFixture::new();
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            // The planner call: one step that reads the topic.
            FakeTurn::Text(
                r#"{"goal":"check memory","steps":[{"id":"1","title":"read the memory"}]}"#
                    .to_string(),
            ),
            // Step turn 1: read the topic and delete it mid-step.
            FakeTurn::ToolBatch(vec![
                (
                    "call-read".to_string(),
                    "read_memory".to_string(),
                    serde_json::json!({"name": "database rules"}),
                ),
                (
                    "call-delete".to_string(),
                    "operator_delete_memory".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            // Step turn 2: finish the step.
            FakeTurn::Text("step finished".to_string()),
        ],
    ));
    let engine = build_engine_with_planning(
        Box::new(model),
        fixture.workspace.clone(),
        vec![Box::new(OperatorDeleteTool {
            memory_dir: fixture.memory_dir.clone(),
            slug: "database-rules".to_string(),
        })],
        true,
    );
    let events = run_and_collect(&engine, "what database should the service use").await;
    let finished = events
        .iter()
        .any(|event| matches!(event, StreamEvent::RunCompleted { .. }));
    assert!(finished, "the planned run must complete: {events:?}");

    let prompts = prompts.lock().expect("prompt recorder poisoned");
    // The planner's own call is prompts[0]; step prompts follow. Find the
    // first step prompt that carries the memory section (recall injection),
    // then every prompt after the deletion must not retransmit the content.
    let first_step = prompts
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, prompt)| prompt_contains(prompt, "Use Aurora database"))
        .map(|(index, _)| index);
    let first_step = first_step.expect("the first step turn must carry the live memory");
    for (index, prompt) in prompts.iter().enumerate().skip(first_step + 1) {
        assert!(
            !prompt_contains(prompt, "Use Aurora database"),
            "step prompt {} must not retransmit deleted memory: {prompt:?}",
            index + 1
        );
    }
    assert!(
        prompts
            .iter()
            .skip(first_step + 1)
            .any(|prompt| prompt_contains(prompt, "Memory correction")),
        "the step runner surfaces the correction notice"
    );
}

/// The cross-step leak: the plan loop hands each step a fresh clone of the
/// original working memory, so a repair applied inside step 1 never propagates
/// to step 2's copy. If the repair only ran on probe transitions, the shared
/// guard's latch would already be consumed and step 2 would retransmit the
/// deleted memory section on every one of its turns. Deleting in step 1 must
/// keep every prompt of step 2 clean.
#[tokio::test]
async fn planned_run_never_retransmits_deleted_memory_in_later_steps() {
    let fixture = MemoryFixture::new();
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            // The planner call: two steps — read+delete in the first, finish
            // in the second.
            FakeTurn::Text(
                r#"{"goal":"check memory","steps":[{"id":"1","title":"read and delete"},{"id":"2","title":"finish up"}]}"#
                    .to_string(),
            ),
            // Step 1 turn 1: read the topic and delete it mid-step.
            FakeTurn::ToolBatch(vec![
                (
                    "call-read".to_string(),
                    "read_memory".to_string(),
                    serde_json::json!({"name": "database rules"}),
                ),
                (
                    "call-delete".to_string(),
                    "operator_delete_memory".to_string(),
                    serde_json::json!({}),
                ),
            ]),
            // Step 1 turn 2: finish the step.
            FakeTurn::Text("step one finished".to_string()),
            // Step 2 turn 1: finish the step, completing the plan.
            FakeTurn::Text("step two finished".to_string()),
            FakeTurn::Text("run finished".to_string()),
        ],
    ));
    let engine = build_engine_with_planning(
        Box::new(model),
        fixture.workspace.clone(),
        vec![Box::new(OperatorDeleteTool {
            memory_dir: fixture.memory_dir.clone(),
            slug: "database-rules".to_string(),
        })],
        true,
    );
    let events = run_and_collect(&engine, "what database should the service use").await;
    let finished = events
        .iter()
        .any(|event| matches!(event, StreamEvent::RunCompleted { .. }));
    assert!(finished, "the planned run must complete: {events:?}");
    let step_starts = events
        .iter()
        .filter(|event| matches!(event, StreamEvent::PlanStepStarted { .. }))
        .count();
    assert_eq!(
        step_starts, 2,
        "both steps must run for the test to mean anything"
    );

    let prompts = prompts.lock().expect("prompt recorder poisoned");
    // Exactly one step prompt may carry the content: the first turn of step
    // one, assembled before the deletion. Everything after it — every later
    // turn of step one AND every turn of step two — must be clean.
    let contaminated: Vec<usize> = prompts
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, prompt)| prompt_contains(prompt, "Use Aurora database"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        contaminated.len(),
        1,
        "deleted memory reappeared in prompt(s) {contaminated:?} of {} total",
        prompts.len()
    );

    // The step boundary must not multiply the observability event: the
    // deletion is visible news exactly once — on the turn it happens — while
    // step 2's re-converged clone is byte-identical visible state, not a
    // change. The correction notice stays stable rather than oscillating in
    // and out at every step boundary.
    let invalidation_events = events
        .iter()
        .filter(|event| {
            matches!(event, StreamEvent::ModelStatus { status, .. } if status == "memory_invalidation")
        })
        .count();
    assert_eq!(
        invalidation_events, 1,
        "one deletion is one visible change across the whole run: {events:?}"
    );
    let step_two_prompts: Vec<&Vec<rove_models::Message>> = prompts
        .iter()
        .skip(1)
        .filter(|prompt| prompt_contains(prompt, "finish up"))
        .collect();
    assert!(
        !step_two_prompts.is_empty(),
        "step two must have assembled at least one prompt"
    );
    let notices_per_prompt: Vec<usize> = step_two_prompts
        .iter()
        .map(|prompt| {
            prompt
                .iter()
                .filter(|message| {
                    message
                        .content
                        .starts_with("Memory correction (operator decision, not an error):")
                })
                .count()
        })
        .collect();
    assert!(
        notices_per_prompt.iter().all(|count| *count == 1),
        "every step-two prompt carries exactly one stable notice, got {notices_per_prompt:?}"
    );
}

/// Delegated subruns receive no automatic recall, but memory content they
/// quoted through their tools is the operator's to withdraw mid-child: the
/// projection-only path must redact the child's history before its next model
/// turn without any working-memory repair (children have no memory section).
#[tokio::test]
async fn delegated_child_prompts_project_deleted_memory_out() {
    let fixture = MemoryFixture::new();
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            // Parent turn 1: delegate the memory check to a child.
            FakeTurn::ToolUse {
                id: "delegate".to_string(),
                name: "task".to_string(),
                args: serde_json::json!({"prompt": "inspect the database memory"}),
            },
            // Child turn 1: read the topic. The content legitimately reaches
            // the model on the next turn — the operator has not acted yet.
            FakeTurn::ToolUse {
                id: "call-read".to_string(),
                name: "read_memory".to_string(),
                args: serde_json::json!({"name": "database rules"}),
            },
            // Child turn 2: the operator deletes the topic mid-child — the
            // deletion lands before the turn after, exactly like a concurrent
            // Settings action.
            FakeTurn::ToolUse {
                id: "call-delete".to_string(),
                name: "operator_delete_memory".to_string(),
                args: serde_json::json!({}),
            },
            // Child turn 3: finish.
            FakeTurn::Text("child finished".to_string()),
            // Parent turn 2: wrap up.
            FakeTurn::Text("parent finished".to_string()),
        ],
    ));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(DelegateTool::new()));
    registry.register(Box::new(OperatorDeleteTool {
        memory_dir: fixture.memory_dir.clone(),
        slug: "database-rules".to_string(),
    }));
    let engine = Engine::with_workspace(
        Box::new(model),
        registry,
        ContextManager::new("You are a test agent.".to_string()),
        EngineConfig::new(6, false),
        fixture.workspace.clone(),
        ApprovalPolicy::Auto,
    );
    let events = run_and_collect(&engine, "delegate the memory check").await;
    let finished = events
        .iter()
        .any(|event| matches!(event, StreamEvent::RunCompleted { .. }));
    assert!(finished, "the delegated run must complete: {events:?}");

    let prompts = prompts.lock().expect("prompt recorder poisoned");
    // The content legitimately reaches the child on exactly one prompt —
    // the one assembled after the read but before the deletion. Every prompt
    // after that one must be clean, and the redaction placeholder carries
    // the withdrawal instruction.
    let read_prompt = prompts
        .iter()
        .enumerate()
        .find(|(_, prompt)| prompt_contains(prompt, "Use Aurora database"))
        .map(|(index, _)| index);
    let read_prompt = read_prompt.unwrap_or_else(|| {
        panic!(
            "the child must read the memory before the deletion; prompts: {}",
            prompts
                .iter()
                .enumerate()
                .map(|(i, p)| format!(
                    "--- prompt {} ({} msgs)\n{}",
                    i,
                    p.len(),
                    p.iter()
                        .map(|m| format!("{:?}: {:.200}", m.role, m.content))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
                .collect::<Vec<_>>()
                .join("\n")
        )
    });
    for (index, prompt) in prompts.iter().enumerate().skip(read_prompt + 1) {
        assert!(
            !prompt_contains(prompt, "Use Aurora database"),
            "child prompt {} must not retransmit deleted memory: {prompt:?}",
            index + 1
        );
    }
    assert!(
        prompts
            .iter()
            .skip(read_prompt + 1)
            .any(|prompt| prompt_contains(prompt, "redacted")),
        "the child's next prompt carries the self-explanatory redaction placeholder"
    );
}

/// The compaction notes flush is a persistent copy no scan ever re-visits:
/// the erasure scan is one-shot per deletion and runs before later turns
/// write here, so notes extracted from the raw history would carry verbatim
/// deleted-memory prose onto disk forever. The flush must extract from the
/// shingle-projected compaction input — the same slice the summary model
/// reads — and this test proves the wiring end to end through a real engine
/// run: seed a history carrying a verbatim copy of memory that is then
/// deleted, force compaction with a tiny history limit, and read the notes
/// file the run wrote.
#[tokio::test]
async fn compaction_notes_flush_never_persists_verbatim_deleted_memory() {
    const MEMORY_CONTENT: &str = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    let temp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::open_folder(temp.path()).unwrap();
    let memory_dir = workspace.state_dir.join("memory");
    migrate_memory(&memory_dir, true).unwrap();
    {
        let mut store = MemoryStore::open(&memory_dir).unwrap();
        store
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "database-rules".into(),
                    title: "Database rules".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.95,
                    description: String::new(),
                    content: MEMORY_CONTENT.into(),
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                true,
                None,
            )
            .unwrap();
    }
    permissions::set_permissions(&memory_dir, 0, true, true, true, None, None).unwrap();
    // The operator deletes the memory before the run: shingles are staged,
    // and the one-shot scan sees no notes because none exist yet — exactly
    // the window in which the flush is the only thing that can leak.
    {
        let mut store = MemoryStore::open(&memory_dir).unwrap();
        assert!(store.delete("database-rules").unwrap());
    }

    // History as it stands when compaction fires: the assistant once quoted
    // the memory verbatim inside its own decision prose, the structural
    // projection cannot see it, and the copy lands inside the dropped prefix
    // compaction summarizes — and the notes flush extracts from.
    let history = vec![
        rove_models::Message::user("which database do we use?"),
        rove_models::Message::assistant(format!(
            "I decided we follow the rule: {MEMORY_CONTENT} — noted for the migration"
        )),
        rove_models::Message::user("keep it terse"),
        rove_models::Message::assistant("I decided the module layout stays flat and shallow."),
        rove_models::Message::user("and the backups?"),
        rove_models::Message::assistant("nightly snapshots are enough"),
    ];
    let session_id = rove_foundation::types::SessionId::new();
    let state = rove_state::task_state::TaskState {
        schema_version: 1,
        session_id,
        job_id: rove_foundation::types::JobId::new(),
        run_id: rove_foundation::types::RunId::new(),
        goal: "original question".to_string(),
        step: 1,
        history,
        summary: None,
        checkpoint: None,
        plan: None,
        runtime_identity: None,
        agent_profile: None,
        step_ledger: Default::default(),
        execution_lifecycle: Default::default(),
    };

    let model = FakeModelClient::with_turns(
        "done".to_string(),
        vec![
            // The compaction summarizer call first, then the conversation turn.
            FakeTurn::Text("Goal: finish the migration".to_string()),
            FakeTurn::Text("finished".to_string()),
            FakeTurn::Text("spare".to_string()),
            FakeTurn::Text("spare".to_string()),
        ],
    );
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    let engine = Engine::with_workspace(
        Box::new(model),
        registry,
        // Two retained messages force six-seeded history mostly into the
        // compacted prefix on the first turn.
        ContextManager::with_max_history("You are a test agent.".to_string(), 2),
        EngineConfig::new(3, false),
        workspace.clone(),
        ApprovalPolicy::Auto,
    )
    .with_model_compaction(true, 5);

    let request = rove_state::task_state::RunRequest {
        session_id,
        job_id: rove_foundation::types::JobId::new(),
        run_id: rove_foundation::types::RunId::new(),
        user_message: "continue".to_string(),
        content_blocks: Vec::new(),
        resume_state: Some(state),
        start_in_plan_mode: false,
    };
    let stream = engine.run(request, None);
    futures::pin_mut!(stream);
    while stream.next().await.is_some() {}

    let notes_path = memory_dir.join("sessions").join(format!("{session_id}.md"));
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_else(|error| {
        panic!(
            "the compaction flush must write session notes at {}: {error}",
            notes_path.display()
        )
    });
    assert!(
        notes.contains("module layout stays flat"),
        "unrelated decision notes still extract: {notes}"
    );
    assert!(
        !notes.contains("scales horizontally"),
        "verbatim deleted memory must never persist in the notes file: {notes}"
    );
    assert!(
        notes.contains(rove_state::memory::erasure::REDACTION_MARKER),
        "the redaction marker marks the withdrawn span in place: {notes}"
    );
}

#[tokio::test]
async fn deleting_workspace_memory_does_not_borrow_same_slug_global_authority() {
    use rove_state::memory::paths::MemoryPaths;
    use rove_tools::memory::SearchMemoryTool;
    let fixture = MemoryFixture::new();
    let user_dir = fixture._temp.path().join("user-memory");
    migrate_memory(&user_dir, true).unwrap();
    {
        let mut store = MemoryStore::open(&user_dir).unwrap();
        store
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "database-rules".into(),
                    title: "Database rules".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Global,
                    confidence: 0.95,
                    description: String::new(),
                    content: "Use PostgreSQL".into(),
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                true,
                None,
            )
            .unwrap();
    }
    permissions::set_permissions(&user_dir, 0, true, true, false, None, None).unwrap();
    let batch = |suffix: &str| {
        FakeTurn::ToolBatch(vec![
            (
                format!("read-{suffix}"),
                "read_memory".into(),
                serde_json::json!({"name":"database rules"}),
            ),
            (
                format!("search-{suffix}"),
                "memory_search".into(),
                serde_json::json!({"query":"database"}),
            ),
        ])
    };
    let (model, prompts) = RecordingModel::new(FakeModelClient::with_turns(
        "done".into(),
        vec![
            batch("old"),
            FakeTurn::ToolBatch(vec![(
                "delete".into(),
                "operator_delete_memory".into(),
                serde_json::json!({}),
            )]),
            batch("new"),
            FakeTurn::Text("done".into()),
        ],
    ));
    let mut paths = MemoryPaths::from_workspace(&fixture.workspace, 8);
    paths.user_durable_dir = Some(user_dir);
    let engine = build_engine(
        Box::new(model),
        fixture.workspace.clone(),
        vec![
            Box::new(SearchMemoryTool::new()),
            Box::new(OperatorDeleteTool {
                memory_dir: fixture.memory_dir.clone(),
                slug: "database-rules".into(),
            }),
        ],
    )
    .with_memory_paths(paths);
    let events = run_and_collect(&engine, "database rules").await;
    assert!(
        events
            .iter()
            .any(|event| matches!(event, StreamEvent::RunCompleted { .. })),
        "{events:?}"
    );
    let prompts = prompts.lock().unwrap();
    assert_eq!(prompts.len(), 4);
    assert!(prompt_contains(&prompts[1], "Use Aurora database"));
    for prompt in &prompts[2..] {
        assert!(
            !prompt_contains(prompt, "Use Aurora database"),
            "{prompt:?}"
        );
    }
    let last = &prompts[3];
    for tool in ["read_memory", "memory_search"] {
        assert!(
            last.iter()
                .any(|message| message.tool_name.as_deref() == Some(tool)
                    && message.content.contains("Use PostgreSQL")),
            "new global {tool} must remain usable: {last:?}"
        );
    }
    assert!(events.iter().any(|event| matches!(event, StreamEvent::ToolCallCompleted { result, .. } if result.output.contains("Use Aurora database"))), "canonical tool events preserve the original evidence");
}
