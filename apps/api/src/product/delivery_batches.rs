//! Durable pilot/rollout batches, dispatch, comparison, and offline export.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::time::Duration;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use rove_agents::skill::{SkillRef, SkillScope};
use rove_foundation::execution::{FinalOutcomeStatus, FinalizationPhase};
use rove_foundation::types::{RunId, TerminationReason};
use rove_product_store::delivery_export::{delivery_batch_json, render_delivery_batch_html};
use rove_product_store::{
    CreateDeliveryBatchRequest, CreateProductMessageRequest, DeliveryArtifactRule, DeliveryAttempt,
    DeliveryBatch, DeliveryBatchActionRequest, DeliveryBatchExport, DeliveryBatchItem,
    DeliveryBatchStatus, DeliveryBatchesResponse, DeliveryCheckRule, DeliveryCompareResponse,
    DeliveryCompareRow, DeliveryGroup, DeliveryItemStatus, DeliveryPlan, DeliveryPlanSnapshot,
    DeliveryResolvedSkill, DeliveryValidationStatus, DeliveryWorktreeDetail,
    MAX_DELIVERY_REPOSITORIES, ProductMessageStatus, ProductSessionId, ProductWorkspace,
    ProductWorkspaceId, ProductWorkspaceKind, RetryDeliveryItemsRequest, delivery_conflict,
    validate_branch, validate_delivery_idempotency_key, validate_delivery_skills,
    validate_relative_path,
};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::delivery::{
    action_lock, artifact_baseline_for_attempt, capture_and_save_preview, ensure_idle,
    ensure_worktree_authority, isolated_session_for_batch, latest_attempt_for_worktree,
    request_digest, store, worktree_detail,
};
use super::skill_files::{global_skill_root, read_skill, workspace_skill_root};
use crate::product::skills::ensure_workspace_skill_trust;
use crate::{ApiError, ApiState};

const BATCH_INTENT_SCOPE: &str = "delivery.batch.create.intent";
const BATCH_COMPLETE_SCOPE: &str = "delivery.batch.create.complete";

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BatchIntent {
    batch_id: String,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct BatchComplete {
    batch_id: String,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_workspace(value: &str) -> Result<ProductWorkspaceId, ApiError> {
    ProductWorkspaceId::from_str(value).map_err(|_| ApiError::bad_request("invalid workspace id"))
}

fn parse_session(value: &str) -> Result<ProductSessionId, ApiError> {
    ProductSessionId::from_str(value).map_err(|_| ApiError::bad_request("invalid session id"))
}

fn render_template(
    template: &str,
    parameters: &BTreeMap<String, String>,
) -> Result<String, ApiError> {
    let mut output = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        output.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("}}").ok_or_else(|| {
            ApiError::bad_request_with_code(
                "delivery_template_invalid",
                "unclosed plan parameter placeholder",
            )
        })?;
        let key = &after[..end];
        let value = parameters.get(key).ok_or_else(|| {
            ApiError::bad_request_with_code(
                "delivery_parameter_missing",
                format!("repository parameter '{key}' is required"),
            )
        })?;
        if output.len().saturating_add(value.len()) > 256 * 1024 {
            return Err(ApiError::bad_request(
                "rendered plan field exceeds its byte limit",
            ));
        }
        output.push_str(value);
        rest = &after[end + 2..];
    }
    if rest.contains("}}") {
        return Err(ApiError::bad_request(
            "unmatched plan parameter closing marker",
        ));
    }
    if output.len().saturating_add(rest.len()) > 256 * 1024 {
        return Err(ApiError::bad_request(
            "rendered plan field exceeds its byte limit",
        ));
    }
    output.push_str(rest);
    Ok(output)
}

fn render_artifacts(
    rules: &[DeliveryArtifactRule],
    parameters: &BTreeMap<String, String>,
) -> Result<Vec<DeliveryArtifactRule>, ApiError> {
    rules
        .iter()
        .map(|rule| {
            let path = render_template(&rule.path, parameters)?;
            validate_relative_path(&path)?;
            Ok(DeliveryArtifactRule {
                path,
                required_text: rule
                    .required_text
                    .iter()
                    .map(|text| render_template(text, parameters))
                    .collect::<Result<Vec<_>, _>>()?,
                must_change: rule.must_change,
                max_bytes: rule.max_bytes,
            })
        })
        .collect()
}

fn render_checks(
    rules: &[DeliveryCheckRule],
    parameters: &BTreeMap<String, String>,
) -> Result<Vec<DeliveryCheckRule>, ApiError> {
    rules
        .iter()
        .map(|rule| {
            let command = render_template(&rule.command, parameters)?;
            if command.trim().is_empty()
                || command.len() > 32 * 1024
                || !(1..=3_600_000).contains(&rule.timeout_ms)
            {
                return Err(ApiError::bad_request("invalid rendered delivery check"));
            }
            Ok(DeliveryCheckRule {
                command,
                timeout_ms: rule.timeout_ms,
            })
        })
        .collect()
}

async fn resolve_delivery_skills(
    state: &ApiState,
    workspace: &ProductWorkspace,
    refs: &[String],
) -> Result<Vec<DeliveryResolvedSkill>, ApiError> {
    let references = refs
        .iter()
        .map(|raw| SkillRef::parse(raw).map_err(|error| ApiError::bad_request(error.to_string())))
        .collect::<Result<Vec<_>, _>>()?;
    if references
        .iter()
        .any(|reference| reference.scope() == SkillScope::Workspace)
    {
        ensure_workspace_skill_trust(state, workspace)?;
    }
    state
        .workbench_control()?
        .ensure_skill_refs_enabled(
            &workspace.id,
            references.iter().map(ToString::to_string).collect(),
        )
        .await?;
    let workspace_root = workspace_skill_root(&workspace.canonical_root);
    let global_root = global_skill_root(state.product_store_path());
    let mut resolved = Vec::new();
    for reference in &references {
        let record = read_skill(
            reference.scope(),
            &workspace_root,
            &global_root,
            reference.name(),
        )?;
        let metadata = record.document.metadata();
        resolved.push(DeliveryResolvedSkill {
            skill_ref: reference.to_string(),
            name: metadata.name,
            version: metadata.version,
            content_hash: metadata.content_hash,
            source_label: metadata.source_path,
            body: record.document.procedure().body.clone(),
            resources_json: serde_json::to_string(&record.resources).map_err(ApiError::internal)?,
        });
    }
    if references
        .iter()
        .any(|reference| reference.scope() == SkillScope::Workspace)
    {
        ensure_workspace_skill_trust(state, workspace)?;
    }
    validate_delivery_skills(&resolved)?;
    Ok(resolved)
}

fn snapshot(
    plan: &DeliveryPlan,
    resolved_skills: Vec<DeliveryResolvedSkill>,
    identity: impl serde::Serialize,
) -> Result<DeliveryPlanSnapshot, ApiError> {
    let digest = request_digest(&(&identity, &resolved_skills))?;
    Ok(DeliveryPlanSnapshot {
        plan: plan.clone(),
        resolved_skills,
        snapshot_digest: digest,
    })
}

#[utoipa::path(
    get,
    path = "/product/delivery-batches",
    tag = "product",
    security(("BearerAuth" = [])),
    responses((status = 200, description = "Delivery batches, newest first", body = DeliveryBatchesResponse))
)]
pub(crate) async fn list_delivery_batches(
    State(state): State<ApiState>,
) -> Result<Json<DeliveryBatchesResponse>, ApiError> {
    Ok(Json(DeliveryBatchesResponse {
        batches: store(&state)?.list_batches().await?,
    }))
}

#[utoipa::path(
    get,
    path = "/product/delivery-batches/{batch_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("batch_id" = String, Path)),
    responses((status = 200, description = "Delivery batch with all attempts", body = DeliveryBatch))
)]
pub(crate) async fn get_delivery_batch(
    State(state): State<ApiState>,
    Path(batch_id): Path<String>,
) -> Result<Json<DeliveryBatch>, ApiError> {
    let batch = store(&state)?
        .get_batch(batch_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery batch not found"))?;
    Ok(Json(batch))
}

#[utoipa::path(
    post,
    path = "/product/delivery-batches",
    tag = "product",
    security(("BearerAuth" = [])),
    request_body = CreateDeliveryBatchRequest,
    responses((status = 201, description = "Created immutable batch and real isolated sessions", body = DeliveryBatch), (status = 200, description = "Idempotent replay", body = DeliveryBatch))
)]
pub(crate) async fn create_delivery_batch(
    State(state): State<ApiState>,
    body: Result<Json<CreateDeliveryBatchRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<DeliveryBatch>), ApiError> {
    let request = super::routes::product_json(body)?;
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    if !(1..=16).contains(&request.concurrency_limit)
        || request.items.is_empty()
        || request.items.len() > MAX_DELIVERY_REPOSITORIES
    {
        return Err(ApiError::bad_request(
            "batch requires 1..=64 repositories and concurrency 1..=16",
        ));
    }
    let delivery = store(&state)?;
    let _guard = action_lock(&state, &format!("batch-create:{}", request.idempotency_key)).await;
    let digest = request_digest(&request)?;
    if let Some(operation) = delivery
        .get_operation(BATCH_COMPLETE_SCOPE, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(delivery_conflict("batch idempotency key has a different request").into());
        }
        let complete: BatchComplete =
            serde_json::from_str(&operation.response_json).map_err(ApiError::internal)?;
        let batch = delivery
            .get_batch(complete.batch_id)
            .await?
            .ok_or_else(|| ApiError::not_found("delivery batch not found"))?;
        return Ok((StatusCode::OK, Json(batch)));
    }
    let plan = delivery
        .get_plan(&request.plan_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery plan not found"))?;
    if plan.revision != request.expected_revision {
        return Err(
            delivery_conflict("plan revision changed; review and restart the batch").into(),
        );
    }
    let intent = if let Some(operation) = delivery
        .get_operation(BATCH_INTENT_SCOPE, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(delivery_conflict("batch idempotency key has a different request").into());
        }
        serde_json::from_str::<BatchIntent>(&operation.response_json).map_err(ApiError::internal)?
    } else {
        let intent = BatchIntent {
            batch_id: ulid::Ulid::new().to_string(),
        };
        let operation = delivery
            .put_operation(
                BATCH_INTENT_SCOPE,
                &request.idempotency_key,
                digest.clone(),
                serde_json::to_string(&intent).map_err(ApiError::internal)?,
            )
            .await?;
        serde_json::from_str(&operation.response_json).map_err(ApiError::internal)?
    };
    if let Some(batch) = delivery.get_batch(&intent.batch_id).await? {
        return Ok((StatusCode::OK, Json(batch)));
    }
    let mut seen = BTreeSet::new();
    for item in &request.items {
        if !seen.insert(item.workspace_id.trim()) {
            return Err(ApiError::bad_request(
                "a repository can appear only once in a batch",
            ));
        }
    }
    let timestamp = now();
    let has_pilot = request
        .items
        .iter()
        .any(|item| item.group == DeliveryGroup::Pilot);
    let has_rollout = request
        .items
        .iter()
        .any(|item| item.group == DeliveryGroup::Rollout);
    let mut prepared = Vec::with_capacity(request.items.len());
    for requested in &request.items {
        let repository = plan
            .repositories
            .iter()
            .find(|repository| repository.workspace_id == requested.workspace_id)
            .ok_or_else(|| ApiError::bad_request("batch repository is not present in the plan"))?;
        let origin_id = parse_workspace(&requested.workspace_id)?;
        let origin = state.product_store()?.get_workspace(&origin_id).await?;
        let branch = requested
            .target_branch
            .clone()
            .unwrap_or_else(|| repository.target_branch.clone());
        validate_branch(&branch)?;
        if origin.kind != ProductWorkspaceKind::Repo
            || delivery
                .get_worktree_by_workspace(origin.id.to_string())
                .await?
                .is_some()
        {
            return Err(ApiError::bad_request(
                "a delivery batch requires original Git workspaces",
            ));
        }
        super::trust::ensure_workspace_read_allowed(
            &state,
            &origin.canonical_root,
            rove_foundation::root::WorkspaceKind::Repo,
        )
        .await?;
        let root = origin.canonical_root.clone();
        let target = branch.clone();
        tokio::task::spawn_blocking(move || {
            let root = rove_product_store::delivery_git::canonical_repository_root(&root)?;
            rove_product_store::delivery_git::target_commit(&root, &target)
        })
        .await
        .map_err(ApiError::internal)??;
        render_template(&plan.task, &repository.parameters)?;
        render_checks(&plan.checks, &repository.parameters)?;
        let artifacts = render_artifacts(&plan.artifacts, &repository.parameters)?;
        let resolved_skills = resolve_delivery_skills(&state, &origin, &plan.skill_refs).await?;
        prepared.push((
            requested,
            repository,
            origin,
            branch,
            artifacts,
            resolved_skills,
        ));
    }
    let mut batch_items = Vec::with_capacity(prepared.len());
    for (requested, repository, origin, branch, artifacts, resolved_skills) in prepared {
        let item_id = ulid::Ulid::new().to_string();
        let worktree = isolated_session_for_batch(
            &state,
            &requested.workspace_id,
            format!("{} · {}", plan.name, origin.display_name),
            branch.clone(),
            repository.approval_policy,
            format!(
                "batch:{}:workspace:{}",
                intent.batch_id, requested.workspace_id
            ),
        )
        .await?;
        let attempt_snapshot = snapshot(
            &plan,
            resolved_skills,
            (
                &plan,
                &requested,
                &repository.parameters,
                &worktree.base_commit,
            ),
        )?;
        let baseline = artifact_baseline_for_attempt(&worktree, &artifacts).await?;
        let initial_status = if requested.group == DeliveryGroup::Rollout && has_pilot {
            DeliveryItemStatus::WaitingPilot
        } else {
            DeliveryItemStatus::Pending
        };
        let attempt_id = ulid::Ulid::new().to_string();
        let attempt = DeliveryAttempt {
            id: attempt_id.clone(),
            item_id: item_id.clone(),
            attempt_no: 1,
            product_session_id: worktree.product_session_id.clone(),
            worktree_id: worktree.id.clone(),
            status: initial_status,
            plan_snapshot: attempt_snapshot,
            artifact_baseline: baseline,
            job_id: None,
            run_id: None,
            agent_completed_at: None,
            validation: None,
            preview_id: None,
            delivered_commit: None,
            error_code: None,
            error_message: None,
            idempotency_key: format!("delivery-attempt:{attempt_id}"),
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
        };
        batch_items.push(DeliveryBatchItem {
            id: item_id,
            batch_id: intent.batch_id.clone(),
            workspace_id: origin.id.to_string(),
            workspace_name: origin.display_name,
            origin_root: origin.canonical_root.to_string_lossy().into_owned(),
            group: requested.group,
            target_branch: branch,
            parameters: repository.parameters.clone(),
            approval_policy: repository.approval_policy,
            status: initial_status,
            current_attempt_id: Some(attempt_id),
            attempts: vec![attempt],
            revision: 1,
            created_at: timestamp.clone(),
            updated_at: timestamp.clone(),
        });
    }
    let batch = DeliveryBatch {
        id: intent.batch_id.clone(),
        plan_id: plan.id.clone(),
        plan_revision: plan.revision,
        snapshot: snapshot(&plan, Vec::new(), &plan)?,
        concurrency_limit: request.concurrency_limit,
        rollout_policy: request.rollout_policy,
        rollout_released: !has_pilot || !has_rollout,
        status: DeliveryBatchStatus::Running,
        items: batch_items,
        idempotency_key: request.idempotency_key.clone(),
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };
    let batch = delivery.create_batch(batch, digest.clone()).await?;
    delivery
        .put_operation(
            BATCH_COMPLETE_SCOPE,
            &request.idempotency_key,
            digest,
            serde_json::to_string(&BatchComplete {
                batch_id: batch.id.clone(),
            })
            .map_err(ApiError::internal)?,
        )
        .await?;
    state.notify_product_events();
    Ok((StatusCode::CREATED, Json(batch)))
}

async fn batch_action(
    state: &ApiState,
    batch_id: String,
    request: DeliveryBatchActionRequest,
    action: &str,
) -> Result<DeliveryBatch, ApiError> {
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    let _guard = action_lock(state, &batch_id).await;
    let delivery = store(state)?;
    let scope = format!("delivery.batch.action:{batch_id}");
    let digest = request_digest(&action)?;
    if let Some(operation) = delivery
        .get_operation(&scope, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(delivery_conflict("batch action key has a different request").into());
        }
        return delivery
            .get_batch(&batch_id)
            .await?
            .ok_or_else(|| ApiError::not_found("delivery batch not found"));
    }
    let batch = match action {
        "pause" => delivery.set_batch_paused(&batch_id, true).await?,
        "resume" => delivery.set_batch_paused(&batch_id, false).await?,
        "release" => delivery.release_rollout(&batch_id).await?,
        _ => return Err(ApiError::bad_request("unknown delivery batch action")),
    };
    delivery
        .put_operation(&scope, &request.idempotency_key, digest, "{}")
        .await?;
    state.notify_product_events();
    Ok(batch)
}

macro_rules! batch_action_route {
    ($name:ident, $path:literal, $action:literal, $description:literal) => {
        #[utoipa::path(
                    post,
                    path = $path,
                    tag = "product",
                    security(("BearerAuth" = [])),
                    params(("batch_id" = String, Path)),
                    request_body = DeliveryBatchActionRequest,
                    responses((status = 200, description = $description, body = DeliveryBatch))
                )]
        pub(crate) async fn $name(
            State(state): State<ApiState>,
            Path(batch_id): Path<String>,
            body: Result<Json<DeliveryBatchActionRequest>, JsonRejection>,
        ) -> Result<Json<DeliveryBatch>, ApiError> {
            batch_action(
                &state,
                batch_id,
                super::routes::product_json(body)?,
                $action,
            )
            .await
            .map(Json)
        }
    };
}

batch_action_route!(
    pause_delivery_batch,
    "/product/delivery-batches/{batch_id}/pause",
    "pause",
    "Paused new dispatch; running work is unchanged"
);
batch_action_route!(
    resume_delivery_batch,
    "/product/delivery-batches/{batch_id}/resume",
    "resume",
    "Resumed dispatch"
);
batch_action_route!(
    release_delivery_rollout,
    "/product/delivery-batches/{batch_id}/release",
    "release",
    "Released rollout after every pilot passed acceptance"
);

#[utoipa::path(
    post,
    path = "/product/delivery-batches/{batch_id}/retry",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("batch_id" = String, Path)),
    request_body = RetryDeliveryItemsRequest,
    responses((status = 201, description = "Created preserved retry attempts", body = DeliveryBatch), (status = 200, description = "Idempotent replay", body = DeliveryBatch))
)]
pub(crate) async fn retry_delivery_items(
    State(state): State<ApiState>,
    Path(batch_id): Path<String>,
    body: Result<Json<RetryDeliveryItemsRequest>, JsonRejection>,
) -> Result<Json<DeliveryBatch>, ApiError> {
    let request = super::routes::product_json(body)?;
    let _guard = action_lock(&state, &batch_id).await;
    let delivery = store(&state)?;
    let batch = delivery
        .get_batch(&batch_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery batch not found"))?;
    if request
        .item_ids
        .iter()
        .any(|id| !batch.items.iter().any(|item| &item.id == id))
    {
        return Err(ApiError::bad_request(
            "retry item does not belong to this batch",
        ));
    }
    delivery
        .create_retry_attempts(request.item_ids, request.idempotency_key)
        .await?;
    state.notify_product_events();
    Ok(Json(delivery.get_batch(&batch_id).await?.ok_or_else(
        || ApiError::not_found("delivery batch not found"),
    )?))
}

#[utoipa::path(
    post,
    path = "/product/delivery-items/{item_id}/stop",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("item_id" = String, Path)),
    request_body = DeliveryBatchActionRequest,
    responses((status = 200, description = "Stopped one repository without deleting evidence", body = DeliveryBatchItem))
)]
pub(crate) async fn stop_delivery_item(
    State(state): State<ApiState>,
    Path(item_id): Path<String>,
    body: Result<Json<DeliveryBatchActionRequest>, JsonRejection>,
) -> Result<Json<DeliveryBatchItem>, ApiError> {
    let request = super::routes::product_json(body)?;
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    let supervisors = state.inner.supervisors.clone();
    supervisors
        .spawn(stop_attempt(state, item_id, request))
        .await
        .map_err(ApiError::internal)?
}

async fn stop_attempt(
    state: ApiState,
    item_id: String,
    request: DeliveryBatchActionRequest,
) -> Result<Json<DeliveryBatchItem>, ApiError> {
    let delivery = store(&state)?;
    let batch_id = delivery
        .get_batch_item(&item_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery item not found"))?
        .batch_id;
    let _guard = action_lock(&state, &batch_id).await;
    let item = delivery
        .get_batch_item(&item_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery item not found"))?;
    let scope = format!("delivery.item.stop:{item_id}");
    if delivery
        .get_operation(&scope, &request.idempotency_key)
        .await?
        .is_some()
    {
        return Ok(Json(item));
    }
    let attempt = item
        .attempts
        .iter()
        .find(|attempt| Some(&attempt.id) == item.current_attempt_id.as_ref())
        .ok_or_else(|| ApiError::internal("delivery item has no current attempt"))?;
    if matches!(item.status, DeliveryItemStatus::Stopped) {
        return Ok(Json(item));
    }
    if item.status.terminal() {
        return Err(
            delivery_conflict("only active or pending delivery items can be stopped").into(),
        );
    }
    let stopping = delivery
        .set_attempt_status(
            attempt.id.clone(),
            DeliveryItemStatus::Stopping,
            Some("stop_requested".into()),
            Some("user requested repository stop".into()),
        )
        .await?;
    let validation = state
        .inner
        .delivery_validations
        .lock()
        .await
        .get(&stopping.id)
        .cloned();
    if let Some(cancel) = &validation {
        cancel.cancel();
    }
    if let Some(job_id) = stopping
        .job_id
        .as_deref()
        .and_then(|id| rove_foundation::types::JobId::from_str(id).ok())
    {
        crate::collaboration::request_job_cancel(&state, &job_id).await;
    }
    if validation.is_none() && stopping.agent_completed_at.is_some() {
        delivery
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Stopped,
                Some("stopped".into()),
                Some("repository stopped by user".into()),
            )
            .await?;
    }
    delivery
        .put_operation(
            &scope,
            &request.idempotency_key,
            request_digest(&attempt.id)?,
            "{}",
        )
        .await?;
    state.notify_product_events();
    Ok(Json(delivery.get_batch_item(&item_id).await?.ok_or_else(
        || ApiError::not_found("delivery item not found"),
    )?))
}

fn attempt_prompt(
    item: &DeliveryBatchItem,
    attempt: &DeliveryAttempt,
    retry: bool,
) -> Result<String, ApiError> {
    let mut prompt = render_template(&attempt.plan_snapshot.plan.task, &item.parameters)?;
    prompt.push_str("\n\nRepository parameters (immutable for this attempt):\n");
    prompt.push_str(&serde_json::to_string_pretty(&item.parameters).map_err(ApiError::internal)?);
    prompt.push_str("\nTarget branch: ");
    prompt.push_str(&item.target_branch);
    if retry {
        prompt.push_str("\nThis is a preserved retry. Inspect existing files and prior failure evidence before acting; do not assume a clean directory.");
    }
    for skill in &attempt.plan_snapshot.resolved_skills {
        prompt.push_str("\n\n<frozen-skill skill_ref=\"");
        prompt.push_str(&skill.skill_ref);
        prompt.push_str("\" content_hash=\"");
        prompt.push_str(&skill.content_hash);
        prompt.push_str("\">\n");
        prompt.push_str(&skill.body);
        prompt.push_str("\nResources: ");
        prompt.push_str(&skill.resources_json);
        prompt.push_str("\n</frozen-skill>");
    }
    prompt.push_str("\n\nAgent completion text alone is not acceptance. Produce the declared files in this isolated worktree; ROVE will independently read them and run the configured local checks. Do not merge or approve your own delivery.");
    Ok(prompt)
}

async fn dispatch_claimed_item(state: &ApiState, item: &DeliveryBatchItem) -> Result<(), ApiError> {
    let attempt = item
        .attempts
        .iter()
        .find(|attempt| Some(&attempt.id) == item.current_attempt_id.as_ref())
        .ok_or_else(|| ApiError::internal("claimed delivery attempt missing"))?;
    let delivery = store(state)?;
    let worktree = delivery
        .get_worktree(&attempt.worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    ensure_worktree_authority(state, &worktree).await?;
    let artifacts = render_artifacts(&attempt.plan_snapshot.plan.artifacts, &item.parameters)?;
    let baseline = artifact_baseline_for_attempt(&worktree, &artifacts).await?;
    delivery
        .set_attempt_artifact_baseline(&attempt.id, baseline)
        .await?;
    let prompt = attempt_prompt(item, attempt, attempt.attempt_no > 1)?;
    let session_id = parse_session(&attempt.product_session_id)?;
    let (_, Json(message)) = super::routes::create_product_session_message(
        State(state.clone()),
        Path(session_id),
        Ok(Json(CreateProductMessageRequest {
            content: prompt,
            idempotency_key: Some(attempt.idempotency_key.clone()),
            attachments: Vec::new(),
            workbench: None,
        })),
    )
    .await?;
    if message.status == ProductMessageStatus::NeedsAttention {
        delivery
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Failed,
                Some("message_start_failed".into()),
                Some("the real product session could not start this attempt".into()),
            )
            .await?;
    }
    Ok(())
}

pub(crate) async fn dispatch_ready_batches(state: &ApiState) {
    let records = state
        .inner
        .jobs
        .read()
        .await
        .values()
        .cloned()
        .collect::<Vec<_>>();
    for record in records {
        on_job_activity(state, &record).await;
    }
    let delivery = match store(state) {
        Ok(store) => store,
        Err(_) => return,
    };
    let batch_ids = match delivery.list_active_batch_ids().await {
        Ok(ids) => ids,
        Err(error) => {
            tracing::warn!(error = %error, "failed to list delivery batches");
            return;
        }
    };
    for batch_id in batch_ids {
        let _guard = action_lock(state, &batch_id).await;
        let claimed = match delivery.claim_next_items(&batch_id, 16).await {
            Ok(items) => items,
            Err(error) => {
                tracing::warn!(%batch_id, error = %error, "failed to claim delivery items");
                continue;
            }
        };
        for item in claimed {
            if let Err(error) = dispatch_claimed_item(state, &item).await
                && let Some(attempt_id) = item.current_attempt_id
            {
                let _ = delivery
                    .set_attempt_status(
                        attempt_id,
                        DeliveryItemStatus::Failed,
                        Some("dispatch_failed".into()),
                        Some(error.message),
                    )
                    .await;
            }
        }
    }
}

pub(crate) fn spawn_delivery_dispatcher(state: &ApiState) {
    let weak = std::sync::Arc::downgrade(&state.inner);
    let shutdown = state.inner.shutdown_token.clone();
    let supervisors = state.inner.supervisors.clone();
    supervisors.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {}
            }
            let Some(inner) = weak.upgrade() else { break };
            dispatch_ready_batches(&ApiState { inner }).await;
        }
    });
}

pub(crate) async fn on_job_started(state: &ApiState, record: &crate::JobRecord) {
    if record.product_session_id.is_none() || record.followup_control_id.is_none() {
        return;
    }
    let delivery = match store(state) {
        Ok(store) => store,
        Err(_) => return,
    };
    // ProductStore bound the attempt before the supervisor registered the job.
    // Honor a stop that arrived while there was no in-memory job to cancel.
    match delivery.attempt_run_active(record.run_id.to_string()).await {
        Ok(Some(true)) => state.notify_product_events(),
        Ok(Some(false)) => record.cancel_token.cancel(),
        Ok(None) => {}
        Err(error) => {
            record.cancel_token.cancel();
            tracing::warn!(error = %error, "failed to check delivery attempt status");
        }
    }
}

pub(crate) async fn on_job_activity(state: &ApiState, record: &crate::JobRecord) {
    if record.product_session_id.is_none()
        || record.followup_control_id.is_none()
        || crate::is_terminal(&*record.status.lock().await)
    {
        return;
    }
    let waiting = !record.pending_approvals.lock().await.is_empty()
        || !record.pending_plan_approvals.lock().await.is_empty()
        || !record.pending_inputs.lock().await.is_empty();
    if let Ok(delivery) = store(state)
        && let Ok(true) = delivery
            .set_attempt_waiting_approval(record.run_id.to_string(), waiting)
            .await
    {
        state.notify_product_events();
    }
}

async fn validate_attempt_now(state: &ApiState, attempt_id: &str) -> Result<(), ApiError> {
    let delivery = store(state)?;
    // Both callers hold the worktree lock. Register before the status changes
    // so a concurrent batch stop can always find an active validation.
    let cancel = state.inner.shutdown_token.child_token();
    state
        .inner
        .delivery_validations
        .lock()
        .await
        .insert(attempt_id.to_owned(), cancel.clone());
    let result = run_attempt_validation(state, attempt_id, cancel).await;
    if result.is_err() {
        // A stop that won the race is finalized as Stopped by the store.
        let _ = delivery
            .set_attempt_status(
                attempt_id.to_owned(),
                DeliveryItemStatus::NeedsReview,
                Some("validation_incomplete".into()),
                Some("inspect files before revalidating".into()),
            )
            .await;
    }
    state
        .inner
        .delivery_validations
        .lock()
        .await
        .remove(attempt_id);
    state.notify_product_events();
    result
}

async fn run_attempt_validation(
    state: &ApiState,
    attempt_id: &str,
    cancel: CancellationToken,
) -> Result<(), ApiError> {
    let delivery = store(state)?;
    let attempt = delivery
        .set_attempt_status(
            attempt_id.to_owned(),
            DeliveryItemStatus::Validating,
            None,
            None,
        )
        .await?;
    state.notify_product_events();
    let item = delivery
        .get_batch_item(&attempt.item_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery item not found"))?;
    let worktree = delivery
        .get_worktree(&attempt.worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    let before = capture_and_save_preview(state, &worktree, Vec::new()).await?;
    let artifacts = render_artifacts(&attempt.plan_snapshot.plan.artifacts, &item.parameters)?;
    let checks = render_checks(&attempt.plan_snapshot.plan.checks, &item.parameters)?;
    let mut report = super::delivery_checks::validate(
        state,
        &worktree,
        super::delivery_checks::DeliveryValidationRequest {
            attempt_id: &attempt.id,
            worktree: std::path::Path::new(&worktree.worktree_path),
            artifacts: &artifacts,
            baseline: &attempt.artifact_baseline,
            checks: &checks,
            source_changed: !before.files.is_empty(),
        },
        cancel.clone(),
    )
    .await?;
    if cancel.is_cancelled() {
        return Err(delivery_conflict("delivery validation was interrupted").into());
    }
    let mut after = capture_and_save_preview(state, &worktree, Vec::new()).await?;
    report.target_commit = after.target_commit.clone();
    report.worktree_head = after.worktree_head.clone();
    report.source_tree = after.source_tree.clone();
    let checkout = std::path::PathBuf::from(&worktree.worktree_path);
    report = super::delivery::blocking(move || {
        rove_product_store::delivery_validation::verify_delivery_tree(&checkout, report)
    })
    .await?;
    report.no_change &= after.files.is_empty();
    if before.fingerprint != after.fingerprint {
        report.status = DeliveryValidationStatus::NeedsReview;
        report.no_change = false;
        report.failure_reasons.push(
            "target or isolated files changed during validation, review and validate again".into(),
        );
    }
    after.checks = report.checks.clone();
    after.id = ulid::Ulid::new().to_string();
    let after = delivery.save_preview(after).await?;
    delivery.set_attempt_preview(attempt.id, after.id).await?;
    if cancel.is_cancelled() {
        return Err(delivery_conflict("delivery validation was interrupted").into());
    }
    delivery.save_validation(report).await?;
    Ok(())
}

pub(crate) async fn on_job_finished(
    state: &ApiState,
    record: &crate::JobRecord,
    terminal: &rove_foundation::events::StreamEvent,
    runtime_durable: bool,
) {
    let Some(session_id) = record.product_session_id.as_ref() else {
        return;
    };
    let delivery = match store(state) {
        Ok(store) => store,
        Err(_) => return,
    };
    let Ok(Some(worktree)) = delivery
        .get_worktree_by_session(session_id.to_string())
        .await
    else {
        return;
    };
    let _guard = action_lock(state, &worktree.id).await;
    let Ok(Some(attempt)) = latest_attempt_for_worktree(state, &worktree.id).await else {
        return;
    };
    if attempt.run_id.as_deref() != Some(record.run_id.to_string().as_str()) {
        return;
    }
    if attempt.status == DeliveryItemStatus::Stopping {
        let _ = delivery
            .set_attempt_status(
                attempt.id,
                DeliveryItemStatus::Stopped,
                Some("stopped".into()),
                Some("repository stopped by user".into()),
            )
            .await;
        state.notify_product_events();
        return;
    }
    let outcome = crate::state_store_for_record(record)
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
    let succeeded = runtime_durable
        && matches!(
            terminal,
            rove_foundation::events::StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                ..
            }
        )
        && outcome == Some(FinalOutcomeStatus::Success);
    if !succeeded {
        let status = if matches!(
            terminal,
            rove_foundation::events::StreamEvent::RunCompleted {
                reason: TerminationReason::Cancelled,
                ..
            }
        ) {
            DeliveryItemStatus::Stopped
        } else {
            DeliveryItemStatus::Failed
        };
        let _ = delivery
            .set_attempt_status(
                attempt.id,
                status,
                Some("run_not_completed".into()),
                Some("the real Agent run did not produce durable successful completion".into()),
            )
            .await;
        state.notify_product_events();
        return;
    }
    match delivery
        .complete_attempt_agent(record.run_id.to_string())
        .await
    {
        Ok(true) => {
            let _ = validate_attempt_now(state, &attempt.id).await;
        }
        Ok(false) => {
            // Stop may have been requested while loading the durable outcome.
            let _ = delivery
                .set_attempt_status(attempt.id, DeliveryItemStatus::Stopped, None, None)
                .await;
            state.notify_product_events();
        }
        Err(error) => tracing::warn!(error = %error, "failed to record Agent completion"),
    }
}

pub(crate) async fn recover_completed_attempts(state: &ApiState) {
    let delivery = match store(state) {
        Ok(store) => store,
        Err(_) => return,
    };
    let runs = match delivery.interrupted_runs().await {
        Ok(runs) => runs,
        Err(error) => {
            tracing::warn!(error = %error, "failed to list interrupted delivery runs");
            return;
        }
    };
    for attempt in runs {
        let Ok(run_id) = RunId::from_str(&attempt.run_id) else {
            continue;
        };
        let Ok(session_id) = parse_session(&attempt.product_session_id) else {
            continue;
        };
        let Ok(product_store) = state.product_store() else {
            continue;
        };
        let Ok(context) = product_store.get_session_context(&session_id).await else {
            continue;
        };
        let Ok(workspace) = crate::open_product_workspace(&context.workspace) else {
            continue;
        };
        let Ok((workspace, config)) = crate::rebased_workspace_config(state, workspace) else {
            continue;
        };
        let state_store =
            crate::state_store_for_parts(&workspace, &config, state.inner._ownership.clone());
        let completed = state_store
            .load_task_state(run_id)
            .await
            .ok()
            .and_then(|task| {
                task.execution_lifecycle.finalization.and_then(|record| {
                    (record.phase == FinalizationPhase::Completed)
                        .then_some(record.outcome)
                        .flatten()
                })
            })
            == Some(FinalOutcomeStatus::Success);
        if completed {
            match delivery.complete_attempt_agent(run_id.to_string()).await {
                Ok(true) => {}
                Ok(false) => continue,
                Err(error) => {
                    tracing::warn!(error = %error, "failed to restore Agent completion");
                    continue;
                }
            }
            let _ = delivery
                .set_attempt_status(
                    attempt.attempt_id,
                    DeliveryItemStatus::NeedsReview,
                    Some("recovered_completion".into()),
                    Some(
                        "Agent completion recovered. Inspect files and explicitly revalidate."
                            .into(),
                    ),
                )
                .await;
        }
    }
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/revalidate",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = DeliveryBatchActionRequest,
    responses((status = 200, description = "Revalidated current disk state without rerunning the Agent", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn revalidate_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<DeliveryBatchActionRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let request = super::routes::product_json(body)?;
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    // Keep the worktree lock, cancellation registration and idempotency write
    // alive even if the client disconnects during a long check.
    let supervisors = state.inner.supervisors.clone();
    supervisors
        .spawn(revalidate_attempt(state, worktree_id, request))
        .await
        .map_err(ApiError::internal)?
}

async fn revalidate_attempt(
    state: ApiState,
    worktree_id: String,
    request: DeliveryBatchActionRequest,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let _guard = action_lock(&state, &worktree_id).await;
    let delivery = store(&state)?;
    let worktree = delivery
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    let attempt = latest_attempt_for_worktree(&state, &worktree_id)
        .await?
        .ok_or_else(|| {
            delivery_conflict("ordinary worktree previews use their own check commands")
        })?;
    if attempt.agent_completed_at.is_none() {
        return Err(delivery_conflict(
            "the Agent run has no durable successful completion; retry the attempt instead of accepting unknown writes",
        )
        .into());
    }
    let scope = format!("delivery.revalidate:{}", attempt.id);
    let digest = request_digest(&(&worktree_id, &attempt.id, &request.idempotency_key))?;
    if let Some(operation) = delivery
        .get_operation(&scope, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(
                delivery_conflict("revalidation idempotency key has a different request").into(),
            );
        }
        return worktree_detail(&state, worktree).await.map(Json);
    }
    if !attempt.status.can_revalidate() {
        return Err(delivery_conflict("this delivery attempt cannot be revalidated").into());
    }
    ensure_idle(&state, &worktree).await?;
    validate_attempt_now(&state, &attempt.id).await?;
    delivery
        .put_operation(
            &scope,
            &request.idempotency_key,
            digest,
            "{\"completed\":true}",
        )
        .await?;
    let worktree = delivery
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    worktree_detail(&state, worktree).await.map(Json)
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct CompareDeliveryQuery {
    left: String,
    right: String,
}

#[utoipa::path(
    get,
    path = "/product/delivery-batches/compare",
    tag = "product",
    security(("BearerAuth" = [])),
    params(CompareDeliveryQuery),
    responses((status = 200, description = "Repository-aligned batch comparison", body = DeliveryCompareResponse))
)]
pub(crate) async fn compare_delivery_batches(
    State(state): State<ApiState>,
    Query(query): Query<CompareDeliveryQuery>,
) -> Result<Json<DeliveryCompareResponse>, ApiError> {
    let delivery = store(&state)?;
    let left = delivery
        .get_batch(&query.left)
        .await?
        .ok_or_else(|| ApiError::not_found("left delivery batch not found"))?;
    let right = delivery
        .get_batch(&query.right)
        .await?
        .ok_or_else(|| ApiError::not_found("right delivery batch not found"))?;
    let ids = left
        .items
        .iter()
        .chain(&right.items)
        .map(|item| item.workspace_id.clone())
        .collect::<BTreeSet<_>>();
    let mut rows = Vec::new();
    for workspace_id in ids {
        let left_item = left
            .items
            .iter()
            .find(|item| item.workspace_id == workspace_id)
            .cloned();
        let right_item = right
            .items
            .iter()
            .find(|item| item.workspace_id == workspace_id)
            .cloned();
        let workspace_name = right_item
            .as_ref()
            .or(left_item.as_ref())
            .map(|item| item.workspace_name.clone())
            .unwrap_or_default();
        rows.push(DeliveryCompareRow {
            workspace_id,
            workspace_name,
            left: left_item,
            right: right_item,
        });
    }
    Ok(Json(DeliveryCompareResponse {
        left_batch_id: left.id,
        right_batch_id: right.id,
        rows,
    }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ExportDeliveryQuery {
    #[serde(default = "default_export_format")]
    format: String,
}

fn default_export_format() -> String {
    "html".into()
}

#[utoipa::path(
    get,
    path = "/product/delivery-batches/{batch_id}/export",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("batch_id" = String, Path), ExportDeliveryQuery),
    responses((status = 200, description = "Self-contained offline HTML or structured JSON", content_type = "application/octet-stream"))
)]
pub(crate) async fn export_delivery_batch(
    State(state): State<ApiState>,
    Path(batch_id): Path<String>,
    Query(query): Query<ExportDeliveryQuery>,
) -> Result<Response, ApiError> {
    let delivery = store(&state)?;
    let batch = delivery
        .get_batch(&batch_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery batch not found"))?;
    let worktree_ids = batch
        .items
        .iter()
        .flat_map(|item| &item.attempts)
        .map(|attempt| attempt.worktree_id.clone())
        .collect::<BTreeSet<_>>();
    let mut worktrees = Vec::new();
    let mut previews = Vec::new();
    for id in worktree_ids {
        if let Some(worktree) = delivery.get_worktree(&id).await? {
            worktrees.push(worktree);
        }
        previews.extend(delivery.get_worktree_previews(&id).await?);
    }
    let mut validations = Vec::new();
    for attempt in batch.items.iter().flat_map(|item| &item.attempts) {
        validations.extend(delivery.list_attempt_validations(&attempt.id).await?);
    }
    let export = DeliveryBatchExport {
        schema_version: 1,
        generated_at: now(),
        batch,
        worktrees,
        previews,
        validations,
    };
    let (bytes, content_type, extension) = match query.format.as_str() {
        "html" => (
            render_delivery_batch_html(&export).into_bytes(),
            "text/html; charset=utf-8",
            "html",
        ),
        "json" => (
            delivery_batch_json(&export)?,
            "application/json; charset=utf-8",
            "json",
        ),
        _ => return Err(ApiError::bad_request("export format must be html or json")),
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!(
                "attachment; filename=\"rove-delivery-{}.{}\"",
                export.batch.id, extension
            ),
        )
        .body(axum::body::Body::from(bytes))
        .map_err(ApiError::internal)
}
