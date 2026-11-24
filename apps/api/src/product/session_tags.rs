//! Session tags: durable, normalized labels on product sessions (U13).
//!
//! The tag set lives in the ProductStore rather than in a client store so the
//! rail's filter chips and the manage-sessions overlay describe the same
//! catalog from any client. The write is a whole-set replace — a tag set is
//! either present or absent per (session, tag), so a delta protocol would only
//! add an `expected_revision` to guard a value the replace already makes
//! idempotent.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};

use super::routes::product_json;
use super::*;
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/tags",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path, description = "Product session id")),
    responses(
        (status = 200, description = "Stored tag set (normalized, deduplicated, sorted)", body = ProductSessionTagsResponse),
        (status = 404, description = "Session not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_session_tags(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
) -> Result<Json<ProductSessionTagsResponse>, ApiError> {
    let tags = state.product_store()?.get_session_tags(&session_id).await?;
    Ok(Json(ProductSessionTagsResponse { tags }))
}

#[utoipa::path(
    put,
    path = "/product/sessions/{session_id}/tags",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path, description = "Product session id")),
    request_body = SetProductSessionTagsRequest,
    responses(
        (status = 200, description = "Stored tag set after the whole-set replace", body = ProductSessionTagsResponse),
        (status = 400, description = "Invalid tag set", body = ApiErrorResponse),
        (status = 404, description = "Session not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn set_product_session_tags(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
    body: Result<Json<SetProductSessionTagsRequest>, JsonRejection>,
) -> Result<Json<ProductSessionTagsResponse>, ApiError> {
    let request = product_json(body)?;
    let tags = state
        .product_store()?
        .set_session_tags(&session_id, request.tags)
        .await?;
    state.notify_product_events();
    Ok(Json(ProductSessionTagsResponse { tags }))
}
