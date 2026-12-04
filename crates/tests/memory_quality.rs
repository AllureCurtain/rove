//! Deterministic paired task/cost fixture through the production Engine.
//! The simulated model uses observed context, never the experimental arm.
use futures::{StreamExt, stream::BoxStream};
use rove_agents::{AgentActivationConfig, AgentSelector, validation::OperatorConstraints};
use rove_core::ToolRegistry;
use rove_engine::{
    context::ContextManager,
    engine::{Engine, EngineConfig},
};
use rove_foundation::{
    events::StreamEvent,
    root::Workspace,
    types::{ApprovalPolicy, TerminationReason},
};
use rove_models::{
    Message, ModelClient, ModelError, ModelEvent, ModelToolSchema, StopReason, Usage,
};
use rove_state::memory::{
    durable::{MemoryScope, MemoryType},
    management::ManagedMemoryTopicWrite,
    permissions,
    store::{MemoryStore, migrate_memory},
};
use rove_tools::fs::FsReadTool;
use std::sync::{Arc, Mutex};

const FACT: &str = "orbit deployment target is staging";
const METHOD: &str = "orbit checks must run in order: schema, smoke, package";
const ANSWER: &str = "staging: schema -> smoke -> package";

#[derive(Default)]
struct Measurements {
    calls: usize,
    input_bytes: usize,
    output_bytes: usize,
}
struct TaskModel {
    measured: Arc<Mutex<Measurements>>,
}
impl ModelClient for TaskModel {
    fn model_id(&self) -> &str {
        "deterministic-context-task"
    }
    fn requires_terminal_event(&self) -> bool {
        true
    }
    fn stream(
        &self,
        messages: &[Message],
        _: &[ModelToolSchema],
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        let text = messages
            .iter()
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let next_file = if !text.contains(FACT) {
            Some("deployment.md")
        } else if !text.contains(METHOD) {
            Some("checks.md")
        } else {
            None
        };
        let mut metrics = self.measured.lock().unwrap();
        metrics.calls += 1;
        metrics.input_bytes += text.len();
        let mut events = if let Some(path) = next_file {
            let id = format!("read-{}", metrics.calls);
            let args = serde_json::json!({"path":path});
            metrics.output_bytes += args.to_string().len();
            vec![
                ModelEvent::ToolUseStart {
                    id: id.clone(),
                    name: "read_file".into(),
                },
                ModelEvent::ToolUseDone {
                    id,
                    name: "read_file".into(),
                    args,
                },
                ModelEvent::StopReason {
                    reason: StopReason::ToolUse,
                },
            ]
        } else {
            metrics.output_bytes += ANSWER.len();
            vec![
                ModelEvent::TextDelta {
                    text: ANSWER.into(),
                },
                ModelEvent::StopReason {
                    reason: StopReason::EndTurn,
                },
            ]
        };
        // No tokenizer or paid provider was used. Usage is explicitly zero;
        // measured bytes and actual calls are the comparable fixture cost.
        events.push(ModelEvent::Usage {
            usage: Usage::default(),
        });
        events.push(ModelEvent::Done);
        Box::pin(futures::stream::iter(events.into_iter().map(Ok)))
    }
}

#[tokio::test]
async fn paired_memory_and_published_procedure_task_costs() {
    let mut rows = Vec::new();
    for arm in [
        "no_memory",
        "memory",
        "memory_and_published_skill",
        "revoked_and_retired",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        std::fs::write(workspace.root.join("deployment.md"), FACT).unwrap();
        std::fs::write(workspace.root.join("checks.md"), METHOD).unwrap();
        std::fs::create_dir_all(workspace.root.join("agents/ops")).unwrap();
        std::fs::write(
            workspace.root.join("agents/ops/agent.toml"),
            r#"
schema_version = 1
id = "ops"
definition_version = "1.0.0"
display_name = "Operations"
[capability_policy]
allow = ["workspace.fs.read"]
[procedure_policy]
roots = ["procedures"]
max_selected = 1
"#,
        )
        .unwrap();
        let directory = workspace.state_dir.join("memory");
        migrate_memory(&directory, true).unwrap();
        permissions::set_permissions(&directory, 0, arm != "no_memory", true, false, None, None)
            .unwrap();
        {
            let mut store = MemoryStore::open(&directory).unwrap();
            store
                .write_user(
                    ManagedMemoryTopicWrite {
                        slug: "orbit-deployment".into(),
                        title: "orbit deployment".into(),
                        memory_type: MemoryType::Project,
                        scope: MemoryScope::Project,
                        confidence: 1.0,
                        description: "orbit deployment target".into(),
                        content: FACT.into(),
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
        if arm == "memory_and_published_skill" || arm == "revoked_and_retired" {
            // Seed the admitted-candidate boundary; admission/evidence validation
            // is independently covered by extraction tests, not simulated here.
            let db = rusqlite::Connection::open(directory.join("memory.sqlite")).unwrap();
            db.execute("INSERT INTO memory_procedure_candidates (slug,status,revision,title,summary,body,mode,risk_level,evidence,contributing_sessions,created_at,updated_at) VALUES ('orbit.verify','candidate',2,'Orbit checks','Deployment verification',?1,'verify','low','[]','[\"session-a\",\"session-b\"]','2026-12-04T00:00:00Z','2026-12-04T00:00:00Z')", [METHOD]).unwrap();
            drop(db);
            MemoryStore::open(&directory)
                .unwrap()
                .promote_procedure_candidate("orbit.verify", &workspace.root)
                .unwrap();
        }
        if arm == "revoked_and_retired" {
            permissions::set_permissions(&directory, 1, false, true, false, None, None).unwrap();
            assert!(
                MemoryStore::open(&directory)
                    .unwrap()
                    .retire_procedure_candidate("orbit.verify", &workspace.root)
                    .unwrap()
                    .file_withdrawn
            );
        }
        let measured = Arc::new(Mutex::new(Measurements::default()));
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
        let engine = Engine::with_workspace(
            Box::new(TaskModel {
                measured: measured.clone(),
            }),
            registry,
            ContextManager::new(
                "Inspect project instructions and report the deployment target and check order."
                    .into(),
            ),
            EngineConfig::new(8, false),
            workspace,
            ApprovalPolicy::Never,
        )
        .with_agent_activation(AgentActivationConfig {
            selector: AgentSelector::parse("workspace:ops").unwrap(),
            workspace_source_authorized: true,
            load_workspace_instructions: false,
            allow_remediation_procedures: false,
            constraints: OperatorConstraints::unconstrained(),
            context_tokens: Some(32_000),
        })
        .unwrap();
        let events: Vec<_> = engine
            .ask("orbit deployment verification".into(), None)
            .collect()
            .await;
        assert!(
            matches!(events.last(), Some(StreamEvent::RunCompleted { reason: TerminationReason::Final, output: Some(output) }) if output == ANSWER),
            "{arm}: {events:?}"
        );
        let tool_calls = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ToolCallCompleted { .. }))
            .count();
        let hydrated = events
            .iter()
            .filter(|event| matches!(event, StreamEvent::ProcedureHydrated { .. }))
            .count();
        let metrics = measured.lock().unwrap();
        let expected = match arm {
            "memory" => (2, 1, 0),
            "memory_and_published_skill" => (1, 0, 1),
            _ => (3, 2, 0),
        };
        assert_eq!((metrics.calls, tool_calls, hydrated), expected, "{arm}");
        rows.push(serde_json::json!({"arm":arm,"task_pass":true,"model_calls":metrics.calls,"tool_calls":tool_calls,"input_bytes":metrics.input_bytes,"output_bytes":metrics.output_bytes,"hydrated_skills":hydrated,"provider_tokens":0,"provider_cost_usd":0}));
    }
    println!(
        "MEMORY_QUALITY_FIXTURE={}",
        serde_json::json!({"kind":"deterministic_context_task_not_real_model_quality","results":rows})
    );
}
