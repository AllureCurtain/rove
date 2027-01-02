//! Agent Client Protocol (ACP v1) JSON-RPC 2.0 server over stdio.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use futures::StreamExt;
use rove_core::ToolError;
use rove_foundation::events::StreamEvent;
use rove_foundation::types::{
    ApprovalDecision, ApprovalPolicy, PendingPlanApproval, PendingToolApproval,
    PlanApprovalDecision, PlanApprovalProvider, PlanApprovalRequest, RunId, SessionId, TaskPlan,
    TerminationReason, ToolApprovalProvider, ToolApprovalRequest, ToolApprovalResolution,
};
use rove_models::ContentBlock;
use rove_state::state::artifacts::RunArtifactRecorder;
use rove_state::task_state::TaskState;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::cli::args::CliApprovalPolicy;
use crate::cli::runtime::{
    CliRuntime, CliRuntimeInteraction, CliRuntimeOptions, build_cli_runtime,
};

const ACP_PROTOCOL_VERSION: u64 = 1;
const ERR_PARSE_ERROR: i64 = -32700;
const ERR_INVALID_REQUEST: i64 = -32600;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;
const ERR_INTERNAL: i64 = -32000;
const ERR_RESOURCE_NOT_FOUND: i64 = -32002;

const MAX_RESOURCE_TEXT_BYTES: usize = 64 * 1024;
const MAX_IMAGE_BASE64_BYTES: usize = 7 * 1024 * 1024;
const MAX_TOOL_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_SESSION_TITLE_BYTES: usize = 120;

/// Configuration for the ACP v1 stdio server.
#[derive(Debug, Clone)]
pub struct AcpServerConfig {
    pub default_cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub max_steps: Option<u32>,
    pub agent: Option<String>,
    pub trust_project: bool,
    pub approval: CliApprovalPolicy,
    pub data_root: Option<PathBuf>,
    pub initial_fake_response: Option<String>,
}

/// Start the ACP v1 JSON-RPC 2.0 server over process stdin/stdout.
pub async fn run_stdio(config: AcpServerConfig) -> anyhow::Result<()> {
    serve_io(config, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Serve ACP v1 JSON-RPC 2.0 over an arbitrary async reader/writer pair.
pub async fn serve_io<R, W>(config: AcpServerConfig, reader: R, writer: W) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let transport = RpcTransport::new(writer);
    let mut state = AcpServerState {
        config,
        initialized: false,
        sessions: HashMap::new(),
    };
    let mut lines = BufReader::new(reader).lines();
    let mut turn_tasks = JoinSet::new();

    loop {
        tokio::select! {
            reaped = turn_tasks.join_next(), if !turn_tasks.is_empty() => {
                if let Some(Err(err)) = reaped {
                    tracing::warn!(error = %err, "ACP prompt turn task panicked");
                }
            }
            next_line = lines.next_line() => {
                let Some(line) = next_line? else {
                    break;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let message: Value = match serde_json::from_str(trimmed) {
                    Ok(value) => value,
                    Err(err) => {
                        let _ = transport
                            .send_error(
                                Value::Null,
                                ERR_PARSE_ERROR,
                                format!("Parse error: {err}"),
                                None,
                            )
                            .await;
                        continue;
                    }
                };
                if !message.is_object() {
                    let _ = transport
                        .send_error(
                            Value::Null,
                            ERR_INVALID_REQUEST,
                            "Invalid Request: expected JSON object".to_string(),
                            None,
                        )
                        .await;
                    continue;
                }

                // Route inbound responses to pending server-to-client requests.
                if message.get("method").is_none()
                    && let Some(id) = message.get("id")
                    && (message.get("result").is_some() || message.get("error").is_some())
                {
                    transport.handle_response(id, &message);
                    continue;
                }

                let method = match message.get("method").and_then(Value::as_str) {
                    Some(method) => method.to_string(),
                    None => {
                        if let Some(id) = message.get("id").cloned() {
                            let _ = transport
                                .send_error(
                                    id,
                                    ERR_INVALID_REQUEST,
                                    "Invalid Request: missing method".to_string(),
                                    None,
                                )
                                .await;
                        }
                        continue;
                    }
                };
                let id = message.get("id").cloned();
                let params = message.get("params").cloned().unwrap_or_else(|| json!({}));

                // Cancellation notifications are handled even while a turn is running.
                if id.is_none() {
                    match method.as_str() {
                        "session/cancel" => handle_session_cancel(&state, &params),
                        "$/cancel_request" => handle_cancel_request(&state, &params),
                        other => tracing::debug!(method = %other, "ignoring unknown ACP notification"),
                    }
                    continue;
                }

                let request_id = id.expect("checked Some");

                if !state.initialized && method != "initialize" {
                    let _ = transport
                        .send_error(
                            request_id,
                            ERR_INVALID_REQUEST,
                            "Invalid Request: initialize required".to_string(),
                            None,
                        )
                        .await;
                    continue;
                }

                match method.as_str() {
                    "initialize" => {
                        state.initialized = true;
                        let result = json!({
                            "protocolVersion": ACP_PROTOCOL_VERSION,
                            "agentCapabilities": {
                                "loadSession": true,
                                "promptCapabilities": {
                                    "image": true,
                                    "audio": false,
                                    "embeddedContext": true
                                },
                                "mcpCapabilities": {
                                    "http": false,
                                    "sse": false
                                }
                            },
                            "agentInfo": {
                                "name": "rove",
                                "title": "Rove",
                                "version": env!("CARGO_PKG_VERSION")
                            },
                            "authMethods": []
                        });
                        let _ = transport.send_response(request_id, result).await;
                    }
                    "authenticate" | "auth/status" => {
                        let _ = transport.send_response(request_id, json!({})).await;
                    }
                    "session/new" => {
                        match handle_session_new(&mut state, &transport, &params).await {
                            Ok(result) => {
                                let _ = transport.send_response(request_id, result).await;
                            }
                            Err(err) => {
                                let _ = transport
                                    .send_error(request_id, err.code, err.message, err.data)
                                    .await;
                            }
                        }
                    }
                    "session/load" => {
                        match handle_session_load(&mut state, &transport, &params).await {
                            Ok(result) => {
                                let _ = transport.send_response(request_id, result).await;
                            }
                            Err(err) => {
                                let _ = transport
                                    .send_error(request_id, err.code, err.message, err.data)
                                    .await;
                            }
                        }
                    }
                    "session/list" => {
                        match handle_session_list(&state, &params).await {
                            Ok(result) => {
                                let _ = transport.send_response(request_id, result).await;
                            }
                            Err(err) => {
                                let _ = transport
                                    .send_error(request_id, err.code, err.message, err.data)
                                    .await;
                            }
                        }
                    }
                    "session/close" => {
                        match handle_session_close(&mut state, &params) {
                            Ok(result) => {
                                let _ = transport.send_response(request_id, result).await;
                            }
                            Err(err) => {
                                let _ = transport
                                    .send_error(request_id, err.code, err.message, err.data)
                                    .await;
                            }
                        }
                    }
                    "session/prompt" => {
                        handle_session_prompt(
                            &state,
                            &transport,
                            &mut turn_tasks,
                            request_id,
                            &params,
                        );
                    }
                    "session/cancel" => {
                        handle_session_cancel(&state, &params);
                        let _ = transport.send_response(request_id, json!({})).await;
                    }
                    "$/cancel_request" => {
                        handle_cancel_request(&state, &params);
                        let _ = transport.send_response(request_id, json!({})).await;
                    }
                    other => {
                        let _ = transport
                            .send_error(
                                request_id,
                                ERR_METHOD_NOT_FOUND,
                                format!("Method not found: {other}"),
                                None,
                            )
                            .await;
                    }
                }
            }
        }
    }

    // Drain any in-flight prompt turns cleanly after stdin reaches EOF.
    while let Some(res) = turn_tasks.join_next().await {
        if let Err(err) = res {
            tracing::warn!(error = %err, "ACP prompt turn task panicked during shutdown");
        }
    }

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
struct JsonRpcErrorPayload {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}

impl JsonRpcErrorPayload {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

type PendingClientRequests =
    Arc<StdMutex<HashMap<String, oneshot::Sender<Result<Value, JsonRpcErrorPayload>>>>>;

struct PendingRequestGuard {
    pending: PendingClientRequests,
    key: String,
    armed: bool,
}

impl PendingRequestGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingRequestGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut map) = self.pending.lock()
        {
            map.remove(&self.key);
        }
    }
}

/// Thread-safe JSON-RPC 2.0 transport with secret redaction on every outbound line.
pub struct RpcTransport<W> {
    writer: Arc<Mutex<W>>,
    next_id: Arc<AtomicU64>,
    pending_client_requests: PendingClientRequests,
}

impl<W> Clone for RpcTransport<W> {
    fn clone(&self) -> Self {
        Self {
            writer: Arc::clone(&self.writer),
            next_id: Arc::clone(&self.next_id),
            pending_client_requests: Arc::clone(&self.pending_client_requests),
        }
    }
}

impl<W> RpcTransport<W>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    pub fn new(writer: W) -> Self {
        Self {
            writer: Arc::new(Mutex::new(writer)),
            next_id: Arc::new(AtomicU64::new(1)),
            pending_client_requests: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    async fn send_value(&self, payload: &Value) -> std::io::Result<()> {
        let serialized = serde_json::to_string(payload).map_err(std::io::Error::other)?;
        let redacted = rove_foundation::secrets::registry().redact_json_text(&serialized);
        let mut writer = self.writer.lock().await;
        writer.write_all(redacted.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await
    }

    async fn send_response(&self, id: Value, result: Value) -> std::io::Result<()> {
        self.send_value(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        }))
        .await
    }

    async fn send_error(
        &self,
        id: Value,
        code: i64,
        message: String,
        data: Option<Value>,
    ) -> std::io::Result<()> {
        let mut error = json!({
            "code": code,
            "message": message
        });
        if let Some(data) = data {
            error["data"] = data;
        }
        self.send_value(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": error
        }))
        .await
    }

    async fn send_notification(&self, method: &str, params: Value) -> std::io::Result<()> {
        self.send_value(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        }))
        .await
    }

    async fn call_client(
        &self,
        method: &str,
        params: Value,
        cancel_token: CancellationToken,
    ) -> Result<Value, JsonRpcErrorPayload> {
        let id = format!("rove-acp-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending_client_requests.lock().map_err(|_| {
                JsonRpcErrorPayload::new(ERR_INTERNAL, "pending request map poisoned")
            })?;
            pending.insert(id.clone(), tx);
        }
        let mut guard = PendingRequestGuard {
            pending: Arc::clone(&self.pending_client_requests),
            key: id.clone(),
            armed: true,
        };

        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        if let Err(err) = self.send_value(&request).await {
            return Err(JsonRpcErrorPayload::new(
                ERR_INTERNAL,
                format!("failed to send client request {method}: {err}"),
            ));
        }

        tokio::select! {
            _ = cancel_token.cancelled() => {
                Err(JsonRpcErrorPayload::new(ERR_INTERNAL, "cancelled"))
            }
            response = rx => {
                guard.disarm();
                match response {
                    Ok(result) => result,
                    Err(_) => Err(JsonRpcErrorPayload::new(
                        ERR_INTERNAL,
                        format!("client request {method} dropped"),
                    )),
                }
            }
        }
    }

    fn handle_response(&self, id: &Value, message: &Value) {
        let key = json_rpc_id_key(id);
        let sender = self
            .pending_client_requests
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&key));
        let Some(sender) = sender else {
            tracing::debug!(id = %key, "ignoring unmatched JSON-RPC response");
            return;
        };
        let payload = if let Some(error) = message.get("error") {
            let parsed = serde_json::from_value::<JsonRpcErrorPayload>(error.clone())
                .unwrap_or_else(|_| JsonRpcErrorPayload::new(ERR_INTERNAL, error.to_string()));
            Err(parsed)
        } else {
            Ok(message.get("result").cloned().unwrap_or(Value::Null))
        };
        let _ = sender.send(payload);
    }
}

struct AcpServerState {
    config: AcpServerConfig,
    initialized: bool,
    sessions: HashMap<SessionId, Arc<AcpSession>>,
}

struct AcpSession {
    session_id: SessionId,
    runtime: Arc<CliRuntime>,
    turn_state: Arc<StdMutex<SessionTurnState>>,
    active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
    announced_tools: Arc<StdMutex<HashSet<String>>>,
}

struct SessionTurnState {
    active_request_id: Option<String>,
    active_resume_state: Option<TaskState>,
    resume_execution: bool,
}

struct ActiveTurnGuard {
    turn_state: Arc<StdMutex<SessionTurnState>>,
    active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
    announced_tools: Arc<StdMutex<HashSet<String>>>,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.turn_state.lock() {
            state.active_request_id = None;
        }
        if let Ok(mut cancel) = self.active_cancel.lock() {
            *cancel = None;
        }
        if let Ok(mut tools) = self.announced_tools.lock() {
            tools.clear();
        }
    }
}

struct AcpToolApprovalProvider<W> {
    session_id: String,
    transport: RpcTransport<W>,
    active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
    announced_tools: Arc<StdMutex<HashSet<String>>>,
    allowed_always: Arc<StdMutex<HashSet<String>>>,
}

impl<W> AcpToolApprovalProvider<W> {
    fn new(
        session_id: String,
        transport: RpcTransport<W>,
        active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
        announced_tools: Arc<StdMutex<HashSet<String>>>,
    ) -> Self {
        Self {
            session_id,
            transport,
            active_cancel,
            announced_tools,
            allowed_always: Arc::new(StdMutex::new(HashSet::new())),
        }
    }

    fn current_cancel(&self) -> CancellationToken {
        self.active_cancel
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl<W> ToolApprovalProvider for AcpToolApprovalProvider<W>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    async fn begin_approval(
        &self,
        request: ToolApprovalRequest,
    ) -> Result<PendingToolApproval, ToolError> {
        if self
            .allowed_always
            .lock()
            .map(|set| set.contains(&request.name))
            .unwrap_or(false)
        {
            return Ok(PendingToolApproval::new(async {
                ApprovalDecision::Approve
            }));
        }

        let session_id = self.session_id.clone();
        let transport = self.transport.clone();
        let cancel_token = self.current_cancel();
        let announced_tools = Arc::clone(&self.announced_tools);
        let allowed_always = Arc::clone(&self.allowed_always);
        let call_id = request.call_id.to_string();
        let name = request.name.clone();
        let args = request.args.clone();

        Ok(PendingToolApproval::with_feedback(async move {
            let tool_kind = tool_kind(&name);
            let newly_announced = announced_tools
                .lock()
                .map(|mut set| set.insert(call_id.clone()))
                .unwrap_or(true);
            let update_kind = if newly_announced {
                "tool_call"
            } else {
                "tool_call_update"
            };
            let _ = transport
                .send_notification(
                    "session/update",
                    json!({
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": update_kind,
                            "toolCallId": call_id,
                            "title": name,
                            "kind": tool_kind,
                            "status": "pending",
                            "rawInput": args
                        }
                    }),
                )
                .await;

            let response = transport
                .call_client(
                    "session/request_permission",
                    json!({
                        "sessionId": session_id,
                        "toolCall": {
                            "toolCallId": call_id,
                            "title": name,
                            "kind": tool_kind,
                            "status": "pending",
                            "rawInput": args
                        },
                        "options": [
                            { "optionId": "allow_once", "name": "Allow once", "kind": "allow_once" },
                            { "optionId": "allow_always", "name": "Allow always", "kind": "allow_always" },
                            { "optionId": "reject_once", "name": "Reject", "kind": "reject_once" }
                        ]
                    }),
                    cancel_token.clone(),
                )
                .await;

            match response {
                Ok(result) => match parse_permission_outcome(&result) {
                    PermissionOutcome::Selected(option_id) => match option_id.as_str() {
                        "allow_once" => ApprovalDecision::Approve.into(),
                        "allow_always" => {
                            if let Ok(mut set) = allowed_always.lock() {
                                set.insert(name);
                            }
                            ApprovalDecision::Approve.into()
                        }
                        "reject_once" | "reject_always" => ToolApprovalResolution {
                            decision: ApprovalDecision::Reject,
                            feedback: Some("User rejected tool execution via ACP".to_string()),
                        },
                        _ => ApprovalDecision::Reject.into(),
                    },
                    PermissionOutcome::Cancelled => {
                        cancel_token.cancel();
                        ApprovalDecision::Reject.into()
                    }
                    PermissionOutcome::Invalid => ApprovalDecision::Reject.into(),
                },
                Err(_) => ApprovalDecision::Reject.into(),
            }
        }))
    }
}

struct AcpPlanApprovalProvider<W> {
    session_id: String,
    transport: RpcTransport<W>,
    active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
}

impl<W> AcpPlanApprovalProvider<W> {
    fn new(
        session_id: String,
        transport: RpcTransport<W>,
        active_cancel: Arc<StdMutex<Option<CancellationToken>>>,
    ) -> Self {
        Self {
            session_id,
            transport,
            active_cancel,
        }
    }

    fn current_cancel(&self) -> CancellationToken {
        self.active_cancel
            .lock()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl<W> PlanApprovalProvider for AcpPlanApprovalProvider<W>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    async fn begin_plan_approval(
        &self,
        request: PlanApprovalRequest,
    ) -> Result<PendingPlanApproval, ToolError> {
        let session_id = self.session_id.clone();
        let transport = self.transport.clone();
        let cancel_token = self.current_cancel();
        let tool_call_id = format!("plan-{}", request.approval_id);
        let plan_title = if request.plan.goal.trim().is_empty() {
            "Approve execution plan".to_string()
        } else {
            truncate_utf8(&request.plan.goal, 200)
        };
        let raw_plan = serde_json::to_value(&request.plan).unwrap_or(Value::Null);

        Ok(PendingPlanApproval::new(async move {
            let response = transport
                .call_client(
                    "session/request_permission",
                    json!({
                        "sessionId": session_id,
                        "toolCall": {
                            "toolCallId": tool_call_id,
                            "title": plan_title,
                            "kind": "think",
                            "status": "pending",
                            "rawInput": raw_plan
                        },
                        "options": [
                            { "optionId": "allow_once", "name": "Approve (ask)", "kind": "allow_once" },
                            { "optionId": "allow_always", "name": "Approve (auto)", "kind": "allow_always" },
                            { "optionId": "reject_once", "name": "Reject plan", "kind": "reject_once" }
                        ]
                    }),
                    cancel_token.clone(),
                )
                .await;

            match response {
                Ok(result) => match parse_permission_outcome(&result) {
                    PermissionOutcome::Selected(option_id) => match option_id.as_str() {
                        "allow_once" => PlanApprovalDecision::Approve(ApprovalPolicy::Ask, None),
                        "allow_always" => PlanApprovalDecision::Approve(ApprovalPolicy::Auto, None),
                        _ => PlanApprovalDecision::Reject(None),
                    },
                    PermissionOutcome::Cancelled => {
                        cancel_token.cancel();
                        PlanApprovalDecision::Reject(None)
                    }
                    PermissionOutcome::Invalid => PlanApprovalDecision::Reject(None),
                },
                Err(_) => PlanApprovalDecision::Reject(None),
            }
        }))
    }
}

enum PermissionOutcome {
    Selected(String),
    Cancelled,
    Invalid,
}

fn parse_permission_outcome(result: &Value) -> PermissionOutcome {
    let Some(outcome) = result.get("outcome") else {
        return PermissionOutcome::Invalid;
    };
    if outcome.get("outcome").and_then(Value::as_str) == Some("cancelled") {
        return PermissionOutcome::Cancelled;
    }
    if let Some(option_id) = outcome.get("optionId").and_then(Value::as_str) {
        return PermissionOutcome::Selected(option_id.to_string());
    }
    PermissionOutcome::Invalid
}

async fn handle_session_new<W>(
    state: &mut AcpServerState,
    transport: &RpcTransport<W>,
    params: &Value,
) -> Result<Value, JsonRpcErrorPayload>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let cwd = validate_existing_abs_dir(params.get("cwd").and_then(Value::as_str))?;
    warn_if_mcp_servers_supplied(params);

    let session_id = SessionId::new();
    let active_cancel = Arc::new(StdMutex::new(None));
    let announced_tools = Arc::new(StdMutex::new(HashSet::new()));
    let approval_provider = Arc::new(AcpToolApprovalProvider::new(
        session_id.to_string(),
        transport.clone(),
        Arc::clone(&active_cancel),
        Arc::clone(&announced_tools),
    ));
    let plan_approval_provider = Arc::new(AcpPlanApprovalProvider::new(
        session_id.to_string(),
        transport.clone(),
        Arc::clone(&active_cancel),
    ));

    let runtime = build_acp_runtime(
        &state.config,
        cwd,
        CliRuntimeInteraction::Providers {
            input_provider: None,
            approval_provider: Some(approval_provider),
            plan_approval_provider: Some(plan_approval_provider),
        },
    )
    .await?;

    let session = Arc::new(AcpSession {
        session_id,
        runtime: Arc::new(runtime),
        turn_state: Arc::new(StdMutex::new(SessionTurnState {
            active_request_id: None,
            active_resume_state: None,
            resume_execution: false,
        })),
        active_cancel,
        announced_tools,
    });
    state.sessions.insert(session_id, session);

    Ok(json!({ "sessionId": session_id.to_string() }))
}

async fn handle_session_load<W>(
    state: &mut AcpServerState,
    transport: &RpcTransport<W>,
    params: &Value,
) -> Result<Value, JsonRpcErrorPayload>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let cwd = validate_existing_abs_dir(params.get("cwd").and_then(Value::as_str))?;
    warn_if_mcp_servers_supplied(params);

    let raw_session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| JsonRpcErrorPayload::new(ERR_INVALID_PARAMS, "missing sessionId"))?;
    let session_id = SessionId::from_str(raw_session_id).map_err(|err| {
        JsonRpcErrorPayload::new(ERR_INVALID_PARAMS, format!("invalid sessionId: {err}"))
    })?;

    let active_cancel = Arc::new(StdMutex::new(None));
    let announced_tools = Arc::new(StdMutex::new(HashSet::new()));
    let approval_provider = Arc::new(AcpToolApprovalProvider::new(
        session_id.to_string(),
        transport.clone(),
        Arc::clone(&active_cancel),
        Arc::clone(&announced_tools),
    ));
    let plan_approval_provider = Arc::new(AcpPlanApprovalProvider::new(
        session_id.to_string(),
        transport.clone(),
        Arc::clone(&active_cancel),
    ));

    let runtime = build_acp_runtime(
        &state.config,
        cwd,
        CliRuntimeInteraction::Providers {
            input_provider: None,
            approval_provider: Some(approval_provider),
            plan_approval_provider: Some(plan_approval_provider),
        },
    )
    .await?;

    let task_states = runtime
        .state_store
        .list_task_states()
        .await
        .map_err(|err| {
            JsonRpcErrorPayload::new(ERR_INTERNAL, format!("failed to list task states: {err}"))
        })?;
    let summary = task_states
        .into_iter()
        .find(|ts| ts.session_id == session_id)
        .ok_or_else(|| {
            JsonRpcErrorPayload::new(
                ERR_RESOURCE_NOT_FOUND,
                "Session not found in this workspace",
            )
        })?;
    let saved_state = runtime
        .state_store
        .load_task_state(summary.run_id)
        .await
        .map_err(|err| {
            JsonRpcErrorPayload::new(ERR_INTERNAL, format!("failed to load task state: {err}"))
        })?;
    let resume_execution = match runtime.state_store.load_report(summary.run_id).await {
        Ok(report) => report.termination_reason != TerminationReason::Final,
        Err(_) => true,
    };

    let session = Arc::new(AcpSession {
        session_id,
        runtime: Arc::new(runtime),
        turn_state: Arc::new(StdMutex::new(SessionTurnState {
            active_request_id: None,
            active_resume_state: Some(saved_state),
            resume_execution,
        })),
        active_cancel,
        announced_tools,
    });
    state.sessions.insert(session_id, session);

    Ok(json!({}))
}

async fn handle_session_list(
    state: &AcpServerState,
    params: &Value,
) -> Result<Value, JsonRpcErrorPayload> {
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| state.config.default_cwd.clone());
    let Some(cwd) = cwd.filter(|path| path.is_absolute() && path.is_dir()) else {
        return Ok(json!({ "sessions": [] }));
    };

    let runtime = build_acp_runtime(
        &state.config,
        cwd,
        CliRuntimeInteraction::Providers {
            input_provider: None,
            approval_provider: None,
            plan_approval_provider: None,
        },
    )
    .await?;

    let task_states = runtime
        .state_store
        .list_task_states()
        .await
        .map_err(|err| {
            JsonRpcErrorPayload::new(ERR_INTERNAL, format!("failed to list sessions: {err}"))
        })?;
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    let workspace_cwd = runtime.workspace.root.display().to_string();
    for task_state in task_states {
        if seen.insert(task_state.session_id) {
            sessions.push(json!({
                "sessionId": task_state.session_id.to_string(),
                "cwd": workspace_cwd,
                "title": truncate_utf8(&task_state.goal, MAX_SESSION_TITLE_BYTES)
            }));
        }
    }

    Ok(json!({ "sessions": sessions }))
}

fn handle_session_close(
    state: &mut AcpServerState,
    params: &Value,
) -> Result<Value, JsonRpcErrorPayload> {
    let session_id = parse_session_id(params)?;
    if let Some(session) = state.sessions.remove(&session_id)
        && let Ok(mut cancel_slot) = session.active_cancel.lock()
        && let Some(token) = cancel_slot.take()
    {
        token.cancel();
    }
    Ok(json!({}))
}

fn handle_session_cancel(state: &AcpServerState, params: &Value) {
    let Ok(session_id) = parse_session_id(params) else {
        return;
    };
    if let Some(session) = state.sessions.get(&session_id)
        && let Ok(cancel_slot) = session.active_cancel.lock()
        && let Some(token) = cancel_slot.as_ref()
    {
        token.cancel();
    }
}

fn handle_cancel_request(state: &AcpServerState, params: &Value) {
    let Some(target) = params.get("id").or_else(|| params.get("requestId")) else {
        return;
    };
    let target_key = json_rpc_id_key(target);
    for session in state.sessions.values() {
        let matched = session
            .turn_state
            .lock()
            .ok()
            .and_then(|st| st.active_request_id.clone())
            .as_deref()
            == Some(target_key.as_str());
        if matched
            && let Ok(cancel_slot) = session.active_cancel.lock()
            && let Some(token) = cancel_slot.as_ref()
        {
            token.cancel();
            return;
        }
    }
}

fn handle_session_prompt<W>(
    state: &AcpServerState,
    transport: &RpcTransport<W>,
    turn_tasks: &mut JoinSet<()>,
    request_id: Value,
    params: &Value,
) where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let session_id = match parse_session_id(params) {
        Ok(id) => id,
        Err(err) => {
            let transport = transport.clone();
            turn_tasks.spawn(async move {
                let _ = transport
                    .send_error(request_id, err.code, err.message, err.data)
                    .await;
            });
            return;
        }
    };
    let Some(session) = state.sessions.get(&session_id).cloned() else {
        let transport = transport.clone();
        turn_tasks.spawn(async move {
            let _ = transport
                .send_error(
                    request_id,
                    ERR_RESOURCE_NOT_FOUND,
                    "Session not found".to_string(),
                    None,
                )
                .await;
        });
        return;
    };
    let (message, content_blocks) = match parse_prompt_content(params.get("prompt")) {
        Ok(parsed) => parsed,
        Err(err) => {
            let transport = transport.clone();
            turn_tasks.spawn(async move {
                let _ = transport
                    .send_error(request_id, err.code, err.message, err.data)
                    .await;
            });
            return;
        }
    };

    let cancel_token = CancellationToken::new();
    let request_key = json_rpc_id_key(&request_id);
    {
        let mut cancel_slot = match session.active_cancel.lock() {
            Ok(guard) => guard,
            Err(_) => {
                let transport = transport.clone();
                turn_tasks.spawn(async move {
                    let _ = transport
                        .send_error(
                            request_id,
                            ERR_INTERNAL,
                            "session cancellation lock poisoned".to_string(),
                            None,
                        )
                        .await;
                });
                return;
            }
        };
        if cancel_slot.is_some() {
            let transport = transport.clone();
            turn_tasks.spawn(async move {
                let _ = transport
                    .send_error(
                        request_id,
                        ERR_INTERNAL,
                        "A prompt turn is already active for this session".to_string(),
                        None,
                    )
                    .await;
            });
            return;
        }
        *cancel_slot = Some(cancel_token.clone());
    }
    if let Ok(mut turn_state) = session.turn_state.lock() {
        turn_state.active_request_id = Some(request_key);
    }
    if let Ok(mut announced) = session.announced_tools.lock() {
        announced.clear();
    }

    let transport = transport.clone();
    turn_tasks.spawn(async move {
        let _guard = ActiveTurnGuard {
            turn_state: Arc::clone(&session.turn_state),
            active_cancel: Arc::clone(&session.active_cancel),
            announced_tools: Arc::clone(&session.announced_tools),
        };
        match execute_prompt_turn(&session, &transport, message, content_blocks, cancel_token).await
        {
            Ok(stop_reason) => {
                let _ = transport
                    .send_response(request_id, json!({ "stopReason": stop_reason }))
                    .await;
            }
            Err(err) => {
                let _ = transport
                    .send_error(request_id, err.code, err.message, err.data)
                    .await;
            }
        }
    });
}

async fn execute_prompt_turn<W>(
    session: &AcpSession,
    transport: &RpcTransport<W>,
    message: String,
    content_blocks: Vec<ContentBlock>,
    cancel_token: CancellationToken,
) -> Result<&'static str, JsonRpcErrorPayload>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (mut resume_state, resume_execution) = {
        let mut turn_state = session
            .turn_state
            .lock()
            .map_err(|_| JsonRpcErrorPayload::new(ERR_INTERNAL, "session state lock poisoned"))?;
        let resume_execution = std::mem::take(&mut turn_state.resume_execution);
        (turn_state.active_resume_state.clone(), resume_execution)
    };

    if !resume_execution && let Some(saved) = resume_state.as_mut() {
        saved.reset_execution_for_follow_up();
    }

    let assembly = session
        .runtime
        .assemble_run(&message, None, resume_state.as_ref(), false)
        .await
        .map_err(|err| JsonRpcErrorPayload::new(ERR_INTERNAL, format!("{err}")))?;

    let job_id = resume_state
        .as_ref()
        .map(|state| state.job_id)
        .unwrap_or_default();
    let run_id = RunId::new();
    let predecessor = resume_state
        .as_ref()
        .filter(|_| resume_execution)
        .map(|state| state.run_id);
    let run_handle = session
        .runtime
        .state_store
        .start_run_with_resume_link(session.session_id, job_id, run_id, predecessor)
        .map_err(|err| {
            JsonRpcErrorPayload::new(ERR_INTERNAL, format!("failed to start run: {err}"))
        })?;

    let req = run_handle.request(message.clone(), content_blocks, resume_state.clone());
    let trace_writer = run_handle.trace_writer.clone();
    let run_dir = run_handle.run_dir.clone();
    let stream = if resume_execution {
        assembly
            .engine
            .resume_with_cancel(req, Some(trace_writer.clone()), cancel_token.clone())
    } else {
        assembly
            .engine
            .run_with_cancel(req, Some(trace_writer.clone()), cancel_token.clone())
    };
    let runtime_identity = Some(stream.runtime_identity().clone());
    let agent_profile = stream.agent_profile().cloned();
    let mut recorder = RunArtifactRecorder::new(
        run_handle.session_id,
        run_handle.job_id,
        run_handle.run_id,
        message,
        resume_state.as_ref(),
        runtime_identity,
    );
    recorder.set_agent_profile(agent_profile);

    let session_id_str = session.session_id.to_string();
    let mut termination_reason = TerminationReason::Error;
    let mut emitted_llm_chunks = false;

    futures::pin_mut!(stream);
    while let Some(event) = stream.next().await {
        recorder
            .record_event(&event, &session.runtime.state_store)
            .await;
        match event {
            StreamEvent::ThinkingDelta { delta } => {
                if !delta.is_empty() {
                    let _ = send_session_update(
                        transport,
                        &session_id_str,
                        json!({
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": delta }
                        }),
                    )
                    .await;
                }
            }
            StreamEvent::LlmChunk { delta } => {
                if !delta.is_empty() {
                    emitted_llm_chunks = true;
                    let _ = send_session_update(
                        transport,
                        &session_id_str,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": delta }
                        }),
                    )
                    .await;
                }
            }
            StreamEvent::LlmMessage { full, .. } => {
                if !emitted_llm_chunks && !full.is_empty() {
                    let _ = send_session_update(
                        transport,
                        &session_id_str,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": full }
                        }),
                    )
                    .await;
                }
                emitted_llm_chunks = false;
            }
            StreamEvent::ToolCallStarted {
                call_id,
                name,
                args,
                ..
            } => {
                let call_id_str = call_id.to_string();
                let newly_inserted = session
                    .announced_tools
                    .lock()
                    .map(|mut set| set.insert(call_id_str.clone()))
                    .unwrap_or(true);
                let update = if newly_inserted {
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": call_id_str,
                        "title": name,
                        "kind": tool_kind(&name),
                        "status": "in_progress",
                        "rawInput": args
                    })
                } else {
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id_str,
                        "status": "in_progress",
                        "rawInput": args
                    })
                };
                let _ = send_session_update(transport, &session_id_str, update).await;
            }
            StreamEvent::ToolCallCompleted { call_id, result } => {
                let call_id_str = call_id.to_string();
                let text = truncate_utf8(&result.output, MAX_TOOL_OUTPUT_BYTES);
                let _ = send_session_update(
                    transport,
                    &session_id_str,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id_str,
                        "status": "completed",
                        "content": [{
                            "type": "content",
                            "content": { "type": "text", "text": text }
                        }]
                    }),
                )
                .await;
            }
            StreamEvent::ToolCallFailed { call_id, error, .. } => {
                let call_id_str = call_id.to_string();
                let text = truncate_utf8(&error.to_string(), MAX_TOOL_OUTPUT_BYTES);
                let _ = send_session_update(
                    transport,
                    &session_id_str,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id_str,
                        "status": "failed",
                        "content": [{
                            "type": "content",
                            "content": { "type": "text", "text": text }
                        }]
                    }),
                )
                .await;
            }
            StreamEvent::ToolCallSkipped {
                call_id,
                name,
                reason,
                ..
            } => {
                let call_id_str = call_id.to_string();
                let newly_inserted = session
                    .announced_tools
                    .lock()
                    .map(|mut set| set.insert(call_id_str.clone()))
                    .unwrap_or(true);
                if newly_inserted {
                    let _ = send_session_update(
                        transport,
                        &session_id_str,
                        json!({
                            "sessionUpdate": "tool_call",
                            "toolCallId": call_id_str,
                            "title": name,
                            "kind": tool_kind(&name),
                            "status": "pending"
                        }),
                    )
                    .await;
                }
                let text = truncate_utf8(&reason, MAX_TOOL_OUTPUT_BYTES);
                let _ = send_session_update(
                    transport,
                    &session_id_str,
                    json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": call_id_str,
                        "status": "failed",
                        "content": [{
                            "type": "content",
                            "content": { "type": "text", "text": text }
                        }]
                    }),
                )
                .await;
            }
            StreamEvent::PlanCreated { plan, .. } => {
                let _ = send_session_update(transport, &session_id_str, plan_update(&plan)).await;
            }
            StreamEvent::PlanModeUpdated { state } => {
                if let Some(plan) = state.approved_plan.as_ref().or(state.draft.as_ref()) {
                    let _ =
                        send_session_update(transport, &session_id_str, plan_update(plan)).await;
                }
            }
            StreamEvent::RunCompleted { reason, .. } => {
                termination_reason = reason;
            }
            _ => {}
        }
    }

    let artifacts_persisted = !trace_writer.has_failed()
        && recorder
            .finalize(
                &session.runtime.state_store,
                &session.runtime.workspace,
                assembly.engine.model_id(),
                &run_dir,
            )
            .await
            .is_ok();

    if cancel_token.is_cancelled() || termination_reason == TerminationReason::Cancelled {
        return Ok("cancelled");
    }
    if !artifacts_persisted {
        return Err(JsonRpcErrorPayload::new(
            ERR_INTERNAL,
            "Run artifacts could not be persisted",
        ));
    }

    if let Ok(saved) = session.runtime.state_store.load_task_state(run_id).await
        && let Ok(mut turn_state) = session.turn_state.lock()
    {
        turn_state.active_resume_state = Some(saved);
    }

    match termination_reason {
        TerminationReason::Final => Ok("end_turn"),
        TerminationReason::TokenLimit => Ok("max_tokens"),
        TerminationReason::StepLimit | TerminationReason::TimeLimit => Ok("max_turn_requests"),
        TerminationReason::Error => Err(JsonRpcErrorPayload::new(
            ERR_INTERNAL,
            "Run terminated with an error",
        )),
        TerminationReason::Cancelled => Ok("cancelled"),
    }
}

async fn send_session_update<W>(
    transport: &RpcTransport<W>,
    session_id: &str,
    update: Value,
) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    transport
        .send_notification(
            "session/update",
            json!({
                "sessionId": session_id,
                "update": update
            }),
        )
        .await
}

fn plan_update(plan: &TaskPlan) -> Value {
    let entries: Vec<Value> = plan
        .steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let status = if step.done {
                "completed"
            } else if idx == plan.current_step {
                "in_progress"
            } else {
                "pending"
            };
            json!({
                "content": step.title,
                "priority": "medium",
                "status": status
            })
        })
        .collect();
    json!({
        "sessionUpdate": "plan",
        "entries": entries
    })
}

fn parse_prompt_content(
    prompt: Option<&Value>,
) -> Result<(String, Vec<ContentBlock>), JsonRpcErrorPayload> {
    let Some(items) = prompt.and_then(Value::as_array) else {
        return Err(JsonRpcErrorPayload::new(
            ERR_INVALID_PARAMS,
            "prompt must be an array",
        ));
    };

    let mut text_parts = Vec::new();
    let mut content_blocks = Vec::new();

    for item in items {
        let block_type = item.get("type").and_then(Value::as_str).unwrap_or_default();
        match block_type {
            "text" => {
                if let Some(text) = item.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    text_parts.push(text.to_string());
                }
            }
            "resource_link" => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("resource");
                let uri = item.get("uri").and_then(Value::as_str).unwrap_or_default();
                text_parts.push(format!("[Resource: {name} ({uri})]"));
            }
            "resource" => {
                let resource = item.get("resource").unwrap_or(item);
                let uri = resource
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let body = resource
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let truncated = truncate_utf8(body, MAX_RESOURCE_TEXT_BYTES);
                text_parts.push(format!(
                    "<resource uri=\"{uri}\">\n{truncated}\n</resource>"
                ));
            }
            "image" => {
                let data = item.get("data").and_then(Value::as_str).ok_or_else(|| {
                    JsonRpcErrorPayload::new(ERR_INVALID_PARAMS, "image block missing data")
                })?;
                if data.len() > MAX_IMAGE_BASE64_BYTES {
                    return Err(JsonRpcErrorPayload::new(
                        ERR_INVALID_PARAMS,
                        "image block exceeds 7 MiB limit",
                    ));
                }
                let mime_type = item
                    .get("mimeType")
                    .or_else(|| item.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                content_blocks.push(ContentBlock::Image {
                    mime_type: mime_type.to_string(),
                    data: data.to_string(),
                });
            }
            _ => {}
        }
    }

    let text = text_parts.join("\n");
    if text.trim().is_empty() && content_blocks.is_empty() {
        return Err(JsonRpcErrorPayload::new(
            ERR_INVALID_PARAMS,
            "prompt must contain non-empty text or image content",
        ));
    }
    if text.trim().is_empty() {
        Ok(("[Attached image]".to_string(), content_blocks))
    } else {
        Ok((text, content_blocks))
    }
}

async fn build_acp_runtime(
    config: &AcpServerConfig,
    cwd: PathBuf,
    interaction: CliRuntimeInteraction,
) -> Result<CliRuntime, JsonRpcErrorPayload> {
    build_cli_runtime(CliRuntimeOptions {
        cwd: Some(cwd),
        model: config.model.clone(),
        max_steps: config.max_steps,
        agent: config.agent.clone(),
        trust_project: config.trust_project,
        approval: config.approval,
        task_workspace: None,
        task_base: None,
        initial_fake_response: config.initial_fake_response.clone(),
        interaction,
        data_root: config.data_root.clone(),
    })
    .await
    .map_err(|err| JsonRpcErrorPayload::new(ERR_INTERNAL, format!("{err}")))
}

fn validate_existing_abs_dir(raw: Option<&str>) -> Result<PathBuf, JsonRpcErrorPayload> {
    let Some(raw) = raw.filter(|s| !s.trim().is_empty()) else {
        return Err(JsonRpcErrorPayload::new(
            ERR_INVALID_PARAMS,
            "missing required cwd parameter",
        ));
    };
    let path = PathBuf::from(raw);
    if !path.is_absolute() || !path.is_dir() {
        return Err(JsonRpcErrorPayload::new(
            ERR_INVALID_PARAMS,
            format!(
                "cwd must be an existing absolute directory: {}",
                Path::new(raw).display()
            ),
        ));
    }
    Ok(path)
}

fn warn_if_mcp_servers_supplied(params: &Value) {
    if let Some(servers) = params.get("mcpServers").and_then(Value::as_array)
        && !servers.is_empty()
    {
        tracing::warn!(
            "ignoring client-supplied mcpServers; Rove enforces Project Trust MCP catalogs"
        );
    }
}

fn parse_session_id(params: &Value) -> Result<SessionId, JsonRpcErrorPayload> {
    let raw = params
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| JsonRpcErrorPayload::new(ERR_INVALID_PARAMS, "missing sessionId"))?;
    SessionId::from_str(raw).map_err(|err| {
        JsonRpcErrorPayload::new(ERR_INVALID_PARAMS, format!("invalid sessionId: {err}"))
    })
}

fn json_rpc_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "read_file"
        | "read_document"
        | "view_image"
        | "list_directory"
        | "glob_paths"
        | "code_outline"
        | "repository_map"
        | "workspace_diff"
        | "git_status"
        | "git_diff"
        | "git_log"
        | "read_memory"
        | "session_read"
        | "resolve_tool_artifact" => "read",
        "search_code" | "web_search" | "search_memory" | "session_search" => "search",
        "write_file"
        | "edit_file"
        | "apply_patch"
        | "git_stage"
        | "git_commit"
        | "git_branch"
        | "save_memory"
        | "update_memory_index"
        | "workspace_rewind" => "edit",
        "delete_path" => "delete",
        "move_path" => "move",
        "run_shell"
        | "run_shell_pty"
        | "shell_output"
        | "shell_terminate"
        | "workspace_diagnostics" => "execute",
        "enter_plan_mode" | "update_plan_draft" | "update_plan_todos" | "submit_plan" => "think",
        "web_fetch" => "fetch",
        _ => "other",
    }
}

fn truncate_utf8(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...(truncated)", &input[..end])
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex as StdMutex};

    use rove_foundation::types::{
        ApprovalDecision, CallId, ToolApprovalProvider, ToolApprovalRequest,
    };
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;

    use super::{
        AcpServerConfig, AcpToolApprovalProvider, ERR_INVALID_REQUEST, RpcTransport, serve_io,
    };
    use crate::cli::args::CliApprovalPolicy;

    fn test_config(data_root: &TempDir, workspace: &TempDir) -> AcpServerConfig {
        AcpServerConfig {
            default_cwd: Some(workspace.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: Some(4),
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Ask,
            data_root: Some(data_root.path().to_path_buf()),
            initial_fake_response: None,
        }
    }

    async fn send_json(writer: &mut (impl AsyncWriteExt + Unpin), value: &Value) {
        let line = serde_json::to_string(value).unwrap();
        writer.write_all(line.as_bytes()).await.unwrap();
        writer.write_all(b"\n").await.unwrap();
        writer.flush().await.unwrap();
    }

    async fn read_json(reader: &mut (impl AsyncBufReadExt + Unpin)) -> Value {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.unwrap();
        assert!(n > 0, "unexpected EOF waiting for JSON-RPC line");
        serde_json::from_str(&line).unwrap()
    }

    async fn read_response_for(
        reader: &mut (impl AsyncBufReadExt + Unpin),
        expected_id: i64,
    ) -> (Value, Vec<Value>) {
        let mut notifications = Vec::new();
        loop {
            let msg = read_json(reader).await;
            if msg.get("id").and_then(Value::as_i64) == Some(expected_id) {
                return (msg, notifications);
            }
            notifications.push(msg);
        }
    }

    #[tokio::test]
    async fn initialize_gate_and_multi_turn_session_with_load() {
        let workspace = TempDir::new().unwrap();
        let data_root = TempDir::new().unwrap();
        let cwd = workspace.path().display().to_string();

        // First server instance: pre-init gate, init, session/new, two prompt turns.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let server_task = tokio::spawn(serve_io(
            test_config(&data_root, &workspace),
            server_read,
            server_write,
        ));
        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        // Pre-initialize request must be rejected with -32600.
        send_json(
            &mut client_write,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "session/new", "params": { "cwd": cwd } }),
        )
        .await;
        let (pre_init, _) = read_response_for(&mut reader, 1).await;
        assert_eq!(pre_init["error"]["code"], ERR_INVALID_REQUEST);

        // Initialize.
        send_json(
            &mut client_write,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": 1 } }),
        )
        .await;
        let (init_resp, _) = read_response_for(&mut reader, 2).await;
        assert_eq!(init_resp["result"]["protocolVersion"], 1);
        assert_eq!(
            init_resp["result"]["agentCapabilities"]["loadSession"],
            true
        );

        // Create session.
        send_json(
            &mut client_write,
            &json!({ "jsonrpc": "2.0", "id": 3, "method": "session/new", "params": { "cwd": cwd } }),
        )
        .await;
        let (new_resp, _) = read_response_for(&mut reader, 3).await;
        let session_id = new_resp["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();

        // Turn 1.
        send_json(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": "hello turn one" }]
                }
            }),
        )
        .await;
        let (turn1, notifs1) = read_response_for(&mut reader, 4).await;
        assert_eq!(turn1["result"]["stopReason"], "end_turn");
        assert!(notifs1.iter().any(|n| n["method"] == "session/update"
            && n["params"]["update"]["sessionUpdate"] == "agent_message_chunk"));

        // Turn 2.
        send_json(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": "hello turn two" }]
                }
            }),
        )
        .await;
        let (turn2, notifs2) = read_response_for(&mut reader, 5).await;
        assert_eq!(turn2["result"]["stopReason"], "end_turn");
        assert!(notifs2.iter().any(|n| n["method"] == "session/update"));

        drop(client_write);
        drop(reader);
        server_task.await.unwrap().unwrap();

        // Fresh server instance: session/load + turn 3.
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (server_read, server_write) = tokio::io::split(server_io);
        let server_task = tokio::spawn(serve_io(
            test_config(&data_root, &workspace),
            server_read,
            server_write,
        ));
        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        send_json(
            &mut client_write,
            &json!({ "jsonrpc": "2.0", "id": 10, "method": "initialize", "params": { "protocolVersion": 1 } }),
        )
        .await;
        let _ = read_response_for(&mut reader, 10).await;

        send_json(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "session/load",
                "params": { "sessionId": session_id, "cwd": cwd }
            }),
        )
        .await;
        let (load_resp, _) = read_response_for(&mut reader, 11).await;
        assert!(
            load_resp.get("result").is_some(),
            "load failed: {load_resp}"
        );

        send_json(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": [{ "type": "text", "text": "hello turn three" }]
                }
            }),
        )
        .await;
        let (turn3, _) = read_response_for(&mut reader, 12).await;
        assert_eq!(turn3["result"]["stopReason"], "end_turn");

        drop(client_write);
        drop(reader);
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn permission_round_trip_allows_and_rejects_destructive_tools() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        let transport = RpcTransport::new(server_io);
        let cancel_token = CancellationToken::new();
        let active_cancel = Arc::new(StdMutex::new(Some(cancel_token.clone())));
        let announced_tools = Arc::new(StdMutex::new(HashSet::new()));
        let provider = AcpToolApprovalProvider::new(
            "sess-1".to_string(),
            transport.clone(),
            active_cancel,
            announced_tools,
        );

        let req = |name: &str| ToolApprovalRequest {
            session_id: None,
            rule_grant: None,
            call_id: CallId::new(),
            name: name.to_string(),
            args: json!({ "command": "rm -rf build" }),
            reason: "destructive".to_string(),
        };

        // 1. allow_always emits tool_call pending BEFORE session/request_permission and caches decision.
        let pending = provider.begin_approval(req("run_shell")).await.unwrap();
        let decision_task = tokio::spawn(async move { pending.resolution().await });

        let first = read_json(&mut reader).await;
        assert_eq!(first["method"], "session/update");
        assert_eq!(first["params"]["update"]["sessionUpdate"], "tool_call");
        assert_eq!(first["params"]["update"]["status"], "pending");

        let perm_req = read_json(&mut reader).await;
        assert_eq!(perm_req["method"], "session/request_permission");
        transport.handle_response(
            &perm_req["id"],
            &json!({ "result": { "outcome": { "outcome": "selected", "optionId": "allow_always" } } }),
        );
        let res = decision_task.await.unwrap();
        assert_eq!(res.decision, ApprovalDecision::Approve);

        // Second call for the same tool must be cached with NO extra RPC.
        let cached = provider
            .begin_approval(req("run_shell"))
            .await
            .unwrap()
            .resolution()
            .await;
        assert_eq!(cached.decision, ApprovalDecision::Approve);

        // 2. reject_once returns Reject with feedback.
        let pending = provider.begin_approval(req("write_file")).await.unwrap();
        let decision_task = tokio::spawn(async move { pending.resolution().await });

        let _ = read_json(&mut reader).await; // tool_call pending
        let perm_req = read_json(&mut reader).await;
        assert_eq!(perm_req["method"], "session/request_permission");
        transport.handle_response(
            &perm_req["id"],
            &json!({ "result": { "outcome": { "optionId": "reject_once" } } }),
        );
        let res = decision_task.await.unwrap();
        assert_eq!(res.decision, ApprovalDecision::Reject);
        assert!(res.feedback.is_some());

        // 3. cancelled cancels the active token and rejects.
        let pending = provider.begin_approval(req("delete_file")).await.unwrap();
        let decision_task = tokio::spawn(async move { pending.resolution().await });

        let _ = read_json(&mut reader).await; // tool_call pending
        let perm_req = read_json(&mut reader).await;
        assert_eq!(perm_req["method"], "session/request_permission");
        transport.handle_response(
            &perm_req["id"],
            &json!({ "result": { "outcome": { "outcome": "cancelled" } } }),
        );
        let res = decision_task.await.unwrap();
        assert_eq!(res.decision, ApprovalDecision::Reject);
        assert!(cancel_token.is_cancelled());

        let _ = client_write.shutdown().await;
    }

    #[tokio::test]
    async fn outbound_messages_redact_registered_secrets() {
        let canary = "rove-acp-secret-canary-9a8b7c6d5e4f";
        assert!(rove_foundation::secrets::registry().register_value(canary));

        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let transport = RpcTransport::new(server_io);
        transport
            .send_notification(
                "session/update",
                json!({
                    "sessionId": "sess-secret",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": format!("token={canary}") }
                    }
                }),
            )
            .await
            .unwrap();

        let mut reader = BufReader::new(client_io);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(
            !line.contains(canary),
            "secret leaked in outbound JSON-RPC line: {line}"
        );
    }

    #[test]
    fn tool_kind_maps_builtin_rove_tools() {
        for (name, expected) in [
            ("read_file", "read"),
            ("read_document", "read"),
            ("view_image", "read"),
            ("list_directory", "read"),
            ("glob_paths", "read"),
            ("code_outline", "read"),
            ("git_status", "read"),
            ("search_code", "search"),
            ("web_search", "search"),
            ("search_memory", "search"),
            ("write_file", "edit"),
            ("edit_file", "edit"),
            ("apply_patch", "edit"),
            ("git_commit", "edit"),
            ("delete_path", "delete"),
            ("move_path", "move"),
            ("run_shell", "execute"),
            ("workspace_diagnostics", "execute"),
            ("enter_plan_mode", "think"),
            ("submit_plan", "think"),
            ("web_fetch", "fetch"),
            ("delegate_external_acp", "other"),
        ] {
            assert_eq!(super::tool_kind(name), expected, "tool {name}");
        }
    }
}
