//! Validated and authorized tool execution through the shared registry.

use crate::hooks::{HookRegistry, PostToolHookContext};
use crate::runtime_context::runtime_tool_services;
use rove_core::{
    ArtifactTrust, Sensitivity, ToolArtifactKind, ToolArtifactSource, ToolError,
    ToolOutputEnvelope, ToolRegistry, ToolResultOutcome,
};
use rove_foundation::boundary::check_tool_allowed;
use rove_foundation::types::{
    CallId, ToolContext, ToolDescriptor, ToolExecutionMetadata, ToolMutation, ToolResult,
    ToolRiskLevel,
};
use rove_foundation::user_input::RegisteredUserInput;
use rove_review::{descriptor_allowed, is_review_mode};
use tokio::sync::mpsc;

/// The executor runs tools through the pipeline.
///
/// M0 pipeline (simplified):
///   1. Look up tool in registry
///   2. Execute
///
/// M1 pipeline (full):
///   schema → validate_input → permission → pre-hook → exec → post-hook → diff
pub struct Executor<'a> {
    registry: &'a ToolRegistry,
    hooks: HookRegistry,
}

impl<'a> Executor<'a> {
    pub fn new(registry: &'a ToolRegistry) -> Self {
        Self::with_hooks(registry, HookRegistry::default())
    }

    pub fn with_hooks(registry: &'a ToolRegistry, hooks: HookRegistry) -> Self {
        Self { registry, hooks }
    }

    /// Execute a tool call through the pipeline.
    pub async fn run(
        &self,
        ctx: &ToolContext<'_>,
        name: &str,
        args: serde_json::Value,
        call_id: CallId,
    ) -> Result<ToolResult, ToolError> {
        self.run_with_input_events(ctx, name, args, call_id, None)
            .await
    }

    pub async fn run_with_input_events(
        &self,
        ctx: &ToolContext<'_>,
        name: &str,
        args: serde_json::Value,
        call_id: CallId,
        input_events: Option<mpsc::Sender<RegisteredUserInput>>,
    ) -> Result<ToolResult, ToolError> {
        // Step 1: schema lookup
        let schema = self.registry.descriptor(name)?;

        // Step 2: input validation
        validate_args(&schema.parameters, &args)?;

        // Review authorization is checked before hooks and before any
        // permission/approval path can observe or influence the call.
        let services = runtime_tool_services(ctx)?;
        if is_review_mode(services.run_mode) && !descriptor_allowed(&schema) {
            return Err(ToolError::PermissionDenied {
                reason: "review mode forbids non-read-only tool".to_string(),
            });
        }

        if let Some(plan_mode) = ctx.extension::<crate::plan_mode::PlanModeRuntime>()
            && plan_mode.is_active()
            && !crate::plan_mode::is_tool_allowed_in_plan_mode(&schema)
        {
            return Err(ToolError::PermissionDenied {
                reason: format!(
                    "plan mode forbids mutating or disallowed tool '{}'; use read-only research tools or hosted planning tools until the plan is approved",
                    schema.name
                ),
            });
        }

        // Permission denial must precede hook side effects.
        check_tool_allowed(&schema, services.approval_policy)?;
        self.hooks.run_pre_tool(ctx, name, &args).await?;

        // Step 5: execute. Destructive operations share a workspace write
        // lease so independent agents cannot interleave check-then-write
        // sequences. Read-only tools remain concurrent.
        let write_guard = if schema.destructive {
            if let Some(lock) = ctx.extension::<crate::collaboration::WorkspaceWriteLock>() {
                tokio::select! {
                    guard = lock.0.clone().lock_owned() => Some(guard),
                    _ = ctx.cancel_token.cancelled() => {
                        return Err(ToolError::ExecutionFailed {
                            reason: "cancelled while waiting for the workspace write lock".to_string(),
                        });
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let facts = std::sync::Arc::new(crate::file_reads::CallFacts::default());
        let invocation = ctx.clone().with_extension(facts.clone());
        let mut output = rove_foundation::user_input::scope(
            call_id,
            input_events,
            self.registry.execute(name, args.clone(), &invocation),
        )
        .await?;
        drop(write_guard);
        retain_eligible_output(ctx, name, &mut output).await;
        let mut metadata = completion_metadata(&schema, &output.mutations, output.outcome());
        metadata.observed_files =
            std::mem::take(&mut *facts.0.lock().expect("invocation observations"));
        if name == "run_shell" {
            metadata.verification_exit_code =
                extract_verification_exit_code(&args, &output.content);
        }

        // Step 6: result wrapping. Hand transient multimodal blocks off via the
        // per-call collector so `ToolResult` and `StreamEvent` stay unchanged.
        if !output.model_media.is_empty()
            && let Some(collector) = ctx.extension::<crate::runtime_context::CallMediaCollector>()
        {
            collector
                .0
                .lock()
                .expect("call media collector")
                .extend(std::mem::take(&mut output.model_media));
        }
        let result = ToolResult {
            call_id,
            output: output.content,
            mutations: output.mutations,
            metadata,
            envelope: output.envelope,
        };

        // Step 7: post-tool hooks
        self.hooks
            .run_post_tool(&PostToolHookContext {
                tool_context: ctx,
                name,
                args: &args,
                result: &result,
            })
            .await;

        Ok(result)
    }
}

async fn retain_eligible_output(
    ctx: &ToolContext<'_>,
    name: &str,
    output: &mut rove_core::ToolOutput,
) {
    if !matches!(
        name,
        "read_file"
            | "read_document"
            | "code_outline"
            | "search_code"
            | "list_directory"
            | "glob_paths"
            | "run_shell"
            | "git_diff"
            | "git_log"
    ) || output.content.is_empty()
    {
        return;
    }
    let Ok(services) = runtime_tool_services(ctx) else {
        return;
    };
    // Review source text is intentionally available to the in-process model,
    // but the immutable snapshot is its only durable source authority. Do not
    // duplicate read/search payloads into the run's Tool Artifact store.
    if is_review_mode(services.run_mode) {
        return;
    }
    let Some(store) = services.tool_artifacts.as_ref() else {
        return;
    };
    let sensitivity = local_tool_output_sensitivity(&output.content);
    if sensitivity == Sensitivity::Sensitive {
        return;
    }
    let source = ToolArtifactSource {
        run_id: store.run_id(),
        call_id: ctx.call_id.to_string(),
        remote_tool_name: Some(name.to_string()),
        captured_at: chrono::Utc::now().to_rfc3339(),
        ..ToolArtifactSource::default()
    };
    let Ok(artifact) = store
        .put(
            ToolArtifactKind::Text,
            output.content.as_bytes(),
            source,
            rove_state::state::tool_artifacts::ArtifactClaim {
                mime_type: Some("text/plain; charset=utf-8".to_string()),
                ..rove_state::state::tool_artifacts::ArtifactClaim::default()
            },
            sensitivity,
            ArtifactTrust::LocalTool,
        )
        .await
    else {
        return;
    };
    if name == "run_shell"
        && output.content.len() > 16 * 1024
        && let Ok(mut receipt) = serde_json::from_str::<serde_json::Value>(&output.content)
    {
        for key in ["stdout", "stderr"] {
            if let Some(value) = receipt[key].as_str()
                && value.len() > 8192
            {
                receipt[key] = format!(
                    "{} … {}",
                    &value[..value.floor_char_boundary(4096)],
                    &value[value.ceil_char_boundary(value.len() - 4096)..]
                )
                .into();
                receipt[format!("{key}_truncated")] = true.into();
            }
        }
        receipt["artifact_id"] = artifact.artifact_id.to_string().into();
        output.content = receipt.to_string();
    }
    let mut envelope = output
        .envelope
        .take()
        .map(|envelope| *envelope)
        .unwrap_or_else(|| ToolOutputEnvelope::text(output.content.clone()));
    if envelope
        .artifacts
        .iter()
        .all(|existing| existing.artifact_id != artifact.artifact_id)
    {
        envelope.artifacts.push(artifact);
    }
    output.envelope = Some(Box::new(envelope));
}

fn local_tool_output_sensitivity(content: &str) -> Sensitivity {
    let lower = content.to_ascii_lowercase();
    let sensitive_path = lower.contains("\"path\":\".env")
        || lower.contains("\"path\":\".git/")
        || lower.contains("\"path\":\".rove/")
        || lower.contains(".pem\"")
        || lower.contains(".key\"");
    let secret_assignment = content.lines().any(|line| {
        let line = line.trim();
        let Some((name, value)) = line.split_once('=') else {
            return false;
        };
        let name = name.to_ascii_uppercase();
        !value.trim().is_empty()
            && ["SECRET", "TOKEN", "PASSWORD", "API_KEY", "PRIVATE_KEY"]
                .iter()
                .any(|marker| name.contains(marker))
    });
    if sensitive_path || secret_assignment {
        Sensitivity::Sensitive
    } else {
        Sensitivity::Normal
    }
}

/// Validate arguments before any hook or tool side effect.
pub fn validate_args(
    schema: &serde_json::Value,
    args: &serde_json::Value,
) -> Result<(), ToolError> {
    rove_core::validate_tool_args(schema, args)
}

/// Metadata for a tool that returned rather than failed.
///
/// The status comes from the rich outcome, not from the fact that the call
/// returned: a partial, cancelled, or indeterminate envelope must not be
/// recorded as a plain success.
fn completion_metadata(
    schema: &ToolDescriptor,
    mutations: &[ToolMutation],
    outcome: ToolResultOutcome,
) -> ToolExecutionMetadata {
    ToolExecutionMetadata {
        status: outcome.to_execution_status(),
        observed_files: Vec::new(),
        error_code: (outcome != ToolResultOutcome::Success).then(|| match outcome {
            ToolResultOutcome::Partial => "tool_partial_result".to_string(),
            ToolResultOutcome::Rejected => "tool_rejected".to_string(),
            ToolResultOutcome::Cancelled => "tool_cancelled".to_string(),
            ToolResultOutcome::TimedOutKnownNotSent => "tool_timed_out_not_sent".to_string(),
            ToolResultOutcome::Indeterminate => "tool_indeterminate_effect".to_string(),
            ToolResultOutcome::Error | ToolResultOutcome::Success => "tool_error".to_string(),
        }),
        security_event_type: None,
        risk_level: if schema.destructive {
            ToolRiskLevel::High
        } else {
            ToolRiskLevel::Low
        },
        read_only: !schema.destructive,
        affected_paths: mutations
            .iter()
            .map(|mutation| mutation.path.clone())
            .collect(),
        workspace_changed: !mutations.is_empty(),
        diff_summary: mutations
            .iter()
            .map(|mutation| format!("{:?}: {}", mutation.operation, mutation.path))
            .collect(),
        verification_exit_code: None,
    }
}

fn extract_verification_exit_code(args: &serde_json::Value, content: &str) -> Option<i32> {
    let parsed = serde_json::from_str::<serde_json::Value>(content).ok()?;
    let command = args
        .get("command")
        .and_then(serde_json::Value::as_str)
        .or_else(|| parsed.get("command").and_then(serde_json::Value::as_str))?;
    if !is_verification_command(command) {
        return None;
    }
    parsed
        .get("exit_code")
        .and_then(serde_json::Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
}

fn is_verification_command(command: &str) -> bool {
    for segment in command.split(['\n', ';', '|']) {
        for part in segment.split("&&").flat_map(|s| s.split("||")) {
            let tokens: Vec<String> = part
                .split_whitespace()
                .map(|raw| {
                    raw.trim_matches(|c| c == '"' || c == '\'')
                        .to_ascii_lowercase()
                })
                .filter(|tok| !tok.is_empty())
                .collect();
            let mut non_env = tokens
                .iter()
                .skip_while(|tok| tok.contains('=') && !tok.starts_with('-'));
            let Some(first) = non_env.next() else {
                continue;
            };
            let cmd = first.rsplit('/').next().unwrap_or(first.as_str());
            if matches!(
                cmd,
                "echo" | "printf" | "cat" | "ls" | "rm" | "mkdir" | "touch"
            ) {
                continue;
            }
            if matches!(
                cmd,
                "pytest"
                    | "unittest"
                    | "vitest"
                    | "jest"
                    | "tsc"
                    | "typecheck"
                    | "lint"
                    | "eslint"
                    | "ruff"
                    | "mypy"
                    | "rspec"
                    | "make"
            ) {
                return true;
            }
            if tokens.windows(2).any(|pair| {
                pair[0].rsplit('/').next().unwrap_or(&pair[0]) == "go" && pair[1] == "test"
            }) {
                return true;
            }
            if non_env.any(|tok| {
                matches!(
                    tok.as_str(),
                    "test"
                        | "check"
                        | "clippy"
                        | "build"
                        | "pytest"
                        | "unittest"
                        | "vitest"
                        | "jest"
                        | "tsc"
                        | "typecheck"
                        | "lint"
                        | "eslint"
                        | "ruff"
                        | "mypy"
                        | "rspec"
                )
            }) {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use tokio_util::sync::CancellationToken;

    use super::{Executor, local_tool_output_sensitivity};
    use crate::runtime_context::{
        runtime_tool_context, runtime_tool_context_with_mode_and_artifacts,
    };
    use rove_core::{Sensitivity, Tool, ToolOutput, ToolRegistry};
    use rove_foundation::environment::local_environment;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{
        ApprovalPolicy, CallId, RunId, RunMode, ToolContext, ToolDescriptor, ToolExecutionStatus,
        ToolMutation, ToolMutationOperation, ToolRiskLevel,
    };
    use rove_state::memory::paths::MemoryPaths;
    use rove_state::state::tool_artifacts::ToolArtifactStore;

    struct MutatingTool;

    struct BooleanTool;

    struct ReadFileTool;

    #[async_trait]
    impl Tool for ReadFileTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                destructive: false,
                parallel_safe: true,
                interactive: false,
                capability_id: Some("workspace.fs.read".to_string()),
                capability: None,
            }
        }

        async fn execute(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext<'_>,
        ) -> Result<ToolOutput, rove_core::ToolError> {
            Ok(ToolOutput {
                content: "ordinary source text".to_string(),
                mutations: Vec::new(),
                envelope: None,
                model_media: Vec::new(),
            })
        }
    }

    #[async_trait]
    impl Tool for BooleanTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: "search".to_string(),
                description: "Search".to_string(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": { "regex": { "type": "boolean" } },
                    "additionalProperties": false
                }),
                destructive: true,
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
        ) -> Result<ToolOutput, rove_core::ToolError> {
            panic!("schema-invalid input must fail before permission or dispatch")
        }
    }

    #[async_trait]
    impl Tool for MutatingTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: "write_note".to_string(),
                description: "Write a note".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                destructive: true,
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
        ) -> Result<ToolOutput, rove_core::ToolError> {
            Ok(ToolOutput {
                content: "wrote note".to_string(),
                mutations: vec![ToolMutation {
                    path: "notes/today.md".to_string(),
                    operation: ToolMutationOperation::Update,
                    diff: Some("+hello".to_string()),
                    before_version: None,
                    after_version: None,
                }],
                envelope: None,
                model_media: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn successful_tool_result_includes_execution_metadata() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(MutatingTool));
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Auto,
            None,
            CancellationToken::new(),
        );

        let result = Executor::new(&registry)
            .run(&ctx, "write_note", serde_json::json!({}), CallId::new())
            .await
            .unwrap();

        assert_eq!(result.metadata.status, ToolExecutionStatus::Ok);
        assert_eq!(result.metadata.risk_level, ToolRiskLevel::High);
        assert!(!result.metadata.read_only);
        assert!(result.metadata.workspace_changed);
        assert_eq!(result.metadata.affected_paths, vec!["notes/today.md"]);
        assert_eq!(result.metadata.diff_summary, vec!["Update: notes/today.md"]);
    }

    #[tokio::test]
    async fn type_error_names_field_types_value_and_bounded_correction_before_approval() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(BooleanTool));
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Never,
            None,
            CancellationToken::new(),
        );

        let error = Executor::new(&registry)
            .run(
                &ctx,
                "search",
                serde_json::json!({"regex":"true"}),
                CallId::new(),
            )
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("field 'regex'"));
        assert!(message.contains("JSON boolean"));
        assert!(message.contains("received string \"true\""));
        assert!(message.contains(r#"Retry with {"regex":true}"#));
        assert!(!message.contains("Permission denied"));
        assert!(message.len() < 512);
    }

    #[tokio::test]
    async fn review_read_output_is_not_retained_as_a_durable_tool_artifact() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ReadFileTool));
        let store = Arc::new(ToolArtifactStore::new(
            tmp.path().join("runs").join(RunId::new().to_string()),
        ));
        let ctx = runtime_tool_context_with_mode_and_artifacts(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Never,
            None,
            CancellationToken::new(),
            local_environment(&workspace),
            Some(Arc::clone(&store)),
            RunMode::Review,
        );

        let result = Executor::new(&registry)
            .run(&ctx, "read_file", serde_json::json!({}), CallId::new())
            .await
            .unwrap();

        assert_eq!(result.output, "ordinary source text");
        assert!(
            result
                .envelope
                .as_deref()
                .is_none_or(|envelope| envelope.artifacts.is_empty())
        );
        assert!(store.ledger().await.unwrap().is_empty());
    }

    #[test]
    fn secret_shaped_local_output_is_not_eligible_for_normal_retention() {
        assert_eq!(
            local_tool_output_sensitivity("API_KEY=live-value"),
            Sensitivity::Sensitive
        );
        assert_eq!(
            local_tool_output_sensitivity(r#"{"path":".env","content":"x"}"#),
            Sensitivity::Sensitive
        );
        assert_eq!(
            local_tool_output_sensitivity("API_KEY=live-value"),
            Sensitivity::Sensitive
        );
        assert_eq!(
            local_tool_output_sensitivity(r#"{"entries":[{"path":".rove/config.toml"}]}"#),
            Sensitivity::Sensitive
        );
        assert_eq!(
            local_tool_output_sensitivity("token is discussed here"),
            Sensitivity::Normal
        );
    }

    #[test]
    fn verification_command_detection_and_exit_code_extraction() {
        use super::{extract_verification_exit_code, is_verification_command};

        for cmd in [
            "cargo test -p rove-core",
            "cargo clippy --workspace",
            "cargo check",
            "cargo build",
            "cd apps/web && pnpm test",
            "npm run typecheck",
            "pytest -q",
            "python -m unittest discover",
            "npx vitest run",
            "jest",
            "npx tsc --noEmit",
            "eslint src/",
            "ruff check .",
            "mypy src",
            "rspec spec/",
            "make test",
            "go test ./...",
        ] {
            assert!(is_verification_command(cmd), "expected verification: {cmd}");
        }

        for cmd in ["echo hello", "ls -la", "cat README.md", "rm -rf build"] {
            assert!(
                !is_verification_command(cmd),
                "unexpected verification match: {cmd}"
            );
        }

        let content = serde_json::json!({
            "command": "cargo test",
            "exit_code": 101,
            "stdout": "",
            "stderr": "failed"
        })
        .to_string();
        assert_eq!(
            extract_verification_exit_code(&serde_json::json!({"command": "cargo test"}), &content),
            Some(101)
        );
        assert_eq!(
            extract_verification_exit_code(&serde_json::json!({"command": "echo hi"}), &content),
            None
        );
    }

    struct CountingPreHook {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait]
    impl crate::hooks::PreToolHook for CountingPreHook {
        async fn before_tool(
            &self,
            _ctx: &ToolContext<'_>,
            _name: &str,
            _args: &serde_json::Value,
        ) -> Result<(), rove_core::ToolError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    struct StubWriteFileTool;

    #[async_trait]
    impl Tool for StubWriteFileTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: "write_file".to_string(),
                description: "Write a file".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                destructive: true,
                parallel_safe: false,
                interactive: false,
                capability_id: Some("workspace.fs.write".to_string()),
                capability: None,
            }
        }

        async fn execute(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext<'_>,
        ) -> Result<ToolOutput, rove_core::ToolError> {
            Ok(ToolOutput::text("wrote file"))
        }
    }

    struct StubCreateSubtaskGroupTool;

    #[async_trait]
    impl Tool for StubCreateSubtaskGroupTool {
        fn schema(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: "create_subtask_group".to_string(),
                description: "Create subtask group".to_string(),
                parameters: serde_json::json!({"type": "object"}),
                destructive: false,
                parallel_safe: false,
                interactive: false,
                capability_id: Some("agent.collaborate.create".to_string()),
                capability: None,
            }
        }

        async fn execute(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext<'_>,
        ) -> Result<ToolOutput, rove_core::ToolError> {
            Ok(ToolOutput::text("created group"))
        }
    }

    #[tokio::test]
    async fn plan_mode_gate_blocks_mutators_before_hooks_even_under_auto_or_never() {
        use std::sync::atomic::Ordering;

        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(ReadFileTool));
        registry.register(Box::new(StubWriteFileTool));
        registry.register(Box::new(StubCreateSubtaskGroupTool));
        registry.register(Box::new(crate::plan_mode::UpdatePlanDraftTool));

        let pre_hook = Arc::new(CountingPreHook {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        struct SharedPreHook(Arc<CountingPreHook>);
        #[async_trait]
        impl crate::hooks::PreToolHook for SharedPreHook {
            async fn before_tool(
                &self,
                ctx: &ToolContext<'_>,
                name: &str,
                args: &serde_json::Value,
            ) -> Result<(), rove_core::ToolError> {
                self.0.before_tool(ctx, name, args).await
            }
        }
        let hooks = crate::hooks::HookRegistry::new()
            .with_pre_tool(Box::new(SharedPreHook(Arc::clone(&pre_hook))));
        let executor = Executor::with_hooks(&registry, hooks);

        for policy in [ApprovalPolicy::Auto, ApprovalPolicy::Never] {
            let plan_mode = Arc::new(crate::plan_mode::PlanModeRuntime::new(None));
            plan_mode.enter_by_user(policy);
            let ctx = runtime_tool_context(
                CallId::new(),
                &workspace,
                MemoryPaths::from_workspace(&workspace, 8),
                policy,
                None,
                CancellationToken::new(),
            )
            .with_extension(Arc::clone(&plan_mode));

            let read = executor
                .run(&ctx, "read_file", serde_json::json!({}), CallId::new())
                .await
                .unwrap();
            assert_eq!(read.output, "ordinary source text");

            executor
                .run(
                    &ctx,
                    "update_plan_draft",
                    serde_json::json!({
                        "goal": "Safe plan",
                        "steps": [{"title": "Inspect"}]
                    }),
                    CallId::new(),
                )
                .await
                .unwrap();

            let hooks_before_blocked = pre_hook.calls.load(Ordering::SeqCst);

            let write_err = executor
                .run(&ctx, "write_file", serde_json::json!({}), CallId::new())
                .await
                .unwrap_err();
            assert!(matches!(
                write_err,
                rove_core::ToolError::PermissionDenied { .. }
            ));

            let group_err = executor
                .run(
                    &ctx,
                    "create_subtask_group",
                    serde_json::json!({}),
                    CallId::new(),
                )
                .await
                .unwrap_err();
            assert!(matches!(
                group_err,
                rove_core::ToolError::PermissionDenied { .. }
            ));
            assert_eq!(
                pre_hook.calls.load(Ordering::SeqCst),
                hooks_before_blocked,
                "blocked tools must fail before pre-tool hooks run"
            );

            if policy == ApprovalPolicy::Auto {
                plan_mode.resolve_approved(ApprovalPolicy::Auto, None);
                let after_approval = executor
                    .run(&ctx, "write_file", serde_json::json!({}), CallId::new())
                    .await
                    .unwrap();
                assert_eq!(after_approval.output, "wrote file");
            }
        }
    }
}
