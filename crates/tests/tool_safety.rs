use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use tempfile::TempDir;

use async_trait::async_trait;
use futures::stream::BoxStream;
use rove_cli::cli::oneshot::run_oneshot;
use rove_core::ToolError;
use rove_core::ToolRegistry;
use rove_core::{Tool, ToolOutput};
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::root::Workspace;
use rove_foundation::types::{
    ApprovalPolicy, CallId, Message, ModelToolSchema, RunId, SessionId, ToolContext,
    ToolDescriptor, Usage,
};
use rove_models::ModelError;
use rove_models::{ModelClient, ModelEvent};
use rove_state::memory::paths::MemoryPaths;
use rove_state::state::store::StateStore;
use rove_tools::executor::Executor;
use rove_tools::fs::{FsReadTool, FsWriteTool};
use rove_tools::memory::SaveMemoryTool;
use rove_tools::runtime_context::runtime_tool_context;
use rove_tools::search::{SearchCodePolicy, SearchCodeTool};
use rove_tools::shell::{ShellPolicy, ShellTool};
use tokio_util::sync::CancellationToken;

struct FakeModelClient {
    responses: Vec<String>,
    call_count: AtomicUsize,
}

impl FakeModelClient {
    fn new(responses: Vec<String>) -> Self {
        Self {
            responses,
            call_count: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ModelClient for FakeModelClient {
    fn stream(
        &self,
        _messages: &[Message],
        _tools: &[ModelToolSchema],
    ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
        let idx = self.call_count.fetch_add(1, Ordering::SeqCst);
        let response = self
            .responses
            .get(idx)
            .cloned()
            .unwrap_or_else(|| "done".to_string());
        Box::pin(futures::stream::iter([
            Ok(ModelEvent::TextDelta { text: response }),
            Ok(ModelEvent::Usage {
                usage: Usage::default(),
            }),
        ]))
    }

    fn model_id(&self) -> &str {
        "fake-model"
    }

    fn compatibility_text_tool_calls(&self) -> bool {
        true
    }
}

struct NestedFixtureTool {
    calls: Arc<AtomicUsize>,
}

#[tokio::test]
async fn apply_patch_records_shared_runtime_mutations_and_obeys_never_policy() {
    for (policy, expected_mutations) in [(ApprovalPolicy::Auto, 2), (ApprovalPolicy::Never, 0)] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let store = StateStore::new(&workspace.state_dir);
        let run_id = RunId::new();
        let run = store
            .start_run(
                SessionId::new(),
                rove_foundation::types::JobId::new(),
                run_id,
            )
            .unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(rove_tools::apply_patch::ApplyPatchTool));
        let call = serde_json::json!({"tool":"apply_patch", "args": {
            "patch":"*** Begin Patch\n*** Add File: one.txt\n+one\n*** Add File: two.txt\n+two\n*** End Patch",
            "observations":[]
        }}).to_string();
        let engine = Engine::with_workspace(
            Box::new(FakeModelClient::new(vec![call, "done".into()])),
            registry,
            ContextManager::new("test".into()),
            EngineConfig::new(5, false),
            workspace.clone(),
            policy,
        );
        run_oneshot(&engine, "write two files".into(), run, None, &store).await;
        let report: serde_json::Value = serde_json::from_slice(
            &std::fs::read(
                workspace
                    .state_dir
                    .join("runs")
                    .join(run_id.to_string())
                    .join("report.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let mutations = report["tool_mutations"].as_array().unwrap();
        assert_eq!(mutations.len(), expected_mutations);
        assert_eq!(
            workspace.root.join("one.txt").exists(),
            expected_mutations > 0
        );
        for mutation in mutations {
            assert!(
                mutation["after_version"]
                    .as_str()
                    .unwrap()
                    .starts_with("sha256:")
            );
        }
    }
}

#[async_trait]
impl Tool for NestedFixtureTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "nested_fixture".to_string(),
            description: "Test-only nested schema fixture.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "options": {
                        "type": "object",
                        "properties": {
                            "modes": {
                                "type": "array",
                                "items": { "type": "string" },
                                "minItems": 1
                            },
                            "level": {
                                "type": "integer",
                                "minimum": 1,
                                "maximum": 5
                            }
                        },
                        "required": ["modes", "level"],
                        "additionalProperties": false
                    }
                },
                "required": ["options"],
                "additionalProperties": false
            }),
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::text("should not run"))
    }
}

#[tokio::test]
async fn write_file_records_diff_metadata_in_report() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let state_store = StateStore::new(&workspace.state_dir);
    let run_id = RunId::new();
    let run = state_store
        .start_run(
            SessionId::new(),
            rove_foundation::types::JobId::new(),
            run_id,
        )
        .unwrap();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    let engine = Engine::with_workspace(
        Box::new(FakeModelClient::new(vec![
            r#"{"tool":"write_file","args":{"path":"note.txt","content":"hello"}}"#.to_string(),
            r#"{"tool":"write_file","args":{"path":"note.txt","content":"goodbye","mode":"overwrite"}}"#.to_string(),
            "done".to_string(),
        ])),
        registry,
        ContextManager::new("test".to_string()),
        EngineConfig::new(5, false),
        workspace.clone(),
        ApprovalPolicy::Auto,
    );

    run_oneshot(&engine, "write twice".to_string(), run, None, &state_store).await;

    let report_path = workspace
        .state_dir
        .join("runs")
        .join(run_id.to_string())
        .join("report.json");
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    let mutations = report["tool_mutations"]
        .as_array()
        .expect("report should include tool mutations");

    assert_eq!(mutations.len(), 2);
    assert_eq!(mutations[1]["path"], "note.txt");
    assert_eq!(mutations[1]["operation"], "update");
    let diff = mutations[1]["diff"].as_str().unwrap();
    assert!(diff.contains("-hello"), "{diff}");
    assert!(diff.contains("+goodbye"), "{diff}");
}

#[tokio::test]
async fn read_file_rejects_parent_traversal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let outside = tmp.path().parent().unwrap().join("outside-rove-test.txt");
    std::fs::write(&outside, "outside").unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "read_file",
            serde_json::json!({"path": "../outside-rove-test.txt"}),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::PermissionDenied { reason } if reason.contains("escapes workspace")
    ));
    let _ = std::fs::remove_file(outside);
}

#[tokio::test]
async fn read_file_rejects_symlink_escape_when_supported() {
    let (_tmp, workspace, outside_file) = workspace_with_outside_file();
    let link = workspace.root.join("linked-outside.txt");
    if !create_file_symlink(&outside_file, &link) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "read_file",
            serde_json::json!({"path": "linked-outside.txt"}),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::PermissionDenied { reason } if reason.contains("escapes workspace")
    ));
}

#[tokio::test]
async fn write_file_rejects_existing_symlink_escape_when_supported() {
    let (_tmp, workspace, outside_file) = workspace_with_outside_file();
    let link = workspace.root.join("linked-outside.txt");
    if !create_file_symlink(&outside_file, &link) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "write_file",
            serde_json::json!({"path": "linked-outside.txt", "content": "changed"}),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::PermissionDenied { reason } if reason.contains("escapes workspace")
    ));
    assert_eq!(std::fs::read_to_string(outside_file).unwrap(), "outside");
}

#[tokio::test]
async fn write_file_still_allows_new_normal_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    executor
        .run(
            &ctx,
            "write_file",
            serde_json::json!({"path": "nested/note.txt", "content": "inside"}),
            CallId::new(),
        )
        .await
        .unwrap();

    assert_eq!(
        std::fs::read_to_string(workspace.root.join("nested").join("note.txt")).unwrap(),
        "inside"
    );
}

#[tokio::test]
async fn search_code_finds_literal_match_inside_workspace() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    std::fs::create_dir_all(workspace.root.join("src")).unwrap();
    std::fs::write(
        workspace.root.join("src").join("main.rs"),
        "fn unique_search_marker() {}\n",
    )
    .unwrap();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SearchCodeTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "search_code",
            serde_json::json!({
                "query": "unique_search_marker",
                "glob": "*.rs"
            }),
            CallId::new(),
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(output["match_count"], 1);
    assert_eq!(output["matches"][0]["path"], "src/main.rs");
    assert_eq!(output["matches"][0]["line"], 1);
    assert!(
        output["matches"][0]["text"]
            .as_str()
            .unwrap()
            .contains("unique_search_marker")
    );
}

#[tokio::test]
async fn search_code_rejects_parent_traversal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SearchCodeTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "search_code",
            serde_json::json!({
                "query": "secret",
                "path": "../"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::PermissionDenied { reason } | ToolError::InvalidInput { reason }
            if reason.contains("escapes workspace")
                || reason.contains("absolute")
                || reason.contains("empty")
                || reason.contains("invalid path")
    ));
}

#[tokio::test]
async fn search_code_rejects_symlink_escape_when_supported() {
    let (_tmp, workspace, outside_file) = workspace_with_outside_file();
    std::fs::write(&outside_file, "outside_secret_token").unwrap();
    let link = workspace.root.join("linked-outside.txt");
    if !create_file_symlink(&outside_file, &link) {
        return;
    }

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SearchCodeTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "search_code",
            serde_json::json!({
                "query": "outside_secret_token",
                "path": "linked-outside.txt"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::PermissionDenied { reason } if reason.contains("escapes workspace")
    ));
}

#[tokio::test]
async fn search_code_respects_max_matches_cap() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut content = String::new();
    for i in 0..20 {
        content.push_str(&format!("marker_line_{i}\n"));
    }
    std::fs::write(workspace.root.join("many.txt"), content).unwrap();

    let mut registry = ToolRegistry::new();
    registry.register(Box::new(SearchCodeTool::with_policy(
        workspace.root.clone(),
        SearchCodePolicy {
            max_matches: 3,
            ..SearchCodePolicy::default()
        },
    )));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "search_code",
            serde_json::json!({ "query": "marker_line_" }),
            CallId::new(),
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(output["match_count"], 3);
    assert_eq!(output["truncated"], true);
    assert_eq!(output["truncated_reason"], "max_matches");
}

#[tokio::test]
async fn search_code_is_registered_in_default_tool_registry() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let registry = rove_app_bootstrap::tool_registry(&workspace);
    assert!(registry.has("search_code"));
    assert!(registry.has("read_file"));
    assert!(registry.has("run_shell"));
}

#[tokio::test]
async fn run_shell_timeout_returns_structured_tool_error() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let command = if cfg!(windows) {
        "Start-Sleep -Milliseconds 200"
    } else {
        "sleep 0.2"
    };
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ShellTool::with_policy(
        workspace.root.clone(),
        ShellPolicy {
            timeout_ms: 50,
            ..ShellPolicy::default()
        },
    )));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "run_shell",
            serde_json::json!({"command": command}),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(err, ToolError::Timeout { timeout_ms: 50 }));
}

#[tokio::test]
async fn run_shell_output_is_truncated_and_marked() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let command = if cfg!(windows) {
        "Write-Output ('x' * 200)"
    } else {
        "printf '%*s' 200 '' | tr ' ' x"
    };
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ShellTool::with_policy(
        workspace.root.clone(),
        ShellPolicy {
            max_output_bytes: 32,
            ..ShellPolicy::default()
        },
    )));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let result = executor
        .run(
            &ctx,
            "run_shell",
            serde_json::json!({"command": command}),
            CallId::new(),
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();

    assert_eq!(output["stdout_truncated"], true);
    assert!(output["stdout"].as_str().unwrap().len() <= 32);
}

#[tokio::test]
async fn run_shell_call_timeout_cannot_increase_the_operator_limit() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ShellTool::with_policy(
        workspace.root.clone(),
        ShellPolicy {
            timeout_ms: 1000,
            ..ShellPolicy::default()
        },
    )));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    for timeout in [0, 1001, 3_600_001] {
        let err = executor
            .run(
                &ctx,
                "run_shell",
                serde_json::json!({
                    "command": "echo must-not-run", "timeout_ms": timeout
                }),
                CallId::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            ToolError::InvalidInput { .. } | ToolError::InvalidArgs { .. }
        ));
    }
    let command = if cfg!(windows) {
        "Start-Sleep -Seconds 1"
    } else {
        "sleep 1"
    };
    let err = executor
        .run(
            &ctx,
            "run_shell",
            serde_json::json!({
                "command": command, "timeout_ms": 50
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Timeout { timeout_ms: 50 }));
}

#[cfg(unix)]
#[tokio::test]
async fn run_shell_default_environment_excludes_unlisted_parent_values() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ShellTool::new(workspace.root.clone())));
    let executor = Executor::new(&registry);
    let result = executor
        .run(
            &tool_context(&workspace),
            "run_shell",
            serde_json::json!({
                "command": "env"
            }),
            CallId::new(),
        )
        .await
        .unwrap();
    let output: serde_json::Value = serde_json::from_str(&result.output).unwrap();
    let allowed = rove_tools::shell::default_environment_allowlist();
    for line in output["stdout"].as_str().unwrap().lines() {
        let name = line.split('=').next().unwrap();
        assert!(
            allowed.iter().any(|allowed| allowed == name)
                || ["PWD", "SHLVL", "_", "TMPDIR", "TMP", "TEMP"].contains(&name),
            "unexpected inherited variable: {name}"
        );
    }
}

#[tokio::test]
async fn save_memory_invalid_type_is_rejected_by_schema_before_execution() {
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
                "topic": "Project",
                "content": "Stable fact.",
                "type": "invalid"
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidArgs { reason } if reason.contains("type") && reason.contains("enum")
    ));
    assert!(!workspace.state_dir.join("memory").exists());
}

#[tokio::test]
async fn nested_schema_validation_rejects_array_items_before_execution() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(NestedFixtureTool {
        calls: calls.clone(),
    }));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "nested_fixture",
            serde_json::json!({
                "options": {
                    "modes": ["safe", 7],
                    "level": 3
                }
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidArgs { reason } if reason.contains("options.modes[1]")
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn nested_schema_validation_rejects_additional_properties_before_execution() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(NestedFixtureTool {
        calls: calls.clone(),
    }));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "nested_fixture",
            serde_json::json!({
                "options": {
                    "modes": ["safe"],
                    "level": 3,
                    "extra": true
                }
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidArgs { reason }
            if reason.contains("options.extra") && reason.contains("additional")
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn nested_schema_validation_rejects_numeric_bounds_before_execution() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(NestedFixtureTool {
        calls: calls.clone(),
    }));
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);

    let err = executor
        .run(
            &ctx,
            "nested_fixture",
            serde_json::json!({
                "options": {
                    "modes": ["safe"],
                    "level": 9
                }
            }),
            CallId::new(),
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        ToolError::InvalidArgs { reason }
            if reason.contains("options.level") && reason.contains("maximum")
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

fn tool_context(workspace: &Workspace) -> ToolContext<'_> {
    runtime_tool_context(
        CallId::new(),
        workspace,
        MemoryPaths::from_workspace(workspace, 8),
        ApprovalPolicy::Auto,
        None,
        CancellationToken::new(),
    )
}

fn workspace_with_outside_file() -> (TempDir, Workspace, PathBuf) {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace_root = tmp.path().join("workspace");
    std::fs::create_dir(&workspace_root).unwrap();
    let workspace = Workspace::detect(&workspace_root).unwrap();
    let outside_file = tmp.path().join("outside.txt");
    std::fs::write(&outside_file, "outside").unwrap();

    assert!(
        !outside_file
            .canonicalize()
            .unwrap()
            .starts_with(&workspace.root),
        "symlink escape fixture must target a file outside the workspace"
    );

    (tmp, workspace, outside_file)
}

#[cfg(unix)]
fn create_file_symlink(target: &std::path::Path, link: &std::path::Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

#[cfg(windows)]
fn create_file_symlink(target: &std::path::Path, link: &std::path::Path) -> bool {
    std::os::windows::fs::symlink_file(target, link).is_ok()
}

struct ComposedSchemaTool {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for ComposedSchemaTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "composed_fixture".to_string(),
            description: "Test executable composition and local references.".to_string(),
            parameters: serde_json::json!({
                "type":"object",
                "$defs":{"name":{"type":"string","pattern":"^[a-z]+$"}},
                "properties":{
                    "value":{"anyOf":[{"$ref":"#/$defs/name"},{"type":"null"}]},
                    "count":{"oneOf":[{"type":"number"},{"type":"integer"}]}
                },
                "required":["value","count"], "additionalProperties":false
            }),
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutput::text("validated"))
    }
}

#[tokio::test]
async fn composed_schemas_guard_registry_and_executor_before_side_effects() {
    let tmp = TempDir::new().unwrap();
    let workspace = Workspace::detect(tmp.path()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry
        .try_register(Box::new(ComposedSchemaTool {
            calls: Arc::clone(&calls),
        }))
        .unwrap();
    let executor = Executor::new(&registry);
    let ctx = tool_context(&workspace);
    for args in [
        serde_json::json!({"value":"123","count":1.5}),
        serde_json::json!({"value":false,"count":1.5}),
        serde_json::json!({"value":"ok","count":1}),
        serde_json::json!({"value":"ok","count":"1"}),
    ] {
        assert!(matches!(
            registry
                .execute("composed_fixture", args.clone(), &ctx)
                .await,
            Err(ToolError::InvalidArgs { .. })
        ));
        assert!(matches!(
            executor
                .run(&ctx, "composed_fixture", args, CallId::new())
                .await,
            Err(ToolError::InvalidArgs { .. })
        ));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    registry
        .execute(
            "composed_fixture",
            serde_json::json!({"value":null,"count":1.5}),
            &ctx,
        )
        .await
        .unwrap();
    executor
        .run(
            &ctx,
            "composed_fixture",
            serde_json::json!({"value":"ok","count":1.5}),
            CallId::new(),
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn scoped_rules_obey_never_and_session_identity_in_the_shared_engine() {
    use rove_app_bootstrap::approval_rules::{ApprovalRuleStore, RuleApprovalProvider};
    use rove_app_bootstrap::{AppConfig, UserStateRoots};
    use rove_foundation::approval_rules::{ApprovalRuleChoice, ApprovalRuleScope};
    use rove_foundation::types::{
        ApprovalDecision, PendingToolApproval, ToolApprovalProvider, ToolApprovalRequest,
    };
    struct RejectProvider;
    #[async_trait]
    impl ToolApprovalProvider for RejectProvider {
        async fn begin_approval(
            &self,
            _: ToolApprovalRequest,
        ) -> Result<PendingToolApproval, ToolError> {
            Ok(PendingToolApproval::new(async { ApprovalDecision::Reject }))
        }
    }
    for (policy, same_session, outside, expected) in [
        (ApprovalPolicy::Ask, true, false, true),
        (ApprovalPolicy::Never, true, false, false),
        (ApprovalPolicy::Ask, false, false, false),
        (ApprovalPolicy::Ask, true, true, false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("work");
        std::fs::create_dir(&root).unwrap();
        let workspace = Workspace::detect(&root).unwrap();
        let mut config = AppConfig::default();
        config.source_summary.workspace_root = workspace.root.clone();
        config.user_state_roots = Some(UserStateRoots::from_root(temp.path().join("operator")));
        let rules = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
        let session_id = SessionId::new();
        rules
            .grant(
                &ToolApprovalRequest {
                    session_id: Some(session_id),
                    rule_grant: None,
                    call_id: CallId::new(),
                    name: "write_file".into(),
                    args: serde_json::json!({}),
                    reason: "operator".into(),
                },
                &ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Session,
                    command_prefix: None,
                },
            )
            .unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
        let path = if outside {
            "../outside.txt"
        } else {
            "result.txt"
        };
        let call =
            serde_json::json!({"tool":"write_file","args":{"path":path,"content":"allowed"}})
                .to_string();
        let engine = Engine::with_workspace(
            Box::new(FakeModelClient::new(vec![call, "done".into()])),
            registry,
            ContextManager::new("fixture".into()),
            EngineConfig::new(4, false),
            workspace.clone(),
            policy,
        )
        .with_approval_provider(Arc::new(RuleApprovalProvider {
            store: rules,
            inner: Arc::new(RejectProvider),
        }));
        let store = StateStore::new(&workspace.state_dir);
        let run = store
            .start_run(
                if same_session {
                    session_id
                } else {
                    SessionId::new()
                },
                rove_foundation::types::JobId::new(),
                RunId::new(),
            )
            .unwrap();
        let trace = run.run_dir.join("trace.jsonl");
        run_oneshot(&engine, "test authorization".into(), run, None, &store).await;
        assert_eq!(root.join("result.txt").exists(), expected);
        assert!(!temp.path().join("outside.txt").exists());
        let trace = std::fs::read_to_string(trace).unwrap();
        assert_eq!(
            trace.contains("approval_rule_applied"),
            policy == ApprovalPolicy::Ask && same_session
        );
        if expected {
            assert!(!trace.contains("tool_call_approval_needed"));
        }
    }
}
