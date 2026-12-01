use std::io::ErrorKind;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use rove_state::memory::admission::{MemorySourceKind, MemoryStatus};
use rove_state::memory::durable::{MemoryScope, MemoryType};
use rove_state::memory::management::{
    ManagedMemorySource, ManagedMemoryTopicInfo, ManagedMemoryTopicWrite, MemoryTopicDeleteOutcome,
    create_memory_topic_for_product_sync, delete_memory_topic_for_product_sync,
    is_valid_memory_topic_slug, list_memory_topics_for_product_sync,
    read_memory_topic_for_product_sync, update_memory_topic_for_product_sync,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::*;
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ProductMemoryWorkspaceQuery {
    /// Server-owned product workspace identity. Client paths are never accepted.
    pub workspace_id: ProductWorkspaceId,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListProductMemoryTopicsQuery {
    /// Server-owned product workspace identity. Client paths are never accepted.
    pub workspace_id: ProductWorkspaceId,
    /// Case-insensitive match against topic slug, title, or description.
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub memory_type: Option<ProductMemoryType>,
    #[serde(default)]
    pub scope: Option<ProductMemoryScope>,
    #[serde(default)]
    pub source: Option<ProductMemorySource>,
}

#[utoipa::path(
    get,
    path = "/product/memory/topics",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ListProductMemoryTopicsQuery),
    responses(
        (status = 200, description = "Bounded durable memory topic catalog", body = ProductMemoryTopicsResponse),
        (status = 400, description = "Missing or invalid product workspace id", body = ApiErrorResponse),
        (status = 404, description = "Product workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Memory path or catalog is outside the selected workspace, unsafe, or corrupt", body = ApiErrorResponse),
        (status = 500, description = "Memory catalog read failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn list_product_memory_topics(
    State(state): State<ApiState>,
    query: Result<Query<ListProductMemoryTopicsQuery>, QueryRejection>,
) -> Result<Json<ProductMemoryTopicsResponse>, ApiError> {
    let Query(query) = query.map_err(|_| invalid_product_memory_query())?;
    let search = product_memory_search_query(query.q)?;
    let memory_dir = product_memory_dir(&state, &query.workspace_id).await?;
    let user_dir = product_user_memory_dir(&state);
    let topics = tokio::task::spawn_blocking(move || {
        // Operator listing composes both stores: user-scope candidates must
        // be visible for confirmation or the user-store admission loop never
        // closes. Workspace shadows by slug, matching recall composition.
        let mut topics = list_memory_topics_for_product_sync(&memory_dir)?;
        if let Some(user_dir) = user_dir {
            let user_enabled =
                rove_state::memory::store::sqlite_memory_enabled(&user_dir).unwrap_or(false);
            if user_enabled && let Ok(user_topics) = list_memory_topics_for_product_sync(&user_dir)
            {
                let taken: std::collections::HashSet<String> =
                    topics.iter().map(|topic| topic.slug.clone()).collect();
                topics.extend(
                    user_topics
                        .into_iter()
                        .filter(|topic| !taken.contains(&topic.slug)),
                );
            }
        }
        Ok::<_, std::io::Error>(topics)
    })
    .await
    .map_err(|_| product_memory_internal())?
    .map_err(map_memory_io_error)?;
    let topics = topics
        .into_iter()
        .filter(|topic| is_valid_memory_topic_slug(&topic.slug))
        .map(product_memory_topic)
        .filter(|topic| {
            query
                .memory_type
                .is_none_or(|memory_type| topic.memory_type == memory_type)
                && query.scope.is_none_or(|scope| topic.scope == scope)
                && query.source.is_none_or(|source| topic.source == source)
                && search.as_ref().is_none_or(|search| {
                    topic.slug.to_lowercase().contains(search)
                        || topic.title.to_lowercase().contains(search)
                        || topic.description.to_lowercase().contains(search)
                })
        })
        .collect::<Vec<_>>();
    let total = topics.len();
    Ok(Json(ProductMemoryTopicsResponse { topics, total }))
}

#[utoipa::path(
    post,
    path = "/product/memory/topics",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ProductMemoryWorkspaceQuery),
    request_body = CreateProductMemoryTopicRequest,
    responses(
        (status = 201, description = "Durable memory topic created", body = ProductMemoryTopicContentResponse),
        (status = 400, description = "Invalid workspace query or memory topic body", body = ApiErrorResponse),
        (status = 404, description = "Product workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Memory topic already exists or memory storage is unsafe or corrupt", body = ApiErrorResponse),
        (status = 500, description = "Memory topic creation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn create_product_memory_topic(
    State(state): State<ApiState>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
    body: Result<Json<CreateProductMemoryTopicRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductMemoryTopicContentResponse>), ApiError> {
    let Query(query) = product_memory_query(query)?;
    let request = super::routes::product_json(body)?;
    validate_product_memory_slug(&request.slug)?;
    let workspace_memory_dir = product_memory_dir(&state, &query.workspace_id).await?;
    let global_scope = matches!(request.scope, ProductMemoryScope::Global);
    let memory_dir = if global_scope {
        product_user_memory_dir(&state).ok_or_else(|| {
            ApiError::bad_request_with_code(
                ProductErrorCode::ProductInvalidInput.as_str(),
                "global-scoped memory requires a resolved user data root",
            )
        })?
    } else {
        workspace_memory_dir
    };
    let content = request.content.clone();
    let supersedes = product_memory_supersedes(request.supersedes.as_ref(), &request.slug)?;
    let valid_from = product_memory_valid_time(request.valid_from.as_ref())?;
    let valid_until = product_memory_valid_time(request.valid_until.as_ref())?;
    if let (Some(from), Some(until)) = (&valid_from, &valid_until)
        && from >= until
    {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "memory valid_until must be later than valid_from",
        ));
    }
    let topic = product_memory_write(ProductMemoryWriteInput {
        slug: request.slug,
        title: request.title,
        memory_type: request.memory_type,
        scope: request.scope,
        confidence: request.confidence,
        description: request.description,
        content: request.content,
        supersedes,
        valid_from,
        valid_until,
        scope_session: product_memory_scope_binding(request.scope_session, 64, "session")?,
        scope_agent: product_memory_scope_binding(request.scope_agent, 256, "agent")?,
    });
    let topic = tokio::task::spawn_blocking(move || {
        if global_scope && !rove_state::memory::store::sqlite_memory_enabled(&memory_dir)? {
            // First write initializes the user store: unlike the workspace
            // store there is no legacy user-memory format to convert, so
            // initialization is not a migration decision.
            rove_state::memory::store::migrate_memory(&memory_dir, true)?;
        }
        create_memory_topic_for_product_sync(&memory_dir, topic)
    })
    .await
    .map_err(|_| product_memory_internal())?
    .map_err(map_memory_io_error)?;
    Ok((
        StatusCode::CREATED,
        Json(ProductMemoryTopicContentResponse {
            topic: product_memory_topic(topic),
            content,
            truncated: false,
        }),
    ))
}

#[utoipa::path(
    get,
    path = "/product/memory/topics/{slug}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ProductMemoryWorkspaceQuery,
        ("slug" = String, Path, description = "Validated durable memory topic slug")
    ),
    responses(
        (status = 200, description = "Bounded durable memory topic content", body = ProductMemoryTopicContentResponse),
        (status = 400, description = "Missing/invalid product workspace id or memory topic slug", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or memory topic not found", body = ApiErrorResponse),
        (status = 409, description = "Memory path or topic is outside the selected workspace, unsafe, or corrupt", body = ApiErrorResponse),
        (status = 500, description = "Memory topic read failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_memory_topic(
    State(state): State<ApiState>,
    Path(slug): Path<String>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
) -> Result<Json<ProductMemoryTopicContentResponse>, ApiError> {
    validate_product_memory_slug(&slug)?;
    let Query(query) = product_memory_query(query)?;
    let workspace_memory_dir = product_memory_dir(&state, &query.workspace_id).await?;
    let memory_dir = {
        let user_dir = product_user_memory_dir(&state);
        let workspace_clone = workspace_memory_dir.clone();
        let slug_probe = slug.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<std::path::PathBuf> {
            let resolution =
                resolve_product_memory_slug(&workspace_clone, user_dir.as_deref(), &slug_probe)?;
            // Reads and deletes follow the same composition as recall: the
            // live workspace copy is what the operator sees first, then the
            // user copy when the workspace store lacks a live record — a
            // workspace tombstone is "gone from this workspace", never a
            // claim about the user's global fact, so it neither shadows the
            // user copy nor shields it from deletion. Unknown slugs resolve
            // to the workspace store so not-found behavior is unchanged.
            Ok(if resolution.workspace_live {
                workspace_clone
            } else if resolution.user_live
                && let Some(user_dir) = user_dir
            {
                user_dir
            } else {
                workspace_clone
            })
        })
        .await
        .map_err(|_| product_memory_internal())?
        .map_err(map_memory_io_error)?
    };
    let requested_slug = slug.clone();
    let result = tokio::task::spawn_blocking(move || {
        let topics = list_memory_topics_for_product_sync(&memory_dir)?;
        let topic = topics
            .into_iter()
            .find(|topic| topic.slug == requested_slug);
        let content = read_memory_topic_for_product_sync(&memory_dir, &requested_slug)?;
        Ok::<_, std::io::Error>((topic, content))
    })
    .await
    .map_err(|_| product_memory_internal())?
    .map_err(map_memory_io_error)?;
    let (Some(topic), Some(content)) = result else {
        return Err(ApiError::not_found_with_code(
            ProductErrorCode::ProductMemoryNotFound.as_str(),
            "product memory topic was not found",
        ));
    };
    Ok(Json(ProductMemoryTopicContentResponse {
        topic: product_memory_topic(topic),
        content: content.content,
        truncated: content.truncated,
    }))
}

#[utoipa::path(
    put,
    path = "/product/memory/topics/{slug}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ProductMemoryWorkspaceQuery,
        ("slug" = String, Path, description = "Validated durable memory topic slug")
    ),
    request_body = UpdateProductMemoryTopicRequest,
    responses(
        (status = 200, description = "Durable memory topic updated", body = ProductMemoryTopicContentResponse),
        (status = 400, description = "Invalid workspace query, slug, or memory topic body", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or memory topic not found", body = ApiErrorResponse),
        (status = 409, description = "Memory topic revision conflict or memory storage is unsafe or corrupt", body = ApiErrorResponse),
        (status = 500, description = "Memory topic update failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn update_product_memory_topic(
    State(state): State<ApiState>,
    Path(slug): Path<String>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
    body: Result<Json<UpdateProductMemoryTopicRequest>, JsonRejection>,
) -> Result<Json<ProductMemoryTopicContentResponse>, ApiError> {
    validate_product_memory_slug(&slug)?;
    let Query(query) = product_memory_query(query)?;
    let request = super::routes::product_json(body)?;
    let workspace_memory_dir = product_memory_dir(&state, &query.workspace_id).await?;
    let global_scope = matches!(request.scope, ProductMemoryScope::Global);
    let (memory_dir, resolution) = {
        let user_dir = product_user_memory_dir(&state);
        let workspace_clone = workspace_memory_dir.clone();
        let slug_probe = slug.clone();
        tokio::task::spawn_blocking(
            move || -> std::io::Result<(Option<std::path::PathBuf>, MemorySlugResolution)> {
                let resolution = resolve_product_memory_slug(
                    &workspace_clone,
                    user_dir.as_deref(),
                    &slug_probe,
                )?;
                // The write scope selects the target store outright: `global`
                // memory lives only in the user store, everything else only in
                // the workspace store — placement is the write invariant, so an
                // update never wanders across the boundary by accident.
                let target = if global_scope {
                    user_dir.clone()
                } else {
                    Some(workspace_clone)
                };
                Ok((target, resolution))
            },
        )
        .await
        .map_err(|_| product_memory_internal())?
        .map_err(map_memory_io_error)?
    };
    let target_exists = if global_scope {
        resolution.user_live
    } else {
        resolution.workspace_live
    };
    let other_exists = if global_scope {
        resolution.workspace_live
    } else {
        resolution.user_live
    };
    if target_exists {
        // The update targets the store the record lives in: a same-store
        // revision, the one honest kind of memory edit.
    } else if other_exists {
        // The record exists only in the other store: rewriting it here
        // would move it across the boundary, which is a delete-plus-recreate
        // per the design, never a revision — refused loudly instead.
        return Err(product_memory_crossing_conflict());
    } else {
        // Nothing anywhere: an update of a nonexistent slug is not-found,
        // never a crossing conflict.
        return Err(product_memory_not_found());
    }
    let memory_dir = memory_dir.ok_or_else(|| {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "global-scoped memory requires a resolved user data root",
        )
    })?;
    let expected_updated_at = request.expected_updated_at.clone();
    let content = request.content.clone();
    let supersedes = product_memory_supersedes(request.supersedes.as_ref(), &slug)?;
    let valid_from = product_memory_valid_time(request.valid_from.as_ref())?;
    let valid_until = product_memory_valid_time(request.valid_until.as_ref())?;
    if let (Some(from), Some(until)) = (&valid_from, &valid_until)
        && from >= until
    {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "memory valid_until must be later than valid_from",
        ));
    }
    let topic = product_memory_write(ProductMemoryWriteInput {
        slug,
        title: request.title,
        memory_type: request.memory_type,
        scope: request.scope,
        confidence: request.confidence,
        description: request.description,
        content: request.content,
        supersedes,
        valid_from,
        valid_until,
        scope_session: product_memory_scope_binding(request.scope_session, 64, "session")?,
        scope_agent: product_memory_scope_binding(request.scope_agent, 256, "agent")?,
    });
    let shadowed_user_copy = global_scope && resolution.workspace_live && resolution.user_live;
    let topic = tokio::task::spawn_blocking(move || {
        update_memory_topic_for_product_sync(&memory_dir, topic, expected_updated_at.as_deref())
    })
    .await
    .map_err(|_| product_memory_internal())?
    .map_err(|error| {
        // A global-scope update of a slug the workspace copy shadows targets
        // the user copy, whose revision token reads in this workspace can
        // never expose — composition serves the workspace copy and LIST
        // filters the shadowed slug. A bare CAS conflict then reads as
        // "changed since it was loaded" against a record the operator can
        // prove has not changed. The write itself is legitimate (the correct
        // token obtained elsewhere still passes), so the honest response is
        // the conflict with the shadowing named and the remedy stated.
        if shadowed_user_copy && error.kind() == std::io::ErrorKind::PermissionDenied {
            return ApiError::conflict_with_code(
                ProductErrorCode::ProductMemoryConflict.as_str(),
                "the workspace copy of this slug shadows the global copy this update targets, so its revision token cannot be read here; delete the shadowing workspace copy or update the global copy from a workspace without one",
            );
        }
        map_memory_io_error(error)
    })?;
    Ok(Json(ProductMemoryTopicContentResponse {
        topic: product_memory_topic(topic),
        content,
        truncated: false,
    }))
}

#[utoipa::path(
    delete,
    path = "/product/memory/topics/{slug}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ProductMemoryWorkspaceQuery,
        ("slug" = String, Path, description = "Validated durable memory topic slug")
    ),
    responses(
        (status = 204, description = "Memory topic deleted from the selected product workspace"),
        (status = 400, description = "Missing/invalid product workspace id or memory topic slug", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or memory topic not found", body = ApiErrorResponse),
        (status = 409, description = "Memory path, topic, or index is outside the selected workspace, unsafe, or corrupt", body = ApiErrorResponse),
        (status = 500, description = "Memory topic deletion failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn delete_product_memory_topic(
    State(state): State<ApiState>,
    Path(slug): Path<String>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
) -> Result<StatusCode, ApiError> {
    validate_product_memory_slug(&slug)?;
    let Query(query) = product_memory_query(query)?;
    let workspace_memory_dir = product_memory_dir(&state, &query.workspace_id).await?;
    let memory_dir = {
        let user_dir = product_user_memory_dir(&state);
        let workspace_clone = workspace_memory_dir.clone();
        let slug_probe = slug.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<std::path::PathBuf> {
            let resolution =
                resolve_product_memory_slug(&workspace_clone, user_dir.as_deref(), &slug_probe)?;
            // Reads and deletes follow the same composition as recall: the
            // live workspace copy is what the operator sees first, then the
            // user copy when the workspace store lacks a live record — a
            // workspace tombstone is "gone from this workspace", never a
            // claim about the user's global fact, so it neither shadows the
            // user copy nor shields it from deletion. Unknown slugs resolve
            // to the workspace store so not-found behavior is unchanged.
            Ok(if resolution.workspace_live {
                workspace_clone
            } else if resolution.user_live
                && let Some(user_dir) = user_dir
            {
                user_dir
            } else {
                workspace_clone
            })
        })
        .await
        .map_err(|_| product_memory_internal())?
        .map_err(map_memory_io_error)?
    };
    let outcome: MemoryTopicDeleteOutcome = tokio::task::spawn_blocking(move || {
        delete_memory_topic_for_product_sync(&memory_dir, &slug)
    })
    .await
    .map_err(|_| product_memory_internal())?
    .map_err(map_memory_io_error)?;
    if !outcome.topic_deleted {
        return Err(product_memory_not_found());
    }
    Ok(StatusCode::NO_CONTENT)
}

fn product_memory_query(
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
) -> Result<Query<ProductMemoryWorkspaceQuery>, ApiError> {
    query.map_err(|_| invalid_product_memory_query())
}

fn invalid_product_memory_query() -> ApiError {
    ApiError::bad_request_with_code(
        ProductErrorCode::ProductInvalidInput.as_str(),
        "a valid product workspace id and bounded memory filters are required",
    )
}

fn product_memory_search_query(query: Option<String>) -> Result<Option<String>, ApiError> {
    let Some(query) = query else {
        return Ok(None);
    };
    if query.len() > MAX_PRODUCT_TEXT_BYTES || query.chars().any(char::is_control) {
        return Err(invalid_product_memory_query());
    }
    let query = query.trim();
    if query.is_empty() {
        return Ok(None);
    }
    Ok(Some(query.to_lowercase()))
}

/// The user-level memory store shared across this operator's workspaces,
/// when the host resolved a user data root. Product writes route `global`
/// scope here and read/update/delete resolve slugs workspace-first.
pub(super) fn product_user_memory_dir(state: &ApiState) -> Option<std::path::PathBuf> {
    state.inner.config.user_memory_durable_dir()
}

pub(super) async fn product_memory_dir(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
) -> Result<std::path::PathBuf, ApiError> {
    let product_workspace = state.product_store()?.get_workspace(workspace_id).await?;
    let workspace = crate::open_product_workspace(&product_workspace)?;
    let (_, config) = crate::rebased_workspace_config(state, workspace)?;
    config
        .workspace_bounded_durable_memory_dir()
        .map_err(|error| {
            tracing::warn!(
                product_workspace_id = %workspace_id,
                "rejected unbounded product memory path: {error}"
            );
            ApiError::conflict_with_code(
                ProductErrorCode::ProductMemoryConflict.as_str(),
                "product memory is not bounded by the selected workspace",
            )
        })
}

/// Where a slug lives across the two stores. Mutation resolution is
/// deliberately scope-explicit: an update already declares its scope, so it
/// targets exactly the store that scope implies — `global` the user store,
/// anything else the workspace store — and the workspace-first ambiguity
/// never exists. Deletion resolves workspace-live first, then user-live:
/// one copy per store is one fact per store, and deleting the workspace
/// copy must not silently take the user copy down with it, nor must the
/// workspace tombstone shield the user copy — a workspace deletion means
/// "gone from this workspace", never a claim about the user's global fact.
/// Reads compose the same way recall does: workspace copy first, falling
/// through to the user copy when the workspace store lacks a live record —
/// including when it holds only a tombstone.
struct MemorySlugResolution {
    workspace_live: bool,
    user_live: bool,
}

fn resolve_product_memory_slug(
    workspace_dir: &std::path::Path,
    user_dir: Option<&std::path::Path>,
    slug: &str,
) -> std::io::Result<MemorySlugResolution> {
    // A listing failure is never evidence of absence: resolving a mutation
    // on "absent" computed from a broken store redirects the operation into
    // the other store, which for a delete destroys the copy the operator
    // never asked about. Errors propagate instead, and the caller answers
    // loudly rather than guessing.
    let workspace_live = list_memory_topics_for_product_sync(workspace_dir)
        .map(|topics| topics.iter().any(|topic| topic.slug == slug))?;
    let user_live = match user_dir {
        Some(dir) if rove_state::memory::store::sqlite_memory_enabled(dir)? => {
            list_memory_topics_for_product_sync(dir)
                .map(|topics| topics.iter().any(|topic| topic.slug == slug))?
        }
        _ => false,
    };
    Ok(MemorySlugResolution {
        workspace_live,
        user_live,
    })
}

fn product_memory_crossing_conflict() -> ApiError {
    ApiError::conflict_with_code(
        ProductErrorCode::ProductMemoryConflict.as_str(),
        "changing memory scope across the workspace/user store boundary is not a revision; delete the topic and recreate it with the new scope",
    )
}

fn product_memory_not_found() -> ApiError {
    ApiError::not_found_with_code(
        ProductErrorCode::ProductMemoryNotFound.as_str(),
        "product memory topic was not found in the selected workspace",
    )
}

#[utoipa::path(
    get,
    path = "/product/runtime",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    responses(
        (status = 200, description = "Bounded API version, connection, ProductStore, and resume health", body = ProductRuntimeInfo),
        (status = 500, description = "Product resume health read failed", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_runtime_info(
    State(state): State<ApiState>,
) -> Result<Json<ProductRuntimeInfo>, ApiError> {
    use rove_foundation::environment::{ExecutionEnvironment, LocalExecutionEnvironment};

    let (product_store, resume_health) = match state.inner.product_store.as_ref() {
        Some(store) => (
            ProductStoreStatus::Ready,
            Some(store.get_resume_health().await?),
        ),
        None => (ProductStoreStatus::Unavailable, None),
    };
    let environment = LocalExecutionEnvironment::new(&state.inner.workspace);
    let identity = environment.identity();
    let capabilities = environment.capabilities();
    Ok(Json(ProductRuntimeInfo {
        api_version: env!("CARGO_PKG_VERSION").to_string(),
        connection: ProductConnectionStatus::Connected,
        product_store,
        execution_environment: ProductExecutionEnvironmentInfo {
            adapter: ProductExecutionAdapter::Local,
            workspace_kind: match identity.workspace_kind {
                rove_foundation::root::WorkspaceKind::Folder => {
                    ProductExecutionWorkspaceKind::Folder
                }
                rove_foundation::root::WorkspaceKind::Repo => ProductExecutionWorkspaceKind::Repo,
                rove_foundation::root::WorkspaceKind::Task => ProductExecutionWorkspaceKind::Task,
            },
            workspace_digest: identity.workspace_digest.clone(),
            capabilities: ProductExecutionCapabilities {
                filesystem_read: capabilities.filesystem_read,
                filesystem_write: capabilities.filesystem_write,
                process_run: capabilities.process_run,
                process_stdio: capabilities.process_stdio,
                observations: capabilities.observations,
                process_background: capabilities.process_background,
                process_pty: capabilities.process_pty,
                workspace_checkpoints: capabilities.workspace_checkpoints,
                artifact_projection: capabilities.artifact_projection,
            },
        },
        agent: ProductAgentRuntimeInfo {
            selector: state.inner.config.runtime.agent.selector.clone(),
            workspace_source_authorized: state
                .inner
                .config
                .project_capability_allowed(rove_app_bootstrap::CAP_WORKSPACE_INSTRUCTIONS),
            workspace_instructions_enabled: state.inner.config.runtime.agent.workspace_instructions,
            allow_remediation_procedures: state
                .inner
                .config
                .runtime
                .agent
                .allow_remediation_procedures,
            max_procedure_selections: state.inner.config.runtime.agent.max_procedure_selections,
        },
        resume_health,
    }))
}

fn validate_product_memory_slug(slug: &str) -> Result<(), ApiError> {
    if is_valid_memory_topic_slug(slug) {
        Ok(())
    } else {
        Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductMemoryInvalidSlug.as_str(),
            "invalid product memory topic slug",
        ))
    }
}

pub(super) fn map_memory_io_error(error: std::io::Error) -> ApiError {
    match error.kind() {
        ErrorKind::InvalidInput => ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "invalid product memory topic input",
        ),
        ErrorKind::NotFound => product_memory_not_found(),
        ErrorKind::AlreadyExists | ErrorKind::InvalidData | ErrorKind::PermissionDenied => {
            ApiError::conflict_with_code(
                ProductErrorCode::ProductMemoryConflict.as_str(),
                "product memory topic changed, already exists, or its storage is unsafe",
            )
        }
        _ => product_memory_internal(),
    }
}

fn product_memory_internal() -> ApiError {
    ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "product memory operation failed",
    )
    .into()
}

fn product_memory_topic(topic: ManagedMemoryTopicInfo) -> ProductMemoryTopic {
    let (title, title_truncated) = bounded_metadata(&topic.title);
    let (description, description_truncated) = bounded_metadata(&topic.description);
    let (created_at, created_at_truncated) = bounded_optional_metadata(topic.created_at);
    let (updated_at, updated_at_truncated) = bounded_optional_metadata(topic.updated_at);
    ProductMemoryTopic {
        slug: topic.slug,
        title,
        layer: ProductMemoryLayer::Durable,
        memory_type: match topic.memory_type {
            MemoryType::User => ProductMemoryType::User,
            MemoryType::Feedback => ProductMemoryType::Feedback,
            MemoryType::Project => ProductMemoryType::Project,
            MemoryType::Reference => ProductMemoryType::Reference,
        },
        scope: match topic.scope {
            MemoryScope::Global => ProductMemoryScope::Global,
            MemoryScope::Project => ProductMemoryScope::Project,
            MemoryScope::Session => ProductMemoryScope::Session,
            MemoryScope::Agent => ProductMemoryScope::Agent,
        },
        source: match topic.source {
            ManagedMemorySource::ProductSettings => ProductMemorySource::ProductSettings,
            ManagedMemorySource::LlmTool => ProductMemorySource::LlmTool,
            ManagedMemorySource::Extraction => ProductMemorySource::Extraction,
            ManagedMemorySource::Other => ProductMemorySource::Other,
            ManagedMemorySource::Unknown => ProductMemorySource::Unknown,
        },
        source_kind: match topic.source_kind {
            MemorySourceKind::UserExplicit => ProductMemorySourceKind::UserExplicit,
            MemorySourceKind::AgentObservation => ProductMemorySourceKind::AgentObservation,
            MemorySourceKind::ModelInference => ProductMemorySourceKind::ModelInference,
            MemorySourceKind::External => ProductMemorySourceKind::External,
            MemorySourceKind::Unknown => ProductMemorySourceKind::Unknown,
        },
        source_ref: topic.source_ref,
        status: match topic.status {
            MemoryStatus::Candidate => ProductMemoryStatus::Candidate,
            MemoryStatus::Confirmed => ProductMemoryStatus::Confirmed,
            MemoryStatus::Disputed => ProductMemoryStatus::Disputed,
            MemoryStatus::Tombstone => ProductMemoryStatus::Disputed,
        },
        confidence: topic.confidence.clamp(0.0, 1.0),
        created_at,
        updated_at,
        description,
        metadata_truncated: topic.metadata_truncated
            || title_truncated
            || description_truncated
            || created_at_truncated
            || updated_at_truncated,
        supersedes: topic.supersedes,
        superseded_by: topic.superseded_by,
        valid_from: topic.valid_from,
        valid_until: topic.valid_until,
        status_note: topic.status_note,
        scope_session: topic.scope_session,
        scope_agent: topic.scope_agent,
    }
}

/// The scalar content of a product memory write, bundled so the conversion
/// stays within the argument budget — every field is already validated or
/// canonicalized at the handler boundary.
struct ProductMemoryWriteInput {
    slug: String,
    title: String,
    memory_type: ProductMemoryType,
    scope: ProductMemoryScope,
    confidence: f32,
    description: String,
    content: String,
    supersedes: Option<String>,
    valid_from: Option<String>,
    valid_until: Option<String>,
    scope_session: Option<String>,
    scope_agent: Option<String>,
}

fn product_memory_write(input: ProductMemoryWriteInput) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: input.slug,
        title: input.title,
        memory_type: match input.memory_type {
            ProductMemoryType::User => MemoryType::User,
            ProductMemoryType::Feedback => MemoryType::Feedback,
            ProductMemoryType::Project => MemoryType::Project,
            ProductMemoryType::Reference => MemoryType::Reference,
        },
        scope: match input.scope {
            ProductMemoryScope::Global => MemoryScope::Global,
            ProductMemoryScope::Project => MemoryScope::Project,
            ProductMemoryScope::Session => MemoryScope::Session,
            ProductMemoryScope::Agent => MemoryScope::Agent,
        },
        confidence: input.confidence,
        description: input.description,
        content: input.content,
        supersedes: input.supersedes,
        valid_from: input.valid_from,
        valid_until: input.valid_until,
        // Scope bindings apply only under their matching scope; the record
        // builder clears mismatched ones, so passing input verbatim is safe.
        scope_session: input.scope_session,
        scope_agent: input.scope_agent,
    }
}

/// Canonicalize one operator-supplied valid-time bound into the fixed-width
/// UTC form the store validates and compares lexicographically. Unparseable
/// input is rejected at the boundary rather than dropped — a dropped bound
/// would recall a time-limited fact forever.
/// Boundary validation for operator-supplied scope bindings: single-line,
/// bounded, no control characters — the same shape the record validator
/// enforces, surfaced as a 400 rather than a store error.
/// Scope binding validation at the API boundary enforces the same caps the
/// record layer does — 64 bytes for a session identity, 256 for an agent —
/// as 400 input errors, rather than letting an over-long session binding
/// reach `MemoryRecord::validate` and surface as a storage-conflict 409.
fn product_memory_scope_binding(
    raw: Option<String>,
    byte_cap: usize,
    label: &str,
) -> Result<Option<String>, ApiError> {
    match raw {
        None => Ok(None),
        Some(value)
            if value.len() <= byte_cap
                && !value.is_empty()
                && !value.chars().any(char::is_control) =>
        {
            Ok(Some(value))
        }
        Some(_) => Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            format!(
                "memory {label} binding must be a non-empty single-line value of at most {byte_cap} bytes"
            ),
        )),
    }
}

fn product_memory_valid_time(raw: Option<&String>) -> Result<Option<String>, ApiError> {
    match raw {
        None => Ok(None),
        Some(value) if value.trim().is_empty() => Ok(None),
        Some(value) => rove_state::memory::record::canonical_valid_time(value)
            .map(Some)
            .ok_or_else(|| {
                ApiError::bad_request_with_code(
                    ProductErrorCode::ProductInvalidInput.as_str(),
                    "memory valid-time bounds must be RFC3339 timestamps",
                )
            }),
    }
}

/// Normalize an operator-supplied supersession target into its slug. Invalid
/// or self-referential targets are rejected at the boundary.
fn product_memory_supersedes(
    raw: Option<&String>,
    own_slug: &str,
) -> Result<Option<String>, ApiError> {
    match raw {
        None => Ok(None),
        Some(value) if value.trim().is_empty() => Ok(None),
        Some(value) => {
            let slug = rove_state::memory::management::normalize_memory_topic_name(value)
                .ok_or_else(|| {
                    ApiError::bad_request_with_code(
                        ProductErrorCode::ProductInvalidInput.as_str(),
                        "memory supersession target is not a valid topic name",
                    )
                })?;
            if slug == own_slug {
                return Err(ApiError::bad_request_with_code(
                    ProductErrorCode::ProductInvalidInput.as_str(),
                    "a memory cannot supersede itself",
                ));
            }
            Ok(Some(slug))
        }
    }
}

fn bounded_optional_metadata(value: Option<String>) -> (Option<String>, bool) {
    match value {
        Some(value) => {
            let (value, truncated) = bounded_metadata(&value);
            (Some(value), truncated)
        }
        None => (None, false),
    }
}

fn bounded_metadata(value: &str) -> (String, bool) {
    let sanitized = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    let sanitized_changed = sanitized != value;
    if sanitized.len() <= MAX_PRODUCT_TEXT_BYTES {
        return (sanitized, sanitized_changed);
    }
    let mut end = 0;
    for (index, character) in sanitized.char_indices() {
        let next = index + character.len_utf8();
        if next > MAX_PRODUCT_TEXT_BYTES {
            break;
        }
        end = next;
    }
    (sanitized[..end].to_string(), true)
}
