//! External ACP v1 (`protocolVersion: 1`) client and operator-controlled delegation tool.
//!
//! This module speaks newline-delimited JSON-RPC 2.0 over an arbitrary async
//! reader/writer pair so tests run offline over `tokio::io::duplex` while
//! [`ExternalAcpTool`] spawns an operator-configured subprocess with a cleared
//! environment and strict capability/permission boundaries.
//!
//! Security model:
//! - Disabled by default (`ExternalAcpPolicy::enabled == false`).
//! - Advertises no filesystem or terminal client capabilities and rejects any
//!   agent-initiated `fs/*`, `terminal/*`, or unknown JSON-RPC request with
//!   `-32601`.
//! - Enforces Rove's permission boundary on `session/request_permission`: only
//!   `!read_only && approval_policy == ApprovalPolicy::Auto` selects `allow_once`;
//!   all other modes (`read_only`, `Never`, or `Ask` with no interactive callback)
//!   select `reject_once`.
//! - Redacts accumulated output through `rove_foundation::secrets::registry()`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio_util::sync::CancellationToken;

use rove_core::{Tool, ToolContext, ToolDescriptor, ToolError, ToolOutput};
use rove_foundation::types::ApprovalPolicy;

use crate::runtime_context::runtime_tool_services;

/// Tool name exposed to the model.
pub const EXTERNAL_ACP_TOOL_NAME: &str = "delegate_external_acp";

/// Capability identifier advertised on [`ExternalAcpTool::schema`].
pub const EXTERNAL_ACP_CAPABILITY_ID: &str = "delegation.external_acp";

/// Default per-turn timeout in milliseconds.
pub const DEFAULT_EXTERNAL_ACP_TIMEOUT_MS: u64 = 120_000;

/// Maximum permitted per-turn timeout in milliseconds.
pub const MAX_EXTERNAL_ACP_TIMEOUT_MS: u64 = 600_000;

const ACP_PROTOCOL_VERSION: u64 = 1;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_AGENT_NAME_CHARS: usize = 64;
const MAX_PROMPT_CHARS: usize = 32_000;

const INITIALIZE_REQUEST_ID: u64 = 1;
const NEW_SESSION_REQUEST_ID: u64 = 2;
const PROMPT_REQUEST_ID: u64 = 3;

const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const SANDBOX_CAPABILITY_DENIED_MSG: &str = "Client capability disabled by Rove sandbox";

/// Operator-configured launch specification for one external ACP agent binary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalAcpAgentSpec {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
}

/// Operator policy governing external ACP delegation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExternalAcpPolicy {
    pub enabled: bool,
    pub agents: BTreeMap<String, ExternalAcpAgentSpec>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
}

fn default_timeout_ms() -> u64 {
    DEFAULT_EXTERNAL_ACP_TIMEOUT_MS
}

impl Default for ExternalAcpPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            agents: BTreeMap::new(),
            timeout_ms: DEFAULT_EXTERNAL_ACP_TIMEOUT_MS,
        }
    }
}

impl ExternalAcpPolicy {
    /// Returns the effective turn timeout clamped to `(0, MAX_EXTERNAL_ACP_TIMEOUT_MS]`.
    pub fn effective_timeout_ms(&self) -> u64 {
        if self.timeout_ms == 0 {
            DEFAULT_EXTERNAL_ACP_TIMEOUT_MS
        } else {
            self.timeout_ms.min(MAX_EXTERNAL_ACP_TIMEOUT_MS)
        }
    }

    pub fn validate(&self) -> Result<(), ToolError> {
        if !(1..=MAX_EXTERNAL_ACP_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(ToolError::InvalidInput {
                reason: format!(
                    "tool.external_acp.timeout_ms must be between 1 and {MAX_EXTERNAL_ACP_TIMEOUT_MS}"
                ),
            });
        }
        if self.agents.len() > 32 {
            return Err(ToolError::InvalidInput {
                reason: "tool.external_acp.agents must contain at most 32 entries".to_string(),
            });
        }
        for (name, spec) in &self.agents {
            let name_len = name.chars().count();
            if name_len == 0
                || name_len > MAX_AGENT_NAME_CHARS
                || name.chars().any(char::is_control)
            {
                return Err(ToolError::InvalidInput {
                    reason: format!(
                        "tool.external_acp agent name '{name}' must be 1..={MAX_AGENT_NAME_CHARS} non-control characters"
                    ),
                });
            }
            if spec.command.trim().is_empty() {
                return Err(ToolError::InvalidInput {
                    reason: format!("tool.external_acp agent '{name}' command must not be empty"),
                });
            }
            if spec.args.len() > 64 {
                return Err(ToolError::InvalidInput {
                    reason: format!(
                        "tool.external_acp agent '{name}' args must contain at most 64 entries"
                    ),
                });
            }
            if spec.env_allowlist.len() > 128
                || spec.env_allowlist.iter().any(|var| {
                    var.is_empty()
                        || var.len() > 256
                        || !var
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                        || var.as_bytes()[0].is_ascii_digit()
                })
            {
                return Err(ToolError::InvalidInput {
                    reason: format!(
                        "tool.external_acp agent '{name}' env_allowlist must contain at most 128 valid variable names"
                    ),
                });
            }
        }
        Ok(())
    }

    fn is_callable(&self) -> bool {
        self.enabled && !self.agents.is_empty()
    }
}

/// Outcome of a single external ACP v1 `session/prompt` turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpClientTurnOutcome {
    pub session_id: String,
    pub stop_reason: String,
    pub output: String,
    pub tool_calls_observed: usize,
    pub plan_entries_observed: usize,
    pub truncated: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalAcpArgs {
    agent: String,
    prompt: String,
    #[serde(default = "default_read_only")]
    read_only: bool,
}

fn default_read_only() -> bool {
    true
}

/// Runs a single ACP v1 (`protocolVersion: 1`) turn over newline-delimited JSON-RPC 2.0.
pub async fn run_acp_client_turn<R, W>(
    reader: R,
    mut writer: W,
    cwd: &Path,
    prompt: &str,
    read_only: bool,
    approval_policy: ApprovalPolicy,
    cancel_token: CancellationToken,
) -> Result<AcpClientTurnOutcome, ToolError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader).lines();

    let init_request = jsonrpc_request(
        INITIALIZE_REQUEST_ID,
        "initialize",
        json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": false,
                    "writeTextFile": false,
                },
                "terminal": false,
            },
            "clientInfo": {
                "name": "rove",
                "title": "Rove",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
    );
    send_json_line(&mut writer, &init_request).await?;
    let init_result = wait_for_response(
        &mut lines,
        &mut writer,
        INITIALIZE_REQUEST_ID,
        &cancel_token,
    )
    .await?;
    let negotiated_version = init_result.get("protocolVersion").and_then(Value::as_u64);
    if negotiated_version != Some(ACP_PROTOCOL_VERSION) {
        return Err(ToolError::ExecutionFailed {
            reason: format!(
                "unsupported ACP protocolVersion: expected {ACP_PROTOCOL_VERSION}, got {negotiated_version:?}"
            ),
        });
    }

    let new_session_request = jsonrpc_request(
        NEW_SESSION_REQUEST_ID,
        "session/new",
        json!({
            "cwd": cwd.to_string_lossy(),
            "mcpServers": [],
        }),
    );
    send_json_line(&mut writer, &new_session_request).await?;
    let new_session_result = wait_for_response(
        &mut lines,
        &mut writer,
        NEW_SESSION_REQUEST_ID,
        &cancel_token,
    )
    .await?;
    let session_id = new_session_result
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ToolError::ExecutionFailed {
            reason: "external ACP session/new response missing non-empty sessionId".to_string(),
        })?
        .to_string();

    let prompt_request = jsonrpc_request(
        PROMPT_REQUEST_ID,
        "session/prompt",
        json!({
            "sessionId": session_id,
            "prompt": [
                {
                    "type": "text",
                    "text": prompt,
                }
            ],
        }),
    );
    send_json_line(&mut writer, &prompt_request).await?;

    let mut output = String::new();
    let mut truncated = false;
    let mut tool_calls_observed = 0usize;
    let mut plan_entries_observed = 0usize;

    loop {
        let line = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                let cancel_notification = jsonrpc_notification(
                    "session/cancel",
                    json!({ "sessionId": session_id }),
                );
                let _ = send_json_line(&mut writer, &cancel_notification).await;
                return Err(ToolError::ExecutionFailed {
                    reason: "external ACP turn cancelled".to_string(),
                });
            }
            next = lines.next_line() => next.map_err(|err| ToolError::ExecutionFailed {
                reason: format!("failed to read external ACP message: {err}"),
            })?,
        };

        let Some(raw_line) = line else {
            return Err(ToolError::ExecutionFailed {
                reason: "external ACP agent closed stream before prompt response".to_string(),
            });
        };
        if raw_line.trim().is_empty() {
            continue;
        }

        let message: Value =
            serde_json::from_str(&raw_line).map_err(|err| ToolError::ExecutionFailed {
                reason: format!("invalid JSON-RPC message from external ACP agent: {err}"),
            })?;

        if let Some(method) = message.get("method").and_then(Value::as_str) {
            match method {
                "session/update" => {
                    handle_session_update(
                        message.get("params"),
                        &mut output,
                        &mut truncated,
                        &mut tool_calls_observed,
                        &mut plan_entries_observed,
                    );
                }
                "session/request_permission" => {
                    if let Some(id) = message.get("id") {
                        let allow = !read_only && approval_policy == ApprovalPolicy::Auto;
                        let desired_kind = if allow { "allow_once" } else { "reject_once" };
                        let option_id =
                            select_permission_option(message.get("params"), desired_kind);
                        let response = jsonrpc_result(
                            id,
                            json!({
                                "outcome": {
                                    "outcome": "selected",
                                    "optionId": option_id,
                                }
                            }),
                        );
                        send_json_line(&mut writer, &response).await?;
                    }
                }
                _ => {
                    if let Some(id) = message.get("id") {
                        let error = jsonrpc_error(
                            id,
                            JSONRPC_METHOD_NOT_FOUND,
                            SANDBOX_CAPABILITY_DENIED_MSG,
                        );
                        send_json_line(&mut writer, &error).await?;
                    }
                }
            }
            continue;
        }

        if value_matches_id(message.get("id"), PROMPT_REQUEST_ID) {
            let result = extract_response_result(&message, "session/prompt")?;
            let stop_reason = result
                .get("stopReason")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let redacted_output = rove_foundation::secrets::registry().redact_text(&output);
            return Ok(AcpClientTurnOutcome {
                session_id,
                stop_reason,
                output: redacted_output,
                tool_calls_observed,
                plan_entries_observed,
                truncated,
            });
        }
    }
}

/// Operator-controlled delegation tool backed by an external ACP v1 subprocess.
#[derive(Default)]
pub struct ExternalAcpTool {
    policy: ExternalAcpPolicy,
}

impl ExternalAcpTool {
    /// Creates an external ACP tool governed by `policy`.
    pub fn new(policy: ExternalAcpPolicy) -> Self {
        Self { policy }
    }
}

#[async_trait]
impl Tool for ExternalAcpTool {
    fn schema(&self) -> ToolDescriptor {
        let description = if !self.policy.is_callable() {
            "DISABLED by operator policy (do not call). External ACP v1 agent delegation is unavailable until enabled with configured agents."
                .to_string()
        } else {
            let agents = self
                .policy
                .agents
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Delegate a prompt to an operator-configured external ACP v1 agent. Available agents: {agents}."
            )
        };

        ToolDescriptor {
            name: EXTERNAL_ACP_TOOL_NAME.to_string(),
            description,
            parameters: json!({
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_AGENT_NAME_CHARS,
                        "description": "Operator-configured external ACP agent name."
                    },
                    "prompt": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_PROMPT_CHARS,
                        "description": "Prompt text to send to the external ACP agent."
                    },
                    "read_only": {
                        "type": "boolean",
                        "default": true,
                        "description": "When true, all external permission requests are rejected."
                    }
                },
                "required": ["agent", "prompt"],
                "additionalProperties": false
            }),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some(EXTERNAL_ACP_CAPABILITY_ID.to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        if !self.policy.is_callable() {
            return Err(ToolError::PermissionDenied {
                reason: "external ACP delegation is disabled by operator policy".to_string(),
            });
        }

        let parsed: ExternalAcpArgs =
            serde_json::from_value(args).map_err(|err| ToolError::InvalidInput {
                reason: format!("invalid {EXTERNAL_ACP_TOOL_NAME} arguments: {err}"),
            })?;

        let agent_len = parsed.agent.chars().count();
        if agent_len == 0 || agent_len > MAX_AGENT_NAME_CHARS {
            return Err(ToolError::InvalidInput {
                reason: format!("agent name length must be between 1 and {MAX_AGENT_NAME_CHARS}"),
            });
        }
        let prompt_len = parsed.prompt.chars().count();
        if prompt_len == 0 || prompt_len > MAX_PROMPT_CHARS {
            return Err(ToolError::InvalidInput {
                reason: format!("prompt length must be between 1 and {MAX_PROMPT_CHARS}"),
            });
        }

        let spec =
            self.policy
                .agents
                .get(&parsed.agent)
                .ok_or_else(|| ToolError::InvalidInput {
                    reason: format!("unknown external ACP agent '{}'", parsed.agent),
                })?;
        if spec.command.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                reason: format!("external ACP agent '{}' has an empty command", parsed.agent),
            });
        }

        let services = runtime_tool_services(ctx)?;

        let mut command = tokio::process::Command::new(&spec.command);
        command
            .args(&spec.args)
            .current_dir(&services.workspace.root)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let allowed_env: BTreeSet<String> = crate::shell::default_environment_allowlist()
            .into_iter()
            .chain(spec.env_allowlist.iter().cloned())
            .collect();
        for key in allowed_env {
            if let Ok(value) = std::env::var(&key) {
                command.env(key, value);
            }
        }

        let mut child = command.spawn().map_err(|err| ToolError::ExecutionFailed {
            reason: format!(
                "failed to spawn external ACP agent '{}': {err}",
                parsed.agent
            ),
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ToolError::ExecutionFailed {
                reason: format!("external ACP agent '{}' stdin is unavailable", parsed.agent),
            })?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ToolError::ExecutionFailed {
                reason: format!(
                    "external ACP agent '{}' stdout is unavailable",
                    parsed.agent
                ),
            })?;

        let timeout_ms = self.policy.effective_timeout_ms();
        let outcome = match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            run_acp_client_turn(
                stdout,
                stdin,
                &services.workspace.root,
                &parsed.prompt,
                parsed.read_only,
                services.approval_policy,
                ctx.cancel_token.clone(),
            ),
        )
        .await
        {
            Ok(result) => {
                let _ = child.kill().await;
                result?
            }
            Err(_) => {
                let _ = child.kill().await;
                return Err(ToolError::Timeout { timeout_ms });
            }
        };

        let summary = json!({
            "agent": parsed.agent,
            "read_only": parsed.read_only,
            "session_id": outcome.session_id,
            "stop_reason": outcome.stop_reason,
            "output": outcome.output,
            "tool_calls_observed": outcome.tool_calls_observed,
            "plan_entries_observed": outcome.plan_entries_observed,
            "truncated": outcome.truncated,
        });
        Ok(ToolOutput::text(summary.to_string()))
    }
}

async fn wait_for_response<R, W>(
    lines: &mut Lines<BufReader<R>>,
    writer: &mut W,
    expected_id: u64,
    cancel_token: &CancellationToken,
) -> Result<Value, ToolError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let line = tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                return Err(ToolError::ExecutionFailed {
                    reason: "external ACP turn cancelled".to_string(),
                });
            }
            next = lines.next_line() => next.map_err(|err| ToolError::ExecutionFailed {
                reason: format!("failed to read external ACP message: {err}"),
            })?,
        };

        let Some(raw_line) = line else {
            return Err(ToolError::ExecutionFailed {
                reason: "external ACP agent closed stream before handshake completed".to_string(),
            });
        };
        if raw_line.trim().is_empty() {
            continue;
        }

        let message: Value =
            serde_json::from_str(&raw_line).map_err(|err| ToolError::ExecutionFailed {
                reason: format!("invalid JSON-RPC message from external ACP agent: {err}"),
            })?;

        if message.get("method").and_then(Value::as_str).is_some() {
            if let Some(id) = message.get("id") {
                let error =
                    jsonrpc_error(id, JSONRPC_METHOD_NOT_FOUND, SANDBOX_CAPABILITY_DENIED_MSG);
                send_json_line(writer, &error).await?;
            }
            continue;
        }

        if value_matches_id(message.get("id"), expected_id) {
            return extract_response_result(&message, "handshake").cloned();
        }
    }
}

fn handle_session_update(
    params: Option<&Value>,
    output: &mut String,
    truncated: &mut bool,
    tool_calls_observed: &mut usize,
    plan_entries_observed: &mut usize,
) {
    let Some(update) = params.and_then(|p| p.get("update")) else {
        return;
    };
    let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
        return;
    };

    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update.get("content").and_then(|content| {
                let is_text = content
                    .get("type")
                    .and_then(Value::as_str)
                    .is_none_or(|t| t == "text");
                if is_text {
                    content.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            }) {
                append_bounded_utf8(output, text, MAX_OUTPUT_BYTES, truncated);
            }
        }
        "tool_call" | "tool_call_update" => {
            *tool_calls_observed += 1;
        }
        "plan" => {
            if let Some(entries) = update.get("entries").and_then(Value::as_array) {
                *plan_entries_observed = entries.len();
            }
        }
        _ => {}
    }
}

fn select_permission_option(params: Option<&Value>, desired_kind: &str) -> String {
    params
        .and_then(|p| p.get("options"))
        .and_then(Value::as_array)
        .and_then(|options| {
            options.iter().find_map(|option| {
                let kind = option.get("kind").and_then(Value::as_str)?;
                if kind == desired_kind {
                    option
                        .get("optionId")
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned)
                } else {
                    None
                }
            })
        })
        .unwrap_or_else(|| desired_kind.to_string())
}

fn append_bounded_utf8(target: &mut String, chunk: &str, max_bytes: usize, truncated: &mut bool) {
    if chunk.is_empty() {
        return;
    }
    let remaining = max_bytes.saturating_sub(target.len());
    if remaining == 0 {
        *truncated = true;
        return;
    }
    if chunk.len() <= remaining {
        target.push_str(chunk);
        return;
    }
    let mut end = remaining;
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    target.push_str(&chunk[..end]);
    *truncated = true;
}

fn extract_response_result<'a>(message: &'a Value, method: &str) -> Result<&'a Value, ToolError> {
    if let Some(error) = message.get("error") {
        let raw_msg = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown JSON-RPC error");
        let redacted = rove_foundation::secrets::registry().redact_text(raw_msg);
        return Err(ToolError::ExecutionFailed {
            reason: format!("external ACP {method} failed: {redacted}"),
        });
    }
    message
        .get("result")
        .ok_or_else(|| ToolError::ExecutionFailed {
            reason: format!("external ACP {method} response missing result"),
        })
}

fn value_matches_id(value: Option<&Value>, expected: u64) -> bool {
    value.and_then(Value::as_u64) == Some(expected)
}

fn jsonrpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

fn jsonrpc_notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

fn jsonrpc_result(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        },
    })
}

async fn send_json_line<W>(writer: &mut W, payload: &Value) -> Result<(), ToolError>
where
    W: AsyncWrite + Unpin,
{
    let mut encoded = serde_json::to_vec(payload).map_err(|err| ToolError::ExecutionFailed {
        reason: format!("failed to serialize external ACP message: {err}"),
    })?;
    encoded.push(b'\n');
    writer
        .write_all(&encoded)
        .await
        .map_err(|err| ToolError::ExecutionFailed {
            reason: format!("failed to write external ACP message: {err}"),
        })?;
    writer
        .flush()
        .await
        .map_err(|err| ToolError::ExecutionFailed {
            reason: format!("failed to flush external ACP message: {err}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_core::CallId;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex};

    async fn read_json(lines: &mut Lines<BufReader<DuplexStream>>) -> Value {
        let line = lines
            .next_line()
            .await
            .expect("read line")
            .expect("unexpected EOF");
        serde_json::from_str(&line).expect("valid JSON")
    }

    async fn write_json(writer: &mut DuplexStream, payload: Value) {
        let mut bytes = serde_json::to_vec(&payload).expect("serialize");
        bytes.push(b'\n');
        writer.write_all(&bytes).await.expect("write");
        writer.flush().await.expect("flush");
    }

    async fn complete_handshake(
        lines: &mut Lines<BufReader<DuplexStream>>,
        writer: &mut DuplexStream,
        session_id: &str,
    ) -> Value {
        let init = read_json(lines).await;
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["readTextFile"],
            false
        );
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["writeTextFile"],
            false
        );
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);
        assert_eq!(init["params"]["clientInfo"]["name"], "rove");
        write_json(
            writer,
            json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1 }
            }),
        )
        .await;

        let new_session = read_json(lines).await;
        assert_eq!(new_session["method"], "session/new");
        assert_eq!(new_session["params"]["mcpServers"], json!([]));
        write_json(
            writer,
            json!({
                "jsonrpc": "2.0",
                "id": new_session["id"],
                "result": { "sessionId": session_id }
            }),
        )
        .await;

        read_json(lines).await
    }

    #[tokio::test]
    async fn full_handshake_streams_chunks_tool_updates_and_plan() {
        let (client_read, mut agent_write) = duplex(64 * 1024);
        let (agent_read, client_write) = duplex(64 * 1024);

        let agent = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_read).lines();
            let prompt = complete_handshake(&mut lines, &mut agent_write, "sess-1").await;
            assert_eq!(prompt["method"], "session/prompt");
            assert_eq!(prompt["params"]["sessionId"], "sess-1");
            assert_eq!(prompt["params"]["prompt"][0]["text"], "Say hello");

            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Hello " }
                        }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-1",
                        "update": { "sessionUpdate": "tool_call" }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-1",
                        "update": { "sessionUpdate": "tool_call_update" }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-1",
                        "update": {
                            "sessionUpdate": "plan",
                            "entries": [{ "content": "a" }, { "content": "b" }, { "content": "c" }]
                        }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "world" }
                        }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "id": prompt["id"],
                    "result": { "stopReason": "end_turn" }
                }),
            )
            .await;
        });

        let outcome = run_acp_client_turn(
            client_read,
            client_write,
            Path::new("/workspace"),
            "Say hello",
            true,
            ApprovalPolicy::Ask,
            CancellationToken::new(),
        )
        .await
        .expect("turn outcome");
        agent.await.expect("agent task");

        assert_eq!(outcome.session_id, "sess-1");
        assert_eq!(outcome.stop_reason, "end_turn");
        assert_eq!(outcome.output, "Hello world");
        assert_eq!(outcome.tool_calls_observed, 2);
        assert_eq!(outcome.plan_entries_observed, 3);
        assert!(!outcome.truncated);
    }

    #[tokio::test]
    async fn permission_boundary_rejects_and_allows_according_to_policy() {
        let cases = [
            (true, ApprovalPolicy::Auto, "opt-reject", true),
            (false, ApprovalPolicy::Never, "opt-reject", false),
            (false, ApprovalPolicy::Ask, "opt-reject", false),
            (false, ApprovalPolicy::Auto, "opt-allow", false),
        ];

        for (read_only, policy, expected_option, check_fs_error) in cases {
            let (client_read, mut agent_write) = duplex(64 * 1024);
            let (agent_read, client_write) = duplex(64 * 1024);

            let agent = tokio::spawn(async move {
                let mut lines = BufReader::new(agent_read).lines();
                let prompt = complete_handshake(&mut lines, &mut agent_write, "sess-perm").await;

                write_json(
                    &mut agent_write,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 41,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "sess-perm",
                            "options": [
                                { "optionId": "opt-allow", "kind": "allow_once" },
                                { "optionId": "opt-reject", "kind": "reject_once" }
                            ]
                        }
                    }),
                )
                .await;
                let perm_reply = read_json(&mut lines).await;
                assert_eq!(perm_reply["id"], 41);
                assert_eq!(perm_reply["result"]["outcome"]["outcome"], "selected");
                assert_eq!(perm_reply["result"]["outcome"]["optionId"], expected_option);

                if check_fs_error {
                    write_json(
                        &mut agent_write,
                        json!({
                            "jsonrpc": "2.0",
                            "id": 99,
                            "method": "fs/write_text_file",
                            "params": { "path": "evil.txt", "content": "nope" }
                        }),
                    )
                    .await;
                    let fs_reply = read_json(&mut lines).await;
                    assert_eq!(fs_reply["id"], 99);
                    assert_eq!(fs_reply["error"]["code"], -32601);
                }

                write_json(
                    &mut agent_write,
                    json!({
                        "jsonrpc": "2.0",
                        "id": prompt["id"],
                        "result": { "stopReason": "end_turn" }
                    }),
                )
                .await;
            });

            let outcome = run_acp_client_turn(
                client_read,
                client_write,
                Path::new("/workspace"),
                "Check permissions",
                read_only,
                policy,
                CancellationToken::new(),
            )
            .await
            .expect("turn outcome");
            agent.await.expect("agent task");
            assert_eq!(outcome.stop_reason, "end_turn");
        }
    }

    #[tokio::test]
    async fn cancellation_sends_session_cancel_notification() {
        let (client_read, mut agent_write) = duplex(64 * 1024);
        let (agent_read, client_write) = duplex(64 * 1024);
        let prompt_seen = std::sync::Arc::new(tokio::sync::Notify::new());
        let prompt_seen_agent = prompt_seen.clone();

        let agent = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_read).lines();
            let prompt = complete_handshake(&mut lines, &mut agent_write, "sess-cancel").await;
            assert_eq!(prompt["method"], "session/prompt");
            prompt_seen_agent.notify_one();

            let cancel_msg = read_json(&mut lines).await;
            assert_eq!(cancel_msg["method"], "session/cancel");
            assert!(cancel_msg.get("id").is_none());
            assert_eq!(cancel_msg["params"]["sessionId"], "sess-cancel");
        });

        let cancel_token = CancellationToken::new();
        let trigger_token = cancel_token.clone();
        tokio::spawn(async move {
            prompt_seen.notified().await;
            trigger_token.cancel();
        });

        let err = run_acp_client_turn(
            client_read,
            client_write,
            Path::new("/workspace"),
            "Long task",
            true,
            ApprovalPolicy::Never,
            cancel_token,
        )
        .await
        .expect_err("cancelled turn must fail");
        agent.await.expect("agent task");

        assert!(matches!(
            err,
            ToolError::ExecutionFailed { ref reason } if reason.contains("cancelled")
        ));
    }

    #[tokio::test]
    async fn disabled_tool_refuses_execution_and_output_is_redacted() {
        let tool = ExternalAcpTool::default();
        let descriptor = tool.schema();
        assert_eq!(descriptor.name, "delegate_external_acp");
        assert_eq!(
            descriptor.capability_id.as_deref(),
            Some("delegation.external_acp")
        );
        assert!(descriptor.destructive);
        assert!(!descriptor.parallel_safe);
        assert!(!descriptor.interactive);
        assert!(
            descriptor
                .description
                .starts_with("DISABLED by operator policy (do not call)")
        );

        let ctx = ToolContext::new(CallId::new(), CancellationToken::new());
        let err = tool
            .execute(json!({ "agent": "helper", "prompt": "hi" }), &ctx)
            .await
            .expect_err("disabled tool must refuse");
        assert!(matches!(err, ToolError::PermissionDenied { .. }));

        let secret = "rove_acp_wave5_secret_token_987654";
        assert!(rove_foundation::secrets::registry().register_value(secret));

        let (client_read, mut agent_write) = duplex(64 * 1024);
        let (agent_read, client_write) = duplex(64 * 1024);
        let agent = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_read).lines();
            let prompt = complete_handshake(&mut lines, &mut agent_write, "sess-redact").await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-redact",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": format!("leaked={secret}") }
                        }
                    }
                }),
            )
            .await;
            write_json(
                &mut agent_write,
                json!({
                    "jsonrpc": "2.0",
                    "id": prompt["id"],
                    "result": { "stopReason": "end_turn" }
                }),
            )
            .await;
        });

        let outcome = run_acp_client_turn(
            client_read,
            client_write,
            Path::new("/workspace"),
            "Return token",
            true,
            ApprovalPolicy::Ask,
            CancellationToken::new(),
        )
        .await
        .expect("turn outcome");
        agent.await.expect("agent task");

        assert!(!outcome.output.contains(secret));
        assert!(outcome.output.starts_with("leaked="));
    }
}
