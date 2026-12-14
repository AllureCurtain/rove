//! Host-owned isolated worktrees, durable merge review, and plan routes.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path as FsPath, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use super::delivery_checks::DeliveryValidationRequest;
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use rove_app_bootstrap::{
    CAP_WORKSPACE_INSTRUCTIONS, ProjectActivationState, ProjectTrustDecision, capability_digest_map,
};
use rove_foundation::root::WorkspaceKind;
use rove_product_store::delivery_git as git;
use rove_product_store::delivery_git::{
    GitMergePreparation, GitMergePrepareOutcome, GitMergeRequest, GitPublishOutcome,
};
use rove_product_store::delivery_validation::capture_artifact_baseline;
use rove_product_store::{
    ApproveDeliveryMergeRequest, CleanupDeliveryWorktreeRequest, CreateDeliveryPreviewRequest,
    CreateIsolatedSessionRequest, DeliveryArtifactBaseline, DeliveryArtifactRule, DeliveryAttempt,
    DeliveryBatchActionRequest, DeliveryCheckRule, DeliveryItemStatus, DeliveryMergeIntent,
    DeliveryMergeIntentStatus, DeliveryPlan, DeliveryPlanInput, DeliveryPlansResponse,
    DeliveryPreview, DeliveryStore, DeliveryValidationReport, DeliveryValidationStatus,
    DeliveryWorktree, DeliveryWorktreeDetail, DeliveryWorktreeStatus, MAX_DELIVERY_CHECKS,
    MAX_PRODUCT_TEXT_BYTES, NewIsolatedSession, ProductApprovalPreference, ProductErrorCode,
    ProductSessionId, ProductSessionOutcome, ProductStoreError, ProductWorkspace,
    ProductWorkspaceId, ProductWorkspaceKind, delivery_conflict, delivery_invalid,
    delivery_not_found, validate_branch, validate_delivery_idempotency_key,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::trust::{product_provider_capability_selector, resolve_product_workspace_trust};
use crate::{ApiError, ApiState};

const CREATE_INTENT_SCOPE: &str = "delivery.worktree.create.intent";
const CREATE_COMPLETE_SCOPE: &str = "delivery.worktree.create.complete";
const MAX_PROJECT_OVERLAY_FILES: usize = 128;
const MAX_PROJECT_OVERLAY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CreationIntent {
    worktree_id: String,
    origin_workspace_id: String,
    title: Option<String>,
    target_branch: String,
    approval_policy: Option<ProductApprovalPreference>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CreationComplete {
    worktree_id: String,
}

pub(crate) fn store(state: &ApiState) -> Result<Arc<DeliveryStore>, ApiError> {
    state.inner.delivery.clone().ok_or_else(|| {
        ApiError::service_unavailable_with_code(
            "delivery_unavailable",
            "local delivery store is unavailable",
        )
    })
}

pub(crate) fn data_root(state: &ApiState) -> PathBuf {
    state
        .inner
        .product_store_path
        .parent()
        .unwrap_or_else(|| FsPath::new("."))
        .join("delivery")
}

fn worktree_checkout(state: &ApiState, id: &str) -> PathBuf {
    data_root(state).join("worktrees").join(id).join("checkout")
}

/// State readers can locate an archived session by its original server-owned
/// workspace identity after Git removes the checkout. Execution always opens
/// a real repository using `open_product_workspace`.
pub(crate) fn is_removed_checkout(config: &rove_app_bootstrap::AppConfig, root: &FsPath) -> bool {
    let path = config.product_sqlite_path();
    let Some(parent) = path.parent() else {
        return false;
    };
    let Ok(relative) = root.strip_prefix(parent.join("delivery/worktrees")) else {
        return false;
    };
    let mut components = relative.iter();
    components
        .next()
        .and_then(|id| id.to_str())
        .is_some_and(|id| id.parse::<ulid::Ulid>().is_ok())
        && components.next() == Some(std::ffi::OsStr::new("checkout"))
        && components.next().is_none()
        && matches!(root.try_exists(), Ok(false))
}

fn integration_checkout(state: &ApiState, id: &str) -> PathBuf {
    data_root(state)
        .join("worktrees")
        .join(id)
        .join("integration")
}

fn scratch_root(state: &ApiState) -> PathBuf {
    data_root(state).join("scratch")
}

pub(crate) fn request_digest<T: Serialize>(value: &T) -> Result<String, ApiError> {
    let encoded = serde_json::to_vec(value).map_err(ApiError::internal)?;
    Ok(format!("sha256:{:x}", Sha256::digest(encoded)))
}

pub(super) async fn blocking<T, F>(operation: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, ProductStoreError> + Send + 'static,
{
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| ApiError::internal("local delivery blocking task failed"))?
        .map_err(ApiError::from)
}

pub(crate) async fn action_lock(state: &ApiState, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = {
        let mut actions = state.inner.delivery_actions.lock().await;
        actions.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = actions.get(id).and_then(std::sync::Weak::upgrade) {
            lock
        } else {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            actions.insert(id.to_string(), Arc::downgrade(&lock));
            lock
        }
    };
    lock.lock_owned().await
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_workspace_id(value: &str) -> Result<ProductWorkspaceId, ApiError> {
    ProductWorkspaceId::from_str(value).map_err(|_| ApiError::bad_request("invalid workspace id"))
}

async fn validate_plan_workspaces(
    state: &ApiState,
    input: &DeliveryPlanInput,
) -> Result<(), ApiError> {
    for repository in &input.repositories {
        let id = parse_workspace_id(&repository.workspace_id)?;
        let workspace = state.product_store()?.get_workspace(&id).await?;
        if workspace.kind != ProductWorkspaceKind::Repo
            || store(state)?
                .get_worktree_by_workspace(id.to_string())
                .await?
                .is_some()
        {
            return Err(ApiError::bad_request(
                "delivery targets must be Git workspaces",
            ));
        }
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/product/delivery-plans",
    tag = "product",
    security(("BearerAuth" = [])),
    responses((status = 200, description = "Reusable local delivery plans", body = DeliveryPlansResponse))
)]
pub(crate) async fn list_delivery_plans(
    State(state): State<ApiState>,
) -> Result<Json<DeliveryPlansResponse>, ApiError> {
    Ok(Json(DeliveryPlansResponse {
        plans: store(&state)?.list_plans().await?,
    }))
}

#[utoipa::path(
    post,
    path = "/product/delivery-plans",
    tag = "product",
    security(("BearerAuth" = [])),
    request_body = DeliveryPlanInput,
    responses((status = 201, description = "Created delivery plan", body = DeliveryPlan))
)]
pub(crate) async fn create_delivery_plan(
    State(state): State<ApiState>,
    body: Result<Json<DeliveryPlanInput>, JsonRejection>,
) -> Result<(axum::http::StatusCode, Json<DeliveryPlan>), ApiError> {
    let input = super::routes::product_json(body)?;
    validate_plan_workspaces(&state, &input).await?;
    let plan = store(&state)?.create_plan(input).await?;
    state.notify_product_events();
    Ok((axum::http::StatusCode::CREATED, Json(plan)))
}

#[utoipa::path(
    get,
    path = "/product/delivery-plans/{plan_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("plan_id" = String, Path)),
    responses((status = 200, description = "Delivery plan", body = DeliveryPlan))
)]
pub(crate) async fn get_delivery_plan(
    State(state): State<ApiState>,
    Path(plan_id): Path<String>,
) -> Result<Json<DeliveryPlan>, ApiError> {
    let plan = store(&state)?
        .get_plan(plan_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery plan not found"))?;
    Ok(Json(plan))
}

#[utoipa::path(
    put,
    path = "/product/delivery-plans/{plan_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("plan_id" = String, Path)),
    request_body = DeliveryPlanInput,
    responses((status = 200, description = "Updated plan; existing batches are unchanged", body = DeliveryPlan))
)]
pub(crate) async fn update_delivery_plan(
    State(state): State<ApiState>,
    Path(plan_id): Path<String>,
    body: Result<Json<DeliveryPlanInput>, JsonRejection>,
) -> Result<Json<DeliveryPlan>, ApiError> {
    let input = super::routes::product_json(body)?;
    validate_plan_workspaces(&state, &input).await?;
    let plan = store(&state)?.update_plan(plan_id, input).await?;
    state.notify_product_events();
    Ok(Json(plan))
}

// A tracked file already came from the reviewed branch. Only import missing,
// ignored skill resources, never project config or uncommitted tracked edits.
fn copy_ignored_skills(origin: &FsPath, checkout: &FsPath) -> Result<(), ProductStoreError> {
    use rove_foundation::boundary::{
        resolve_workspace_read_path_without_links, resolve_workspace_write_path,
    };
    let unavailable = |_| delivery_invalid("cannot read or copy the workspace Skill");
    let mut pending = vec![PathBuf::from(".rove/skills")];
    if !origin.join(&pending[0]).try_exists().map_err(unavailable)? {
        return Ok(());
    }
    let mut count = 0;
    let mut remaining = MAX_PROJECT_OVERLAY_BYTES;
    while let Some(relative) = pending.pop() {
        let raw = relative
            .to_str()
            .ok_or_else(|| delivery_invalid("non-UTF-8 Skill path"))?;
        let source = resolve_workspace_read_path_without_links(origin, raw)
            .map_err(|_| delivery_invalid("invalid or linked workspace Skill"))?;
        let metadata = std::fs::symlink_metadata(&source).map_err(unavailable)?;
        if metadata.is_dir() {
            for entry in std::fs::read_dir(source).map_err(unavailable)? {
                count += 1;
                if count > MAX_PROJECT_OVERLAY_FILES {
                    return Err(delivery_invalid("workspace Skills exceed file limit"));
                }
                let name = entry.map_err(unavailable)?.file_name();
                if !name.to_string_lossy().starts_with(".env") {
                    pending.push(relative.join(name));
                }
            }
            continue;
        }
        if !metadata.is_file() || !git::is_ignored(origin, raw)? || !git::is_ignored(checkout, raw)?
        {
            continue;
        }
        #[cfg(unix)]
        if std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 {
            return Err(delivery_invalid("linked Skill resources are not copied"));
        }
        let target = resolve_workspace_write_path(checkout, raw)
            .map_err(|_| delivery_invalid("invalid or linked Skill destination"))?;
        if target.try_exists().map_err(unavailable)? {
            continue;
        }
        let mut data = Vec::new();
        std::fs::File::open(source)
            .map_err(unavailable)?
            .take(remaining as u64 + 1)
            .read_to_end(&mut data)
            .map_err(unavailable)?;
        remaining = remaining
            .checked_sub(data.len())
            .ok_or_else(|| delivery_invalid("workspace Skills exceed byte limit"))?;
        std::fs::create_dir_all(
            target
                .parent()
                .ok_or_else(|| delivery_invalid("invalid Skill destination"))?,
        )
        .map_err(unavailable)?;
        std::fs::File::create_new(target)
            .map_err(unavailable)?
            .write_all(&data)
            .map_err(unavailable)?;
    }
    Ok(())
}

pub(crate) async fn derive_project_trust(
    state: &ApiState,
    origin: &ProductWorkspace,
    execution: &ProductWorkspace,
) -> Result<(), ApiError> {
    let Some(authority) = state.inner.project_trust.clone() else {
        return Ok(());
    };
    let store = state.product_store()?;
    let catalog = state.provider_catalog().await?;
    let origin_selector =
        product_provider_capability_selector(&store, &catalog, &origin.id, &origin.canonical_root)
            .await?;
    let origin_digests =
        capability_digest_map(&origin.canonical_root, None, Some(&origin_selector));
    let origin_resolution = authority
        .resolve(&origin.canonical_root, WorkspaceKind::Repo, &origin_digests)
        .map_err(|_| ApiError::internal("origin project trust lookup failed"))?;
    let existing = authority
        .resolve(
            &execution.canonical_root,
            WorkspaceKind::Repo,
            &BTreeMap::new(),
        )
        .map_err(|_| ApiError::internal("isolated project trust lookup failed"))?;
    if existing.state != ProjectActivationState::Unknown {
        return Ok(());
    }
    if origin_resolution.state == ProjectActivationState::Revoked {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            "origin project trust is revoked",
        ));
    }
    if origin_resolution
        .granted_capabilities
        .contains(CAP_WORKSPACE_INSTRUCTIONS)
    {
        let execution_root = execution.canonical_root.clone();
        let origin_root = origin.canonical_root.clone();
        blocking(move || copy_ignored_skills(&origin_root, &execution_root)).await?;
    }
    let execution_selector = product_provider_capability_selector(
        &store,
        &catalog,
        &execution.id,
        &execution.canonical_root,
    )
    .await?;
    let digests = capability_digest_map(&execution.canonical_root, None, Some(&execution_selector));
    let granted = digests
        .into_iter()
        .filter(|(capability, digest)| {
            origin_resolution.granted_capabilities.contains(capability)
                && origin_digests.get(capability) == Some(digest)
                && !digest.starts_with("unavailable:")
        })
        .collect::<BTreeMap<_, _>>();
    let decision = if granted.is_empty() {
        ProjectTrustDecision::Deny
    } else {
        ProjectTrustDecision::Grant
    };
    authority
        .decide(
            &execution.canonical_root,
            WorkspaceKind::Repo,
            decision,
            granted,
        )
        .map_err(|error| {
            ApiError::from(ProductStoreError::new(
                ProductErrorCode::ProjectTrustUnavailable,
                format!("derived project trust failed: {error}"),
            ))
        })?;
    Ok(())
}

pub(crate) async fn ensure_worktree_authority(
    state: &ApiState,
    worktree: &DeliveryWorktree,
) -> Result<(), ApiError> {
    let product = state.product_store()?;
    let origin = product
        .get_workspace(&parse_workspace_id(&worktree.origin_workspace_id)?)
        .await?;
    let execution = product
        .get_workspace(&parse_workspace_id(&worktree.workspace_id)?)
        .await?;
    if origin.canonical_root != FsPath::new(&worktree.origin_root)
        || execution.canonical_root != FsPath::new(&worktree.worktree_path)
        || execution.canonical_root != worktree_checkout(state, &worktree.id)
    {
        return Err(delivery_conflict("isolated workspace roots changed").into());
    }
    let origin_root = origin.canonical_root.clone();
    let execution_root = execution.canonical_root.clone();
    let branch = worktree.worktree_branch.clone();
    blocking(move || git::verify_isolated_worktree(&origin_root, &execution_root, &branch)).await?;
    let authority = state.project_trust()?;
    let catalog = state.provider_catalog().await?;
    let origin_selector = product_provider_capability_selector(
        &product,
        &catalog,
        &origin.id,
        &origin.canonical_root,
    )
    .await?;
    let execution_selector = product_provider_capability_selector(
        &product,
        &catalog,
        &execution.id,
        &execution.canonical_root,
    )
    .await?;
    let origin_trust = resolve_product_workspace_trust(
        &authority,
        &origin.canonical_root,
        WorkspaceKind::Repo,
        &origin_selector,
    )
    .await?;
    let execution_trust = resolve_product_workspace_trust(
        &authority,
        &execution.canonical_root,
        WorkspaceKind::Repo,
        &execution_selector,
    )
    .await?;
    if origin_trust.state == ProjectActivationState::Revoked
        || execution_trust.state == ProjectActivationState::Revoked
        || !execution_trust
            .granted_capabilities
            .is_subset(&origin_trust.granted_capabilities)
    {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            "review origin and isolated project trust before continuing",
        ));
    }
    Ok(())
}

async fn create_isolated_session_internal(
    state: &ApiState,
    origin_workspace_id: &str,
    request: CreateIsolatedSessionRequest,
) -> Result<DeliveryWorktree, ApiError> {
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    validate_branch(&request.target_branch)?;
    if request.title.as_deref().is_some_and(|title| {
        title.trim().is_empty()
            || title.len() > MAX_PRODUCT_TEXT_BYTES
            || title.chars().any(char::is_control)
    }) {
        return Err(delivery_invalid("invalid isolated session title").into());
    }
    let _guard = action_lock(state, &format!("create:{}", request.idempotency_key)).await;
    let origin_id = parse_workspace_id(origin_workspace_id)?;
    let origin = state.product_store()?.get_workspace(&origin_id).await?;
    if origin.kind != ProductWorkspaceKind::Repo {
        return Err(ApiError::bad_request(
            "isolated sessions require a Git workspace",
        ));
    }
    let delivery = store(state)?;
    let digest = request_digest(&(&origin_workspace_id, &request))?;
    if let Some(operation) = delivery
        .get_operation(CREATE_COMPLETE_SCOPE, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(delivery_conflict(
                "isolated-session idempotency key has a different request",
            )
            .into());
        }
        let complete: CreationComplete =
            serde_json::from_str(&operation.response_json).map_err(ApiError::internal)?;
        if let Some(worktree) = delivery.get_worktree(complete.worktree_id).await? {
            return Ok(worktree);
        }
    }
    let intent = if let Some(operation) = delivery
        .get_operation(CREATE_INTENT_SCOPE, &request.idempotency_key)
        .await?
    {
        if operation.request_digest != digest {
            return Err(delivery_conflict(
                "isolated-session idempotency key has a different request",
            )
            .into());
        }
        serde_json::from_str::<CreationIntent>(&operation.response_json)
            .map_err(ApiError::internal)?
    } else {
        let intent = CreationIntent {
            worktree_id: ulid::Ulid::new().to_string(),
            origin_workspace_id: origin_workspace_id.to_string(),
            title: request.title.clone(),
            target_branch: request.target_branch.clone(),
            approval_policy: request.approval_policy,
        };
        let response = serde_json::to_string(&intent).map_err(ApiError::internal)?;
        let operation = delivery
            .put_operation(
                CREATE_INTENT_SCOPE,
                &request.idempotency_key,
                digest.clone(),
                response,
            )
            .await?;
        serde_json::from_str(&operation.response_json).map_err(ApiError::internal)?
    };
    super::trust::ensure_workspace_read_allowed(state, &origin.canonical_root, WorkspaceKind::Repo)
        .await?;
    let checkout = worktree_checkout(state, &intent.worktree_id);
    if checkout.starts_with(&origin.canonical_root)
        || delivery
            .get_worktree_by_workspace(origin.id.to_string())
            .await?
            .is_some()
    {
        return Err(delivery_invalid(
            "isolated sessions require an original Git workspace outside the delivery data root",
        )
        .into());
    }
    let private_branch = format!("rove/delivery/{}", intent.worktree_id.to_lowercase());
    let mut worktree = if let Some(existing) = delivery.get_worktree(&intent.worktree_id).await? {
        existing
    } else {
        let created = !checkout.try_exists().map_err(ApiError::internal)?;
        let origin_root = origin.canonical_root.clone();
        let path = checkout.clone();
        let branch = private_branch.clone();
        let target = intent.target_branch.clone();
        let base = blocking(move || {
            if created {
                git::create_isolated_worktree(&origin_root, &path, &branch, &target)
            } else {
                git::verify_isolated_worktree(&origin_root, &path, &branch)?;
                git::worktree_head(&path)
            }
        })
        .await?;
        let result = state
            .product_store()?
            .create_isolated_session(NewIsolatedSession {
                worktree_id: intent.worktree_id.clone(),
                origin_workspace_id: origin.id.clone(),
                checkout: checkout.clone(),
                title: intent.title.clone(),
                target_branch: intent.target_branch,
                base_commit: base,
                worktree_branch: private_branch.clone(),
                approval_policy: intent.approval_policy,
            })
            .await;
        if created && result.is_err() {
            let origin_root = origin.canonical_root.clone();
            let _ = blocking(move || {
                git::remove_isolated_worktree(&origin_root, &checkout, &private_branch, false)
            })
            .await;
        }
        result?
    };
    if worktree.status == DeliveryWorktreeStatus::Creating {
        let execution = state
            .product_store()?
            .get_workspace(&parse_workspace_id(&worktree.workspace_id)?)
            .await?;
        ensure_worktree_authority(state, &worktree).await?;
        derive_project_trust(state, &origin, &execution).await?;
        ensure_worktree_authority(state, &worktree).await?;
        let revision = worktree.revision;
        worktree.status = DeliveryWorktreeStatus::Active;
        worktree = delivery.update_worktree(worktree, revision).await?;
    }
    delivery
        .put_operation(
            CREATE_COMPLETE_SCOPE,
            &request.idempotency_key,
            digest,
            serde_json::to_string(&CreationComplete {
                worktree_id: worktree.id.clone(),
            })
            .map_err(ApiError::internal)?,
        )
        .await?;
    state.notify_product_events();
    Ok(worktree)
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/isolated-sessions",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = String, Path)),
    request_body = CreateIsolatedSessionRequest,
    responses((status = 201, description = "Created isolated session and worktree", body = DeliveryWorktree), (status = 200, description = "Idempotent replay", body = DeliveryWorktree))
)]
pub(crate) async fn create_isolated_session(
    State(state): State<ApiState>,
    Path(workspace_id): Path<String>,
    body: Result<Json<CreateIsolatedSessionRequest>, JsonRejection>,
) -> Result<(axum::http::StatusCode, Json<DeliveryWorktree>), ApiError> {
    let request = super::routes::product_json(body)?;
    let existed = store(&state)?
        .get_operation(CREATE_COMPLETE_SCOPE, &request.idempotency_key)
        .await?
        .is_some();
    let worktree = create_isolated_session_internal(&state, &workspace_id, request).await?;
    Ok((
        if existed {
            axum::http::StatusCode::OK
        } else {
            axum::http::StatusCode::CREATED
        },
        Json(worktree),
    ))
}

pub(crate) async fn latest_attempt_for_worktree(
    state: &ApiState,
    worktree_id: &str,
) -> Result<Option<DeliveryAttempt>, ApiError> {
    Ok(store(state)?
        .latest_attempt_for_worktree(worktree_id)
        .await?)
}

pub(crate) async fn worktree_detail(
    state: &ApiState,
    worktree: DeliveryWorktree,
) -> Result<DeliveryWorktreeDetail, ApiError> {
    let delivery = store(state)?;
    let attempt = latest_attempt_for_worktree(state, &worktree.id).await?;
    let merge_approved = delivery
        .get_merge_intent(&worktree.id)
        .await?
        .is_some_and(|intent| intent.status != DeliveryMergeIntentStatus::NeedsReview);
    let session_completed = match worktree.product_session_id.parse::<ProductSessionId>() {
        Ok(session_id) => {
            state
                .product_store()?
                .get_session_context(&session_id)
                .await?
                .session
                .last_outcome
                == Some(ProductSessionOutcome::Success)
        }
        Err(_) => false,
    };
    let agent_completed = attempt
        .as_ref()
        .is_some_and(|attempt| attempt.agent_completed_at.is_some())
        || (attempt.is_none() && session_completed);
    let can_revalidate = agent_completed
        && !merge_approved
        && attempt
            .as_ref()
            .is_some_and(|attempt| attempt.status.can_revalidate())
        && matches!(
            worktree.status,
            DeliveryWorktreeStatus::Active
                | DeliveryWorktreeStatus::AwaitingReview
                | DeliveryWorktreeStatus::NeedsReview
                | DeliveryWorktreeStatus::Conflicted
        );
    let latest_preview = delivery.latest_preview(&worktree.id).await?;
    let preview_validation = if attempt.is_none() {
        latest_preview.as_ref().and_then(|preview| {
            if preview.checks.is_empty() {
                return None;
            }
            let passed = preview
                .checks
                .iter()
                .all(|check| check.exit_code == Some(0) && check.failure_reason.is_none());
            Some(DeliveryValidationReport {
                id: format!("preview-validation:{}", preview.id),
                attempt_id: String::new(),
                status: if preview.checks.iter().any(|check| check.exit_code.is_none()) {
                    DeliveryValidationStatus::NeedsReview
                } else if passed {
                    DeliveryValidationStatus::Passed
                } else {
                    DeliveryValidationStatus::Failed
                },
                artifacts: Vec::new(),
                checks: preview.checks.clone(),
                failure_reasons: preview
                    .checks
                    .iter()
                    .filter_map(|check| check.failure_reason.clone())
                    .collect(),
                no_change: passed && preview.files.is_empty(),
                target_commit: preview.target_commit.clone(),
                worktree_head: preview.worktree_head.clone(),
                source_tree: preview.source_tree.clone(),
                started_at: preview.created_at.clone(),
                finished_at: preview.created_at.clone(),
            })
        })
    } else {
        None
    };
    Ok(DeliveryWorktreeDetail {
        latest_preview,
        latest_validation: attempt
            .as_ref()
            .and_then(|attempt| attempt.validation.clone())
            .or(preview_validation),
        agent_completed,
        is_batch: attempt.is_some(),
        can_revalidate,
        merge_approved,
        worktree,
    })
}

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/delivery-worktree",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("session_id" = String, Path)),
    responses((status = 200, description = "Session worktree detail", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn get_session_delivery_worktree(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let worktree = store(&state)?
        .get_worktree_by_session(session_id)
        .await?
        .ok_or_else(|| ApiError::not_found("session has no isolated worktree"))?;
    Ok(Json(worktree_detail(&state, worktree).await?))
}

#[utoipa::path(
    get,
    path = "/product/delivery-worktrees/{worktree_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    responses((status = 200, description = "Worktree detail", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn get_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let worktree = store(&state)?
        .get_worktree(worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    Ok(Json(worktree_detail(&state, worktree).await?))
}

#[utoipa::path(
    get,
    path = "/product/delivery-worktrees/{worktree_id}/previews/{preview_id}",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path), ("preview_id" = String, Path)),
    responses((status = 200, description = "Immutable historical preview", body = DeliveryPreview))
)]
pub(crate) async fn get_delivery_preview(
    State(state): State<ApiState>,
    Path((worktree_id, preview_id)): Path<(String, String)>,
) -> Result<Json<DeliveryPreview>, ApiError> {
    let preview = store(&state)?
        .get_preview(preview_id)
        .await?
        .filter(|preview| preview.worktree_id == worktree_id)
        .ok_or_else(|| ApiError::not_found("delivery preview not found"))?;
    Ok(Json(preview))
}

async fn capture(
    state: &ApiState,
    worktree: &DeliveryWorktree,
) -> Result<git::GitPreviewCapture, ApiError> {
    let origin = PathBuf::from(&worktree.origin_root);
    let root = PathBuf::from(&worktree.worktree_path);
    let scratch = scratch_root(state);
    let target = worktree.target_branch.clone();
    let base = worktree.base_commit.clone();
    blocking(move || git::capture_preview(&origin, &root, &scratch, &target, &base)).await
}

pub(crate) async fn capture_and_save_preview(
    state: &ApiState,
    worktree: &DeliveryWorktree,
    checks: Vec<DeliveryCheckRule>,
) -> Result<DeliveryPreview, ApiError> {
    ensure_worktree_authority(state, worktree).await?;
    let mut capture = capture(state, worktree).await?;
    let preview_id = ulid::Ulid::new().to_string();
    let check_report = if checks.is_empty() {
        None
    } else {
        let root = PathBuf::from(&worktree.worktree_path);
        let empty_baseline = BTreeMap::new();
        Some(
            super::delivery_checks::validate(
                state,
                worktree,
                DeliveryValidationRequest {
                    attempt_id: &preview_id,
                    worktree: &root,
                    artifacts: &[],
                    baseline: &empty_baseline,
                    checks: &checks,
                    source_changed: true,
                },
                state.inner.shutdown_token.clone(),
            )
            .await?,
        )
    };
    if check_report.is_some() {
        let after = self::capture(state, worktree).await?;
        if after.fingerprint != capture.fingerprint {
            return Err(ApiError::conflict_with_code(
                "delivery_stale_review",
                "files changed during validation, request a fresh preview",
            ));
        }
        capture = after;
    }
    let mut preview = DeliveryPreview {
        id: preview_id,
        worktree_id: worktree.id.clone(),
        target_commit: capture.target_commit,
        worktree_head: capture.worktree_head,
        source_tree: capture.source_tree,
        fingerprint: capture.fingerprint,
        files: capture.files,
        diff: capture.diff,
        diff_truncated: capture.diff_truncated,
        origin_changes: capture.origin_changes,
        merge_blockers: capture.merge_blockers,
        conflict_files: capture.conflict_files,
        checks: check_report.map_or_else(Vec::new, |report| report.checks),
        created_at: now(),
    };
    if preview.checks.is_empty()
        && let Some(previous) = store(state)?.latest_preview(&worktree.id).await?
        && previous.fingerprint == preview.fingerprint
    {
        preview.checks = previous.checks;
    }
    Ok(store(state)?.save_preview(preview).await?)
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/preview",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = CreateDeliveryPreviewRequest,
    responses((status = 201, description = "Captured content-bound preview and real checks", body = DeliveryPreview))
)]
pub(crate) async fn create_delivery_preview(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<CreateDeliveryPreviewRequest>, JsonRejection>,
) -> Result<(axum::http::StatusCode, Json<DeliveryPreview>), ApiError> {
    let request = super::routes::product_json(body)?;
    if request.check_commands.len() > MAX_DELIVERY_CHECKS
        || request.check_commands.iter().any(|check| {
            check.command.trim().is_empty()
                || check.command.len() > 32 * 1024
                || !(1..=3_600_000).contains(&check.timeout_ms)
        })
    {
        return Err(ApiError::bad_request("invalid preview check commands"));
    }
    let _guard = action_lock(&state, &worktree_id).await;
    let worktree = store(&state)?
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    if matches!(
        worktree.status,
        DeliveryWorktreeStatus::Creating
            | DeliveryWorktreeStatus::Cleaning
            | DeliveryWorktreeStatus::Synchronizing
            | DeliveryWorktreeStatus::Cleaned
            | DeliveryWorktreeStatus::Discarded
            | DeliveryWorktreeStatus::Delivered
            | DeliveryWorktreeStatus::Merging
            | DeliveryWorktreeStatus::MergeApproved
    ) {
        return Err(delivery_conflict("cleaned worktrees only expose historical evidence").into());
    }
    ensure_idle(&state, &worktree).await?;
    let preview = capture_and_save_preview(&state, &worktree, request.check_commands).await?;
    let mut updated = worktree.clone();
    updated.status = if !preview.conflict_files.is_empty() {
        DeliveryWorktreeStatus::Conflicted
    } else {
        DeliveryWorktreeStatus::AwaitingReview
    };
    updated.recovery_reason = None;
    store(&state)?
        .update_worktree(updated, worktree.revision)
        .await?;
    state.notify_product_events();
    Ok((axum::http::StatusCode::CREATED, Json(preview)))
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/synchronize",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = DeliveryBatchActionRequest,
    responses((status = 200, description = "Synchronized target into the isolated worktree", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn synchronize_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<DeliveryBatchActionRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let request = super::routes::product_json(body)?;
    validate_delivery_idempotency_key(&request.idempotency_key)?;
    let _guard = action_lock(&state, &worktree_id).await;
    let delivery = store(&state)?;
    let worktree = delivery
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    let scope = format!("delivery.sync:{worktree_id}");
    if delivery
        .get_operation(&scope, &request.idempotency_key)
        .await?
        .is_some()
    {
        return worktree_detail(&state, worktree).await.map(Json);
    }
    ensure_idle(&state, &worktree).await?;
    ensure_worktree_authority(&state, &worktree).await?;
    let origin = PathBuf::from(&worktree.origin_root);
    let branch = worktree.target_branch.clone();
    let target = blocking(move || git::target_commit(&origin, &branch)).await?;
    let mut syncing = worktree.clone();
    syncing.status = DeliveryWorktreeStatus::Synchronizing;
    let mut updated = delivery.update_worktree(syncing, worktree.revision).await?;
    let root = PathBuf::from(&worktree.worktree_path);
    let target_commit = target.clone();
    let revision = updated.revision;
    match blocking(move || git::synchronize_target(&root, &target_commit)).await {
        Ok(conflicts) if conflicts.is_empty() => {
            updated.base_commit = target;
            updated.status = DeliveryWorktreeStatus::Active;
            updated.recovery_reason = None;
        }
        Ok(conflicts) => {
            updated.status = DeliveryWorktreeStatus::Conflicted;
            updated.recovery_reason = Some(conflicts.join(", "));
        }
        Err(error) => {
            updated.status = DeliveryWorktreeStatus::NeedsReview;
            updated.recovery_reason =
                Some("target synchronization incomplete, inspect the isolated checkout".into());
            delivery.update_worktree(updated, revision).await?;
            return Err(error);
        }
    }
    let updated = delivery.update_worktree(updated, revision).await?;
    delivery
        .put_operation(
            &scope,
            &request.idempotency_key,
            request_digest(&worktree_id)?,
            "{}",
        )
        .await?;
    state.notify_product_events();
    Ok(Json(worktree_detail(&state, updated).await?))
}

async fn worktree_has_active_job(state: &ApiState, worktree: &DeliveryWorktree) -> bool {
    let records = state
        .inner
        .jobs
        .read()
        .await
        .values()
        .filter(|record| record.workspace.root == FsPath::new(&worktree.worktree_path))
        .cloned()
        .collect::<Vec<_>>();
    for record in records {
        if !crate::is_terminal(&*record.status.lock().await) {
            return true;
        }
    }
    false
}

pub(super) async fn ensure_idle(
    state: &ApiState,
    worktree: &DeliveryWorktree,
) -> Result<(), ApiError> {
    if !matches!(
        worktree.status,
        DeliveryWorktreeStatus::Active
            | DeliveryWorktreeStatus::Conflicted
            | DeliveryWorktreeStatus::AwaitingReview
            | DeliveryWorktreeStatus::NeedsReview
    ) || worktree.delivered_commit.is_some()
        || worktree_has_active_job(state, worktree).await
    {
        return Err(delivery_conflict("worktree is busy or closed").into());
    }
    if let Some(intent) = store(state)?.get_merge_intent(&worktree.id).await?
        && intent.status != DeliveryMergeIntentStatus::NeedsReview
    {
        return Err(delivery_conflict("reconcile the recorded merge before continuing").into());
    }
    if let Some(attempt) = latest_attempt_for_worktree(state, &worktree.id).await?
        && matches!(
            attempt.status,
            DeliveryItemStatus::Pending
                | DeliveryItemStatus::WaitingPilot
                | DeliveryItemStatus::Dispatched
                | DeliveryItemStatus::Running
                | DeliveryItemStatus::WaitingApproval
                | DeliveryItemStatus::Validating
                | DeliveryItemStatus::Stopping
        )
    {
        return Err(delivery_conflict("wait for or stop the active batch attempt").into());
    }
    Ok(())
}

fn merge_parts(intent: &DeliveryMergeIntent) -> Result<(String, String, String), ApiError> {
    let target: serde_json::Value =
        serde_json::from_str(&intent.target_json).map_err(ApiError::internal)?;
    let source: serde_json::Value =
        serde_json::from_str(&intent.source_json).map_err(ApiError::internal)?;
    let branch = target["branch"].as_str().unwrap_or_default().to_string();
    let previous = target["previous"].as_str().unwrap_or_default().to_string();
    let tree = source["tree"].as_str().unwrap_or_default().to_string();
    if branch.is_empty() || previous.is_empty() || tree.is_empty() {
        return Err(ApiError::internal("merge intent evidence is incomplete"));
    }
    Ok((branch, previous, tree))
}

async fn publish_recorded_merge(
    state: &ApiState,
    worktree: &DeliveryWorktree,
) -> Result<GitPublishOutcome, ApiError> {
    let delivery = store(state)?;
    let intent = delivery
        .get_merge_intent(&worktree.id)
        .await?
        .ok_or_else(|| delivery_not_found("merge intent not found"))?;
    match intent.status {
        DeliveryMergeIntentStatus::Finished => return Ok(GitPublishOutcome::Delivered),
        DeliveryMergeIntentStatus::NeedsReview => {
            return Err(delivery_conflict("review a new preview before merging").into());
        }
        _ => {}
    }
    ensure_worktree_authority(state, worktree).await?;
    let (branch, previous, tree) = merge_parts(&intent)?;
    let preview = delivery
        .get_preview(&intent.preview_id)
        .await?
        .ok_or_else(|| delivery_conflict("missing approved merge preview"))?;
    if preview.worktree_id != worktree.id
        || preview.fingerprint != intent.preview_fingerprint
        || preview.target_commit != previous
        || preview.source_tree != tree
        || branch != worktree.target_branch
    {
        return Ok(GitPublishOutcome::NeedsReview(
            "recorded branch or content differs from approval".into(),
        ));
    }
    let origin = PathBuf::from(&worktree.origin_root);
    let checkout = PathBuf::from(&worktree.worktree_path);
    let integration = integration_checkout(state, &worktree.id);
    let recorded = intent.delivered_commit.clone();
    let evidence = blocking(move || {
        let commit = match recorded {
            Some(commit) => commit,
            None => git::worktree_head(&integration)?,
        };
        if git::commit_tree(&origin, &commit)? != tree {
            return Err(delivery_conflict(
                "merge tree differs from reviewed content",
            ));
        }
        if commit == previous {
            return Ok(None);
        }
        let source_commit = git::worktree_head(&checkout)?;
        if git::commit_parents(&origin, &commit)? != [previous.clone(), source_commit.clone()]
            || git::commit_tree(&origin, &source_commit)? != tree
        {
            return Err(delivery_conflict(
                "merge parents or source tree differ from approved evidence",
            ));
        }
        let changed_files = git::changed_paths_between(&origin, &previous, &commit)?;
        Ok(Some(GitMergePreparation {
            target_previous: previous,
            source_commit,
            merge_commit: commit,
            changed_files,
        }))
    })
    .await?;
    let outcome = if let Some(preparation) = evidence {
        if intent.delivered_commit.is_none() {
            delivery
                .record_merge_commit(&worktree.id, preparation.merge_commit.clone())
                .await?;
        }
        let origin = PathBuf::from(&worktree.origin_root);
        let branch = worktree.target_branch.clone();
        blocking(move || git::publish_merge(&origin, &branch, &preparation)).await?
    } else {
        if intent.delivered_commit.is_none() {
            delivery
                .record_merge_commit(&worktree.id, preview.target_commit.clone())
                .await?;
        }
        let origin = PathBuf::from(&worktree.origin_root);
        let branch = worktree.target_branch.clone();
        blocking(move || {
            let current = git::target_commit(&origin, &branch)?;
            git::published_in_history(&origin, &preview.target_commit, &current)
        })
        .await?
    };
    if outcome == GitPublishOutcome::Delivered {
        store(state)?
            .finish_merge_intent_idempotent(&worktree.id)
            .await?;
        let integration = integration_checkout(state, &worktree.id);
        let origin = PathBuf::from(&worktree.origin_root);
        let _ = blocking(move || git::remove_integration_worktree(&origin, &integration)).await;
    }
    Ok(outcome)
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/merge",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = ApproveDeliveryMergeRequest,
    responses((status = 200, description = "Approved preview and reconciled target publication", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn merge_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<ApproveDeliveryMergeRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    let request = super::routes::product_json(body)?;
    let _guard = action_lock(&state, &worktree_id).await;
    let delivery = store(&state)?;
    let worktree = delivery
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    if worktree_has_active_job(&state, &worktree).await {
        return Err(delivery_conflict("stop the session turn before merging").into());
    }
    let preview = delivery
        .get_preview(&request.preview_id)
        .await?
        .filter(|preview| preview.worktree_id == worktree_id)
        .ok_or_else(|| ApiError::not_found("delivery preview not found"))?;
    if preview.fingerprint != request.preview_fingerprint
        || !preview.merge_blockers.is_empty()
        || !preview.conflict_files.is_empty()
        || preview
            .checks
            .iter()
            .any(|check| check.failure_reason.is_some() || check.exit_code != Some(0))
    {
        return Err(delivery_conflict("preview is not eligible for merge approval").into());
    }
    if let Some(existing) = delivery.get_merge_intent(&worktree_id).await?
        && existing.status != DeliveryMergeIntentStatus::NeedsReview
    {
        if existing.preview_id != preview.id || existing.preview_fingerprint != preview.fingerprint
        {
            return Err(delivery_conflict("a different merge intent is already active").into());
        }
        reconcile_merge(&state, &worktree).await?;
        let latest = delivery
            .get_worktree(&worktree_id)
            .await?
            .unwrap_or(worktree);
        return worktree_detail(&state, latest).await.map(Json);
    }
    ensure_idle(&state, &worktree).await?;
    if !delivery
        .latest_preview(&worktree.id)
        .await?
        .is_some_and(|latest| latest.id == preview.id)
    {
        return Err(ApiError::conflict_with_code(
            "delivery_stale_review",
            "review the latest preview before merging",
        ));
    }
    if worktree.base_commit != preview.target_commit {
        return Err(ApiError::conflict_with_code(
            "delivery_stale_review",
            "synchronize the target and review a fresh preview before merging",
        ));
    }
    let current = capture_and_save_preview(&state, &worktree, Vec::new()).await?;
    if current.fingerprint != preview.fingerprint
        || !current.merge_blockers.is_empty()
        || !current.conflict_files.is_empty()
    {
        return Err(ApiError::conflict_with_code(
            "delivery_stale_review",
            "target or isolated files changed; review a fresh preview",
        ));
    }
    let attempt = latest_attempt_for_worktree(&state, &worktree_id).await?;
    if let Some(attempt) = attempt.as_ref() {
        if !matches!(
            attempt.status,
            DeliveryItemStatus::AwaitingReview | DeliveryItemStatus::NoChange
        ) || attempt.agent_completed_at.is_none()
            || !attempt.validation.as_ref().is_some_and(|validation| {
                validation.status == DeliveryValidationStatus::Passed
                    && validation.source_tree == preview.source_tree
                    && validation.target_commit == preview.target_commit
                    && validation.worktree_head == preview.worktree_head
            })
        {
            return Err(delivery_conflict(
                "validate the current disk state successfully before merging",
            )
            .into());
        }
        delivery
            .set_attempt_preview(attempt.id.clone(), preview.id.clone())
            .await?;
    }
    let intent = DeliveryMergeIntent::new(
        worktree.id.clone(),
        preview.id.clone(),
        preview.fingerprint.clone(),
        attempt.as_ref().map(|attempt| attempt.id.clone()),
        serde_json::to_string(&serde_json::json!({
            "branch": worktree.target_branch,
            "previous": preview.target_commit,
        }))
        .map_err(ApiError::internal)?,
        serde_json::to_string(&serde_json::json!({
            "tree": preview.source_tree,
            "base": worktree.base_commit,
            "head": preview.worktree_head,
        }))
        .map_err(ApiError::internal)?,
    );
    delivery.start_merge_intent(intent).await?;
    let origin = PathBuf::from(&worktree.origin_root);
    let root = PathBuf::from(&worktree.worktree_path);
    let integration = integration_checkout(&state, &worktree.id);
    let scratch = scratch_root(&state);
    let target = worktree.target_branch.clone();
    let base = worktree.base_commit.clone();
    let expected_target = preview.target_commit.clone();
    let expected_tree = preview.source_tree.clone();
    let prepared = blocking(move || {
        git::prepare_merge(&GitMergeRequest {
            origin: &origin,
            worktree: &root,
            integration: &integration,
            scratch: &scratch,
            target_branch: &target,
            base_commit: &base,
            expected_target: &expected_target,
            expected_source_tree: &expected_tree,
        })
    })
    .await;
    match prepared {
        Err(error) => {
            mark_for_review(
                &delivery,
                &worktree.id,
                "merge preparation incomplete, review a fresh preview".into(),
            )
            .await?;
            return Err(error);
        }
        Ok(GitMergePrepareOutcome::NoChange) => {
            delivery
                .record_merge_commit(&worktree.id, preview.target_commit.clone())
                .await?;
            reconcile_merge(&state, &worktree).await?;
        }
        Ok(GitMergePrepareOutcome::Conflict(files)) => {
            delivery.mark_merge_needs_review(&worktree.id).await?;
            let mut conflicted = worktree.clone();
            conflicted.status = DeliveryWorktreeStatus::Conflicted;
            conflicted.recovery_reason = Some(files.join(", "));
            delivery
                .update_worktree(conflicted, worktree.revision + 1)
                .await?;
        }
        Ok(GitMergePrepareOutcome::Ready(preparation)) => {
            delivery
                .record_merge_commit(&worktree.id, preparation.merge_commit)
                .await?;
            reconcile_merge(&state, &worktree).await?;
        }
    }
    state.notify_product_events();
    let latest = delivery
        .get_worktree(&worktree.id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    Ok(Json(worktree_detail(&state, latest).await?))
}

async fn mark_for_review(
    delivery: &DeliveryStore,
    id: &str,
    reason: String,
) -> Result<(), ApiError> {
    if let Some(intent) = delivery.get_merge_intent(id).await? {
        if intent.status == DeliveryMergeIntentStatus::Finished {
            return Ok(());
        }
        if intent.delivered_commit.is_none() {
            delivery.mark_merge_needs_review(id).await?;
        }
    }
    let mut latest = delivery
        .get_worktree(id)
        .await?
        .ok_or_else(|| ApiError::not_found("worktree not found"))?;
    let revision = latest.revision;
    latest.status = DeliveryWorktreeStatus::NeedsReview;
    latest.recovery_reason = Some(reason);
    delivery.update_worktree(latest, revision).await?;
    Ok(())
}

async fn reconcile_merge(state: &ApiState, worktree: &DeliveryWorktree) -> Result<(), ApiError> {
    let delivery = store(state)?;
    let intent = delivery
        .get_merge_intent(&worktree.id)
        .await?
        .ok_or_else(|| delivery_not_found("merge intent not found"))?;
    if matches!(
        intent.status,
        DeliveryMergeIntentStatus::Finished | DeliveryMergeIntentStatus::NeedsReview
    ) {
        return Ok(());
    }
    match publish_recorded_merge(state, worktree).await {
        Ok(GitPublishOutcome::Delivered) => {}
        Ok(GitPublishOutcome::TargetDiverged) => {
            delivery
                .retire_diverged_merge(&worktree.id, intent.id)
                .await?;
        }
        Ok(GitPublishOutcome::NeedsReview(reason)) => {
            mark_for_review(&delivery, &worktree.id, reason).await?
        }
        Err(error) => {
            mark_for_review(
                &delivery,
                &worktree.id,
                "merge recovery incomplete, inspect recorded evidence".into(),
            )
            .await?;
            return Err(error);
        }
    }
    state.notify_product_events();
    Ok(())
}

pub(crate) async fn recover_merge_intents(state: &ApiState) {
    let Ok(delivery) = store(state) else { return };
    let Ok(worktrees) = delivery.list_worktrees().await else {
        return;
    };
    for worktree in worktrees {
        if !matches!(
            worktree.status,
            DeliveryWorktreeStatus::Merging
                | DeliveryWorktreeStatus::MergeApproved
                | DeliveryWorktreeStatus::NeedsReview
        ) {
            continue;
        }
        let _guard = action_lock(state, &worktree.id).await;
        if let Ok(Some(intent)) = delivery.get_merge_intent(&worktree.id).await
            && matches!(
                intent.status,
                DeliveryMergeIntentStatus::Merging | DeliveryMergeIntentStatus::CommitRecorded
            )
            && let Err(error) = reconcile_merge(state, &worktree).await
        {
            tracing::warn!(worktree_id = %worktree.id, code = ?error.code, "merge evidence requires review");
        }
    }
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/recover",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = DeliveryBatchActionRequest,
    responses((status = 200, description = "Reconciled durable intent, Git and origin evidence", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn recover_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<DeliveryBatchActionRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    validate_delivery_idempotency_key(&super::routes::product_json(body)?.idempotency_key)?;
    let _guard = action_lock(&state, &worktree_id).await;
    let worktree = store(&state)?
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    reconcile_merge(&state, &worktree).await?;
    let latest = store(&state)?
        .get_worktree(&worktree_id)
        .await?
        .unwrap_or(worktree);
    Ok(Json(worktree_detail(&state, latest).await?))
}

async fn cleanup_delivery(
    state: &ApiState,
    worktree_id: String,
    request: CleanupDeliveryWorktreeRequest,
    discard: bool,
) -> Result<DeliveryWorktreeDetail, ApiError> {
    let _guard = action_lock(state, &worktree_id).await;
    let delivery = store(state)?;
    let worktree = delivery
        .get_worktree(&worktree_id)
        .await?
        .ok_or_else(|| ApiError::not_found("delivery worktree not found"))?;
    let requested_status = if discard {
        DeliveryWorktreeStatus::Discarded
    } else {
        DeliveryWorktreeStatus::Cleaned
    };
    if worktree.status == requested_status {
        return worktree_detail(state, worktree).await;
    }
    if discard && !request.acknowledge_unmerged_changes {
        return Err(delivery_conflict(
            "discarding unmerged work requires explicit acknowledgement",
        )
        .into());
    }
    let action = if discard { "discarding" } else { "cleaning" };
    let resuming = worktree.status == DeliveryWorktreeStatus::Cleaning
        && worktree.cleanup_status.as_deref() == Some(action);
    if !resuming {
        if discard {
            ensure_idle(state, &worktree).await?;
        } else if worktree.status != DeliveryWorktreeStatus::Delivered
            || worktree_has_active_job(state, &worktree).await
        {
            return Err(
                delivery_conflict("only delivered worktrees can be cleaned as delivered").into(),
            );
        }
    }
    let root = PathBuf::from(&worktree.worktree_path);
    if root != worktree_checkout(state, &worktree.id) {
        return Err(delivery_conflict("registered worktree root changed").into());
    }
    let exists = root.try_exists().map_err(ApiError::internal)?;
    if !resuming || exists {
        ensure_worktree_authority(state, &worktree).await?;
        if discard {
            capture_and_save_preview(state, &worktree, Vec::new()).await?;
        } else {
            let intent = delivery
                .get_merge_intent(&worktree.id)
                .await?
                .filter(|intent| intent.status == DeliveryMergeIntentStatus::Finished)
                .ok_or_else(|| delivery_conflict("delivered worktree has no merge evidence"))?;
            let (_, _, approved_tree) = merge_parts(&intent)?;
            let root_for_tree = root.clone();
            let base = worktree.base_commit.clone();
            let scratch = scratch_root(state);
            let actual_tree =
                blocking(move || git::source_tree(&root_for_tree, &base, &scratch)).await?;
            if actual_tree != approved_tree {
                return Err(delivery_conflict("delivered worktree changed after merge review; preserve it until the extra changes are resolved").into());
            }
        }
    }
    let mut cleaned = worktree.clone();
    if !resuming {
        cleaned.status = DeliveryWorktreeStatus::Cleaning;
        cleaned.cleanup_status = Some(action.into());
        cleaned = delivery.update_worktree(cleaned, worktree.revision).await?;
    }
    {
        let origin = PathBuf::from(&worktree.origin_root);
        let branch = worktree.worktree_branch.clone();
        let root_for_remove = root.clone();
        let integration = integration_checkout(state, &worktree.id);
        blocking(move || {
            git::remove_isolated_worktree(&origin, &root_for_remove, &branch, discard)?;
            git::remove_integration_worktree(&origin, &integration)
        })
        .await?;
    }
    let revision = cleaned.revision;
    cleaned.status = if discard {
        DeliveryWorktreeStatus::Discarded
    } else {
        DeliveryWorktreeStatus::Cleaned
    };
    cleaned.cleanup_status = Some(
        if discard {
            "discarded_with_evidence"
        } else {
            "delivered_cleaned"
        }
        .into(),
    );
    let cleaned = delivery.update_worktree(cleaned, revision).await?;
    state.notify_product_events();
    worktree_detail(state, cleaned).await
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/cleanup",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = CleanupDeliveryWorktreeRequest,
    responses((status = 200, description = "Removed delivered execution files and retained history", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn cleanup_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<CleanupDeliveryWorktreeRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    cleanup_delivery(
        &state,
        worktree_id,
        super::routes::product_json(body)?,
        false,
    )
    .await
    .map(Json)
}

#[utoipa::path(
    post,
    path = "/product/delivery-worktrees/{worktree_id}/discard",
    tag = "product",
    security(("BearerAuth" = [])),
    params(("worktree_id" = String, Path)),
    request_body = CleanupDeliveryWorktreeRequest,
    responses((status = 200, description = "Explicitly discarded unmerged work and retained evidence", body = DeliveryWorktreeDetail))
)]
pub(crate) async fn discard_delivery_worktree(
    State(state): State<ApiState>,
    Path(worktree_id): Path<String>,
    body: Result<Json<CleanupDeliveryWorktreeRequest>, JsonRejection>,
) -> Result<Json<DeliveryWorktreeDetail>, ApiError> {
    cleanup_delivery(
        &state,
        worktree_id,
        super::routes::product_json(body)?,
        true,
    )
    .await
    .map(Json)
}

pub(crate) async fn artifact_baseline_for_attempt(
    worktree: &DeliveryWorktree,
    rules: &[DeliveryArtifactRule],
) -> Result<BTreeMap<String, DeliveryArtifactBaseline>, ApiError> {
    capture_artifact_baseline(FsPath::new(&worktree.worktree_path), rules)
        .await
        .map_err(ApiError::from)
}

pub(crate) async fn isolated_session_for_batch(
    state: &ApiState,
    origin_workspace_id: &str,
    title: String,
    target_branch: String,
    approval_policy: Option<ProductApprovalPreference>,
    idempotency_key: String,
) -> Result<DeliveryWorktree, ApiError> {
    create_isolated_session_internal(
        state,
        origin_workspace_id,
        CreateIsolatedSessionRequest {
            title: Some(title),
            target_branch,
            approval_policy,
            idempotency_key,
        },
    )
    .await
}

pub(crate) async fn validate_session_can_accept_message(
    state: &ApiState,
    session_id: &ProductSessionId,
) -> Result<(), ApiError> {
    let Some(worktree) = store(state)?
        .get_worktree_by_session(session_id.to_string())
        .await?
    else {
        return Ok(());
    };
    if matches!(
        worktree.status,
        DeliveryWorktreeStatus::Creating
            | DeliveryWorktreeStatus::Cleaning
            | DeliveryWorktreeStatus::Synchronizing
            | DeliveryWorktreeStatus::Cleaned
            | DeliveryWorktreeStatus::Discarded
            | DeliveryWorktreeStatus::Delivered
            | DeliveryWorktreeStatus::Merging
            | DeliveryWorktreeStatus::MergeApproved
    ) {
        return Err(delivery_conflict(
            "this delivery session is closed; create a new isolated session",
        )
        .into());
    }
    if let Some(attempt) = latest_attempt_for_worktree(state, &worktree.id).await?
        && matches!(
            attempt.status,
            DeliveryItemStatus::AwaitingReview | DeliveryItemStatus::NoChange
        )
    {
        return Err(
            delivery_conflict("accepted batch work requires an explicit new attempt").into(),
        );
    }
    Ok(())
}
