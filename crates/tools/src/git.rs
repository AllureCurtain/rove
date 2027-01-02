//! Shell-free, hardened built-in Git tools.
//!
//! Every invocation runs `git` directly (never through a shell), disables
//! external fsmonitor/hooks/file protocols, validates paths against the
//! workspace boundary, and rejects leading-dash values to block option
//! injection.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde_json::Value;

use crate::coding::{map_environment_error, normalize_tool_path};
use crate::runtime_context::runtime_tool_services;
use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use rove_foundation::environment::{ProcessOutput, ProcessRequest};

const GIT_TIMEOUT_MS: u64 = 15_000;
const GIT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_REF_BYTES: usize = 256;
const MAX_PATHS: usize = 64;
const MAX_COMMIT_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_LOG_LIMIT: u64 = 50;
const DEFAULT_LOG_LIMIT: u64 = 15;

fn base_git_args(no_optional_locks: bool) -> Vec<String> {
    let mut args = Vec::new();
    if no_optional_locks {
        args.push("--no-optional-locks".to_string());
    }
    args.extend(
        [
            "-c",
            "protocol.file.allow=never",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ]
        .into_iter()
        .map(str::to_string),
    );
    args
}

async fn run_git(ctx: &ToolContext<'_>, args: Vec<String>) -> Result<ProcessOutput, ToolError> {
    let services = runtime_tool_services(ctx)?;
    if !services.environment.capabilities().process_run {
        return Err(ToolError::PermissionDenied {
            reason: "execution capability unavailable: process_run".to_string(),
        });
    }
    let request = ProcessRequest {
        program: "git".to_string(),
        args,
        cwd: services.workspace.root.clone(),
        environment: BTreeMap::from([
            ("GIT_TERMINAL_PROMPT".to_string(), "0".to_string()),
            ("LC_ALL".to_string(), "C.UTF-8".to_string()),
        ]),
        clear_environment: true,
        environment_allowlist: crate::shell::default_environment_allowlist(),
        workspace_sandbox: false,
        timeout_ms: GIT_TIMEOUT_MS,
        max_output_bytes: GIT_MAX_OUTPUT_BYTES,
    };
    services
        .environment
        .processes()
        .run(request, ctx.cancel_token.clone())
        .await
        .map_err(map_environment_error)
}

fn validate_ref_value(field: &str, raw: &str) -> Result<String, ToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} must not be empty"),
        });
    }
    if trimmed.len() > MAX_REF_BYTES {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} exceeds {MAX_REF_BYTES} bytes"),
        });
    }
    if trimmed.starts_with('-') {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} must not start with '-'"),
        });
    }
    if trimmed
        .chars()
        .any(|c| c == '\0' || c.is_whitespace() || c.is_control())
    {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} contains invalid whitespace or control characters"),
        });
    }
    Ok(trimmed.to_string())
}

fn validate_git_path(raw: &str, refuse_rove: bool) -> Result<String, ToolError> {
    let normalized = normalize_tool_path(raw)?;
    if normalized.starts_with('-') {
        return Err(ToolError::InvalidInput {
            reason: "path must not start with '-'".to_string(),
        });
    }
    if refuse_rove
        && normalized
            .to_ascii_lowercase()
            .split('/')
            .any(|segment| segment == ".rove" || segment == ".git")
    {
        return Err(ToolError::PermissionDenied {
            reason: "protected workspace metadata (.git, .rove) cannot be staged".to_string(),
        });
    }
    Ok(normalized)
}

fn parse_paths_arg(
    args: &Value,
    field: &str,
    required: bool,
    refuse_rove: bool,
) -> Result<Vec<String>, ToolError> {
    let Some(value) = args.get(field) else {
        if required {
            return Err(ToolError::InvalidArgs {
                reason: format!("Missing required argument: {field}"),
            });
        }
        return Ok(Vec::new());
    };
    let array = value.as_array().ok_or_else(|| ToolError::InvalidInput {
        reason: format!("{field} must be an array of strings"),
    })?;
    if required && array.is_empty() {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} must contain at least one path"),
        });
    }
    if array.len() > MAX_PATHS {
        return Err(ToolError::InvalidInput {
            reason: format!("{field} exceeds maximum of {MAX_PATHS} paths"),
        });
    }
    let mut paths = Vec::with_capacity(array.len());
    for entry in array {
        let raw = entry.as_str().ok_or_else(|| ToolError::InvalidInput {
            reason: format!("{field} entries must be strings"),
        })?;
        paths.push(validate_git_path(raw, refuse_rove)?);
    }
    Ok(paths)
}

fn git_output_json(out: ProcessOutput) -> Result<ToolOutput, ToolError> {
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let success = out.status_code == Some(0);
    if !success {
        return Err(ToolError::ExecutionFailed {
            reason: format!("git failed (exit {:?}): {}", out.status_code, stderr.trim()),
        });
    }
    Ok(ToolOutput::text(
        serde_json::json!({
            "success": true,
            "exit_code": out.status_code,
            "stdout": stdout,
            "stderr": stderr,
            "stdout_truncated": out.stdout_truncated,
            "stderr_truncated": out.stderr_truncated,
        })
        .to_string(),
    ))
}

pub struct GitStatusTool;

impl Default for GitStatusTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitStatusTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_status".to_string(),
            description: "Inspect repository branch and working-tree status without running a shell or repository hooks.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "include_branches": {
                        "type": "boolean",
                        "default": false,
                        "description": "Also list local branches"
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.git.status".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let include_branches = args
            .get("include_branches")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut status_args = base_git_args(true);
        status_args.extend(
            ["status", "--porcelain=v1", "-b"]
                .into_iter()
                .map(str::to_string),
        );
        let out = run_git(ctx, status_args).await?;
        if out.status_code != Some(0) {
            return Err(ToolError::ExecutionFailed {
                reason: format!(
                    "git status failed (exit {:?}): {}",
                    out.status_code,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            });
        }
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let mut lines = stdout.lines();
        let branch_header = lines.next().unwrap_or("").to_string();
        let clean = lines.next().is_none();

        let branches = if include_branches {
            let mut branch_args = base_git_args(true);
            branch_args.extend(
                ["branch", "--list", "--no-color"]
                    .into_iter()
                    .map(str::to_string),
            );
            let branch_out = run_git(ctx, branch_args).await?;
            if branch_out.status_code == Some(0) {
                Some(
                    String::from_utf8_lossy(&branch_out.stdout)
                        .lines()
                        .map(|line| line.trim().to_string())
                        .filter(|line| !line.is_empty())
                        .collect::<Vec<_>>(),
                )
            } else {
                None
            }
        } else {
            None
        };

        Ok(ToolOutput::text(
            serde_json::json!({
                "branch_header": branch_header,
                "clean": clean,
                "stdout": stdout,
                "stdout_truncated": out.stdout_truncated,
                "branches": branches,
            })
            .to_string(),
        ))
    }
}

pub struct GitDiffTool;

impl Default for GitDiffTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitDiffTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_diff".to_string(),
            description: "Inspect unified Git diffs (unstaged, staged, or against a base ref) without running a shell or external diff drivers.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "staged": {
                        "type": "boolean",
                        "default": false,
                        "description": "Show staged changes (--cached)"
                    },
                    "base_ref": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REF_BYTES,
                        "description": "Optional base commit/branch/tag to diff against"
                    },
                    "paths": {
                        "type": "array",
                        "maxItems": MAX_PATHS,
                        "items": { "type": "string", "minLength": 1, "maxLength": 4096 },
                        "description": "Optional workspace-relative paths to scope the diff"
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.git.diff".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let staged = args.get("staged").and_then(Value::as_bool).unwrap_or(false);
        let base_ref = match args.get("base_ref").and_then(Value::as_str) {
            Some(raw) => Some(validate_ref_value("base_ref", raw)?),
            None => None,
        };
        let paths = parse_paths_arg(&args, "paths", false, false)?;

        let mut git_args = base_git_args(true);
        git_args.extend(
            ["diff", "--no-ext-diff", "--no-color"]
                .into_iter()
                .map(str::to_string),
        );
        if staged {
            git_args.push("--cached".to_string());
        }
        if let Some(base) = base_ref {
            git_args.push(base);
        }
        if !paths.is_empty() {
            git_args.push("--".to_string());
            git_args.extend(paths);
        }
        git_output_json(run_git(ctx, git_args).await?)
    }
}

pub struct GitLogTool;

impl Default for GitLogTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitLogTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_log".to_string(),
            description:
                "Inspect recent Git commit history without running a shell or external drivers."
                    .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LOG_LIMIT,
                        "default": DEFAULT_LOG_LIMIT
                    },
                    "rev": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REF_BYTES,
                        "description": "Optional revision or range to inspect"
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096,
                        "description": "Optional workspace-relative path filter"
                    }
                },
                "additionalProperties": false
            }),
            destructive: false,
            parallel_safe: true,
            interactive: false,
            capability_id: Some("workspace.git.log".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_LOG_LIMIT)
            .clamp(1, MAX_LOG_LIMIT);
        let rev = match args.get("rev").and_then(Value::as_str) {
            Some(raw) => Some(validate_ref_value("rev", raw)?),
            None => None,
        };
        let path = match args.get("path").and_then(Value::as_str) {
            Some(raw) => Some(validate_git_path(raw, false)?),
            None => None,
        };

        let mut git_args = base_git_args(true);
        git_args.extend([
            "log".to_string(),
            "--no-ext-diff".to_string(),
            "--no-color".to_string(),
            "-n".to_string(),
            limit.to_string(),
            "--pretty=format:%H%x09%h%x09%an%x09%ad%x09%s".to_string(),
            "--date=iso".to_string(),
        ]);
        if let Some(rev) = rev {
            git_args.push(rev);
        }
        if let Some(path) = path {
            git_args.push("--".to_string());
            git_args.push(path);
        }
        git_output_json(run_git(ctx, git_args).await?)
    }
}

pub struct GitStageTool;

impl Default for GitStageTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitStageTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_stage".to_string(),
            description: "Stage or unstage explicit workspace-relative paths without running a shell or hooks.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "paths": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": MAX_PATHS,
                        "items": { "type": "string", "minLength": 1, "maxLength": 4096 }
                    },
                    "unstage": {
                        "type": "boolean",
                        "default": false
                    }
                },
                "required": ["paths"],
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.git.stage".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let paths = parse_paths_arg(&args, "paths", true, true)?;
        let unstage = args
            .get("unstage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut git_args = base_git_args(false);
        if unstage {
            git_args.extend(["reset", "HEAD", "--"].into_iter().map(str::to_string));
        } else {
            git_args.extend(["add", "--"].into_iter().map(str::to_string));
        }
        git_args.extend(paths);
        git_output_json(run_git(ctx, git_args).await?)
    }
}

pub struct GitCommitTool;

impl Default for GitCommitTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitCommitTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_commit".to_string(),
            description: "Create a local Git commit from currently staged changes without running a shell or hooks. Never amends or pushes.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "message": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_COMMIT_MESSAGE_BYTES
                    }
                },
                "required": ["message"],
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.git.commit".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let message = args
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|msg| !msg.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs {
                reason: "Missing or empty required argument: message".to_string(),
            })?;
        if message.len() > MAX_COMMIT_MESSAGE_BYTES {
            return Err(ToolError::InvalidInput {
                reason: format!("commit message exceeds {MAX_COMMIT_MESSAGE_BYTES} bytes"),
            });
        }
        if message.contains('\0') {
            return Err(ToolError::InvalidInput {
                reason: "commit message must not contain NUL bytes".to_string(),
            });
        }
        let mut git_args = base_git_args(false);
        git_args.extend(["commit".to_string(), "-m".to_string(), message.to_string()]);
        git_output_json(run_git(ctx, git_args).await?)
    }
}

pub struct GitBranchTool;

impl Default for GitBranchTool {
    fn default() -> Self {
        Self
    }
}

#[async_trait]
impl Tool for GitBranchTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "git_branch".to_string(),
            description: "Create or switch a local Git branch without running a shell or hooks."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["create", "switch"]
                    },
                    "name": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REF_BYTES
                    },
                    "start_point": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REF_BYTES
                    }
                },
                "required": ["action", "name"],
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.git.branch".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let action =
            args.get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    reason: "Missing required argument: action".to_string(),
                })?;
        if !matches!(action, "create" | "switch") {
            return Err(ToolError::InvalidInput {
                reason: "action must be 'create' or 'switch'".to_string(),
            });
        }
        let name =
            args.get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    reason: "Missing required argument: name".to_string(),
                })?;
        let name = validate_ref_value("name", name)?;
        let start_point = match args.get("start_point").and_then(Value::as_str) {
            Some(raw) => Some(validate_ref_value("start_point", raw)?),
            None => None,
        };

        let mut check_args = base_git_args(true);
        check_args.extend([
            "check-ref-format".to_string(),
            "--branch".to_string(),
            name.clone(),
        ]);
        let check = run_git(ctx, check_args).await?;
        if check.status_code != Some(0) {
            return Err(ToolError::InvalidInput {
                reason: format!("invalid Git branch name '{name}'"),
            });
        }

        let mut git_args = base_git_args(false);
        git_args.push("switch".to_string());
        if action == "create" {
            git_args.push("-c".to_string());
            git_args.push(name);
            if let Some(start) = start_point {
                git_args.push(start);
            }
        } else {
            git_args.push(name);
        }
        git_output_json(run_git(ctx, git_args).await?)
    }
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::{
        GitBranchTool, GitCommitTool, GitDiffTool, GitLogTool, GitStageTool, GitStatusTool,
    };
    use crate::runtime_context::runtime_tool_context;
    use rove_core::{CallId, Tool};
    use rove_foundation::root::Workspace;
    use rove_foundation::types::ApprovalPolicy;
    use rove_state::memory::paths::MemoryPaths;

    fn git_cmd(dir: &std::path::Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[tokio::test]
    async fn builtin_git_tools_stage_commit_branch_diff_log_and_block_injection() {
        let dir = tempfile::TempDir::new().unwrap();
        git_cmd(dir.path(), &["init", "-b", "main"]);
        git_cmd(dir.path(), &["config", "user.name", "Rove Test"]);
        git_cmd(dir.path(), &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("hello.txt"), "one\n").unwrap();

        let workspace = Workspace::detect(dir.path()).unwrap();
        let ctx = runtime_tool_context(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Auto,
            None,
            CancellationToken::new(),
        );

        let err = GitDiffTool
            .execute(serde_json::json!({"base_ref": "--output=/tmp/pwn"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(err, rove_core::ToolError::InvalidInput { .. }));

        let rove_err = GitStageTool
            .execute(serde_json::json!({"paths": [".rove/config.toml"]}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(
            rove_err,
            rove_core::ToolError::PermissionDenied { .. }
        ));

        GitStageTool
            .execute(serde_json::json!({"paths": ["hello.txt"]}), &ctx)
            .await
            .unwrap();
        GitCommitTool
            .execute(serde_json::json!({"message": "initial commit"}), &ctx)
            .await
            .unwrap();

        GitBranchTool
            .execute(
                serde_json::json!({"action": "create", "name": "feature/check"}),
                &ctx,
            )
            .await
            .unwrap();
        std::fs::write(dir.path().join("hello.txt"), "two\n").unwrap();

        let status: serde_json::Value = serde_json::from_str(
            &GitStatusTool
                .execute(serde_json::json!({"include_branches": true}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(status["clean"], false);
        assert!(
            status["branch_header"]
                .as_str()
                .unwrap()
                .contains("feature/check")
        );

        let diff: serde_json::Value = serde_json::from_str(
            &GitDiffTool
                .execute(serde_json::json!({"paths": ["hello.txt"]}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert!(diff["stdout"].as_str().unwrap().contains("+two"));

        let log: serde_json::Value = serde_json::from_str(
            &GitLogTool
                .execute(serde_json::json!({"limit": 5}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert!(log["stdout"].as_str().unwrap().contains("initial commit"));
    }
}
