//! Versioned Canvas tools and read/export routes.
//!
//! Canvas mutations enter through ordinary registered tools, so the existing
//! `tool_call_started` / `tool_call_completed` (or failed) events remain the
//! canonical trace. This module adds no lifecycle event variant. Exported HTML
//! is returned as JSON or written through the authorized workspace filesystem;
//! it is never served as active content by the product origin.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path as AxumPath, Query, State};
use rove_core::{CallId, Tool, ToolError};
use rove_foundation::environment::{EnvironmentError, WorkspaceFileSystem};
use rove_product_store::{
    CanvasBlock, CanvasDocument, CanvasError, CanvasEvidence, CanvasExportError, CanvasMutation,
    CanvasProvenance, CanvasRecord, CanvasResponse, CanvasStore, CanvasVersionMetadata,
    ProductErrorCode, ProductSessionId, ProductStoreError, ProductWorkspace, ProductWorkspaceId,
    render_canvas_html,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utoipa::{IntoParams, ToSchema};

use super::workbench_tools::{ApiWorkbenchTool, descriptor, json_output, storage_error};
use crate::{ApiError, ApiErrorResponse, ApiState, JobRecord, docs};

const CANVAS_CREATE_NAME: &str = "canvas_create";
const CANVAS_UPDATE_NAME: &str = "canvas_update";
const CANVAS_CREATE_CAPABILITY: &str = "canvas.create";
const CANVAS_UPDATE_CAPABILITY: &str = "canvas.update";
const MAX_SAFE_TITLE_BYTES: usize = 80;

/// Identity captured once while the product job's Engine is assembled.
///
/// No tool argument can move a create or update to another workspace/session,
/// and provenance always names the run that owns the assembled Engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanvasToolIdentity {
    pub workspace_id: String,
    pub product_session_id: String,
    pub run_id: String,
}

/// Server-side evidence authority used by canvas writes.
///
/// Every implementation must fail closed. In particular, an unknown reference
/// must not become an implicitly verified URL or filesystem lookup.
pub(crate) trait CanvasEvidenceVerifier: Send + Sync {
    fn verify<'a>(
        &'a self,
        identity: &'a CanvasToolIdentity,
        evidence: &'a [CanvasEvidence],
    ) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>>;
}

struct ApiCanvasEvidenceVerifier {
    state: ApiState,
}

impl CanvasEvidenceVerifier for ApiCanvasEvidenceVerifier {
    fn verify<'a>(
        &'a self,
        identity: &'a CanvasToolIdentity,
        evidence: &'a [CanvasEvidence],
    ) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>> {
        Box::pin(async move {
            if evidence.is_empty() {
                return Ok(());
            }
            let workspace_id = identity
                .workspace_id
                .parse::<ProductWorkspaceId>()
                .map_err(|_| ToolError::ExecutionFailed {
                    reason: "canvas workspace identity is invalid".to_string(),
                })?;
            let product_session_id = identity
                .product_session_id
                .parse::<ProductSessionId>()
                .map_err(|_| ToolError::ExecutionFailed {
                    reason: "canvas product session identity is invalid".to_string(),
                })?;
            super::knowledge::validate_canvas_evidence_references(
                &self.state,
                &workspace_id,
                &product_session_id,
                evidence,
            )
            .await
            .map_err(|error| {
                // Keep the stable evidence code in the canonical tool error while
                // bounding helper text before it becomes durable model/tool output.
                let code = error.code;
                let detail: String = error.message.chars().take(1_000).collect();
                let reason = if detail.is_empty() {
                    code.clone()
                } else {
                    format!("{code}: {detail}")
                };
                match code.as_str() {
                    "canvas_evidence_workspace_mismatch" => ToolError::PermissionDenied { reason },
                    "canvas_evidence_invalid" | "canvas_evidence_not_found" => {
                        ToolError::InvalidArgs { reason }
                    }
                    _ => ToolError::ExecutionFailed { reason },
                }
            })
        })
    }
}

#[derive(Clone)]
pub(crate) struct CanvasToolContext {
    store: CanvasStore,
    identity: CanvasToolIdentity,
    evidence_verifier: Arc<dyn CanvasEvidenceVerifier>,
    notify_product_events: Arc<dyn Fn() + Send + Sync>,
}

impl CanvasToolContext {
    pub(crate) fn new(
        store: CanvasStore,
        identity: CanvasToolIdentity,
        evidence_verifier: Arc<dyn CanvasEvidenceVerifier>,
        notify_product_events: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            store,
            identity,
            evidence_verifier,
            notify_product_events,
        }
    }

    fn provenance(&self, call_id: &CallId) -> CanvasProvenance {
        let mut provenance = CanvasProvenance::default();
        provenance.run_id = Some(self.identity.run_id.clone());
        provenance.call_id = Some(call_id.to_string());
        provenance
    }
}

/// Build both Canvas tools for a product run, or no tools for a generic job.
///
/// Assembly calls this before freezing the run's ToolRegistry. The returned
/// tools retain only the server-resolved identity, never a request-supplied
/// workspace root or a model-selectable session.
pub(crate) async fn canvas_tools_for_product_job(
    state: &ApiState,
    record: &JobRecord,
) -> Result<Vec<Box<dyn Tool>>, ProductStoreError> {
    let Some(product_session_id) = record.product_session_id.as_ref() else {
        return Ok(Vec::new());
    };
    let product_store = state
        .product_store()
        .map_err(|_| ProductStoreError::unavailable())?;
    let session = product_store
        .get_session_context(product_session_id)
        .await?;
    if session.session.id != *product_session_id
        || session.session.workspace_id != session.workspace.id
    {
        return Err(ProductStoreError::new(
            ProductErrorCode::ProductBindingCorrupt,
            "canvas product session ownership is inconsistent",
        ));
    }
    if record.workspace.root != session.workspace.canonical_root {
        return Err(ProductStoreError::new(
            ProductErrorCode::ProductSessionWorkspaceMismatch,
            "canvas run workspace does not match its product session",
        ));
    }
    let identity = CanvasToolIdentity {
        workspace_id: session.workspace.id.to_string(),
        product_session_id: session.session.id.to_string(),
        run_id: record.run_id.to_string(),
    };
    let notification_state = state.clone();
    let canvas_store = state
        .canvases()
        .map_err(|_| ProductStoreError::unavailable())?;
    let context = CanvasToolContext::new(
        canvas_store.as_ref().clone(),
        identity,
        Arc::new(ApiCanvasEvidenceVerifier {
            state: state.clone(),
        }),
        Arc::new(move || notification_state.notify_product_events()),
    );
    Ok(vec![
        Box::new(canvas_create_tool(context.clone())),
        Box::new(canvas_update_tool(context)),
    ])
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanvasCreateToolInput {
    title: String,
    #[serde(default)]
    summary: Option<String>,
    blocks: Vec<CanvasBlock>,
    evidence: Vec<CanvasEvidence>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CanvasUpdateToolInput {
    canvas_id: String,
    mutation: CanvasMutation,
    change_summary: String,
}

#[derive(Debug, Serialize)]
struct CanvasToolTrace {
    run_id: String,
    call_id: String,
}

#[derive(Debug, Serialize)]
struct CanvasToolResult {
    canvas_id: String,
    /// The selected immutable snapshot. Usually equal to `current_version`; an
    /// idempotent replay can select an older snapshot after later updates.
    version: u64,
    current_version: u64,
    title: String,
    change_summary: String,
    /// Correlates this JSON with the canonical tool events and stored version.
    trace: CanvasToolTrace,
}

impl CanvasToolResult {
    fn new(response: CanvasResponse, identity: &CanvasToolIdentity, call_id: &CallId) -> Self {
        Self {
            canvas_id: response.canvas.canvas_id,
            version: response.version.version,
            current_version: response.canvas.current_version,
            title: response.canvas.title,
            change_summary: response.version.change_summary,
            trace: CanvasToolTrace {
                run_id: identity.run_id.clone(),
                call_id: call_id.to_string(),
            },
        }
    }
}

/// The `canvas_create{title,summary?,blocks,evidence}` derived-output tool.
pub(crate) fn canvas_create_tool(context: CanvasToolContext) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            CANVAS_CREATE_NAME,
            "Create a versioned data-only Canvas in this product session. Blocks use the exact tagged `kind` contract; evidence contains only server-verified typed references. Keep metric, summary, chart, and comparison blocks mutually consistent and keep table cells concise without internal subtask prompt headers. No URLs, HTML, CSS, scripts, colors, callbacks, or arbitrary components are accepted.",
            canvas_create_schema(),
            CANVAS_CREATE_CAPABILITY,
            false,
        ),
        move |args, call_id| {
            let context = context.clone();
            async move {
                let input: CanvasCreateToolInput = parse_tool_args(args, CANVAS_CREATE_NAME)?;
                let document = CanvasDocument::try_new(
                    input.title,
                    input.summary,
                    input.blocks,
                    input.evidence,
                )
                .map_err(canvas_input_error)?;
                let call_text = call_id.to_string();
                // Deriving both values from ToolContext.call_id makes a runtime
                // retry select the same row even though no client ID is trusted.
                let canvas_id = format!("canvas-{call_text}");
                let create_idempotency_key = format!("canvas-create-{call_text}");
                let provenance = context.provenance(&call_id);

                // A replay must not become invalid merely because a referenced
                // resource disappeared after the original committed write. The
                // store still compares the complete original document and key.
                let existing = context
                    .store
                    .get_create_by_idempotency_key(create_idempotency_key.clone())
                    .await
                    .map_err(canvas_store_error)?;
                if let Some(existing) = existing {
                    ensure_tool_ownership(&context.identity, &existing.canvas)?;
                } else {
                    context
                        .evidence_verifier
                        .verify(&context.identity, &document.evidence)
                        .await?;
                }
                let response = context
                    .store
                    .create(
                        canvas_id,
                        context.identity.workspace_id.clone(),
                        context.identity.product_session_id.clone(),
                        document,
                        create_idempotency_key,
                        provenance,
                    )
                    .await
                    .map_err(canvas_store_error)?;
                (context.notify_product_events)();
                json_output(&CanvasToolResult::new(
                    response,
                    &context.identity,
                    &call_id,
                ))
            }
        },
    )
}

/// The `canvas_update{canvas_id,mutation,change_summary}` derived-output tool.
pub(crate) fn canvas_update_tool(context: CanvasToolContext) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            CANVAS_UPDATE_NAME,
            "Atomically update a Canvas owned by this product session. mutation.base_version is required; stale writes fail without replacing newer work. Whenever a revision changes values reflected in summary, metric cards, charts, or comparison tables, update all dependent blocks together in the same atomic mutation and keep comparison cells free of internal subtask prompt headers. Added/replaced blocks and evidence use the same closed data-only contract as canvas_create.",
            canvas_update_schema(),
            CANVAS_UPDATE_CAPABILITY,
            false,
        ),
        move |args, call_id| {
            let context = context.clone();
            async move {
                let input: CanvasUpdateToolInput = parse_tool_args(args, CANVAS_UPDATE_NAME)?;
                let current = context
                    .store
                    .get_current(input.canvas_id.clone())
                    .await
                    .map_err(canvas_store_error)?
                    .ok_or_else(|| ToolError::InvalidInput {
                        reason: "product_not_found: canvas not found in this product session"
                            .to_string(),
                    })?;
                ensure_tool_ownership(&context.identity, &current.canvas)?;
                let provenance = context.provenance(&call_id);
                let replay = context
                    .store
                    .get_version_by_call_id(input.canvas_id.clone(), call_id.to_string())
                    .await
                    .map_err(canvas_store_error)?;
                if replay.is_none() {
                    context
                        .evidence_verifier
                        .verify(&context.identity, &input.mutation.upsert_evidence)
                        .await?;
                    // CanvasStore repeats this against an IMMEDIATE transaction,
                    // which remains authoritative if a concurrent writer wins.
                    input
                        .mutation
                        .apply(&current.document, current.canvas.current_version)
                        .map_err(canvas_input_error)?;
                }
                // The indexed lookup above avoids any history scan and skips
                // external evidence revalidation on replay. Store apply still
                // verifies the complete original mutation before replaying.
                let response = context
                    .store
                    .apply(
                        input.canvas_id,
                        input.mutation,
                        input.change_summary,
                        provenance,
                    )
                    .await
                    .map_err(canvas_store_error)?;
                (context.notify_product_events)();
                json_output(&CanvasToolResult::new(
                    response,
                    &context.identity,
                    &call_id,
                ))
            }
        },
    )
}

fn ensure_tool_ownership(
    identity: &CanvasToolIdentity,
    canvas: &CanvasRecord,
) -> Result<(), ToolError> {
    if canvas.workspace_id == identity.workspace_id
        && canvas.product_session_id == identity.product_session_id
    {
        Ok(())
    } else {
        Err(ToolError::PermissionDenied {
            reason: "canvas is not owned by this product session".to_string(),
        })
    }
}

fn parse_tool_args<T: DeserializeOwned>(args: Value, tool_name: &str) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|_| ToolError::InvalidArgs {
        reason: format!("{tool_name} arguments do not match the strict Canvas contract"),
    })
}

fn canvas_input_error(error: CanvasError) -> ToolError {
    let revision = matches!(
        error,
        CanvasError::VersionMismatch { .. }
            | CanvasError::CurrentVersionMismatch { .. }
            | CanvasError::VersionOverflow { .. }
    );
    let code = if revision {
        ProductErrorCode::ProductRevisionConflict
    } else {
        ProductErrorCode::ProductInvalidInput
    };
    let reason = format!("{}: {error}", code.as_str());
    if revision {
        ToolError::PreconditionRequired { reason }
    } else {
        ToolError::InvalidArgs { reason }
    }
}

fn canvas_store_error(error: ProductStoreError) -> ToolError {
    let reason = format!("{}: {}", error.code.as_str(), error.message);
    match error.code {
        ProductErrorCode::ProductInvalidInput => ToolError::InvalidArgs { reason },
        ProductErrorCode::ProductNotFound => ToolError::InvalidInput { reason },
        ProductErrorCode::ProductRevisionConflict => ToolError::PreconditionRequired { reason },
        ProductErrorCode::ProductControlConflict
        | ProductErrorCode::ProductSessionWorkspaceMismatch => {
            ToolError::PermissionDenied { reason }
        }
        _ => storage_error(reason),
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductCanvasesResponse {
    pub workspace_id: ProductWorkspaceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_session_id: Option<ProductSessionId>,
    pub canvases: Vec<CanvasRecord>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductCanvasVersionsResponse {
    pub canvas_id: String,
    pub current_version: u64,
    pub versions: Vec<CanvasVersionMetadata>,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProductCanvasVersionsQuery {
    /// Opaque cursor from the previous page's `next_cursor`.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Newest-first page size, 1..=100. Defaults to 50.
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProductCanvasExportQuery {
    /// Immutable version to export. Omit for the current version.
    #[serde(default)]
    pub version: Option<u64>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveProductCanvasExportRequest {
    /// Immutable version to save. Omit for the current version.
    #[serde(default)]
    pub version: Option<u64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ProductCanvasExportResponse {
    pub canvas_id: String,
    pub version: u64,
    pub title: String,
    pub change_summary: String,
    /// Safe download-style basename, independent of the workspace write path.
    pub suggested_filename: String,
    /// Escaped, self-contained HTML carried in JSON, never as product HTML.
    pub html: String,
    /// Present only after the explicit save-to-workspace route succeeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Pass this exact path to CreateProductPreviewRequest on the existing
    /// isolated-origin preview endpoint. No product-origin HTML URL is issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_path: Option<String>,
    pub preview_content_type: String,
    /// Durable workspace.file_op sequence for a save; a committed file remains
    /// honestly reported if recording that derived directory fact failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_seq: Option<i64>,
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/canvases",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses(
        (status = 200, description = "Canvases owned by sessions in this workspace", body = ProductCanvasesResponse),
        (status = 404, description = "Workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Canvas ownership binding is corrupt", body = ApiErrorResponse),
        (status = 500, description = "Canvas store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn list_product_workspace_canvases(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<ProductCanvasesResponse>, ApiError> {
    let workspace = state.product_store()?.get_workspace(&workspace_id).await?;
    let canvases = canvas_store(&state)?
        .list_by_workspace(workspace_id.to_string())
        .await?;
    for canvas in &canvases {
        authorize_canvas_record(&state, &workspace, canvas).await?;
    }
    Ok(Json(ProductCanvasesResponse {
        workspace_id,
        product_session_id: None,
        canvases,
    }))
}

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/canvases",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path, description = "Product session id")),
    responses(
        (status = 200, description = "Canvases owned by this exact product session", body = ProductCanvasesResponse),
        (status = 404, description = "Product session not found", body = ApiErrorResponse),
        (status = 409, description = "Canvas ownership binding is corrupt", body = ApiErrorResponse),
        (status = 500, description = "Canvas store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn list_product_session_canvases(
    State(state): State<ApiState>,
    AxumPath(session_id): AxumPath<ProductSessionId>,
) -> Result<Json<ProductCanvasesResponse>, ApiError> {
    let context = state
        .product_store()?
        .get_session_context(&session_id)
        .await?;
    if context.session.workspace_id != context.workspace.id {
        return Err(ProductStoreError::new(
            ProductErrorCode::ProductBindingCorrupt,
            "product session workspace ownership is inconsistent",
        )
        .into());
    }
    let canvases = canvas_store(&state)?
        .list_by_session(context.workspace.id.to_string(), session_id.to_string())
        .await?;
    if canvases.iter().any(|canvas| {
        canvas.workspace_id != context.workspace.id.to_string()
            || canvas.product_session_id != session_id.to_string()
    }) {
        return Err(ProductStoreError::new(
            ProductErrorCode::ProductBindingCorrupt,
            "canvas list escaped its product session scope",
        )
        .into());
    }
    Ok(Json(ProductCanvasesResponse {
        workspace_id: context.workspace.id,
        product_session_id: Some(session_id),
        canvases,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/canvases/{canvas_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("canvas_id" = String, Path, description = "Canvas id")
    ),
    responses(
        (status = 200, description = "Current full Canvas document", body = CanvasResponse),
        (status = 404, description = "Canvas not found in this workspace", body = ApiErrorResponse),
        (status = 500, description = "Canvas store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_canvas(
    State(state): State<ApiState>,
    AxumPath((workspace_id, canvas_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<CanvasResponse>, ApiError> {
    let (_, response) = load_scoped_canvas(&state, &workspace_id, &canvas_id, None).await?;
    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/canvases/{canvas_id}/versions",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("canvas_id" = String, Path, description = "Canvas id"),
        ProductCanvasVersionsQuery
    ),
    responses(
        (status = 200, description = "One bounded newest-first page of immutable Canvas version metadata", body = ProductCanvasVersionsResponse),
        (status = 400, description = "Invalid version cursor or page limit", body = ApiErrorResponse),
        (status = 404, description = "Canvas not found in this workspace", body = ApiErrorResponse),
        (status = 500, description = "Canvas store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn list_product_canvas_versions(
    State(state): State<ApiState>,
    AxumPath((workspace_id, canvas_id)): AxumPath<(ProductWorkspaceId, String)>,
    query: Result<Query<ProductCanvasVersionsQuery>, QueryRejection>,
) -> Result<Json<ProductCanvasVersionsResponse>, ApiError> {
    let (cursor, limit) = canvas_versions_query(query)?;
    let (_, current) = load_scoped_canvas(&state, &workspace_id, &canvas_id, None).await?;
    let page = canvas_store(&state)?
        .list_versions_page(canvas_id.clone(), cursor, limit)
        .await?;
    Ok(Json(ProductCanvasVersionsResponse {
        canvas_id,
        current_version: current.canvas.current_version,
        versions: page.versions,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/canvases/{canvas_id}/versions/{version}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("canvas_id" = String, Path, description = "Canvas id"),
        ("version" = u64, Path, description = "Exact positive immutable Canvas version")
    ),
    responses(
        (status = 200, description = "One exact full Canvas snapshot", body = CanvasResponse),
        (status = 400, description = "Version must be positive", body = ApiErrorResponse),
        (status = 404, description = "Canvas or version not found in this workspace", body = ApiErrorResponse),
        (status = 500, description = "Canvas store operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_canvas_version(
    State(state): State<ApiState>,
    AxumPath((workspace_id, canvas_id, version)): AxumPath<(ProductWorkspaceId, String, u64)>,
) -> Result<Json<CanvasResponse>, ApiError> {
    let (_, response) =
        load_scoped_canvas(&state, &workspace_id, &canvas_id, Some(version)).await?;
    Ok(Json(response))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/canvases/{canvas_id}/export",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("canvas_id" = String, Path, description = "Canvas id"),
        ProductCanvasExportQuery
    ),
    responses(
        (status = 200, description = "Escaped self-contained HTML in JSON; no workspace write occurs", body = ProductCanvasExportResponse),
        (status = 400, description = "Invalid export version", body = ApiErrorResponse),
        (status = 404, description = "Canvas or version not found in this workspace", body = ApiErrorResponse),
        (status = 413, description = "Rendered Canvas exceeds the bounded export size", body = ApiErrorResponse),
        (status = 500, description = "Canvas store or export operation failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn export_product_canvas(
    State(state): State<ApiState>,
    AxumPath((workspace_id, canvas_id)): AxumPath<(ProductWorkspaceId, String)>,
    query: Result<Query<ProductCanvasExportQuery>, QueryRejection>,
) -> Result<Json<ProductCanvasExportResponse>, ApiError> {
    let Query(query) = canvas_export_query(query)?;
    let (_, response) =
        load_scoped_canvas(&state, &workspace_id, &canvas_id, query.version).await?;
    Ok(Json(render_export(&response)?))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/canvases/{canvas_id}/export",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("canvas_id" = String, Path, description = "Canvas id")
    ),
    request_body = SaveProductCanvasExportRequest,
    responses(
        (status = 200, description = "The exact immutable HTML report already existed; no write or event occurred", body = ProductCanvasExportResponse),
        (status = 201, description = "Immutable HTML snapshot explicitly saved under reports/ through the authorized workspace filesystem", body = ProductCanvasExportResponse),
        (status = 400, description = "Invalid export version or generated workspace path", body = ApiErrorResponse),
        (status = 404, description = "Canvas, version, or workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Report already exists, project trust is revoked, or the path is not writable", body = ApiErrorResponse),
        (status = 413, description = "Rendered Canvas exceeds the bounded export size", body = ApiErrorResponse),
        (status = 500, description = "Canvas store, export, or workspace write failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn save_product_canvas_export(
    State(state): State<ApiState>,
    AxumPath((workspace_id, canvas_id)): AxumPath<(ProductWorkspaceId, String)>,
    body: Result<Json<SaveProductCanvasExportRequest>, JsonRejection>,
) -> Result<(axum::http::StatusCode, Json<ProductCanvasExportResponse>), ApiError> {
    let request = super::routes::product_json(body)?;
    let (workspace, response) =
        load_scoped_canvas(&state, &workspace_id, &canvas_id, request.version).await?;
    let mut export = render_export(&response)?;
    let root = super::files::workspace_root(&workspace.kind, &workspace.canonical_root)?;
    super::trust::ensure_workspace_read_allowed(
        &state,
        &root,
        super::trust::product_workspace_kind(&workspace.kind),
    )
    .await?;
    let opened = crate::open_product_workspace(&workspace)?;
    let environment = rove_foundation::environment::local_environment(&opened);
    let saved = save_export_with_filesystem(environment.filesystem(), &export).await?;
    if !saved.created {
        // Re-saving the exact immutable bytes is a read-only replay: no second
        // workspace event or mutation nudge is manufactured.
        export.preview_path = Some(saved.path.clone());
        export.path = Some(saved.path);
        return Ok((axum::http::StatusCode::OK, Json(export)));
    }
    let event_seq = match state
        .product_store()?
        .record_workspace_file_op(
            &workspace_id,
            json!({
                "op": "canvas_export",
                "canvas_id": canvas_id.as_str(),
                "version": export.version,
                "path": saved.path.as_str(),
            })
            .to_string(),
        )
        .await
    {
        Ok(sequence) => {
            state.notify_product_events();
            Some(sequence)
        }
        Err(error) => {
            tracing::warn!(%error, "canvas export was saved but its directory event was not recorded");
            None
        }
    };
    export.preview_path = Some(saved.path.clone());
    export.path = Some(saved.path);
    export.event_seq = event_seq;
    Ok((axum::http::StatusCode::CREATED, Json(export)))
}

fn canvas_versions_query(
    query: Result<Query<ProductCanvasVersionsQuery>, QueryRejection>,
) -> Result<(Option<String>, usize), ApiError> {
    let Query(query) = query.map_err(|_| {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "canvas version page query is invalid",
        )
    })?;
    let limit = query
        .limit
        .unwrap_or(rove_product_store::CANVAS_VERSION_DEFAULT_PAGE_LIMIT);
    if limit == 0
        || limit > rove_product_store::CANVAS_VERSION_MAX_PAGE_LIMIT
        || query.cursor.as_ref().is_some_and(|cursor| {
            cursor.is_empty() || cursor.len() > 128 || cursor.trim() != cursor
        })
    {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "canvas version cursor or page limit is invalid",
        ));
    }
    Ok((query.cursor, limit))
}

fn canvas_export_query(
    query: Result<Query<ProductCanvasExportQuery>, QueryRejection>,
) -> Result<Query<ProductCanvasExportQuery>, ApiError> {
    query.map_err(|_| {
        ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "canvas export query is invalid",
        )
    })
}

async fn load_scoped_canvas(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
    canvas_id: &str,
    version: Option<u64>,
) -> Result<(ProductWorkspace, CanvasResponse), ApiError> {
    if version == Some(0) {
        return Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "canvas version must be positive",
        ));
    }
    if canvas_id.trim().is_empty() || canvas_id.len() > 256 {
        return Err(canvas_not_found());
    }
    let workspace = state.product_store()?.get_workspace(workspace_id).await?;
    let store = canvas_store(state)?;
    let response = match version {
        Some(version) => store.get_version(canvas_id.to_string(), version).await?,
        None => store.get_current(canvas_id.to_string()).await?,
    }
    .ok_or_else(canvas_not_found)?;
    authorize_canvas_record(state, &workspace, &response.canvas).await?;
    Ok((workspace, response))
}

async fn authorize_canvas_record(
    state: &ApiState,
    workspace: &ProductWorkspace,
    canvas: &CanvasRecord,
) -> Result<(), ApiError> {
    if canvas.workspace_id != workspace.id.to_string() {
        return Err(canvas_not_found());
    }
    let session_id = canvas
        .product_session_id
        .parse::<ProductSessionId>()
        .map_err(|_| {
            ProductStoreError::new(
                ProductErrorCode::ProductBindingCorrupt,
                "canvas product session identity is invalid",
            )
        })?;
    let context = match state
        .product_store()?
        .get_session_context(&session_id)
        .await
    {
        Ok(context) => context,
        Err(error) if error.code == ProductErrorCode::ProductNotFound => {
            return Err(canvas_not_found());
        }
        Err(error) => return Err(error.into()),
    };
    if context.session.id != session_id
        || context.session.workspace_id != workspace.id
        || context.workspace.id != workspace.id
    {
        return Err(canvas_not_found());
    }
    Ok(())
}

fn canvas_not_found() -> ApiError {
    ApiError::not_found_with_code(
        ProductErrorCode::ProductNotFound.as_str(),
        "canvas not found in this workspace",
    )
}

fn canvas_store(state: &ApiState) -> Result<CanvasStore, ApiError> {
    Ok(state.canvases()?.as_ref().clone())
}

fn render_export(response: &CanvasResponse) -> Result<ProductCanvasExportResponse, ApiError> {
    let html = match render_canvas_html(&response.document, &response.version) {
        Ok(html) => html,
        Err(CanvasExportError::OutputTooLarge { .. }) => {
            return Err(canvas_export_too_large());
        }
        Err(_) => {
            return Err(ApiError::internal(
                "canvas export could not render a validated snapshot",
            ));
        }
    };
    if html.len() > rove_product_store::MAX_CANVAS_EXPORT_BYTES {
        return Err(canvas_export_too_large());
    }
    let suggested_filename = safe_canvas_filename(
        &response.document.title,
        &response.canvas.canvas_id,
        response.version.version,
    );
    Ok(ProductCanvasExportResponse {
        canvas_id: response.canvas.canvas_id.clone(),
        version: response.version.version,
        title: response.document.title.clone(),
        change_summary: response.version.change_summary.clone(),
        suggested_filename,
        html,
        path: None,
        preview_path: None,
        preview_content_type: "text/html; charset=utf-8".to_string(),
        event_seq: None,
    })
}

fn canvas_export_too_large() -> ApiError {
    ApiError::payload_too_large_with_code(
        ProductErrorCode::ProductArtifactTooLarge.as_str(),
        "rendered canvas exceeds the export size limit",
    )
}

#[derive(Debug)]
struct SavedCanvasExport {
    path: String,
    created: bool,
}

async fn save_export_with_filesystem(
    filesystem: &dyn WorkspaceFileSystem,
    export: &ProductCanvasExportResponse,
) -> Result<SavedCanvasExport, ApiError> {
    let path = format!("reports/{}", export.suggested_filename);
    // create_utf8 is the same canonicalizing/no-symlink workspace write
    // boundary used by file tools. It never overwrites an existing report.
    match filesystem.create_utf8(&path, &export.html).await {
        Ok(_) => Ok(SavedCanvasExport {
            path,
            created: true,
        }),
        Err(EnvironmentError::Conflict(_)) => {
            // An immutable export is idempotent only when every existing byte
            // matches. The bounded binary read also rejects oversized, invalid
            // UTF-8, or unrelated content without rewriting it.
            let existing = filesystem
                .read_relative_bytes(&path, rove_product_store::MAX_CANVAS_EXPORT_BYTES)
                .await
                .map_err(map_export_write_error)?;
            if !existing.truncated && existing.bytes == export.html.as_bytes() {
                Ok(SavedCanvasExport {
                    path,
                    created: false,
                })
            } else {
                Err(ApiError::conflict_with_code(
                    ProductErrorCode::ProductFileOpConflict.as_str(),
                    "canvas report already exists with different content",
                ))
            }
        }
        Err(error) => Err(map_export_write_error(error)),
    }
}

fn map_export_write_error(error: EnvironmentError) -> ApiError {
    match error {
        EnvironmentError::InvalidPath(_) | EnvironmentError::Boundary => {
            ApiError::bad_request_with_code(
                ProductErrorCode::ProductFileOpInvalidInput.as_str(),
                "canvas report path must stay inside the workspace",
            )
        }
        EnvironmentError::Conflict(_) => ApiError::conflict_with_code(
            ProductErrorCode::ProductFileOpConflict.as_str(),
            "canvas report already exists at this immutable version path",
        ),
        EnvironmentError::CapabilityUnavailable(_)
        | EnvironmentError::SandboxUnavailable { .. } => ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            "workspace file writes are not permitted on this workspace",
        ),
        EnvironmentError::NotFound | EnvironmentError::ResourceNotFound(_) => {
            ApiError::not_found_with_code(
                ProductErrorCode::ProductFileOpConflict.as_str(),
                "canvas report parent could not be created",
            )
        }
        EnvironmentError::ResourceLimit(_) | EnvironmentError::StaleObservation => {
            ApiError::conflict_with_code(
                ProductErrorCode::ProductFileOpConflict.as_str(),
                "canvas report write exceeded a filesystem boundary",
            )
        }
        EnvironmentError::Timeout(_) | EnvironmentError::Cancelled | EnvironmentError::Host(_) => {
            ApiError::internal("canvas report workspace write failed")
        }
    }
}

fn safe_canvas_filename(title: &str, canvas_id: &str, version: u64) -> String {
    let mut slug = String::new();
    let mut separator = false;
    for character in title.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            if separator && !slug.is_empty() && slug.len() < MAX_SAFE_TITLE_BYTES {
                slug.push('-');
            }
            separator = false;
            if slug.len() < MAX_SAFE_TITLE_BYTES {
                slug.push(character);
            }
        } else {
            separator = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() || is_reserved_windows_filename(&slug) {
        slug = "canvas".to_string();
    }
    format!("{slug}-{}-v{version}.html", short_canvas_id(canvas_id))
}

fn short_canvas_id(canvas_id: &str) -> String {
    let safe = safe_canvas_id(canvas_id);
    let identity = safe.strip_prefix("canvas-").unwrap_or(safe.as_str());
    // Keep the random suffix of generated canvas ULIDs rather than the common
    // prefix/timestamp. All characters are ASCII, so this byte slice is safe.
    let start = identity.len().saturating_sub(20);
    let short = &identity[start..];
    if short.is_empty() {
        "canvas".to_string()
    } else {
        short.to_string()
    }
}

fn safe_canvas_id(canvas_id: &str) -> String {
    if !canvas_id.is_empty()
        && canvas_id.len() <= rove_product_store::MAX_CANVAS_ID_BYTES
        && canvas_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        canvas_id.to_string()
    } else {
        // Production IDs already take the readable branch. Hashing a legacy or
        // externally seeded unsafe ID keeps the generated path bounded without
        // lossy character replacement collisions.
        format!("canvas-{:x}", Sha256::digest(canvas_id.as_bytes()))
    }
}

fn is_reserved_windows_filename(value: &str) -> bool {
    matches!(value, "con" | "prn" | "aux" | "nul")
        || (value.len() == 4
            && (value.starts_with("com") || value.starts_with("lpt"))
            && value
                .as_bytes()
                .last()
                .is_some_and(|digit| matches!(*digit, b'1'..=b'9')))
}

fn canvas_evidence_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "kind", "reference", "label"],
        "properties": {
            "id": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_ID_BYTES},
            "kind": {"type": "string", "enum": ["wiki_page", "knowledge_source", "workspace_file", "subtask"]},
            "reference": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_EVIDENCE_REFERENCE_BYTES},
            "label": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_EVIDENCE_LABEL_BYTES},
            "excerpt": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_EVIDENCE_EXCERPT_BYTES}
        }
    })
}

/// JSON Schema's oneOf is intentionally not used: the runtime's bounded schema
/// dialect excludes it. The model-facing schema names every allowed property;
/// strict serde dispatch on `kind` then rejects fields belonging to other kinds.
fn canvas_block_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["kind", "id"],
        "properties": {
            "kind": {"type": "string", "enum": ["metric", "comparison", "chart", "timeline", "evidence_gallery", "text"]},
            "id": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_ID_BYTES},
            "label": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_METRIC_LABEL_BYTES},
            "value": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_METRIC_VALUE_BYTES},
            "delta": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_METRIC_DELTA_BYTES},
            "tone": {"type": "string", "enum": ["neutral", "positive", "negative", "warning"]},
            "columns": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_COMPARISON_COLUMNS, "items": {"type": "string"}},
            "rows": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_COMPARISON_ROWS, "items": {
                "type": "object", "additionalProperties": false, "required": ["cells"],
                "properties": {"cells": {"type": "array", "items": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_COMPARISON_CELL_BYTES}}}
            }},
            "chart_type": {"type": "string", "enum": ["bar", "line"]},
            "labels": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_CHART_LABELS, "items": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_EVIDENCE_LABEL_BYTES}},
            "series": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_CHART_SERIES, "items": {
                "type": "object", "additionalProperties": false, "required": ["name", "values"],
                "properties": {
                    "name": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_CHART_SERIES_NAME_BYTES},
                    "values": {"type": "array", "items": {"type": "number"}}
                }
            }},
            "entries": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_TIMELINE_ENTRIES, "items": {
                "type": "object", "additionalProperties": false, "required": ["date", "title", "description"],
                "properties": {
                    "date": {"type": "string"},
                    "title": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_TIMELINE_TITLE_BYTES},
                    "description": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_TIMELINE_DESCRIPTION_BYTES},
                    "evidence_ids": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_EVIDENCE_REFS, "items": {"type": "string"}}
                }
            }},
            "evidence_ids": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_EVIDENCE_REFS, "items": {"type": "string"}},
            "format": {"type": "string", "enum": ["plain", "markdown"]},
            "text": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_TEXT_BYTES}
        }
    })
}

fn canvas_create_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "blocks", "evidence"],
        "properties": {
            "title": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_TITLE_BYTES},
            "summary": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_SUMMARY_BYTES},
            "blocks": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_BLOCKS, "items": canvas_block_schema()},
            "evidence": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_EVIDENCE, "items": canvas_evidence_schema()}
        }
    })
}

fn canvas_update_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["canvas_id", "mutation", "change_summary"],
        "properties": {
            "canvas_id": {"type": "string", "minLength": 1, "maxLength": 128},
            "change_summary": {"type": "string", "minLength": 1, "maxLength": 2_000},
            "mutation": {
                "type": "object", "additionalProperties": false, "required": ["base_version"],
                "properties": {
                    "base_version": {"type": "integer", "minimum": 1},
                    "title": {"type": "string", "minLength": 1, "maxLength": rove_product_store::MAX_CANVAS_TITLE_BYTES},
                    "summary": {"type": "string", "maxLength": rove_product_store::MAX_CANVAS_SUMMARY_BYTES},
                    "add_blocks": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_BLOCKS, "items": canvas_block_schema()},
                    "replace_blocks": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_BLOCKS, "items": canvas_block_schema()},
                    "remove_block_ids": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_BLOCKS, "items": {"type": "string"}},
                    "upsert_evidence": {"type": "array", "maxItems": rove_product_store::MAX_CANVAS_EVIDENCE, "items": canvas_evidence_schema()}
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rove_core::{ToolContext, ToolRegistry};
    use rove_foundation::root::Workspace;
    use rove_product_store::{
        CanvasTextFormat, CreateProductSessionRequest, CreateProductWorkspaceRequest,
        ProductSession, ProductStore, ProductWorkspaceKind,
    };
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;

    #[derive(Default)]
    struct TestEvidenceVerifier {
        seen: Mutex<Vec<String>>,
    }

    impl CanvasEvidenceVerifier for TestEvidenceVerifier {
        fn verify<'a>(
            &'a self,
            identity: &'a CanvasToolIdentity,
            evidence: &'a [CanvasEvidence],
        ) -> Pin<Box<dyn Future<Output = Result<(), ToolError>> + Send + 'a>> {
            Box::pin(async move {
                assert!(!identity.workspace_id.is_empty());
                assert!(!identity.product_session_id.is_empty());
                let mut seen = self.seen.lock().unwrap();
                for item in evidence {
                    if item.reference.starts_with("foreign:") {
                        return Err(ToolError::PermissionDenied {
                            reason: "canvas_evidence_workspace_mismatch: foreign evidence"
                                .to_string(),
                        });
                    }
                    seen.push(item.reference.clone());
                }
                Ok(())
            })
        }
    }

    struct Fixture {
        canvas_store: CanvasStore,
        product_store: Arc<dyn ProductStore>,
        workspace: ProductWorkspace,
        session: ProductSession,
        verifier: Arc<TestEvidenceVerifier>,
        notifications: Arc<AtomicUsize>,
        _temp: TempDir,
    }

    impl Fixture {
        async fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let database_path = temp.path().join("product.sqlite");
            let product_store =
                rove_product_store::store::open_product_store(database_path.clone(), 5_000)
                    .unwrap();
            let workspace_root = temp.path().join("workspace");
            std::fs::create_dir(&workspace_root).unwrap();
            let workspace = product_store
                .create_workspace(CreateProductWorkspaceRequest {
                    root: workspace_root,
                    kind: ProductWorkspaceKind::Folder,
                    display_name: Some("Canvas tests".to_string()),
                    pinned: false,
                })
                .await
                .unwrap();
            let session = product_store
                .create_session(CreateProductSessionRequest {
                    workspace_id: workspace.id.clone(),
                    title: Some("Canvas session".to_string()),
                })
                .await
                .unwrap();
            Self {
                canvas_store: CanvasStore::new(database_path),
                product_store,
                workspace,
                session,
                verifier: Arc::new(TestEvidenceVerifier::default()),
                notifications: Arc::new(AtomicUsize::new(0)),
                _temp: temp,
            }
        }

        fn identity(&self) -> CanvasToolIdentity {
            self.identity_for_session(&self.session.id)
        }

        fn identity_for_session(&self, session_id: &ProductSessionId) -> CanvasToolIdentity {
            CanvasToolIdentity {
                workspace_id: self.workspace.id.to_string(),
                product_session_id: session_id.to_string(),
                run_id: "run-canvas-test".to_string(),
            }
        }

        fn context(&self) -> CanvasToolContext {
            self.context_for_identity(self.identity())
        }

        fn context_for_identity(&self, identity: CanvasToolIdentity) -> CanvasToolContext {
            let notifications = self.notifications.clone();
            CanvasToolContext::new(
                self.canvas_store.clone(),
                identity,
                self.verifier.clone(),
                Arc::new(move || {
                    notifications.fetch_add(1, Ordering::SeqCst);
                }),
            )
        }

        async fn create(
            &self,
            title: &str,
            call_id: CallId,
            blocks: Vec<CanvasBlock>,
            evidence: Vec<CanvasEvidence>,
        ) -> Value {
            execute_tool(
                &canvas_create_tool(self.context()),
                json!({"title": title, "blocks": blocks, "evidence": evidence}),
                call_id,
            )
            .await
        }
    }

    async fn execute_tool(tool: &ApiWorkbenchTool, args: Value, call_id: CallId) -> Value {
        let context = ToolContext::new(call_id, CancellationToken::new());
        let output = tool.execute(args, &context).await.unwrap();
        serde_json::from_str(&output.content).unwrap()
    }

    fn text_block(id: &str, text: &str) -> CanvasBlock {
        CanvasBlock::Text {
            id: id.to_string(),
            format: CanvasTextFormat::Plain,
            text: text.to_string(),
        }
    }

    fn evidence(reference: &str) -> CanvasEvidence {
        serde_json::from_value(json!({
            "id": "evidence-1",
            "kind": "wiki_page",
            "reference": reference,
            "label": "Evidence",
            "excerpt": "bounded excerpt"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn tools_create_list_update_and_replay_exact_versions() {
        let fixture = Fixture::new().await;
        let create_call = CallId::new();
        let blocks = vec![text_block("intro", "Version one")];
        let created = fixture
            .create("Shared title", create_call, blocks.clone(), Vec::new())
            .await;
        let canvas_id = created["canvas_id"].as_str().unwrap().to_string();
        assert_eq!(created["version"], 1);
        assert_eq!(created["current_version"], 1);
        assert_eq!(created["title"], "Shared title");
        assert_eq!(created["change_summary"], "Created canvas");
        assert_eq!(created["trace"]["call_id"], create_call.to_string());
        assert_eq!(created["trace"]["run_id"], "run-canvas-test");

        let mut mutation = CanvasMutation::new(1);
        mutation
            .add_blocks
            .push(text_block("second", "Version two"));
        let update_call = CallId::new();
        let update_tool = canvas_update_tool(fixture.context());
        let update_args = json!({
            "canvas_id": canvas_id,
            "mutation": mutation,
            "change_summary": "Add second block"
        });
        let updated = execute_tool(&update_tool, update_args.clone(), update_call).await;
        assert_eq!(updated["version"], 2);
        assert_eq!(updated["current_version"], 2);

        let mut later = CanvasMutation::new(2);
        later.title = Some("Current title".to_string());
        execute_tool(
            &update_tool,
            json!({
                "canvas_id": canvas_id,
                "mutation": later,
                "change_summary": "Rename current title"
            }),
            CallId::new(),
        )
        .await;

        // Both stores replay by ToolContext.call_id, including an update whose
        // original base version is stale by the time the retry arrives.
        let create_replay = fixture
            .create("Shared title", create_call, blocks, Vec::new())
            .await;
        assert_eq!(create_replay["canvas_id"], canvas_id);
        assert_eq!(create_replay["version"], 1);
        assert_eq!(create_replay["current_version"], 3);
        let update_replay = execute_tool(&update_tool, update_args, update_call).await;
        assert_eq!(update_replay["version"], 2);
        assert_eq!(update_replay["current_version"], 3);
        assert_eq!(update_replay["title"], "Current title");

        let versions = fixture
            .canvas_store
            .list_versions(canvas_id.clone())
            .await
            .unwrap();
        assert_eq!(
            versions
                .iter()
                .map(|version| version.version)
                .collect::<Vec<_>>(),
            [3, 2, 1]
        );
        let version_one = fixture
            .canvas_store
            .get_version(canvas_id.clone(), 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(version_one.document.title, "Shared title");
        assert_eq!(
            version_one.document.blocks,
            vec![text_block("intro", "Version one")]
        );
        assert_eq!(
            fixture
                .canvas_store
                .list_by_session(
                    fixture.workspace.id.to_string(),
                    fixture.session.id.to_string()
                )
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(fixture.notifications.load(Ordering::SeqCst) >= 5);
    }

    #[tokio::test]
    async fn stale_replay_after_large_history_skips_revalidation_and_preserves_version() {
        let fixture = Fixture::new().await;
        let created = fixture
            .create("Long history", CallId::new(), Vec::new(), Vec::new())
            .await;
        let canvas_id = created["canvas_id"].as_str().unwrap().to_string();
        let update_tool = canvas_update_tool(fixture.context());
        let update_call = CallId::new();
        let original_args = json!({
            "canvas_id": canvas_id,
            "mutation": {
                "base_version": 1,
                "upsert_evidence": [evidence("local-page")]
            },
            "change_summary": "Attach evidence"
        });
        let original = execute_tool(&update_tool, original_args.clone(), update_call).await;
        assert_eq!(original["version"], 2);
        assert_eq!(fixture.verifier.seen.lock().unwrap().len(), 1);

        for base_version in 2..=32 {
            execute_tool(
                &update_tool,
                json!({
                    "canvas_id": canvas_id,
                    "mutation": {"base_version": base_version},
                    "change_summary": format!("Version {}", base_version + 1)
                }),
                CallId::new(),
            )
            .await;
        }
        fixture.verifier.seen.lock().unwrap().clear();
        let replay = execute_tool(&update_tool, original_args, update_call).await;
        assert_eq!(replay["version"], 2);
        assert_eq!(replay["current_version"], 33);
        assert!(fixture.verifier.seen.lock().unwrap().is_empty());
        assert_eq!(
            fixture
                .canvas_store
                .get_current(canvas_id.clone())
                .await
                .unwrap()
                .unwrap()
                .canvas
                .current_version,
            33
        );

        let mut cursor = None;
        let mut page_count = 0;
        let mut seen = BTreeSet::new();
        loop {
            let page = fixture
                .canvas_store
                .list_versions_page(canvas_id.clone(), cursor.clone(), 7)
                .await
                .unwrap();
            assert!(page.versions.len() <= 7);
            assert_eq!(page.has_more, page.next_cursor.is_some());
            for version in &page.versions {
                assert!(seen.insert(version.version));
            }
            page_count += 1;
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(page_count, 5);
        assert_eq!(seen.len(), 33);
        assert_eq!(seen.first(), Some(&1));
        assert_eq!(seen.last(), Some(&33));

        for limit in [0, rove_product_store::CANVAS_VERSION_MAX_PAGE_LIMIT + 1] {
            let error = canvas_versions_query(Ok(Query(ProductCanvasVersionsQuery {
                cursor: None,
                limit: Some(limit),
            })))
            .unwrap_err();
            assert_eq!(error.status(), axum::http::StatusCode::BAD_REQUEST);
        }
        let (_, default_limit) =
            canvas_versions_query(Ok(Query(ProductCanvasVersionsQuery::default()))).unwrap();
        assert_eq!(
            default_limit,
            rove_product_store::CANVAS_VERSION_DEFAULT_PAGE_LIMIT
        );
    }

    #[tokio::test]
    async fn stale_base_version_and_foreign_session_updates_do_not_mutate() {
        let fixture = Fixture::new().await;
        let created = fixture
            .create("Versioned", CallId::new(), Vec::new(), Vec::new())
            .await;
        let canvas_id = created["canvas_id"].as_str().unwrap().to_string();
        let update = canvas_update_tool(fixture.context());
        execute_tool(
            &update,
            json!({
                "canvas_id": canvas_id,
                "mutation": {"base_version": 1, "summary": "new"},
                "change_summary": "Advance"
            }),
            CallId::new(),
        )
        .await;

        let stale_context = ToolContext::new(CallId::new(), CancellationToken::new());
        let stale = update
            .execute(
                json!({
                    "canvas_id": canvas_id,
                    "mutation": {"base_version": 1, "title": "stale"},
                    "change_summary": "Stale write"
                }),
                &stale_context,
            )
            .await
            .unwrap_err();
        assert!(matches!(stale, ToolError::PreconditionRequired { .. }));
        assert!(stale.to_string().contains("product_revision_conflict"));

        let other_session = fixture
            .product_store
            .create_session(CreateProductSessionRequest {
                workspace_id: fixture.workspace.id.clone(),
                title: Some("Other session".to_string()),
            })
            .await
            .unwrap();
        let foreign_tool = canvas_update_tool(
            fixture.context_for_identity(fixture.identity_for_session(&other_session.id)),
        );
        let foreign_context = ToolContext::new(CallId::new(), CancellationToken::new());
        let foreign = foreign_tool
            .execute(
                json!({
                    "canvas_id": canvas_id,
                    "mutation": {"base_version": 2, "title": "foreign"},
                    "change_summary": "Foreign write"
                }),
                &foreign_context,
            )
            .await
            .unwrap_err();
        assert!(matches!(foreign, ToolError::PermissionDenied { .. }));
        let current = fixture
            .canvas_store
            .get_current(canvas_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.document.version, 2);
        assert_eq!(current.document.title, "Versioned");
    }

    #[tokio::test]
    async fn foreign_or_unbounded_evidence_is_rejected_before_persistence() {
        let fixture = Fixture::new().await;
        let context = ToolContext::new(CallId::new(), CancellationToken::new());
        let error = canvas_create_tool(fixture.context())
            .execute(
                json!({
                    "title": "Foreign",
                    "blocks": [],
                    "evidence": [evidence("foreign:wiki-page")]
                }),
                &context,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::PermissionDenied { .. }));
        assert!(
            fixture
                .canvas_store
                .list_by_workspace(fixture.workspace.id.to_string())
                .await
                .unwrap()
                .is_empty()
        );

        let mut oversized = evidence("local-page");
        oversized.excerpt =
            Some("x".repeat(rove_product_store::MAX_CANVAS_EVIDENCE_EXCERPT_BYTES + 1));
        let context = ToolContext::new(CallId::new(), CancellationToken::new());
        let error = canvas_create_tool(fixture.context())
            .execute(
                json!({"title": "Oversized", "blocks": [], "evidence": [oversized]}),
                &context,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs { .. }));
        assert!(fixture.verifier.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn same_title_canvases_have_distinct_identity_and_history() {
        let fixture = Fixture::new().await;
        let first = fixture
            .create("Duplicate title", CallId::new(), Vec::new(), Vec::new())
            .await;
        let second = fixture
            .create("Duplicate title", CallId::new(), Vec::new(), Vec::new())
            .await;
        assert_ne!(first["canvas_id"], second["canvas_id"]);
        assert_eq!(first["title"], second["title"]);
        let canvases = fixture
            .canvas_store
            .list_by_workspace(fixture.workspace.id.to_string())
            .await
            .unwrap();
        assert_eq!(canvases.len(), 2);
        assert_eq!(
            canvases
                .iter()
                .filter(|canvas| canvas.title == "Duplicate title")
                .count(),
            2
        );
        let first_snapshot = fixture
            .canvas_store
            .get_current(first["canvas_id"].as_str().unwrap().to_string())
            .await
            .unwrap()
            .unwrap();
        let second_snapshot = fixture
            .canvas_store
            .get_current(second["canvas_id"].as_str().unwrap().to_string())
            .await
            .unwrap()
            .unwrap();
        let first_export = render_export(&first_snapshot).unwrap();
        let second_export = render_export(&second_snapshot).unwrap();
        assert_ne!(
            first_export.suggested_filename,
            second_export.suggested_filename
        );
        assert!(
            first_export
                .suggested_filename
                .contains(short_canvas_id(&first_snapshot.canvas.canvas_id).as_str())
        );
        assert!(
            second_export
                .suggested_filename
                .contains(short_canvas_id(&second_snapshot.canvas.canvas_id).as_str())
        );

        let opened = Workspace::open_folder(&fixture.workspace.canonical_root).unwrap();
        let environment = rove_foundation::environment::local_environment(&opened);
        let first_saved = save_export_with_filesystem(environment.filesystem(), &first_export)
            .await
            .unwrap();
        let second_saved = save_export_with_filesystem(environment.filesystem(), &second_export)
            .await
            .unwrap();
        assert!(first_saved.created);
        assert!(second_saved.created);
        assert_ne!(first_saved.path, second_saved.path);
    }

    #[tokio::test]
    async fn export_escapes_html_and_save_uses_the_bounded_workspace_boundary() {
        let fixture = Fixture::new().await;
        let document = CanvasDocument::try_new(
            "../../<title><script>alert('x')</script>",
            Some("<b>summary</b>".to_string()),
            vec![text_block("text", "<img src=x onerror=alert(1)> & text")],
            Vec::new(),
        )
        .unwrap();
        let snapshot = fixture
            .canvas_store
            .create(
                "canvas-export".to_string(),
                fixture.workspace.id.to_string(),
                fixture.session.id.to_string(),
                document,
                "export-create".to_string(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap();
        let export = render_export(&snapshot).unwrap();
        assert!(
            export
                .html
                .contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt;")
        );
        assert!(
            export
                .html
                .contains("&lt;img src=x onerror=alert(1)&gt; &amp; text")
        );
        assert!(!export.html.contains("<script"));
        assert!(!export.html.contains("<img"));
        assert!(!export.suggested_filename.contains('/'));
        assert!(!export.suggested_filename.contains('\\'));
        assert!(!export.suggested_filename.contains(".."));
        assert!(export.suggested_filename.ends_with("-v1.html"));
        assert!(export.suggested_filename.contains("export"));

        let opened = Workspace::open_folder(&fixture.workspace.canonical_root).unwrap();
        let environment = rove_foundation::environment::local_environment(&opened);
        let saved = save_export_with_filesystem(environment.filesystem(), &export)
            .await
            .unwrap();
        assert!(saved.created);
        let path = saved.path.clone();
        assert!(path.starts_with("reports/"));
        assert!(Path::new(&path).is_relative());
        let full = fixture.workspace.canonical_root.join(&path);
        assert!(full.starts_with(&fixture.workspace.canonical_root));
        assert_eq!(std::fs::read_to_string(&full).unwrap(), export.html);
        let after = fixture
            .canvas_store
            .get_current(snapshot.canvas.canvas_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after, snapshot);

        let replay = save_export_with_filesystem(environment.filesystem(), &export)
            .await
            .unwrap();
        assert!(!replay.created);
        assert_eq!(replay.path, path);
        assert_eq!(std::fs::read_to_string(&full).unwrap(), export.html);

        std::fs::write(&full, "changed report").unwrap();
        let conflict = save_export_with_filesystem(environment.filesystem(), &export)
            .await
            .unwrap_err();
        assert_eq!(conflict.status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(
            conflict.code(),
            ProductErrorCode::ProductFileOpConflict.as_str()
        );
        assert_eq!(std::fs::read_to_string(full).unwrap(), "changed report");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn export_save_refuses_a_symlinked_reports_parent() {
        let fixture = Fixture::new().await;
        let document = CanvasDocument::try_new("Safe title", None, Vec::new(), Vec::new()).unwrap();
        let snapshot = fixture
            .canvas_store
            .create(
                "canvas-symlink".to_string(),
                fixture.workspace.id.to_string(),
                fixture.session.id.to_string(),
                document,
                "symlink-create".to_string(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap();
        let export = render_export(&snapshot).unwrap();
        let outside = fixture._temp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, fixture.workspace.canonical_root.join("reports"))
            .unwrap();
        let opened = Workspace::open_folder(&fixture.workspace.canonical_root).unwrap();
        let environment = rove_foundation::environment::local_environment(&opened);
        assert!(
            save_export_with_filesystem(environment.filesystem(), &export)
                .await
                .is_err()
        );
        assert!(!outside.join(&export.suggested_filename).exists());
    }

    #[test]
    fn descriptors_are_nonparallel_derived_outputs_with_strict_closed_inputs() {
        // The descriptor test does not need a runtime or database. Build the
        // minimal context directly and let ToolRegistry validate both schemas.
        let temp = tempfile::tempdir().unwrap();
        let context = CanvasToolContext::new(
            CanvasStore::new(temp.path().join("product.sqlite")),
            CanvasToolIdentity {
                workspace_id: "workspace".to_string(),
                product_session_id: "session".to_string(),
                run_id: "run".to_string(),
            },
            Arc::new(TestEvidenceVerifier::default()),
            Arc::new(|| {}),
        );
        let create = canvas_create_tool(context.clone());
        let update = canvas_update_tool(context);
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(create));
        registry.register(Box::new(update));
        for (name, capability) in [
            (CANVAS_CREATE_NAME, CANVAS_CREATE_CAPABILITY),
            (CANVAS_UPDATE_NAME, CANVAS_UPDATE_CAPABILITY),
        ] {
            let descriptor = registry.descriptor(name).unwrap();
            assert_eq!(descriptor.capability_id.as_deref(), Some(capability));
            assert!(!descriptor.destructive);
            assert!(!descriptor.parallel_safe);
        }
        let create_schema = registry.descriptor(CANVAS_CREATE_NAME).unwrap().parameters;
        assert_eq!(create_schema["additionalProperties"], false);
        assert!(
            create_schema
                .pointer("/properties/blocks/items/properties/html")
                .is_none()
        );
        assert!(
            create_schema
                .pointer("/properties/blocks/items/properties/css")
                .is_none()
        );
        let error = rove_core::validate_tool_args(
            &create_schema,
            &json!({"title": "Bad", "blocks": [], "evidence": [], "script": "alert(1)"}),
        )
        .unwrap_err();
        assert!(matches!(error, ToolError::InvalidArgs { .. }));
    }
}
