//! Operator controls for workspace memory purposes; no model tool can write them.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use rove_state::memory::permissions;

use super::platform::{self, ProductMemoryWorkspaceQuery};
use super::{
    ProductErrorCode, ProductMemoryPermissions, ProductMemoryPermissionsResponse,
    UpdateProductMemoryPermissionsRequest,
};
use crate::{ApiError, ApiErrorResponse, ApiState, docs};

#[utoipa::path(
    get,
    path = "/product/memory/permissions",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ProductMemoryWorkspaceQuery),
    responses(
        (status = 200, description = "Workspace memory permissions; null in unmanaged legacy file mode", body = ProductMemoryPermissionsResponse),
        (status = 400, description = "Invalid workspace query", body = ApiErrorResponse),
        (status = 404, description = "Unknown workspace", body = ApiErrorResponse),
        (status = 409, description = "Memory storage unsafe, corrupt, or requires explicit schema upgrade", body = ApiErrorResponse),
        (status = 500, description = "Memory permission read failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_memory_permissions(
    State(state): State<ApiState>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
) -> Result<Json<ProductMemoryPermissionsResponse>, ApiError> {
    let query = workspace_query(query)?;
    let directory = platform::product_memory_dir(&state, &query.workspace_id).await?;
    let permissions =
        tokio::task::spawn_blocking(move || permissions::read_permissions(&directory))
            .await
            .map_err(|_| internal_error())?
            .map_err(platform::map_memory_io_error)?;
    Ok(Json(ProductMemoryPermissionsResponse::new(
        permissions.map(product_permissions),
    )))
}

#[utoipa::path(
    put,
    path = "/product/memory/permissions",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(ProductMemoryWorkspaceQuery),
    request_body = UpdateProductMemoryPermissionsRequest,
    responses(
        (status = 200, description = "Committed operator memory permissions", body = ProductMemoryPermissionsResponse),
        (status = 400, description = "Invalid body or workspace query, or unmanaged legacy storage", body = ApiErrorResponse),
        (status = 404, description = "Unknown workspace", body = ApiErrorResponse),
        (status = 409, description = "Stale permission revision or unsafe memory storage", body = ApiErrorResponse),
        (status = 500, description = "Memory permission update failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn set_memory_permissions(
    State(state): State<ApiState>,
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
    body: Result<Json<UpdateProductMemoryPermissionsRequest>, JsonRejection>,
) -> Result<Json<ProductMemoryPermissionsResponse>, ApiError> {
    let query = workspace_query(query)?;
    let request = super::routes::product_json(body)?;
    let directory = platform::product_memory_dir(&state, &query.workspace_id).await?;
    let permissions = tokio::task::spawn_blocking(move || {
        permissions::set_permissions(
            &directory,
            request.expected_revision,
            request.automatic_recall,
            request.tool_retrieval,
            request.model_proposals,
            request.session_retrieval,
            request.background_extraction,
        )
    })
    .await
    .map_err(|_| internal_error())?
    .map_err(platform::map_memory_io_error)?;
    Ok(Json(ProductMemoryPermissionsResponse::new(Some(
        product_permissions(permissions),
    ))))
}

fn workspace_query(
    query: Result<Query<ProductMemoryWorkspaceQuery>, QueryRejection>,
) -> Result<ProductMemoryWorkspaceQuery, ApiError> {
    query.map(|Query(query)| query).map_err(|_| {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "a valid product workspace id is required",
        )
    })
}

fn internal_error() -> ApiError {
    super::ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "memory permission operation failed",
    )
    .into()
}

fn product_permissions(permissions: permissions::MemoryPermissions) -> ProductMemoryPermissions {
    ProductMemoryPermissions::new(
        permissions.revision,
        permissions.automatic_recall,
        permissions.tool_retrieval,
        permissions.model_proposals,
        permissions.session_retrieval,
        permissions.background_extraction,
    )
}
