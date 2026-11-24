//! Transcript quote annotations (U10).
//!
//! The durable half of a "quote thread": the user selects a span inside a
//! transcript message, attaches a note to it, and the row lives beside the
//! session so a reload re-anchors it by `entry_id`. The send path is
//! deliberately absent here — a "send as question" fills the composer with
//! `> `-prefixed quote lines and rides the normal interject/followup channel,
//! so no second run channel exists to keep consistent.
//!
//! Writes are the lightest shape the store offers: keyed by id, optional
//! `idempotency_key` on create, and no `expected_revision` — an annotation is
//! an append-only note whose only writers are the session owner's own edits.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;

use super::routes::product_json;
use super::*;
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/annotations",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = String, Path, description = "Product session ULID")),
    responses(
        (status = 200, description = "Session quote annotations, oldest first", body = ProductMessageAnnotationsResponse),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn list_message_annotations(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
) -> Result<Json<ProductMessageAnnotationsResponse>, ApiError> {
    let annotations = state
        .product_store()?
        .list_message_annotations(&session_id)
        .await?;
    Ok(Json(ProductMessageAnnotationsResponse { annotations }))
}

#[utoipa::path(
    post,
    path = "/product/sessions/{session_id}/annotations",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = String, Path, description = "Product session ULID")),
    request_body = CreateProductMessageAnnotationRequest,
    responses(
        (status = 201, description = "Annotation recorded", body = ProductMessageAnnotation),
        (status = 200, description = "Idempotent replay", body = ProductMessageAnnotation),
        (status = 400, description = "Invalid input", body = ApiErrorResponse),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 409, description = "Idempotency conflict or annotation list full", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn create_message_annotation(
    State(state): State<ApiState>,
    Path(session_id): Path<ProductSessionId>,
    body: Result<Json<CreateProductMessageAnnotationRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductMessageAnnotation>), ApiError> {
    let request = product_json(body)?;
    let (annotation, already_existed) = state
        .product_store()?
        .create_message_annotation(&session_id, request)
        .await?;
    state.notify_product_events();
    Ok((
        if already_existed {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(annotation),
    ))
}

#[utoipa::path(
    patch,
    path = "/product/sessions/{session_id}/annotations/{annotation_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("session_id" = String, Path, description = "Product session ULID"),
        ("annotation_id" = String, Path, description = "Message annotation ULID")
    ),
    request_body = UpdateProductMessageAnnotationRequest,
    responses(
        (status = 200, description = "Annotation updated", body = ProductMessageAnnotation),
        (status = 400, description = "Invalid input", body = ApiErrorResponse),
        (status = 404, description = "Product session or annotation not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn update_message_annotation(
    State(state): State<ApiState>,
    Path((session_id, annotation_id)): Path<(ProductSessionId, ProductMessageAnnotationId)>,
    body: Result<Json<UpdateProductMessageAnnotationRequest>, JsonRejection>,
) -> Result<Json<ProductMessageAnnotation>, ApiError> {
    let request = product_json(body)?;
    let annotation = state
        .product_store()?
        .update_message_annotation(&session_id, &annotation_id, request)
        .await?;
    state.notify_product_events();
    Ok(Json(annotation))
}

#[utoipa::path(
    delete,
    path = "/product/sessions/{session_id}/annotations/{annotation_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("session_id" = String, Path, description = "Product session ULID"),
        ("annotation_id" = String, Path, description = "Message annotation ULID")
    ),
    responses(
        (status = 204, description = "Annotation deleted"),
        (status = 404, description = "Product session or annotation not found", body = ApiErrorResponse),
        (status = 500, description = "Product store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse),
    )
)]
pub(crate) async fn delete_message_annotation(
    State(state): State<ApiState>,
    Path((session_id, annotation_id)): Path<(ProductSessionId, ProductMessageAnnotationId)>,
) -> Result<StatusCode, ApiError> {
    state
        .product_store()?
        .delete_message_annotation(&session_id, &annotation_id)
        .await?;
    state.notify_product_events();
    Ok(StatusCode::NO_CONTENT)
}
