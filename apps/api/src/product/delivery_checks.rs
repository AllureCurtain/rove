//! Local acceptance uses the product session's shell policy and write lease.

use std::sync::Arc;
use std::time::Instant;

use rove_app_bootstrap::{AppConfig, tool_registry_with_shell_policy};
use rove_core::{CallId, ToolError};
use rove_foundation::root::Workspace;
use rove_foundation::types::ApprovalPolicy;
use rove_product_store::delivery_validation::{self, validate_delivery_attempt};
use rove_product_store::{
    DeliveryCheckResult, DeliveryCheckRule, DeliveryValidationReport, DeliveryWorktree,
    MAX_DELIVERY_CHECK_OUTPUT_BYTES, ProductSessionId, delivery_conflict,
};
use rove_tools::Executor;
use rove_tools::collaboration::{WorkspaceWriteLock, workspace_write_lock};
use rove_tools::runtime_context::runtime_tool_context;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use crate::{ApiError, ApiState};

pub(super) type DeliveryValidationRequest<'a> =
    delivery_validation::DeliveryValidationRequest<'a, DeliveryCheckRule>;

pub(super) async fn validate(
    state: &ApiState,
    worktree: &DeliveryWorktree,
    request: DeliveryValidationRequest<'_>,
    cancel: CancellationToken,
) -> Result<DeliveryValidationReport, ApiError> {
    super::delivery::ensure_worktree_authority(state, worktree).await?;
    if request.worktree != std::path::Path::new(&worktree.worktree_path) {
        return Err(delivery_conflict("validation workspace changed").into());
    }
    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let mut results = Vec::with_capacity(request.checks.len());
    if !request.checks.is_empty() {
        let attempt = super::delivery::latest_attempt_for_worktree(state, &worktree.id).await?;
        let session_id = attempt
            .as_ref()
            .map_or(&worktree.product_session_id, |attempt| {
                &attempt.product_session_id
            })
            .parse::<ProductSessionId>()
            .map_err(|_| ApiError::internal("invalid delivery session"))?;
        let store = state.product_store()?;
        let session = store.get_session_context(&session_id).await?;
        if session.workspace.id.as_str() != worktree.workspace_id
            || session.workspace.canonical_root != request.worktree
        {
            return Err(delivery_conflict("validation session is outside the worktree").into());
        }
        let model = store.get_session_model_config(&session_id).await?;
        let (workspace, config, _) = crate::product_session_execution_config(
            state,
            &session.workspace,
            &store,
            &model,
            None,
            false,
        )
        .await?;
        for rule in request.checks {
            super::delivery::ensure_worktree_authority(state, worktree).await?;
            let policy = crate::resolve_product_job_approval_policy(state, &session_id).await?;
            results.push(run_check(&workspace, &config, policy, rule, cancel.clone()).await);
            if cancel.is_cancelled() {
                break;
            }
        }
        super::delivery::ensure_worktree_authority(state, worktree).await?;
    }
    let mut report = validate_delivery_attempt(delivery_validation::DeliveryValidationRequest {
        attempt_id: request.attempt_id,
        worktree: request.worktree,
        artifacts: request.artifacts,
        baseline: request.baseline,
        checks: &results,
        source_changed: request.source_changed,
    })
    .await?;
    report.started_at = started_at;
    Ok(report)
}

#[derive(Deserialize)]
struct ShellOutput {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

fn redact(text: &str) -> String {
    let text = rove_foundation::secrets::registry().redact_text(text);
    rove_foundation::secret_patterns::redact_secret_patterns(text).0
}

async fn run_check(
    workspace: &Workspace,
    config: &AppConfig,
    policy: ApprovalPolicy,
    rule: &DeliveryCheckRule,
    cancel: CancellationToken,
) -> DeliveryCheckResult {
    let started = Instant::now();
    let mut result = DeliveryCheckResult {
        command: redact(&rule.command),
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        truncated: false,
        duration_ms: 0,
        failure_reason: None,
    };
    // An unattended check has no pending tool turn where the user could approve
    // a command hook. Never skip the hook and run the guarded command anyway.
    if cancel.is_cancelled() || config.hooks.call_cost("run_shell") > 1 {
        result.failure_reason = Some(if cancel.is_cancelled() {
            "validation was interrupted".into()
        } else {
            "shell hooks require an interactive session".into()
        });
        return result;
    }
    let mut shell = config.shell_policy();
    shell.max_output_bytes = shell.max_output_bytes.min(MAX_DELIVERY_CHECK_OUTPUT_BYTES);
    let registry = tool_registry_with_shell_policy(workspace, shell);
    let call = CallId::new();
    let context = runtime_tool_context(
        call,
        workspace,
        config.memory_paths(),
        policy,
        None,
        cancel.clone(),
    )
    .with_extension(Arc::new(WorkspaceWriteLock(workspace_write_lock(
        &workspace.root,
    ))));
    let args = serde_json::json!({"command": rule.command, "timeout_ms": rule.timeout_ms});
    let output = Executor::new(&registry)
        .run(&context, "run_shell", args, call)
        .await;
    result.duration_ms = started.elapsed().as_millis() as u64;
    match output {
        Ok(output) => match serde_json::from_str::<ShellOutput>(&output.output) {
            Ok(shell) => {
                result.stdout = redact(&shell.stdout);
                result.stderr = redact(&shell.stderr);
                result.truncated = shell.stdout_truncated || shell.stderr_truncated;
                result.exit_code = shell.exit_code;
                result.failure_reason = match shell.exit_code {
                    Some(0) => None,
                    Some(code) => Some(format!("check exited with status {code}")),
                    None => Some("check did not return an exit status".into()),
                };
            }
            Err(_) => result.failure_reason = Some("invalid local check result".into()),
        },
        Err(ToolError::PermissionDenied { reason }) => {
            result.failure_reason = Some(redact(&reason))
        }
        Err(error) => result.failure_reason = Some(redact(&error.to_string())),
    }
    if cancel.is_cancelled() {
        result.exit_code = None;
        result.failure_reason = Some("validation was interrupted".into());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unattended_checks_cannot_elevate_the_session_policy() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace.root);
        let rule = DeliveryCheckRule {
            command: "echo checked > result.txt".into(),
            timeout_ms: 5000,
        };
        for policy in [ApprovalPolicy::Ask, ApprovalPolicy::Never] {
            let result =
                run_check(&workspace, &config, policy, &rule, CancellationToken::new()).await;
            assert!(result.exit_code.is_none());
            assert!(result.failure_reason.is_some());
            assert!(!workspace.root.join("result.txt").exists());
        }
        config.tool.shell.timeout_ms = 20;
        let result = run_check(
            &workspace,
            &config,
            ApprovalPolicy::Auto,
            &rule,
            CancellationToken::new(),
        )
        .await;
        assert!(result.exit_code.is_none());
        assert!(!workspace.root.join("result.txt").exists());
    }
}
