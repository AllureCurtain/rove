//! Scheduled tasks: durable prompts a background tick enqueues into a session.
//!
//! The route handlers only validate and orchestrate; the schedule spec, fire
//! claim, and run history all live in the ProductStore. The delivery path
//! deliberately reuses the product-message enqueue (`create_message` + the
//! successor-queue drain) rather than a second delivery channel, so a scheduled
//! message inherits the same stranded/recovery semantics as a user-sent
//! follow-up for free: the message is durable the moment the fire resolves, and
//! `claim_next_followup_turn` is what actually starts it.
//!
//! Fire idempotency is layered. The store's `claim_due_task_fires` reserves a
//! `task_runs` row keyed on `(task_id, fire_at)` and advances `next_fire_at`
//! inside one transaction, so a second tick or a restart cannot claim the same
//! instant twice. The message enqueue then uses a deterministic
//! `idempotency_key` derived from `(task_id, fire_at)`, so even if a crash left
//! the run `pending` and a later redrive enqueued again, the message store
//! returns the *same* durable message rather than a duplicate.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use utoipa::IntoParams;

use super::routes::product_json;
use super::*;
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

/// How often the scheduler scans for due fires. A fire lands at the next tick
/// after its instant, so this bounds the worst-case delivery lag the schedule
/// itself does not already quantize to a minute.
pub(crate) const SCHEDULER_TICK_SECONDS: u64 = 15;

/// One tick claims at most this many due fires; a backlog drains over
/// subsequent ticks rather than stalling one tick on an unbounded set. Kept in
/// step with the store's own bound.
pub(crate) const MAX_TASK_FIRES_PER_TICK: usize = 64;

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListScheduledTasksQuery {
    /// When present, restricts the list to one session's tasks. Omit for the
    /// whole catalog (bounded at `MAX_SCHEDULED_TASKS`).
    #[serde(default)]
    pub session_id: Option<ProductSessionId>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListTaskRunsQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

#[utoipa::path(
    get,
    path = "/product/scheduled-tasks",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ListScheduledTasksQuery),
    responses(
        (status = 200, description = "Scheduled tasks", body = ProductScheduledTasksResponse),
        (status = 400, description = "Invalid query", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn list_scheduled_tasks(
    State(state): State<ApiState>,
    Query(query): Query<ListScheduledTasksQuery>,
) -> Result<Json<ProductScheduledTasksResponse>, ApiError> {
    let store = state.product_store()?;
    let tasks = match query.session_id.as_ref() {
        Some(session_id) => store.list_scheduled_tasks_for_session(session_id).await?,
        None => store.list_scheduled_tasks().await?,
    };
    Ok(Json(ProductScheduledTasksResponse { tasks }))
}

#[utoipa::path(
    post,
    path = "/product/scheduled-tasks",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = CreateScheduledTaskRequest,
    responses(
        (status = 201, description = "Task scheduled", body = ProductScheduledTask),
        (status = 200, description = "Idempotent replay", body = ProductScheduledTask),
        (status = 400, description = "Invalid input", body = ApiErrorResponse),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 409, description = "Idempotency conflict or catalog full", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn create_scheduled_task(
    State(state): State<ApiState>,
    body: Result<Json<CreateScheduledTaskRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductScheduledTask>), ApiError> {
    let request = product_json(body)?;
    let store = state.product_store()?;
    let (task, already_existed) = store.create_scheduled_task(request).await?;
    state.notify_product_events();
    Ok((
        if already_existed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(task),
    ))
}

#[utoipa::path(
    get,
    path = "/product/scheduled-tasks/{task_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path, description = "Scheduled task ULID")),
    responses(
        (status = 200, description = "Scheduled task", body = ProductScheduledTask),
        (status = 404, description = "Scheduled task not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn get_scheduled_task(
    State(state): State<ApiState>,
    Path(task_id): Path<ProductScheduledTaskId>,
) -> Result<Json<ProductScheduledTask>, ApiError> {
    let task = state.product_store()?.get_scheduled_task(&task_id).await?;
    Ok(Json(task))
}

#[utoipa::path(
    patch,
    path = "/product/scheduled-tasks/{task_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path, description = "Scheduled task ULID")),
    request_body = UpdateScheduledTaskRequest,
    responses(
        (status = 200, description = "Task updated", body = ProductScheduledTask),
        (status = 400, description = "Invalid input", body = ApiErrorResponse),
        (status = 404, description = "Scheduled task not found", body = ApiErrorResponse),
        (status = 409, description = "Revision conflict", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn update_scheduled_task(
    State(state): State<ApiState>,
    Path(task_id): Path<ProductScheduledTaskId>,
    body: Result<Json<UpdateScheduledTaskRequest>, JsonRejection>,
) -> Result<Json<ProductScheduledTask>, ApiError> {
    let request = product_json(body)?;
    let task = state
        .product_store()?
        .update_scheduled_task(&task_id, request)
        .await?;
    state.notify_product_events();
    Ok(Json(task))
}

#[utoipa::path(
    delete,
    path = "/product/scheduled-tasks/{task_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path, description = "Scheduled task ULID")),
    responses(
        (status = 204, description = "Task deleted"),
        (status = 404, description = "Scheduled task not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn delete_scheduled_task(
    State(state): State<ApiState>,
    Path(task_id): Path<ProductScheduledTaskId>,
) -> Result<StatusCode, ApiError> {
    state
        .product_store()?
        .delete_scheduled_task(&task_id)
        .await?;
    state.notify_product_events();
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/product/scheduled-tasks/{task_id}/runs",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("task_id" = String, Path, description = "Scheduled task ULID"),
        ListTaskRunsQuery
    ),
    responses(
        (status = 200, description = "Task run history", body = ProductTaskRunsResponse),
        (status = 400, description = "Invalid limit", body = ApiErrorResponse),
        (status = 404, description = "Scheduled task not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn list_scheduled_task_runs(
    State(state): State<ApiState>,
    Path(task_id): Path<ProductScheduledTaskId>,
    Query(query): Query<ListTaskRunsQuery>,
) -> Result<Json<ProductTaskRunsResponse>, ApiError> {
    let limit = query.limit.unwrap_or(64);
    if limit == 0 || limit > 512 {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "task run limit must be 1..=512",
        ));
    }
    let runs = state
        .product_store()?
        .list_task_runs(&task_id, limit)
        .await?;
    Ok(Json(ProductTaskRunsResponse { runs }))
}

#[utoipa::path(
    post,
    path = "/product/scheduled-tasks/{task_id}/run-now",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("task_id" = String, Path, description = "Scheduled task ULID")),
    responses(
        (status = 202, description = "Fire enqueued", body = ProductTaskRun),
        (status = 404, description = "Scheduled task not found", body = ApiErrorResponse),
        (status = 409, description = "Task disabled or session cannot accept a message", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn run_scheduled_task_now(
    State(state): State<ApiState>,
    Path(task_id): Path<ProductScheduledTaskId>,
) -> Result<(StatusCode, Json<ProductTaskRun>), ApiError> {
    let store = state.product_store()?;
    let task = store.get_scheduled_task(&task_id).await?;
    // A manual fire is a new instant "now", distinct from any scheduled one, so
    // the same `(task_id, fire_at)` idempotency keeps a double-click from
    // enqueueing twice without colliding with the scheduled ledger.
    let fire_at = task_fire_instant_now();
    let run = fire_task_once(&state, &store, &task, fire_at).await?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

/// The deterministic message `idempotency_key` for one fire.
///
/// `(task_id, fire_at)` names the scheduled instant uniquely; the message store
/// keys on it, so a second enqueue for the same instant returns the existing
/// durable message rather than a duplicate. Prefixed so a task key can never
/// collide with a client-chosen key on the same session.
fn fire_idempotency_key(task_id: &ProductScheduledTaskId, fire_at: &str) -> String {
    format!("sched:{}:{fire_at}", task_id.as_str())
}

/// Current instant rounded down to whole seconds, matching the stored fire
/// resolution so a manual `run-now` instant is stable across the resolve.
fn task_fire_instant_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Deliver one claimed fire: reserve its run row, enqueue the prompt through the
/// shared message path, then resolve the run. Shared by the scheduler tick and
/// by `run-now`, so both produce the same durable `task_runs` record.
async fn fire_task_once(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    task: &ProductScheduledTask,
    fire_at: String,
) -> Result<ProductTaskRun, ApiError> {
    // Reserve the run row first so the delivery and the history agree on which
    // scheduled instant they describe, then enqueue the prompt as a successor
    // message exactly as a user send would.
    let run_id = store.reserve_task_fire(&task.id, &fire_at).await?;
    let idempotency_key = fire_idempotency_key(&task.id, &fire_at);
    let enqueue = store
        .create_message(
            &task.product_session_id,
            CreateProductMessageRequest {
                content: task.prompt.clone(),
                idempotency_key: Some(idempotency_key),
                attachments: Vec::new(),
                workbench: None,
            },
        )
        .await;
    match enqueue {
        Ok((message, _)) => {
            store
                .resolve_task_fire(
                    &run_id,
                    TaskFireResolution::Enqueued {
                        message_id: message.id,
                    },
                )
                .await?;
            // Kick the drain: a queued successor on an idle session starts
            // without waiting for the user, which is the whole point of the
            // schedule. Best-effort — the durable row drives recovery.
            crate::product::routes::try_start_idle_followup(state, &task.product_session_id).await;
            state.notify_product_events();
        }
        Err(error) => {
            store
                .resolve_task_fire(
                    &run_id,
                    TaskFireResolution::Failed {
                        error: error.message.clone(),
                    },
                )
                .await?;
            return Err(error.into());
        }
    }
    // Re-read the resolved row so the response reflects the committed outcome.
    read_fire_run(store, &task.id, &fire_at).await
}

/// Read back the run row for one fire instant (post-resolve).
async fn read_fire_run(
    store: &Arc<dyn ProductStore>,
    task_id: &ProductScheduledTaskId,
    fire_at: &str,
) -> Result<ProductTaskRun, ApiError> {
    let runs = store.list_task_runs(task_id, 1).await?;
    runs.into_iter()
        .find(|run| run.fire_at == fire_at)
        .ok_or_else(|| ApiError::internal("scheduled task run was not recorded"))
}

/// Spawn the background scheduler tick.
///
/// Same shape as `spawn_attachment_cleanup`: fire-and-forget, bounded per tick,
/// cancelled by the state's shutdown token. Each tick claims at most
/// `MAX_TASK_FIRES_PER_TICK` due fires and delivers them through the shared
/// enqueue path; a backlog drains over subsequent ticks rather than stalling
/// one tick on an unbounded set.
pub(crate) fn spawn_scheduled_task_scheduler(
    store: Arc<dyn ProductStore>,
    state: ApiState,
    shutdown: CancellationToken,
    supervisors: &TaskTracker,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("no async runtime at API construction; skipping scheduled-task scheduler");
        return;
    };
    supervisors.spawn_on(
        async move {
            let period = Duration::from_secs(SCHEDULER_TICK_SECONDS);
            let mut ticker = tokio::time::interval(period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                run_due_task_fires(&state, &store).await;
            }
        },
        &handle,
    );
}

/// One scheduler tick: claim due fires and deliver each through the shared
/// message enqueue. Each fire is independent; one failure is recorded on its
/// run row and does not stop the rest of the tick.
async fn run_due_task_fires(state: &ApiState, store: &Arc<dyn ProductStore>) {
    let now = task_fire_instant_now();
    let claimed = match store
        .claim_due_task_fires(&now, MAX_TASK_FIRES_PER_TICK)
        .await
    {
        Ok(claimed) => claimed,
        Err(error) => {
            tracing::warn!("scheduled-task due scan failed: {error}");
            return;
        }
    };
    for claim in claimed {
        let task = claim.task.clone();
        if let Err(error) = deliver_claimed_fire(state, store, &claim).await {
            tracing::warn!(
                task_id = %task.id,
                fire_at = %claim.fire_at,
                "scheduled-task fire could not be delivered: {error}"
            );
        }
    }
}

/// Deliver one already-claimed scheduled fire.
///
/// The claim reserved the run row and advanced `next_fire_at`; this enqueues
/// the prompt through `create_message` and resolves the run, so the only thing
/// left after this call is the durable successor waiting for the drain.
async fn deliver_claimed_fire(
    state: &ApiState,
    store: &Arc<dyn ProductStore>,
    claim: &ClaimedTaskFire,
) -> Result<(), ProductStoreError> {
    let idempotency_key = fire_idempotency_key(&claim.task.id, &claim.fire_at);
    let enqueue = store
        .create_message(
            &claim.task.product_session_id,
            CreateProductMessageRequest {
                content: claim.task.prompt.clone(),
                idempotency_key: Some(idempotency_key),
                attachments: Vec::new(),
                workbench: None,
            },
        )
        .await;
    match enqueue {
        Ok((message, _)) => {
            store
                .resolve_task_fire(
                    &claim.run_id,
                    TaskFireResolution::Enqueued {
                        message_id: message.id,
                    },
                )
                .await?;
            crate::product::routes::try_start_idle_followup(state, &claim.task.product_session_id)
                .await;
            state.notify_product_events();
            Ok(())
        }
        Err(error) => {
            store
                .resolve_task_fire(
                    &claim.run_id,
                    TaskFireResolution::Failed {
                        error: error.message.clone(),
                    },
                )
                .await?;
            Err(error)
        }
    }
}
