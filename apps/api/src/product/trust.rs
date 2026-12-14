//! Product workspace trust bound to executable configuration and credential authority.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use rove_app_bootstrap::{
    ProjectActivationState, ProjectTrustDecision, ProjectTrustRepository, ProviderCatalog,
    ProviderProfileId, capability_digest_map, provider_capability_selector_for_workspace,
};
use rove_foundation::root::{Workspace, WorkspaceKind};

use super::{
    ProductErrorCode, ProductProviderType, ProductStore, ProductStoreError,
    ProductTrustDecisionRequest, ProductTrustState, ProductTrustStatus, ProductWorkspaceId,
    ProductWorkspaceKind,
};
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/trust",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Server-owned workspace id")),
    responses(
        (status = 200, description = "Project trust state and safe capability summary", body = ProductTrustStatus),
        (status = 404, description = "Workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Workspace identity or trust store is invalid", body = ApiErrorResponse),
        (status = 500, description = "Project trust storage failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_project_trust(
    State(state): State<ApiState>,
    Path(workspace_id): Path<ProductWorkspaceId>,
) -> Result<Json<ProductTrustStatus>, ApiError> {
    let authority = state.project_trust()?;
    let store = state.product_store()?;
    let catalog = state.provider_catalog().await?;
    let workspace = store.get_workspace(&workspace_id).await?;
    let (root, kind) = open_workspace(&workspace)?;
    Ok(Json(
        trust_status(&authority, &store, &catalog, &workspace_id, &root, kind).await?,
    ))
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/trust",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Server-owned workspace id")),
    request_body = ProductTrustDecisionRequest,
    responses(
        (status = 200, description = "Durable project trust decision", body = ProductTrustStatus),
        (status = 400, description = "Invalid trust decision", body = ApiErrorResponse),
        (status = 404, description = "Workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Workspace identity or trust store is invalid", body = ApiErrorResponse),
        (status = 500, description = "Project trust storage failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn decide_project_trust(
    State(state): State<ApiState>,
    Path(workspace_id): Path<ProductWorkspaceId>,
    body: Result<Json<ProductTrustDecisionRequest>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ProductTrustStatus>, ApiError> {
    let request = super::routes::product_json(body)?;
    if request.capabilities.len() > super::MAX_PROJECT_TRUST_CAPABILITIES {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProjectTrustInvalidInput.as_str(),
            "project trust capability list is too large",
        ));
    }
    let authority = state.project_trust()?;
    let store = state.product_store()?;
    let catalog = state.provider_catalog().await?;
    let workspace = store.get_workspace(&workspace_id).await?;
    let (root, kind) = open_workspace(&workspace)?;
    let provider_selector =
        product_provider_capability_selector(&store, &catalog, &workspace_id, &root).await?;
    let all_digests = capability_digest_map(&root, None, Some(&provider_selector));
    let requested = selected_capability_digests(&request, all_digests)?;
    let previous = authority
        .resolve(&root, kind.clone(), &requested)
        .map_err(|_| ApiError::internal("project trust lookup failed"))?;
    let restricts_access = !matches!(request.decision, super::ProductTrustDecision::Grant)
        || previous.state == ProjectActivationState::Trusted;
    authority
        .decide(
            &root,
            kind.clone(),
            match request.decision {
                super::ProductTrustDecision::Grant => ProjectTrustDecision::Grant,
                super::ProductTrustDecision::Deny => ProjectTrustDecision::Deny,
                super::ProductTrustDecision::Revoke => ProjectTrustDecision::Revoke,
            },
            requested,
        )
        .map_err(|error| {
            ApiError::from(ProductStoreError::new(
                ProductErrorCode::ProjectTrustUnavailable,
                format!("project trust authority failed: {error}"),
            ))
        })?;
    if request.decision == super::ProductTrustDecision::Revoke {
        state.quarantine_workspace_jobs(&root).await;
    }
    if restricts_access && let Some(delivery) = state.inner.delivery.as_ref() {
        for worktree in delivery.list_worktrees().await? {
            if worktree.origin_workspace_id == workspace_id.to_string()
                && worktree.status.retains_worktree()
                && super::delivery::ensure_worktree_authority(&state, &worktree)
                    .await
                    .is_err()
            {
                state
                    .quarantine_workspace_jobs(std::path::Path::new(&worktree.worktree_path))
                    .await;
            }
        }
    }
    Ok(Json(
        trust_status(&authority, &store, &catalog, &workspace_id, &root, kind).await?,
    ))
}

fn selected_capability_digests(
    request: &ProductTrustDecisionRequest,
    all_digests: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, ApiError> {
    if request.capabilities.is_empty() {
        return Ok(match request.decision {
            super::ProductTrustDecision::Grant => all_digests,
            super::ProductTrustDecision::Deny | super::ProductTrustDecision::Revoke => {
                BTreeMap::new()
            }
        });
    }
    let mut selected = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for capability in &request.capabilities {
        let key = capability.as_str();
        if !seen.insert(key) {
            return Err(ApiError::bad_request_with_code(
                ProductErrorCode::ProjectTrustInvalidInput.as_str(),
                "project trust capability list contains duplicates",
            ));
        }
        let digest = all_digests.get(key).ok_or_else(|| {
            ApiError::bad_request_with_code(
                ProductErrorCode::ProjectTrustInvalidInput.as_str(),
                "unknown project trust capability",
            )
        })?;
        selected.insert(key.to_string(), digest.clone());
    }
    Ok(selected)
}

pub(crate) async fn resolve_product_workspace_trust(
    authority: &Arc<ProjectTrustRepository>,
    root: &std::path::Path,
    kind: WorkspaceKind,
    provider_selector: &str,
) -> Result<rove_app_bootstrap::ProjectTrustResolution, ApiError> {
    let digests = capability_digest_map(root, None, Some(provider_selector));
    authority.resolve(root, kind, &digests).map_err(|error| {
        ApiError::from(ProductStoreError::new(
            ProductErrorCode::ProjectTrustUnavailable,
            format!("project trust authority failed: {error}"),
        ))
    })
}

/// Map the product workspace kind onto the runtime workspace kind used by the
/// canonical Project Trust authority.
pub(crate) fn product_workspace_kind(kind: &super::ProductWorkspaceKind) -> WorkspaceKind {
    match kind {
        super::ProductWorkspaceKind::Folder => WorkspaceKind::Folder,
        super::ProductWorkspaceKind::Repo => WorkspaceKind::Repo,
    }
}

/// Decide whether a bounded workspace read is allowed.
///
/// Reads follow the same project-trust boundary as run creation: a revoked
/// root is denied everywhere (`lib.rs` denies revoked roots before starting a
/// job, and `decide_project_trust` quarantines the workspace's running jobs on
/// revoke). Without this check the file-browsing handlers were the one surface
/// where a revoked workspace stayed readable to any caller that passed the
/// global bearer/CORS gate.
///
/// Unlike run creation this does **not** fail closed when no Project Trust
/// authority is configured. A product workspace root is registered explicitly
/// by the user through the product surface, and the read path is already
/// bounded by the workspace root, the secret-name filter and the byte caps, so
/// refusing every read would remove a working boundary without adding one.
/// Where an authority *is* configured, its decision wins.
///
/// Only the activation state is consulted. Capability digests do not affect
/// `state` (see `resolve_project_trust_record`), so an empty map keeps this
/// call off the per-session provider selector that run creation needs.
pub(crate) async fn ensure_workspace_read_allowed(
    state: &ApiState,
    root: &std::path::Path,
    kind: WorkspaceKind,
) -> Result<(), ApiError> {
    let Ok(authority) = state.project_trust() else {
        return Ok(());
    };
    let trust = authority
        .resolve(root, kind, &BTreeMap::new())
        .map_err(|error| {
            ApiError::from(ProductStoreError::new(
                ProductErrorCode::ProjectTrustUnavailable,
                format!("project trust authority failed: {error}"),
            ))
        })?;
    if trust.state == ProjectActivationState::Revoked {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            "project trust was revoked for this workspace",
        ));
    }
    Ok(())
}

async fn trust_status(
    authority: &Arc<ProjectTrustRepository>,
    store: &Arc<dyn ProductStore>,
    catalog: &ProviderCatalog,
    workspace_id: &ProductWorkspaceId,
    root: &std::path::Path,
    kind: WorkspaceKind,
) -> Result<ProductTrustStatus, ApiError> {
    let provider_selector =
        product_provider_capability_selector(store, catalog, workspace_id, root).await?;
    let resolution =
        resolve_product_workspace_trust(authority, root, kind, &provider_selector).await?;
    Ok(ProductTrustStatus {
        workspace_id: workspace_id.clone(),
        state: activation_state_to_product(resolution.state),
        identity_digest: resolution.identity_digest,
        invalidated_capabilities: resolution.invalidated_capabilities,
        granted_capabilities: resolution.granted_capabilities.into_iter().collect(),
    })
}

pub(crate) async fn product_provider_capability_selector(
    store: &Arc<dyn ProductStore>,
    catalog: &ProviderCatalog,
    workspace_id: &ProductWorkspaceId,
    root: &std::path::Path,
) -> Result<String, ApiError> {
    let mut selectors = BTreeSet::new();
    selectors.insert(format!(
        "workspace_config:{}",
        provider_capability_selector_for_workspace(root)
    ));
    // Every session contributes to the digest, so this is one of the few reads
    // that must span the whole workspace rather than one page.
    for session in store.list_all_sessions(workspace_id).await? {
        let model_config = store.get_session_model_config(&session.id).await?;
        let selector = if let Some(profile_id) = &model_config.profile_id {
            let catalog_profile_id = ProviderProfileId::new(profile_id.to_string())
                .map_err(super::provider_catalog::catalog_error)?;
            match catalog.credential_authority_digest(&catalog_profile_id) {
                Ok(digest) => format!("profile={profile_id};identity={digest}"),
                Err(_) => {
                    let profile = store.get_provider_profile(profile_id).await?;
                    format!(
                        "profile={};type={};identity=unavailable",
                        profile.id,
                        product_provider_type_name(profile.provider_type),
                    )
                }
            }
        } else {
            continue;
        };
        selectors.insert(selector);
    }
    Ok(selectors.into_iter().collect::<Vec<_>>().join("|"))
}

fn product_provider_type_name(provider_type: ProductProviderType) -> &'static str {
    match provider_type {
        ProductProviderType::Openai => "openai",
        ProductProviderType::OpenaiResponses => "openai-responses",
        ProductProviderType::Anthropic => "anthropic",
        ProductProviderType::Ollama => "ollama",
        ProductProviderType::Fake => "fake",
    }
}

fn activation_state_to_product(state: ProjectActivationState) -> ProductTrustState {
    match state {
        ProjectActivationState::Unknown => ProductTrustState::Unknown,
        ProjectActivationState::Restricted => ProductTrustState::Restricted,
        ProjectActivationState::Trusted => ProductTrustState::Trusted,
        ProjectActivationState::Revoked => ProductTrustState::Revoked,
    }
}

fn open_workspace(
    workspace: &super::ProductWorkspace,
) -> Result<(std::path::PathBuf, WorkspaceKind), ApiError> {
    let opened = match workspace.kind {
        ProductWorkspaceKind::Folder => Workspace::open_folder(&workspace.canonical_root),
        ProductWorkspaceKind::Repo => Workspace::open_repo(&workspace.canonical_root),
    }
    .map_err(|error| {
        ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionWorkspaceMismatch.as_str(),
            format!("workspace identity is no longer valid: {error}"),
        )
    })?;
    Ok((opened.root, opened.kind))
}
