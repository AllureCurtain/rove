//! Shell-free workspace diagnostics for Rust, TypeScript, and Python.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use async_trait::async_trait;
use regex::Regex;
use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use rove_foundation::environment::{ProcessRequest, WorkspaceEntryKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::coding::{map_environment_error, normalize_tool_path};
use crate::runtime_context::runtime_tool_services;

const DIAGNOSTICS_TIMEOUT_MS: u64 = 60_000;
const DIAGNOSTICS_MAX_OUTPUT_BYTES: usize = 128 * 1024;
const MAX_DIAGNOSTICS: usize = 50;

static TSC_DIAGNOSTIC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+?)\((\d+),(\d+)\):\s+(error|warning)\s+(TS\d+):\s+(.*)$")
        .expect("valid tsc diagnostic regex")
});

static PYTHON_FILE_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*File\s+"([^"]+)",\s+line\s+(\d+)"#).expect("valid python file line regex")
});

pub struct WorkspaceDiagnosticsTool;

impl Default for WorkspaceDiagnosticsTool {
    fn default() -> Self {
        Self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum DiagnosticKind {
    #[default]
    Auto,
    Rust,
    Typescript,
    Python,
}

impl DiagnosticKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Rust => "rust",
            Self::Typescript => "typescript",
            Self::Python => "python",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiagnosticsInput {
    #[serde(default)]
    kind: DiagnosticKind,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DiagnosticEntry {
    file: Option<String>,
    line: Option<u64>,
    column: Option<u64>,
    severity: String,
    code: Option<String>,
    message: String,
}

#[async_trait]
impl Tool for WorkspaceDiagnosticsTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "workspace_diagnostics".into(),
            description: "Run structured, shell-free compiler or syntax diagnostics for Rust (cargo check), TypeScript (tsc --noEmit), or Python (py_compile) inside the workspace.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["auto", "rust", "typescript", "python"],
                        "default": "auto"
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096
                    }
                },
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.code.diagnostics".into()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let input: DiagnosticsInput =
            serde_json::from_value(args).map_err(|_| ToolError::InvalidInput {
                reason: "invalid arguments for workspace_diagnostics".into(),
            })?;
        let normalized_path = match input.path.as_deref() {
            Some(raw) => Some(validate_diagnostic_path(raw)?),
            None => None,
        };

        let services = runtime_tool_services(ctx)?;
        if !services.environment.capabilities().process_run {
            return Err(ToolError::PermissionDenied {
                reason: "execution capability unavailable: process_run".into(),
            });
        }

        let resolved_kind = match input.kind {
            DiagnosticKind::Auto => {
                detect_kind(
                    services.environment.filesystem(),
                    normalized_path.as_deref(),
                )
                .await?
            }
            explicit => explicit,
        };

        let (program, cmd_args) = build_command(
            resolved_kind,
            normalized_path.as_deref(),
            services.environment.filesystem(),
        )
        .await?;

        let request = ProcessRequest {
            program: program.clone(),
            args: cmd_args,
            cwd: services.workspace.root.clone(),
            environment: BTreeMap::new(),
            clear_environment: true,
            environment_allowlist: crate::shell::default_environment_allowlist(),
            workspace_sandbox: cfg!(any(target_os = "macos", target_os = "linux")),
            timeout_ms: DIAGNOSTICS_TIMEOUT_MS,
            max_output_bytes: DIAGNOSTICS_MAX_OUTPUT_BYTES,
        };

        let output = services
            .environment
            .processes()
            .run(request, ctx.cancel_token.clone())
            .await
            .map_err(map_environment_error)?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let (diagnostics, list_truncated) = match resolved_kind {
            DiagnosticKind::Rust => parse_rust_diagnostics(&stdout, MAX_DIAGNOSTICS),
            DiagnosticKind::Typescript => {
                let combined = if stderr.trim().is_empty() {
                    stdout.into_owned()
                } else if stdout.trim().is_empty() {
                    stderr.into_owned()
                } else {
                    format!("{stdout}\n{stderr}")
                };
                parse_typescript_diagnostics(&combined, MAX_DIAGNOSTICS)
            }
            DiagnosticKind::Python => parse_python_diagnostics(&stderr, &stdout, MAX_DIAGNOSTICS),
            DiagnosticKind::Auto => unreachable!("resolved_kind is never Auto"),
        };
        let truncated = list_truncated || output.stdout_truncated || output.stderr_truncated;

        Ok(ToolOutput::text(
            serde_json::json!({
                "kind": resolved_kind.as_str(),
                "program": program,
                "exit_code": output.status_code,
                "success": output.status_code == Some(0),
                "diagnostics": diagnostics,
                "truncated": truncated
            })
            .to_string(),
        ))
    }
}

fn validate_diagnostic_path(raw: &str) -> Result<String, ToolError> {
    if raw.len() > 4096 || raw.is_empty() || raw.contains('\0') {
        return Err(ToolError::InvalidInput {
            reason: "path must be between 1 and 4096 bytes without NUL bytes".into(),
        });
    }
    let normalized = normalize_tool_path(raw)?;
    if normalized.starts_with('-') {
        return Err(ToolError::InvalidInput {
            reason: "path must not start with '-'".into(),
        });
    }
    let lower = normalized.to_ascii_lowercase();
    for segment in lower.split('/') {
        if segment == ".git" || segment == ".rove" {
            return Err(ToolError::PermissionDenied {
                reason: "sensitive workspace path is not permitted for diagnostics".into(),
            });
        }
    }
    let file_name = Path::new(&lower)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
    {
        return Err(ToolError::PermissionDenied {
            reason: "sensitive workspace file is not permitted for diagnostics".into(),
        });
    }
    Ok(normalized)
}

async fn detect_kind(
    fs: &dyn rove_foundation::environment::WorkspaceFileSystem,
    path: Option<&str>,
) -> Result<DiagnosticKind, ToolError> {
    if let Some(p) = path {
        let lower = p.to_ascii_lowercase();
        let file_name = Path::new(&lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if file_name == "cargo.toml" || lower.ends_with(".rs") {
            return Ok(DiagnosticKind::Rust);
        }
        if file_name == "tsconfig.json"
            || lower.ends_with(".ts")
            || lower.ends_with(".tsx")
            || lower.ends_with(".mts")
            || lower.ends_with(".cts")
        {
            return Ok(DiagnosticKind::Typescript);
        }
        if lower.ends_with(".py") || lower.ends_with(".pyi") {
            return Ok(DiagnosticKind::Python);
        }
    }

    if matches!(
        fs.path_kind("Cargo.toml").await,
        Ok(Some(WorkspaceEntryKind::File))
    ) {
        return Ok(DiagnosticKind::Rust);
    }
    if matches!(
        fs.path_kind("tsconfig.json").await,
        Ok(Some(WorkspaceEntryKind::File))
    ) {
        return Ok(DiagnosticKind::Typescript);
    }
    Err(ToolError::InvalidInput {
        reason: "could not auto-detect language; specify kind as rust, typescript, or python"
            .into(),
    })
}

async fn build_command(
    kind: DiagnosticKind,
    path: Option<&str>,
    fs: &dyn rove_foundation::environment::WorkspaceFileSystem,
) -> Result<(String, Vec<String>), ToolError> {
    match kind {
        DiagnosticKind::Rust => {
            let mut args = vec![
                "check".to_string(),
                "--message-format=json".to_string(),
                "--color=never".to_string(),
            ];
            if let Some(p) = path
                && p.ends_with("Cargo.toml")
            {
                args.push("--manifest-path".to_string());
                args.push(p.to_string());
            }
            Ok(("cargo".to_string(), args))
        }
        DiagnosticKind::Typescript => {
            let program = if matches!(
                fs.path_kind("node_modules/.bin/tsc").await,
                Ok(Some(WorkspaceEntryKind::File))
            ) {
                "./node_modules/.bin/tsc".to_string()
            } else {
                "tsc".to_string()
            };
            let mut args = vec![
                "--noEmit".to_string(),
                "--pretty".to_string(),
                "false".to_string(),
            ];
            if let Some(p) = path
                && p.ends_with("tsconfig.json")
            {
                args.push("-p".to_string());
                args.push(p.to_string());
            }
            Ok((program, args))
        }
        DiagnosticKind::Python => {
            let target = path.ok_or_else(|| ToolError::InvalidInput {
                reason: "python diagnostics requires a file path".into(),
            })?;
            Ok((
                "python3".to_string(),
                vec![
                    "-m".to_string(),
                    "py_compile".to_string(),
                    target.to_string(),
                ],
            ))
        }
        DiagnosticKind::Auto => unreachable!("kind must be resolved before building command"),
    }
}

fn parse_rust_diagnostics(stdout: &str, max_items: usize) -> (Vec<DiagnosticEntry>, bool) {
    let mut diagnostics = Vec::new();
    let mut truncated = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if value.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(msg) = value.get("message") else {
            continue;
        };
        let Some(text) = msg.get("message").and_then(Value::as_str) else {
            continue;
        };
        if diagnostics.len() >= max_items {
            truncated = true;
            break;
        }
        let severity = msg
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let code = msg
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let primary_span = msg
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| spans.first())
            });
        let file = primary_span
            .and_then(|s| s.get("file_name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let line = primary_span
            .and_then(|s| s.get("line_start"))
            .and_then(Value::as_u64);
        let column = primary_span
            .and_then(|s| s.get("column_start"))
            .and_then(Value::as_u64);
        diagnostics.push(DiagnosticEntry {
            file,
            line,
            column,
            severity,
            code,
            message: text.to_string(),
        });
    }
    (diagnostics, truncated)
}

fn parse_typescript_diagnostics(output: &str, max_items: usize) -> (Vec<DiagnosticEntry>, bool) {
    let mut diagnostics = Vec::new();
    let mut truncated = false;
    for line in output.lines() {
        let Some(caps) = TSC_DIAGNOSTIC_RE.captures(line.trim()) else {
            continue;
        };
        if diagnostics.len() >= max_items {
            truncated = true;
            break;
        }
        diagnostics.push(DiagnosticEntry {
            file: caps.get(1).map(|m| m.as_str().to_string()),
            line: caps.get(2).and_then(|m| m.as_str().parse::<u64>().ok()),
            column: caps.get(3).and_then(|m| m.as_str().parse::<u64>().ok()),
            severity: caps.get(4).map_or("error", |m| m.as_str()).to_string(),
            code: caps.get(5).map(|m| m.as_str().to_string()),
            message: caps.get(6).map_or("", |m| m.as_str()).to_string(),
        });
    }
    (diagnostics, truncated)
}

fn parse_python_diagnostics(
    stderr: &str,
    stdout: &str,
    max_items: usize,
) -> (Vec<DiagnosticEntry>, bool) {
    let combined = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    let mut diagnostics = Vec::new();
    let mut truncated = false;
    let mut last_file: Option<String> = None;
    let mut last_line: Option<u64> = None;

    for raw_line in combined.lines() {
        let trimmed = raw_line.trim();
        if let Some(caps) = PYTHON_FILE_LINE_RE.captures(raw_line) {
            last_file = caps.get(1).map(|m| m.as_str().to_string());
            last_line = caps.get(2).and_then(|m| m.as_str().parse::<u64>().ok());
            continue;
        }
        if trimmed.contains("SyntaxError")
            || trimmed.contains("IndentationError")
            || trimmed.contains("TabError")
        {
            if diagnostics.len() >= max_items {
                truncated = true;
                break;
            }
            let code = trimmed
                .strip_prefix("Sorry: ")
                .unwrap_or(trimmed)
                .split(':')
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            diagnostics.push(DiagnosticEntry {
                file: last_file.take(),
                line: last_line.take(),
                column: None,
                severity: "error".to_string(),
                code,
                message: trimmed.to_string(),
            });
        }
    }

    if diagnostics.is_empty() && !trimmed_is_empty(combined) {
        for raw_line in combined.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if diagnostics.len() >= max_items {
                truncated = true;
                break;
            }
            diagnostics.push(DiagnosticEntry {
                file: last_file.clone(),
                line: last_line,
                column: None,
                severity: "error".to_string(),
                code: None,
                message: trimmed.to_string(),
            });
        }
    }

    (diagnostics, truncated)
}

fn trimmed_is_empty(s: &str) -> bool {
    s.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use rove_core::CallId;
    use rove_foundation::environment::{InMemoryExecutionEnvironment, ProcessOutput};
    use rove_foundation::root::Workspace;
    use rove_foundation::types::ApprovalPolicy;
    use rove_state::memory::paths::MemoryPaths;
    use tokio_util::sync::CancellationToken;

    #[test]
    fn parses_rust_compiler_message_json_lines() {
        let stdout = r#"{"reason":"compiler-artifact","package_id":"demo"}
{"reason":"compiler-message","message":{"level":"error","code":{"code":"E0308"},"message":"mismatched types","spans":[{"file_name":"src/lib.rs","line_start":12,"column_start":5,"is_primary":true}]}}
{"reason":"compiler-message","message":{"level":"warning","code":null,"message":"unused variable: x","spans":[{"file_name":"src/main.rs","line_start":3,"column_start":9,"is_primary":true}]}}
{"reason":"build-finished","success":false}"#;
        let (items, truncated) = parse_rust_diagnostics(stdout, MAX_DIAGNOSTICS);
        assert!(!truncated);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(items[0].line, Some(12));
        assert_eq!(items[0].column, Some(5));
        assert_eq!(items[0].severity, "error");
        assert_eq!(items[0].code.as_deref(), Some("E0308"));
        assert_eq!(items[0].message, "mismatched types");
        assert_eq!(items[1].severity, "warning");
        assert_eq!(items[1].code, None);
    }

    #[test]
    fn parses_typescript_diagnostics_lines() {
        let output = "\
src/index.ts(10,7): error TS2322: Type 'string' is not assignable to type 'number'.
src/app.tsx(42,13): warning TS6133: 'foo' is declared but its value is never read.
unrelated noise line";
        let (items, truncated) = parse_typescript_diagnostics(output, 1);
        assert!(truncated);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].file.as_deref(), Some("src/index.ts"));
        assert_eq!(items[0].line, Some(10));
        assert_eq!(items[0].column, Some(7));
        assert_eq!(items[0].severity, "error");
        assert_eq!(items[0].code.as_deref(), Some("TS2322"));
        assert_eq!(
            items[0].message,
            "Type 'string' is not assignable to type 'number'."
        );
    }

    #[test]
    fn rejects_sensitive_and_escaping_paths() {
        for bad in [
            ".git/config",
            "sub/.git/HEAD",
            ".rove/config.toml",
            ".env",
            ".env.local",
            "config/.env.production",
            "certs/server.pem",
            "keys/private.key",
            "../outside.rs",
            "/etc/passwd",
        ] {
            let err = validate_diagnostic_path(bad).unwrap_err();
            assert!(
                matches!(err, ToolError::PermissionDenied { .. }),
                "expected PermissionDenied for {bad}, got {err:?}"
            );
        }
        assert_eq!(
            validate_diagnostic_path("src/lib.rs").unwrap(),
            "src/lib.rs"
        );
        assert_eq!(
            validate_diagnostic_path("./sub/Cargo.toml").unwrap(),
            "sub/Cargo.toml"
        );
    }

    #[tokio::test]
    async fn executes_via_in_memory_environment_for_rust_ts_and_python() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let env = Arc::new(InMemoryExecutionEnvironment::new(&workspace));
        env.seed_file("Cargo.toml", "[package]\nname = \"demo\"\n")
            .await;
        env.processes()
            .set_response(
                "cargo",
                ProcessOutput {
                    status_code: Some(101),
                    stdout: r#"{"reason":"compiler-message","message":{"level":"error","code":{"code":"E0425"},"message":"cannot find value `x`","spans":[{"file_name":"src/main.rs","line_start":4,"column_start":13,"is_primary":true}]}}"#
                        .as_bytes()
                        .to_vec(),
                    stderr: Vec::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                },
            )
            .await;
        env.processes()
            .set_response(
                "tsc",
                ProcessOutput {
                    status_code: Some(2),
                    stdout: b"src/index.ts(1,5): error TS2304: Cannot find name 'y'.\n".to_vec(),
                    stderr: Vec::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                },
            )
            .await;
        env.processes()
            .set_response(
                "python3",
                ProcessOutput {
                    status_code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"  File \"app.py\", line 7\n    def broken(\n               ^\nSyntaxError: '(' was never closed\n".to_vec(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                },
            )
            .await;

        let ctx = crate::runtime_context::runtime_tool_context_with_environment(
            CallId::new(),
            &workspace,
            MemoryPaths::from_workspace(&workspace, 8),
            ApprovalPolicy::Auto,
            None,
            CancellationToken::new(),
            env,
        );

        let rust_out: Value = serde_json::from_str(
            &WorkspaceDiagnosticsTool
                .execute(serde_json::json!({}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(rust_out["kind"], "rust");
        assert_eq!(rust_out["program"], "cargo");
        assert_eq!(rust_out["success"], false);
        assert_eq!(rust_out["diagnostics"][0]["code"], "E0425");

        let ts_out: Value = serde_json::from_str(
            &WorkspaceDiagnosticsTool
                .execute(serde_json::json!({"kind": "typescript"}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(ts_out["kind"], "typescript");
        assert_eq!(ts_out["program"], "tsc");
        assert_eq!(ts_out["diagnostics"][0]["code"], "TS2304");

        let py_out: Value = serde_json::from_str(
            &WorkspaceDiagnosticsTool
                .execute(serde_json::json!({"path": "app.py"}), &ctx)
                .await
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(py_out["kind"], "python");
        assert_eq!(py_out["program"], "python3");
        assert_eq!(py_out["diagnostics"][0]["file"], "app.py");
        assert_eq!(py_out["diagnostics"][0]["line"], 7);
        assert_eq!(py_out["diagnostics"][0]["code"], "SyntaxError");

        let denied = WorkspaceDiagnosticsTool
            .execute(serde_json::json!({"path": ".env"}), &ctx)
            .await
            .unwrap_err();
        assert!(matches!(denied, ToolError::PermissionDenied { .. }));
    }
}
