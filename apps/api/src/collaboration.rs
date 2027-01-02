//! Durable multi-agent collaboration routes and runtime host.
//!
//! Each subtask runs in an independent hidden product session. The ordinary
//! product turn machinery owns its Engine, approvals, trace, report, usage and
//! recovery; this module only creates those sessions and records attribution.

use std::collections::HashSet;
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde_json::{Value, json};

use rove_foundation::events::StreamEvent;
use rove_foundation::execution::{FinalOutcomeStatus, FinalizationPhase};
use rove_foundation::types::{JobId, RunStatus, TerminationReason};
use rove_product_store::{
    AgentRole, AgentRoleInput, AgentRolesResponse, AppendSubtaskRequest, AttemptCompletion,
    CollaborationStore, CollaborationUsage, CreateProductMessageRequest,
    CreateProductSessionRequest, NewAttempt, NewSubtask, NewTaskGroup, ProductSessionId,
    RetrySubtaskRequest, Subtask, SubtaskDetail, SubtaskMutationResponse, SubtaskStatus, TaskGroup,
    TaskGroupsResponse, UpdateProductSessionModelConfigRequest,
};
use rove_tools::collaboration::{
    CollaborationHost, CollaborationParent, CreateCollaborationGroup, CreateCollaborationTask,
    WaitCollaborationGroup,
};

use super::{ApiError, ApiState};

static WAITING_GROUPS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub(crate) fn store(state: &ApiState) -> Result<Arc<CollaborationStore>, ApiError> {
    state.inner.collaboration.clone().ok_or_else(|| {
        ApiError::service_unavailable_with_code(
            "collaboration_unavailable",
            "product store is unavailable",
        )
    })
}

fn parse_session(value: &str) -> Result<ProductSessionId, ApiError> {
    ProductSessionId::from_str(value).map_err(|_| ApiError::bad_request("invalid session id"))
}

fn parse_job(value: &str) -> Result<JobId, ApiError> {
    JobId::from_str(value).map_err(|_| ApiError::bad_request("invalid job id"))
}

fn require_key(value: Option<String>) -> Result<String, ApiError> {
    const MAX_KEY_BYTES: usize =
        rove_engine::conversation::MAX_IDEMPOTENCY_KEY_BYTES - "retry-message:".len();
    value
        .map(|key| key.trim().to_string())
        .filter(|key| {
            !key.is_empty() && key.len() <= MAX_KEY_BYTES && !key.chars().any(char::is_control)
        })
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "idempotency_key is required (1..={MAX_KEY_BYTES} bytes)"
            ))
        })
}

async fn lock_task_action(state: &ApiState, task_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut actions = state.inner.collaboration_actions.lock().await;
        actions.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = actions.get(task_id).and_then(std::sync::Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            actions.insert(task_id.to_string(), Arc::downgrade(&lock));
            lock
        }
    };
    lock.lock_owned().await
}

async fn owned_mutation<T: Send + 'static>(
    state: &ApiState,
    mutation: impl std::future::Future<Output = Result<T, ApiError>> + Send + 'static,
) -> Result<T, ApiError> {
    if state.inner.shutdown_token.is_cancelled() || state.inner.job_starts.is_closed() {
        return Err(ApiError::service_unavailable_with_code(
            "collaboration_unavailable",
            "API is shutting down",
        ));
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    drop(state.inner.job_starts.spawn(async move {
        let _ = sender.send(mutation.await);
    }));
    receiver
        .await
        .map_err(|_| ApiError::internal("collaboration mutation did not finish"))?
}

// ─── Role routes ────────────────────────────────────────────────────────────

#[utoipa::path(
    get,
    path = "/product/agent-roles",
    tag = "product",
    security(("BearerAuth" = [])),
    responses((status = 200, description = "Reusable agent roles", body = AgentRolesResponse))
)]
pub(crate) async fn list_agent_roles(
    State(state): State<ApiState>,
) -> Result<Json<AgentRolesResponse>, ApiError> {
    let roles = store(&state)?.list_roles().await?;
    Ok(Json(AgentRolesResponse { roles }))
}

#[utoipa::path(
    post,
    path = "/product/agent-roles",
    tag = "product",
    security(("BearerAuth" = [])),
    request_body = AgentRoleInput,
    responses((status = 201, description = "Created role", body = AgentRole))
)]
pub(crate) async fn create_agent_role(
    State(state): State<ApiState>,
    body: Result<Json<AgentRoleInput>, JsonRejection>,
) -> Result<(StatusCode, Json<AgentRole>), ApiError> {
    let input = super::routes::product_json(body)?;
    let role = store(&state)?.create_role(input).await?;
    state.notify_product_events();
    Ok((StatusCode::CREATED, Json(role)))
}

#[utoipa::path(
    put,
    path = "/product/agent-roles/{role_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("role_id" = String, Path)),
    request_body = AgentRoleInput,
    responses((status = 200, description = "Updated role; new tasks use the new revision", body = AgentRole))
)]
pub(crate) async fn update_agent_role(
    State(state): State<ApiState>,
    Path(role_id): Path<String>,
    body: Result<Json<AgentRoleInput>, JsonRejection>,
) -> Result<Json<AgentRole>, ApiError> {
    let input = super::routes::product_json(body)?;
    let role = store(&state)?.update_role(role_id, input).await?;
    state.notify_product_events();
    Ok(Json(role))
}

// ─── Group/task query and control routes ───────────────────────────────────

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/task-groups",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("session_id" = String, Path)),
    responses((status = 200, description = "Collaboration groups owned by a session", body = TaskGroupsResponse))
)]
pub(crate) async fn list_session_task_groups(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Result<Json<TaskGroupsResponse>, ApiError> {
    let groups = store(&state)?
        .list_groups(parse_session(&session_id)?.to_string())
        .await?;
    Ok(Json(TaskGroupsResponse { groups }))
}

#[utoipa::path(
    get,
    path = "/product/task-groups/{group_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("group_id" = String, Path)),
    responses((status = 200, description = "Task group with live statuses", body = TaskGroup))
)]
pub(crate) async fn get_task_group(
    State(state): State<ApiState>,
    Path(group_id): Path<String>,
) -> Result<Json<TaskGroup>, ApiError> {
    let group = store(&state)?
        .get_group(group_id)
        .await?
        .ok_or_else(|| ApiError::not_found("task group not found"))?;
    Ok(Json(group))
}

#[utoipa::path(
    post,
    path = "/product/task-groups/{group_id}/stop",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("group_id" = String, Path)),
    responses((status = 200, description = "Stop requested for every active subtask", body = TaskGroup))
)]
pub(crate) async fn stop_task_group(
    State(state): State<ApiState>,
    Path(group_id): Path<String>,
) -> Result<Json<TaskGroup>, ApiError> {
    let owner = state.clone();
    owned_mutation(&owner, stop_task_group_owned(state, group_id)).await
}

async fn stop_task_group_owned(
    state: ApiState,
    group_id: String,
) -> Result<Json<TaskGroup>, ApiError> {
    let collaboration = store(&state)?;
    let group = collaboration
        .get_group(group_id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("task group not found"))?;
    for task in &group.tasks {
        if task.status.is_active() {
            stop_task_internal(&state, task).await?;
        }
    }
    // The parent coordinator must not remain blocked in wait_subtasks after
    // its children have been told to stop. Independent child runs are not
    // cancelled by the parent token, so both sides are explicit.
    if let Some(parent_job) = group.parent_job_id.as_deref()
        && let Ok(job_id) = parse_job(parent_job)
    {
        request_job_cancel(&state, &job_id).await;
    }
    state.notify_product_events();
    let group = collaboration
        .get_group(group_id)
        .await?
        .ok_or_else(|| ApiError::not_found("task group not found"))?;
    Ok(Json(group))
}

#[utoipa::path(
    get,
    path = "/product/subtasks/{task_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path)),
    responses((status = 200, description = "Subtask, immutable role snapshot and all attempts", body = SubtaskDetail))
)]
pub(crate) async fn get_subtask(
    State(state): State<ApiState>,
    Path(task_id): Path<String>,
) -> Result<Json<SubtaskDetail>, ApiError> {
    let detail = store(&state)?
        .task_detail(task_id)
        .await?
        .ok_or_else(|| ApiError::not_found("subtask not found"))?;
    Ok(Json(detail))
}

#[utoipa::path(
    post,
    path = "/product/subtasks/{task_id}/stop",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path)),
    responses((status = 200, description = "Stop requested; repeated calls are idempotent", body = Subtask))
)]
pub(crate) async fn stop_subtask(
    State(state): State<ApiState>,
    Path(task_id): Path<String>,
) -> Result<Json<Subtask>, ApiError> {
    let owner = state.clone();
    owned_mutation(&owner, stop_subtask_owned(state, task_id)).await
}

async fn stop_subtask_owned(state: ApiState, task_id: String) -> Result<Json<Subtask>, ApiError> {
    let collaboration = store(&state)?;
    let task = collaboration
        .get_task(task_id)
        .await?
        .ok_or_else(|| ApiError::not_found("subtask not found"))?;
    let task = stop_task_internal(&state, &task).await?;
    state.notify_product_events();
    Ok(Json(task))
}

#[utoipa::path(
    post,
    path = "/product/subtasks/{task_id}/messages",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path)),
    request_body = AppendSubtaskRequest,
    responses(
        (status = 200, description = "Idempotent replay", body = SubtaskMutationResponse),
        (status = 201, description = "Message durably accepted for the selected subtask", body = SubtaskMutationResponse)
    )
)]
pub(crate) async fn append_subtask_message(
    State(state): State<ApiState>,
    Path(task_id): Path<String>,
    body: Result<Json<AppendSubtaskRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<SubtaskMutationResponse>), ApiError> {
    let request = super::routes::product_json(body)?;
    let owner = state.clone();
    owned_mutation(
        &owner,
        append_subtask_message_owned(state, task_id, request),
    )
    .await
}

async fn append_subtask_message_owned(
    state: ApiState,
    task_id: String,
    request: AppendSubtaskRequest,
) -> Result<(StatusCode, Json<SubtaskMutationResponse>), ApiError> {
    let key = require_key(request.idempotency_key)?;
    let content = request.content.trim().to_string();
    if content.is_empty() || content.len() > 32_000 {
        return Err(ApiError::bad_request("content must be 1..=32000 bytes"));
    }
    let _action = lock_task_action(&state, &task_id).await;
    let collaboration = store(&state)?;
    let mut task = collaboration
        .get_task(task_id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("subtask not found"))?;
    let attempt_key = format!("append:{key}");
    let existing = collaboration
        .find_attempt_by_idempotency(task.id.clone(), attempt_key.clone())
        .await?;
    if let Some(attempt) = existing {
        if matches!(
            attempt.status,
            SubtaskStatus::Interrupted | SubtaskStatus::Stopped | SubtaskStatus::NeedsAttention
        ) || task.desired_stop
        {
            return Err(ApiError::conflict(
                "该追加尝试已停止或中断，请核对已有结果后显式继续",
            ));
        }
        // Replay the same product message too. Its own idempotency contract
        // detects a different body and prevents duplicate execution.
        deliver_child_message(&state, &attempt.child_session_id, &content, &key).await?;
        let detail = collaboration.task_detail(task.id.clone()).await?;
        return Ok((
            StatusCode::OK,
            Json(SubtaskMutationResponse {
                replayed: true,
                attempt,
                task: None,
                detail,
            }),
        ));
    }
    if task.status == SubtaskStatus::Stopping {
        return Err(ApiError::conflict("子任务正在停止，请等待停止完成后再追加"));
    }
    if matches!(
        task.status,
        SubtaskStatus::Failed | SubtaskStatus::Interrupted | SubtaskStatus::NeedsAttention
    ) {
        return Err(ApiError::conflict(
            "失败或中断的任务请使用“修正并重试”，以便先核对已有修改并保留旧尝试",
        ));
    }

    let attempt = collaboration
        .create_attempt(NewAttempt {
            id: rove_foundation::types::SessionId::new().to_string(),
            task_id: task.id.clone(),
            kind: "append".to_string(),
            child_session_id: task.child_session_id.clone(),
            idempotency_key: Some(attempt_key),
        })
        .await?;
    if let Err(error) = deliver_child_message(&state, &task.child_session_id, &content, &key).await
    {
        collaboration.fail_delivery(attempt.id.clone()).await?;
        return Err(error);
    }
    task = collaboration
        .get_task(task.id.clone())
        .await?
        .unwrap_or(task);
    state.notify_product_events();
    Ok((
        StatusCode::CREATED,
        Json(SubtaskMutationResponse {
            replayed: false,
            attempt,
            task: Some(task),
            detail: None,
        }),
    ))
}

#[utoipa::path(
    post,
    path = "/product/subtasks/{task_id}/retry",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path)),
    request_body = RetrySubtaskRequest,
    responses(
        (status = 200, description = "Idempotent replay", body = SubtaskMutationResponse),
        (status = 201, description = "A new conservative attempt was created; old attempts remain", body = SubtaskMutationResponse)
    )
)]
pub(crate) async fn retry_subtask(
    State(state): State<ApiState>,
    Path(task_id): Path<String>,
    body: Result<Json<RetrySubtaskRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<SubtaskMutationResponse>), ApiError> {
    let request = super::routes::product_json(body)?;
    let owner = state.clone();
    owned_mutation(&owner, retry_subtask_owned(state, task_id, request)).await
}

async fn retry_subtask_owned(
    state: ApiState,
    task_id: String,
    request: RetrySubtaskRequest,
) -> Result<(StatusCode, Json<SubtaskMutationResponse>), ApiError> {
    let key = require_key(request.idempotency_key)?;
    if request
        .instructions
        .as_ref()
        .is_some_and(|value| value.len() > 24_000)
    {
        return Err(ApiError::bad_request(
            "instructions must be at most 24000 bytes; space is reserved for task and recovery context",
        ));
    }
    let _action = lock_task_action(&state, &task_id).await;
    let attempt_key = format!("retry:{key}");
    let collaboration = store(&state)?;
    let task = collaboration
        .get_task(task_id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("subtask not found"))?;
    if let Some(existing) = collaboration
        .find_attempt_by_idempotency(task.id.clone(), attempt_key.clone())
        .await?
    {
        if existing.kind == "retry" {
            if matches!(
                existing.status,
                SubtaskStatus::Interrupted | SubtaskStatus::Stopped | SubtaskStatus::NeedsAttention
            ) || task.desired_stop
            {
                return Err(ApiError::conflict(
                    "该重试尝试已停止或中断，请使用新的请求显式重试",
                ));
            }
            let attempts = collaboration.list_attempts(task.id.clone()).await?;
            let prior = attempts
                .iter()
                .find(|attempt| attempt.attempt_no + 1 == existing.attempt_no);
            let instructions = retry_instructions(request.instructions);
            let prompt = retry_prompt(&task, prior, &instructions, existing.attempt_no);
            deliver_child_message(
                &state,
                &existing.child_session_id,
                &prompt,
                &format!("retry-message:{key}"),
            )
            .await?;
        }
        let detail = collaboration.task_detail(task.id.clone()).await?;
        return Ok((
            StatusCode::OK,
            Json(SubtaskMutationResponse {
                replayed: true,
                attempt: existing,
                task: None,
                detail,
            }),
        ));
    }
    if !matches!(
        task.status,
        SubtaskStatus::Failed
            | SubtaskStatus::Stopped
            | SubtaskStatus::Interrupted
            | SubtaskStatus::NeedsAttention
    ) {
        return Err(ApiError::conflict(
            "只能重试失败、停止或中断的子任务；已完成任务请追加要求",
        ));
    }

    let parent = parent_context(&state, &task).await?;
    let child_session = create_child_session(
        &state,
        &parent.workspace.id.to_string(),
        &task.role,
        &format!("{} · 重试", task.title),
    )
    .await?;
    let attempt = collaboration
        .create_attempt(NewAttempt {
            id: rove_foundation::types::SessionId::new().to_string(),
            task_id: task.id.clone(),
            kind: "retry".to_string(),
            child_session_id: child_session.to_string(),
            idempotency_key: Some(attempt_key),
        })
        .await?;
    let attempts = collaboration.list_attempts(task.id.clone()).await?;
    let prior = attempts
        .iter()
        .find(|item| item.attempt_no + 1 == attempt.attempt_no);
    let instructions = retry_instructions(request.instructions);
    let prompt = retry_prompt(&task, prior, &instructions, attempt.attempt_no);
    let message_key = format!("retry-message:{key}");
    if let Err(error) =
        deliver_child_message(&state, &child_session.to_string(), &prompt, &message_key).await
    {
        collaboration.fail_delivery(attempt.id.clone()).await?;
        return Err(error);
    }
    state.notify_product_events();
    let detail = collaboration.task_detail(task.id.clone()).await?;
    Ok((
        StatusCode::CREATED,
        Json(SubtaskMutationResponse {
            replayed: false,
            attempt,
            task: None,
            detail,
        }),
    ))
}

fn retry_instructions(instructions: Option<String>) -> String {
    instructions
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "修正上一次失败的原因并完成原任务".to_string())
}

fn retry_prompt(
    task: &Subtask,
    previous: Option<&rove_product_store::SubtaskAttempt>,
    instructions: &str,
    next_attempt: u32,
) -> String {
    let previous_status = previous
        .map(|attempt| attempt.status)
        .unwrap_or(task.status);
    let previous_result = previous
        .and_then(|attempt| {
            attempt
                .result_text
                .as_ref()
                .or(attempt.error_message.as_ref())
        })
        .cloned()
        .unwrap_or_else(|| "上一次尝试没有留下最终文本".to_string());
    format!(
        "这是子任务的第 {next_attempt} 次独立尝试（重试）。\n原任务：{prompt}\n\n上一次尝试的状态：{previous_status:?}\n上一次结果/错误：\n{previous_result}\n\n用户补充要求：\n{instructions}\n\n安全继续要求：先检查工作区实际文件和已有修改；已经正确完成的修改不要重复执行；无法确认是否成功的写入或外部操作必须先核对，不得盲目重放。保留旧尝试记录，完成后说明本次实际修改和验证结果。",
        prompt = bounded_excerpt(&task.prompt, 6_000),
        previous_result = bounded_excerpt(&previous_result, 1_000),
    )
}

fn bounded_excerpt(text: &str, max_bytes: usize) -> String {
    const NOTICE: &str =
        "\n[节选已截断；请核对旧尝试的完整要求和已有文件，无法确认的要求需先询问用户。]";
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes.saturating_sub(NOTICE.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{NOTICE}", &text[..end])
}

// ─── Host used by main-agent tools ─────────────────────────────────────────

pub(crate) struct ApiCollaborationHost {
    state: ApiState,
}

impl ApiCollaborationHost {
    pub(crate) fn new(state: ApiState) -> Self {
        Self { state }
    }
}

#[async_trait::async_trait]
impl CollaborationHost for ApiCollaborationHost {
    async fn create_group(&self, request: CreateCollaborationGroup) -> Result<Value, String> {
        create_group_internal(&self.state, request)
            .await
            .and_then(|group| serde_json::to_value(group).map_err(ApiError::internal))
            .map_err(|error| error.message)
    }

    async fn wait_group(&self, request: WaitCollaborationGroup) -> Result<Value, String> {
        wait_group_internal(&self.state, request)
            .await
            .map_err(|error| error.message)
    }

    async fn get_task(
        &self,
        parent: &CollaborationParent,
        task_id: String,
    ) -> Result<Value, String> {
        let detail = store(&self.state)
            .map_err(|error| error.message)?
            .task_detail(task_id)
            .await
            .map_err(|error| error.message)?
            .filter(|detail| detail.parent_session_id == parent.product_session_id)
            .ok_or_else(|| "subtask not found".to_string())?;
        serde_json::to_value(detail).map_err(|error| error.to_string())
    }
}

async fn create_group_internal(
    state: &ApiState,
    request: CreateCollaborationGroup,
) -> Result<TaskGroup, ApiError> {
    let owner = state.clone();
    owned_mutation(
        state,
        async move { create_group_owned(&owner, request).await },
    )
    .await
}

async fn create_group_owned(
    state: &ApiState,
    request: CreateCollaborationGroup,
) -> Result<TaskGroup, ApiError> {
    let collaboration = store(state)?;
    let parent_session_id = parse_session(&request.parent.product_session_id)?;
    let idempotency_key = format!("main-call:{}", request.parent_call_id);
    let _group_action =
        lock_task_action(state, &format!("{}:{idempotency_key}", parent_session_id)).await;
    if let Some(existing) = collaboration
        .get_group_by_idempotency(parent_session_id.to_string(), idempotency_key.clone())
        .await?
    {
        return Ok(existing);
    }
    let parent_store = state.product_store()?;
    let parent_context = parent_store.get_session_context(&parent_session_id).await?;
    let parent_model = parent_store
        .get_session_model_config(&parent_session_id)
        .await?;
    if request.tasks.is_empty() || request.tasks.len() > 8 {
        return Err(ApiError::bad_request("1..=8 tasks are required"));
    }

    let mut resolved_tasks = Vec::with_capacity(request.tasks.len());
    for spec in request.tasks {
        let role = resolve_role(state, &spec, &parent_model).await?;
        resolved_tasks.push((spec, role));
    }
    let group_id = rove_foundation::types::SessionId::new().to_string();
    let mut new_tasks = Vec::new();
    let mut launches = Vec::new();
    for (spec, role) in resolved_tasks {
        let child_session = create_child_session(
            state,
            &parent_context.workspace.id.to_string(),
            &role,
            &spec.title,
        )
        .await?;
        let task_id = rove_foundation::types::SessionId::new().to_string();
        let attempt_id = rove_foundation::types::SessionId::new().to_string();
        let prompt = format!(
            "协作组任务：{group_title}\n你的子任务：{title}\n\n{prompt}\n\n请独立完成并验证。你的结果会交给主 Agent 汇总；列出实际修改的文件、验证方式和未完成事项。",
            group_title = request.title,
            title = spec.title,
            prompt = spec.prompt,
        );
        new_tasks.push(NewSubtask {
            id: task_id.clone(),
            group_id: group_id.clone(),
            child_session_id: child_session.to_string(),
            role,
            title: spec.title,
            prompt: prompt.clone(),
            attempt_id: attempt_id.clone(),
            attempt_kind: "initial".to_string(),
            idempotency_key: Some(format!("initial:{task_id}")),
        });
        launches.push((task_id, child_session, prompt));
    }

    collaboration
        .insert_group(
            NewTaskGroup {
                id: group_id.clone(),
                parent_session_id: parent_session_id.to_string(),
                parent_job_id: Some(request.parent.job_id),
                parent_run_id: Some(request.parent.run_id),
                parent_call_id: request.parent_call_id.to_string(),
                title: request.title,
                idempotency_key,
            },
            new_tasks,
        )
        .await?;

    for (task_id, child_session, prompt) in launches {
        let key = format!("initial-message:{task_id}");
        if let Err(error) =
            deliver_child_message(state, &child_session.to_string(), &prompt, &key).await
        {
            tracing::warn!(task_id, error = %error.message, "failed to launch collaboration subtask");
            let _ = collaboration
                .fail_launch(&task_id, "child_launch_failed", &error.message)
                .await;
        }
    }
    state.notify_product_events();
    collaboration
        .get_group(group_id)
        .await?
        .ok_or_else(|| ApiError::internal("inserted collaboration group missing"))
}

async fn resolve_role(
    state: &ApiState,
    spec: &CreateCollaborationTask,
    parent_model: &rove_product_store::ProductSessionModelConfig,
) -> Result<AgentRole, ApiError> {
    let collaboration = store(state)?;
    let roles = collaboration.list_roles().await?;
    let mut role = configured_role(&roles, &spec.role)?.clone();
    // Pin the actual provider/model into the immutable task snapshot. Later
    // edits to the role or parent defaults cannot rewrite this fact.
    if role.profile_id.is_none() {
        role.profile_id = parent_model.profile_id.as_ref().map(|id| id.to_string());
    }
    if role.model.is_none() {
        role.model = Some(parent_model.model.clone());
    }
    Ok(role)
}

fn configured_role<'a>(roles: &'a [AgentRole], reference: &str) -> Result<&'a AgentRole, ApiError> {
    let reference = reference.trim();
    if let Some(role) = roles.iter().find(|role| role.id == reference) {
        return Ok(role);
    }
    let mut matches = roles.iter().filter(|role| role.name == reference);
    let role = matches.next().ok_or_else(|| {
        ApiError::bad_request_with_code(
            "collaboration_role_not_found",
            "找不到协作角色，请使用已配置角色的 ID 或完整名称",
        )
    })?;
    if matches.next().is_some() {
        return Err(ApiError::bad_request_with_code(
            "collaboration_role_ambiguous",
            "多个协作角色使用相同名称，请使用角色 ID",
        ));
    }
    Ok(role)
}

async fn create_child_session(
    state: &ApiState,
    workspace_id: &str,
    role: &AgentRole,
    title: &str,
) -> Result<ProductSessionId, ApiError> {
    let store = state.product_store()?;
    let workspace_id = rove_product_store::ProductWorkspaceId::from_str(workspace_id)
        .map_err(|_| ApiError::bad_request("invalid workspace id"))?;
    let session = store
        .create_session(CreateProductSessionRequest {
            workspace_id,
            title: Some(
                format!("{} · {}", role.name, title)
                    .chars()
                    .take(160)
                    .collect(),
            ),
        })
        .await?;
    let parent = store.get_session_model_config(&session.id).await?;
    let profile_id = match role.profile_id.as_deref() {
        Some(value) => Some(
            rove_product_store::ProductProviderProfileId::from_str(value)
                .map_err(|_| ApiError::bad_request("role has invalid provider profile id"))?,
        ),
        None => parent.profile_id,
    };
    let model = role.model.clone().unwrap_or(parent.model);
    store
        .update_session_model_config(
            &session.id,
            UpdateProductSessionModelConfigRequest {
                max_model_turns: None,
                profile_id,
                model,
                reasoning: parent.reasoning,
                max_steps: role.max_steps.clamp(1, 256),
                expected_revision: None,
            },
        )
        .await?;
    state
        .inner
        .collaboration
        .as_ref()
        .ok_or_else(|| {
            ApiError::service_unavailable_with_code(
                "collaboration_unavailable",
                "collaboration is unavailable",
            )
        })?
        .mark_child_session(session.id.to_string())
        .await?;
    Ok(session.id)
}

async fn deliver_child_message(
    state: &ApiState,
    child_session_id: &str,
    content: &str,
    idempotency_key: &str,
) -> Result<(), ApiError> {
    let session_id = parse_session(child_session_id)?;
    let request = CreateProductMessageRequest {
        content: content.to_string(),
        idempotency_key: Some(idempotency_key.to_string()),
        attachments: Vec::new(),
        workbench: None,
    };
    let (_, Json(message)) = super::product::routes::create_product_session_message(
        State(state.clone()),
        Path(session_id),
        Ok(Json(request)),
    )
    .await?;
    if message.status == rove_product_store::ProductMessageStatus::NeedsAttention {
        return Err(ApiError::conflict(
            "子任务消息需要显式恢复，请核对已有结果后重试",
        ));
    }
    Ok(())
}

async fn wait_group_internal(
    state: &ApiState,
    request: WaitCollaborationGroup,
) -> Result<Value, ApiError> {
    let collaboration = store(state)?;
    let selected: HashSet<String> = request.task_ids.iter().cloned().collect();
    let mut group = collaboration
        .get_group(request.group_id.clone())
        .await?
        .filter(|group| group.parent_session_id == request.parent.product_session_id)
        .ok_or_else(|| ApiError::not_found("task group not found"))?;
    if !selected
        .iter()
        .all(|id| group.tasks.iter().any(|task| &task.id == id))
    {
        return Err(ApiError::bad_request(
            "subtask does not belong to this group",
        ));
    }
    WAITING_GROUPS
        .lock()
        .expect("the waiting collaboration groups lock is poisoned")
        .insert(request.group_id.clone());
    let _guard = WaitGuard(request.group_id.clone());
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(request.timeout_seconds.clamp(1, 300));
    loop {
        for task in &mut group.tasks {
            reconcile_live_task(state, task).await?;
        }
        let waiting: Vec<&Subtask> = group
            .tasks
            .iter()
            .filter(|task| selected.is_empty() || selected.contains(&task.id))
            .collect();
        if waiting.iter().all(|task| task.status.is_terminal())
            || tokio::time::Instant::now() >= deadline
        {
            let timed_out = waiting.iter().any(|task| !task.status.is_terminal());
            let value = serde_json::to_value(group).map_err(ApiError::internal)?;
            return Ok(json!({
                "group": value,
                "timed_out": timed_out,
                "instruction": if timed_out { "仍有任务未结束；稍后再次调用 wait_subtasks，不要重复创建任务。" } else { "所有选定任务已到终态；按结果汇总，明确完成、失败、停止和缺失部分。" }
            }));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        group = collaboration
            .get_group(request.group_id.clone())
            .await?
            .ok_or_else(|| ApiError::not_found("task group not found"))?;
    }
}

struct WaitGuard(String);

impl Drop for WaitGuard {
    fn drop(&mut self) {
        let group = self.0.clone();
        WAITING_GROUPS
            .lock()
            .expect("the waiting collaboration groups lock is poisoned")
            .remove(&group);
    }
}

async fn reconcile_live_task(state: &ApiState, task: &mut Subtask) -> Result<(), ApiError> {
    if !task.status.is_active() {
        return Ok(());
    }
    let Some(attempt) = store(state)?
        .list_attempts(task.id.clone())
        .await?
        .into_iter()
        .filter(|attempt| attempt.status.is_active() && attempt.job_id.is_some())
        .max_by_key(|attempt| attempt.attempt_no)
    else {
        return Ok(());
    };
    let Some(job_id) = attempt.job_id.as_deref() else {
        return Ok(());
    };
    let Ok(job_id) = parse_job(job_id) else {
        return Ok(());
    };
    let record = state.inner.jobs.read().await.get(&job_id).cloned();
    if let Some(record) = record {
        let status = record.status.lock().await.clone();
        if matches!(status, RunStatus::Running | RunStatus::Init) {
            let pending = record.pending_approvals.lock().await.len()
                + record.pending_plan_approvals.lock().await.len()
                + record.pending_inputs.lock().await.len();
            let next = if pending > 0 {
                SubtaskStatus::WaitingApproval
            } else {
                SubtaskStatus::Running
            };
            if next != task.status {
                let _ = store(state)?
                    .set_waiting_approval(job_id.to_string(), pending > 0)
                    .await;
                task.status = next;
            }
        }
    }
    Ok(())
}

async fn stop_task_internal(state: &ApiState, task: &Subtask) -> Result<Subtask, ApiError> {
    let _action = lock_task_action(state, &task.id).await;
    let collaboration = store(state)?;
    let task = collaboration
        .request_stop(task.id.clone())
        .await?
        .unwrap_or(task.clone());
    let attempts = collaboration.list_attempts(task.id.clone()).await?;
    for child in attempts
        .iter()
        .map(|attempt| attempt.child_session_id.as_str())
        .collect::<HashSet<_>>()
    {
        state
            .product_store()?
            .abandon_pending_controls(&parse_session(child)?, "collaboration stopped by user")
            .await?;
    }
    for attempt in &attempts {
        if attempt.status.is_active()
            && let Some(job_id) = attempt.job_id.as_deref()
            && let Ok(job_id) = parse_job(job_id)
        {
            request_job_cancel(state, &job_id).await;
        }
    }
    Ok(task)
}

pub(crate) async fn request_job_cancel(state: &ApiState, job_id: &JobId) {
    let record = state.inner.jobs.read().await.get(job_id).cloned();
    if let Some(record) = record {
        let status = record.status.lock().await.clone();
        if !super::is_terminal(&status) {
            record.cancel_token.cancel();
            let state_store = super::state_store_for_record(&record);
            super::reject_pending_approvals(&record, &state_store.index).await;
            super::reject_pending_plan_approvals(&record).await;
            super::reject_pending_inputs(&record, &state_store.index).await;
        }
    }
}

async fn parent_context(
    state: &ApiState,
    task: &Subtask,
) -> Result<rove_product_store::ProductSessionContext, ApiError> {
    let detail = store(state)?
        .task_detail(task.id.clone())
        .await?
        .ok_or_else(|| ApiError::not_found("subtask not found"))?;
    let parent_id = parse_session(&detail.parent_session_id)?;
    Ok(state
        .product_store()?
        .get_session_context(&parent_id)
        .await?)
}

// ─── Supervisor hooks ──────────────────────────────────────────────────────

pub(crate) async fn on_job_started(state: &ApiState, record: &super::JobRecord) {
    let Some(product_session_id) = record.product_session_id.as_ref() else {
        return;
    };
    let Ok(collaboration) = store(state) else {
        return;
    };
    let Ok(Some(task)) = collaboration
        .get_task_by_child_session(product_session_id.to_string())
        .await
    else {
        return;
    };
    if collaboration
        .get_task(task.id.clone())
        .await
        .ok()
        .flatten()
        .is_none_or(|task| task.desired_stop)
    {
        record.cancel_token.cancel();
        return;
    }
    match collaboration
        .bind_attempt_to_run(
            product_session_id.to_string(),
            record.job_id.to_string(),
            record.run_id.to_string(),
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => record.cancel_token.cancel(),
        Err(error) => {
            record.cancel_token.cancel();
            tracing::warn!(error = %error, "failed to bind collaboration attempt to run");
        }
    }
}

pub(crate) async fn on_job_finished(
    state: &ApiState,
    record: &super::JobRecord,
    terminal: &StreamEvent,
    runtime_durable: bool,
) {
    let Some(product_session_id) = record.product_session_id.as_ref() else {
        return;
    };
    let Ok(collaboration) = store(state) else {
        return;
    };
    let Ok(Some(task)) = collaboration
        .get_task_by_child_session(product_session_id.to_string())
        .await
    else {
        return;
    };
    let Ok(attempts) = collaboration.list_attempts(task.id.clone()).await else {
        return;
    };
    let Some(attempt) = attempts
        .iter()
        .find(|attempt| attempt.run_id.as_deref() == Some(record.run_id.to_string().as_str()))
    else {
        return;
    };
    let state_store = super::state_store_for_record(record);
    let outcome = state_store
        .load_task_state(record.run_id)
        .await
        .ok()
        .and_then(|state| {
            state.execution_lifecycle.finalization.and_then(|record| {
                (record.phase == FinalizationPhase::Completed)
                    .then_some(record.outcome)
                    .flatten()
            })
        });
    let (status, error_code, error_message) = completion_status(terminal, outcome, runtime_durable);
    let result_text = match terminal {
        StreamEvent::RunCompleted { output, .. } => output.clone(),
        _ => None,
    };
    let mut usage = CollaborationUsage::default();
    let mut files = Vec::new();
    if let Ok(report) = super::state_store_for_record(record)
        .load_report(record.run_id)
        .await
    {
        usage.prompt_tokens = u64::from(report.total_usage.prompt_tokens);
        usage.completion_tokens = u64::from(report.total_usage.completion_tokens);
        usage.total_tokens = u64::from(report.total_usage.total_tokens);
        usage.tool_calls = u64::from(report.tool_calls);
        usage.tool_failures = u64::from(report.tool_failures);
        for mutation in report.tool_mutations {
            files.push(mutation.path);
        }
        files.sort();
        files.dedup();
    }
    if let Err(error) = collaboration
        .finish_attempt(AttemptCompletion {
            run_id: record.run_id.to_string(),
            status,
            result_text,
            error_code: error_code.map(str::to_string),
            error_message: error_message.map(str::to_string),
            usage,
            files: files.clone(),
        })
        .await
    {
        tracing::warn!(error = %error, "failed to finish collaboration attempt");
        return;
    }
    state.notify_product_events();

    // User-initiated append/retry work is reported back to the coordinator
    // only when no live wait_subtasks call is already collecting it.
    if matches!(attempt.kind.as_str(), "append" | "retry")
        && !WAITING_GROUPS
            .lock()
            .expect("the waiting collaboration groups lock is poisoned")
            .contains(&task.group_id)
        && let Ok(detail) = collaboration.task_detail(task.id.clone()).await
        && let Some(detail) = detail
    {
        let parent_id = detail.parent_session_id;
        let message = format!(
            "子任务 {}（{}）的追加/重试已有新结果。\n状态：{status:?}\n结果：{}\n错误：{}\n文件：{}\n请结合此前结论和本次修订继续汇总，明确哪些内容发生了变化。",
            task.title,
            task.role_name,
            detail.task.result_text.as_deref().unwrap_or("无"),
            detail.task.error_message.as_deref().unwrap_or("无"),
            if files.is_empty() {
                "无记录".to_string()
            } else {
                files.join(", ")
            },
        );
        let key = format!("collaboration-result:{}:{}", attempt.id, record.run_id);
        if let Err(error) = deliver_child_message(state, &parent_id, &message, &key).await {
            tracing::warn!(error = %error.message, "failed to notify parent about subtask result");
        }
    }
}

fn completion_status(
    terminal: &StreamEvent,
    outcome: Option<FinalOutcomeStatus>,
    runtime_durable: bool,
) -> (SubtaskStatus, Option<&'static str>, Option<&'static str>) {
    if !runtime_durable {
        return (
            SubtaskStatus::NeedsAttention,
            Some("runtime_artifacts_incomplete"),
            Some("运行记录未完整保存，请核对已有操作后再继续"),
        );
    }
    let StreamEvent::RunCompleted { reason, .. } = terminal else {
        return (
            SubtaskStatus::Failed,
            Some("runtime_error"),
            Some("运行时异常结束，请查看子任务详情"),
        );
    };
    if *reason == TerminationReason::Cancelled {
        return (
            SubtaskStatus::Stopped,
            Some("stopped"),
            Some("用户停止了该子任务"),
        );
    }
    if *reason != TerminationReason::Final {
        return (
            SubtaskStatus::Failed,
            Some("run_not_completed"),
            Some("子任务未正常完成，请查看执行记录"),
        );
    }
    match outcome {
        Some(FinalOutcomeStatus::Success) => (SubtaskStatus::Completed, None, None),
        Some(FinalOutcomeStatus::Partial) => (
            SubtaskStatus::NeedsAttention,
            Some("partial"),
            Some("子任务仅部分完成，请查看结果后继续"),
        ),
        Some(FinalOutcomeStatus::Blocked) => (
            SubtaskStatus::Failed,
            Some("blocked"),
            Some("子任务受阻，请查看执行记录"),
        ),
        Some(FinalOutcomeStatus::Rejected) => (
            SubtaskStatus::Failed,
            Some("rejected"),
            Some("子任务请求被拒绝，请查看执行记录"),
        ),
        Some(FinalOutcomeStatus::Cancelled) => (
            SubtaskStatus::Stopped,
            Some("stopped"),
            Some("子任务已停止"),
        ),
        Some(FinalOutcomeStatus::Interrupted) => (
            SubtaskStatus::Interrupted,
            Some("interrupted"),
            Some("子任务已中断，请核对已有操作后重试"),
        ),
        Some(FinalOutcomeStatus::Exhausted) => (
            SubtaskStatus::Failed,
            Some("exhausted"),
            Some("子任务已达到执行限制"),
        ),
        Some(FinalOutcomeStatus::Indeterminate) => (
            SubtaskStatus::NeedsAttention,
            Some("indeterminate"),
            Some("部分操作结果未知，请核对后继续"),
        ),
        Some(FinalOutcomeStatus::Failed) => (
            SubtaskStatus::Failed,
            Some("failed"),
            Some("子任务执行失败，请查看执行记录"),
        ),
        None => (
            SubtaskStatus::NeedsAttention,
            Some("final_outcome_missing"),
            Some("缺少完整的最终结果记录，请核对后继续"),
        ),
    }
}

/// Role capability groups are intentionally coarse in the UI, while actual
/// tool names remain the enforcement point at registry construction.
pub(crate) fn role_allows_tool(role: &AgentRole, name: &str, capability: Option<&str>) -> bool {
    if matches!(
        name,
        "create_subtask_group" | "wait_subtasks" | "get_subtask"
    ) {
        return false;
    }
    let group = match name {
        "read_file"
        | "read_document"
        | "view_image"
        | "list_directory"
        | "glob_paths"
        | "search_code"
        | "code_outline"
        | "repository_map"
        | "workspace_diff"
        | "git_status"
        | "git_diff"
        | "git_log"
        | "resolve_tool_artifact" => "files.read",
        "write_file"
        | "edit_file"
        | "apply_patch"
        | "delete_path"
        | "move_path"
        | "workspace_checkpoint"
        | "workspace_rewind"
        | "git_stage"
        | "git_commit"
        | "git_branch" => "files.write",
        "run_shell"
        | "run_shell_pty"
        | "shell_output"
        | "shell_terminate"
        | "workspace_diagnostics" => "shell",
        "read_memory" | "save_memory" | "reindex_memory" => "memory",
        "web_fetch" | "web_search" => "network.http.fetch",
        "knowledge_navigation"
        | "knowledge_search"
        | "knowledge_read_page"
        | "knowledge_read_source"
        | "knowledge_apply_source" => "knowledge",
        "skill_load" | "skill_load_resource" | "skill_save_draft" => "skills",
        "canvas_create" | "canvas_update" => "canvas",
        "task" | "delegate_external_acp" => "delegation",
        "request_input" => "input",
        _ if name.starts_with("mcp_") => "mcp",
        _ => "other",
    };
    role.capabilities.iter().any(|allowed| {
        (allowed == "*" && group != "other")
            || (allowed == "*" && capability.is_some())
            || allowed == group
            || capability.is_some_and(|capability| allowed == capability)
            || (allowed == "mcp" && capability.is_some_and(|value| value.starts_with("mcp.")))
    })
}

#[cfg(test)]
mod tests {
    use rove_foundation::events::StreamEvent;
    use rove_foundation::execution::FinalOutcomeStatus;
    use rove_foundation::types::TerminationReason;
    use rove_product_store::AgentRole;
    use rove_product_store::SubtaskStatus;

    use super::{completion_status, configured_role, role_allows_tool};

    #[test]
    fn collaboration_keys_fit_the_derived_shared_message_key() {
        let limit = rove_engine::conversation::MAX_IDEMPOTENCY_KEY_BYTES - "retry-message:".len();
        assert!(super::require_key(Some("k".repeat(limit))).is_ok());
        for invalid in [
            "k".repeat(limit + 1),
            "k".repeat(200),
            "".into(),
            "a\nb".into(),
        ] {
            assert!(super::require_key(Some(invalid)).is_err());
        }
    }

    #[test]
    fn retry_context_reserves_space_for_the_entire_correction_and_shared_message_limit() {
        let task = rove_product_store::Subtask {
            id: "task".into(),
            group_id: "group".into(),
            child_session_id: "child".into(),
            role_id: None,
            role_name: "review".into(),
            role_version: 1,
            role: role(&["files.read"]),
            title: "Review".into(),
            prompt: "原始要求".repeat(8_000),
            status: SubtaskStatus::Failed,
            desired_stop: false,
            current_attempt_no: 1,
            result_text: None,
            error_code: None,
            error_message: None,
            files: Vec::new(),
            usage: Default::default(),
            created_at: String::new(),
            updated_at: String::new(),
        };
        let instructions = "完整修正要求".repeat(1_000);
        assert!(instructions.len() <= 24_000);
        let prompt = super::retry_prompt(&task, None, &instructions, 2);
        assert!(prompt.len() <= rove_engine::conversation::MAX_MESSAGE_BYTES);
        assert!(prompt.contains(&instructions));
        assert!(prompt.contains("节选已截断"));
    }

    #[tokio::test]
    async fn owned_collaboration_mutation_finishes_after_the_request_is_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = rove_foundation::root::Workspace::detect(temp.path()).unwrap();
        let mut config = rove_app_bootstrap::AppConfig::default();
        config.rebase_to_workspace(&workspace.root);
        let state = crate::ApiState::new(workspace, config).unwrap();
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let caller_state = state.clone();
        let caller = tokio::spawn(async move {
            super::owned_mutation(&caller_state, async move {
                entered_tx.send(()).unwrap();
                release_rx.await.unwrap();
                finished_tx.send(()).unwrap();
                Ok(())
            })
            .await
        });
        entered_rx.await.unwrap();
        caller.abort();
        let _ = caller.await;
        release_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), finished_rx)
            .await
            .unwrap()
            .unwrap();
        state.shutdown().await;
    }

    fn role(capabilities: &[&str]) -> AgentRole {
        AgentRole {
            id: "role".to_string(),
            name: "role".to_string(),
            description: String::new(),
            instructions: String::new(),
            profile_id: None,
            model: None,
            capabilities: capabilities.iter().map(|value| value.to_string()).collect(),
            skill_refs: Vec::new(),
            max_steps: 16,
            revision: 1,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn role_selection_requires_an_id_or_a_unique_exact_name() {
        let reader = AgentRole {
            id: "read-id".to_string(),
            name: "Research".to_string(),
            model: Some("collab-researcher".to_string()),
            ..role(&["files.read"])
        };
        let writer = AgentRole {
            id: "write-id".to_string(),
            name: "Research administrator".to_string(),
            ..role(&["files.write", "shell"])
        };
        let roles = vec![reader, writer];
        assert_eq!(configured_role(&roles, " read-id ").unwrap().id, "read-id");
        assert_eq!(configured_role(&roles, "Research").unwrap().id, "read-id");
        for unknown in [
            "",
            "general",
            "research",
            "collab-researcher",
            "collab",
            "check",
        ] {
            assert_eq!(
                configured_role(&roles, unknown).unwrap_err().code,
                "collaboration_role_not_found",
                "{unknown:?} must never select a role by inference"
            );
        }
    }

    #[test]
    fn duplicate_role_names_require_an_id_and_ids_take_precedence_over_names() {
        let roles = vec![
            AgentRole {
                id: "a".to_string(),
                name: "reviewer".to_string(),
                ..role(&["files.read"])
            },
            AgentRole {
                id: "b".to_string(),
                name: "reviewer".to_string(),
                ..role(&["shell"])
            },
            AgentRole {
                id: "c".to_string(),
                name: "a".to_string(),
                ..role(&["shell"])
            },
        ];
        assert_eq!(
            configured_role(&roles, "reviewer").unwrap_err().code,
            "collaboration_role_ambiguous"
        );
        assert_eq!(
            configured_role(&roles, "a").unwrap().capabilities,
            ["files.read"]
        );
    }

    #[test]
    fn completion_uses_the_canonical_outcome_and_never_answer_text() {
        for output in [
            "已完成",
            "No CONFLICT_DETECTED; recovered from Unable to write output",
            "The final report write failed: was a quoted example",
        ] {
            let terminal = StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some(output.to_string()),
            };
            for (outcome, expected) in [
                (FinalOutcomeStatus::Success, SubtaskStatus::Completed),
                (FinalOutcomeStatus::Partial, SubtaskStatus::NeedsAttention),
                (FinalOutcomeStatus::Blocked, SubtaskStatus::Failed),
                (FinalOutcomeStatus::Rejected, SubtaskStatus::Failed),
                (FinalOutcomeStatus::Cancelled, SubtaskStatus::Stopped),
                (FinalOutcomeStatus::Interrupted, SubtaskStatus::Interrupted),
                (FinalOutcomeStatus::Exhausted, SubtaskStatus::Failed),
                (
                    FinalOutcomeStatus::Indeterminate,
                    SubtaskStatus::NeedsAttention,
                ),
                (FinalOutcomeStatus::Failed, SubtaskStatus::Failed),
            ] {
                assert_eq!(
                    completion_status(&terminal, Some(outcome), true).0,
                    expected
                );
            }
            assert_eq!(
                completion_status(&terminal, None, true).0,
                SubtaskStatus::NeedsAttention
            );
            assert_eq!(
                completion_status(&terminal, Some(FinalOutcomeStatus::Success), false).0,
                SubtaskStatus::NeedsAttention
            );
        }
    }

    #[test]
    fn role_capabilities_filter_tools_and_never_allow_recursive_collaboration() {
        let reader = role(&["files.read"]);
        assert!(role_allows_tool(&reader, "read_file", None));
        assert!(!role_allows_tool(&reader, "write_file", None));
        assert!(!role_allows_tool(&reader, "run_shell", None));

        let writer = role(&["files.write"]);
        assert!(role_allows_tool(&writer, "apply_patch", None));
        assert!(!role_allows_tool(
            &writer,
            "web_fetch",
            Some("network.http.fetch")
        ));
        let fetcher = role(&["network.http.fetch"]);
        assert!(role_allows_tool(
            &fetcher,
            "web_fetch",
            Some("network.http.fetch")
        ));
        assert!(!role_allows_tool(&fetcher, "run_shell", None));
        assert!(!role_allows_tool(
            &reader,
            "web_fetch",
            Some("network.http.fetch")
        ));

        let mcp = role(&["mcp"]);
        assert!(role_allows_tool(&mcp, "mcp_echo", Some("mcp.echo")));
        assert!(!role_allows_tool(&mcp, "write_file", None));

        let wildcard = role(&["*"]);
        assert!(role_allows_tool(&wildcard, "write_file", None));
        assert!(!role_allows_tool(&wildcard, "create_subtask_group", None));
        assert!(!role_allows_tool(&wildcard, "wait_subtasks", None));
        assert!(!role_allows_tool(
            &wildcard,
            "admin_delete_everything",
            None
        ));

        let knowledge = role(&["knowledge", "skills"]);
        assert!(role_allows_tool(&knowledge, "knowledge_search", None));
        assert!(role_allows_tool(&knowledge, "skill_load", None));
        assert!(!role_allows_tool(&knowledge, "canvas_create", None));
        assert!(role_allows_tool(&wildcard, "canvas_update", None));
    }
}
