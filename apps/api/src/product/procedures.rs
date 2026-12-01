//! Operator surface for memory skill extraction: workspace procedure
//! candidates distilled by the extraction pipeline.
//!
//! Procedures are methods, not facts: they never enter recall, search, FTS or
//! the memory catalog, and they live only in the workspace memory store —
//! extraction is workspace-scoped always, so there are deliberately no
//! user-store variants of these routes. The list surface carries metadata and
//! corroboration counts only; the detail surface renders summary and body
//! verbatim because it is the operator review surface — what the operator sees
//! is exactly what promotion publishes. Promotion writes the rendered document
//! into the workspace procedure root where file authority takes over, and
//! diverged files refuse rather than clobbering.
//!
//! Store access follows the product memory endpoints exactly: `MemoryStore`
//! holds a cross-process flock for its whole lifetime, so every handle is
//! opened short-lived inside `spawn_blocking` and dropped before the response
//! is built.

use std::io::ErrorKind;

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use rove_state::memory::evidence::MemoryEvidenceLink;
use rove_state::memory::procedure::{
    ProcedureCandidate, ProcedureCandidateStatus, ProcedureMode, ProcedurePromotion,
    ProcedureRetirementOutcome, ProcedureRiskLevel, is_valid_procedure_slug,
};
use rove_state::memory::store::{MemoryStore, sqlite_memory_enabled};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::*;
use crate::docs;
use crate::{ApiError, ApiErrorResponse, ApiState};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProductMemoryProcedureStatus {
    Observation,
    Candidate,
    Promoted,
    Retired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProductMemoryProcedureMode {
    Diagnose,
    Remediate,
    Verify,
    General,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProductMemoryProcedureRiskLevel {
    Low,
    Medium,
    High,
}

/// One verified evidence link, exposed exactly as the store serializes it: a
/// session-local byte span of the redacted transcript projection. Links attest
/// provenance; they grant no access by themselves.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductMemoryProcedureEvidenceLink {
    pub session_id: String,
    pub source_ref: String,
    pub offset: usize,
    pub end: usize,
    pub role: String,
    pub text_sha256: String,
}

/// One procedure candidate as the list surface reports it: metadata and
/// corroboration counts, never the distilled body. The body is the review
/// payload and belongs to the detail surface alone.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductMemoryProcedure {
    pub slug: String,
    pub status: ProductMemoryProcedureStatus,
    pub revision: u64,
    pub title: String,
    pub mode: ProductMemoryProcedureMode,
    pub risk_level: ProductMemoryProcedureRiskLevel,
    pub evidence_count: usize,
    /// Distinct sessions whose runs contributed accepted evidence — the count
    /// corroboration actually measures, never raw observations.
    pub contributing_session_count: usize,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductMemoryProceduresResponse {
    pub procedures: Vec<ProductMemoryProcedure>,
    pub total: usize,
}

/// The full candidate row: summary and body verbatim, because this is the
/// surface the operator reviews before promotion — what is confirmed here is
/// exactly what lands in Git.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductMemoryProcedureDetailResponse {
    pub slug: String,
    pub status: ProductMemoryProcedureStatus,
    pub revision: u64,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub mode: ProductMemoryProcedureMode,
    pub risk_level: ProductMemoryProcedureRiskLevel,
    pub evidence: Vec<ProductMemoryProcedureEvidenceLink>,
    pub contributing_sessions: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductMemoryProcedurePromotionResponse {
    /// Workspace-relative path the procedure document was written to.
    pub path: String,
    /// True when the promotion was already complete — a retried call, not a
    /// new act.
    pub already_promoted: bool,
    /// The row's status after the act, re-read rather than assumed: a
    /// concurrent retirement between admission read and commit can leave the
    /// file published and the row terminal, and the response must say so.
    pub status: ProductMemoryProcedureStatus,
}

/// What a retirement request actually did. `missing` never appears in a
/// response — absence is a 404 — but the store reports it distinctly, so the
/// mapping is deliberate rather than a default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProductMemoryProcedureRetirementOutcome {
    /// The row flipped terminal in this call.
    Retired,
    /// The row was already retired: a repeated call, not an error. Retirement
    /// is idempotent because repeating it is the convergence path that
    /// withdraws a crash-orphaned byte-identical machine file.
    AlreadyRetired,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct ProductMemoryProcedureRetirementResponse {
    pub outcome: ProductMemoryProcedureRetirementOutcome,
    /// True when the workspace procedure file was byte-identical machine
    /// distillation and is now withdrawn; a diverged operator-owned file
    /// survives untouched, because file authority means the file wins ties.
    pub file_withdrawn: bool,
    /// The row's status after the act, re-read rather than assumed.
    pub status: ProductMemoryProcedureStatus,
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/memory/procedures",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses(
        (status = 200, description = "Procedure candidate metadata rows without bodies; empty for unmanaged legacy memory storage", body = ProductMemoryProceduresResponse),
        (status = 404, description = "Product workspace not found", body = ApiErrorResponse),
        (status = 409, description = "Memory storage is unbounded, unsafe, corrupt, or requires explicit schema upgrade", body = ApiErrorResponse),
        (status = 500, description = "Memory procedure read failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn list_product_memory_procedures(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<ProductMemoryProceduresResponse>, ApiError> {
    let (memory_dir, _) = product_procedure_context(&state, &workspace_id).await?;
    let rows = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<ProcedureCandidate>> {
        let Some(store) = open_procedure_store(&memory_dir)? else {
            // Unmanaged legacy Markdown memory has no procedure pipeline
            // at all, so the empty listing is the honest answer rather
            // than an error: no rows can exist where no rows can be
            // written.
            return Ok(Vec::new());
        };
        store.list_procedure_candidates()
    })
    .await
    .map_err(|_| product_procedure_internal())?
    .map_err(map_procedure_store_error)?;
    let procedures = rows.iter().map(procedure_row_summary).collect::<Vec<_>>();
    let total = procedures.len();
    Ok(Json(ProductMemoryProceduresResponse { procedures, total }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/memory/procedures/{slug}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("slug" = String, Path, description = "Validated memory procedure slug")
    ),
    responses(
        (status = 200, description = "Full procedure candidate detail with verbatim summary and body", body = ProductMemoryProcedureDetailResponse),
        (status = 400, description = "Invalid memory procedure slug", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or procedure candidate not found", body = ApiErrorResponse),
        (status = 409, description = "Memory storage is unbounded, unsafe, corrupt, or requires explicit schema upgrade", body = ApiErrorResponse),
        (status = 500, description = "Memory procedure read failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn get_product_memory_procedure(
    State(state): State<ApiState>,
    AxumPath((workspace_id, slug)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<ProductMemoryProcedureDetailResponse>, ApiError> {
    validate_product_procedure_slug(&slug)?;
    let (memory_dir, _) = product_procedure_context(&state, &workspace_id).await?;
    let probe = slug.clone();
    let row =
        tokio::task::spawn_blocking(move || -> std::io::Result<Option<ProcedureCandidate>> {
            let Some(store) = open_procedure_store(&memory_dir)? else {
                return Ok(None);
            };
            store.read_procedure_candidate(&probe)
        })
        .await
        .map_err(|_| product_procedure_internal())?
        .map_err(map_procedure_store_error)?;
    let Some(candidate) = row else {
        return Err(product_procedure_not_found());
    };
    Ok(Json(procedure_row_detail(&candidate)?))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/memory/procedures/{slug}/promote",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("slug" = String, Path, description = "Validated memory procedure slug")
    ),
    responses(
        (status = 200, description = "Procedure document written into the workspace procedure root, or idempotent replay of a completed promotion", body = ProductMemoryProcedurePromotionResponse),
        (status = 400, description = "Invalid memory procedure slug", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or procedure candidate not found, or the promoted file is missing", body = ApiErrorResponse),
        (status = 409, description = "The candidate is retired or the procedure file diverged; file authority wins and reconciliation is manual", body = ApiErrorResponse),
        (status = 500, description = "Memory procedure promotion failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn promote_product_memory_procedure(
    State(state): State<ApiState>,
    AxumPath((workspace_id, slug)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<ProductMemoryProcedurePromotionResponse>, ApiError> {
    validate_product_procedure_slug(&slug)?;
    let (memory_dir, workspace_root) = product_procedure_context(&state, &workspace_id).await?;
    let probe = slug.clone();
    let outcome = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<(ProcedurePromotion, ProcedureCandidateStatus)>> {
            let Some(mut store) = open_procedure_store(&memory_dir)? else {
                return Ok(None);
            };
            let promotion = store.promote_procedure_candidate(&probe, &workspace_root)?;
            // The post-act status is re-read rather than assumed promoted:
            // promotion is deliberately crash-tolerant rather than
            // transactional with the ledger, so a concurrent adjudication can
            // leave the file published while the row reads differently, and
            // the operator surface reports what the ledger says.
            let status = store
                .read_procedure_candidate(&probe)?
                .map(|row| row.status)
                .unwrap_or(ProcedureCandidateStatus::Promoted);
            Ok(Some((promotion, status)))
        },
    )
    .await
    .map_err(|_| product_procedure_internal())?
    .map_err(map_procedure_mutation_error)?;
    let Some((promotion, status)) = outcome else {
        return Err(product_procedure_not_found());
    };
    Ok(Json(ProductMemoryProcedurePromotionResponse {
        path: promotion.path,
        already_promoted: promotion.already_promoted,
        status: product_procedure_status(status),
    }))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/memory/procedures/{slug}/retire",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("slug" = String, Path, description = "Validated memory procedure slug")
    ),
    responses(
        (status = 200, description = "Procedure candidate retired or already retired; a byte-identical machine-published file is withdrawn while operator-diverged files survive", body = ProductMemoryProcedureRetirementResponse),
        (status = 400, description = "Invalid memory procedure slug", body = ApiErrorResponse),
        (status = 404, description = "Product workspace or procedure candidate not found", body = ApiErrorResponse),
        (status = 409, description = "Memory storage is unbounded, unsafe, corrupt, or the procedure root is a link", body = ApiErrorResponse),
        (status = 500, description = "Memory procedure retirement failed", body = ApiErrorResponse),
        (status = 503, description = "ProductStore is unavailable", body = ApiErrorResponse)
    )
)]
pub(crate) async fn retire_product_memory_procedure(
    State(state): State<ApiState>,
    AxumPath((workspace_id, slug)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<ProductMemoryProcedureRetirementResponse>, ApiError> {
    validate_product_procedure_slug(&slug)?;
    let (memory_dir, workspace_root) = product_procedure_context(&state, &workspace_id).await?;
    let probe = slug.clone();
    let outcome = tokio::task::spawn_blocking(
        move || -> std::io::Result<Option<(ProcedureRetirementOutcome, bool, Option<ProcedureCandidateStatus>)>> {
            let Some(mut store) = open_procedure_store(&memory_dir)? else {
                return Ok(None);
            };
            // Retirement is universal: promoted rows retire too, because a row
            // the operator adjudicates against cannot keep its machine-
            // published file live as trusted content. Byte-identical files are
            // withdrawn inside the store; diverged operator-owned files
            // survive by file authority. Already-retired rows still converge:
            // repeating the act is the withdrawal path for a crash-orphaned
            // machine file, so it answers success rather than conflict.
            let retirement = store.retire_procedure_candidate(&probe, &workspace_root)?;
            let status = store
                .read_procedure_candidate(&probe)?
                .map(|row| row.status);
            Ok(Some((retirement.outcome, retirement.file_withdrawn, status)))
        },
    )
    .await
    .map_err(|_| product_procedure_internal())?
    .map_err(map_procedure_mutation_error)?;
    let Some((outcome, file_withdrawn, status)) = outcome else {
        return Err(product_procedure_not_found());
    };
    match outcome {
        ProcedureRetirementOutcome::Missing => Err(product_procedure_not_found()),
        ProcedureRetirementOutcome::Retired | ProcedureRetirementOutcome::AlreadyRetired => {
            Ok(Json(ProductMemoryProcedureRetirementResponse {
                outcome: if outcome == ProcedureRetirementOutcome::Retired {
                    ProductMemoryProcedureRetirementOutcome::Retired
                } else {
                    ProductMemoryProcedureRetirementOutcome::AlreadyRetired
                },
                file_withdrawn,
                // A missing row was filtered by the Missing arm; only retire-
                // outcomes reach here and they guarantee the row exists.
                status: product_procedure_status(
                    status.unwrap_or(ProcedureCandidateStatus::Retired),
                ),
            }))
        }
    }
}

/// Resolve the workspace's bounded memory directory and canonical root in one
/// catalog read. The root is promotion's publication target; the memory
/// directory is the admission ledger. Both follow the product memory
/// endpoints' resolution exactly, including the unbounded-path conflict.
async fn product_procedure_context(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
) -> Result<(std::path::PathBuf, std::path::PathBuf), ApiError> {
    let product_workspace = state.product_store()?.get_workspace(workspace_id).await?;
    let workspace = crate::open_product_workspace(&product_workspace)?;
    let workspace_root = workspace.root.clone();
    let (_, config) = crate::rebased_workspace_config(state, workspace)?;
    let memory_dir = config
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
        })?;
    Ok((memory_dir, workspace_root))
}

/// Open the memory store when SQLite authority exists, or report its absence.
/// An unmanaged legacy workspace is not corrupt — it simply has no procedure
/// rows — so absence is `None` here and each endpoint decides what no store
/// means for its own semantics. Safety, corruption and schema failures
/// propagate as errors, exactly like the memory permission endpoints.
fn open_procedure_store(memory_dir: &std::path::Path) -> std::io::Result<Option<MemoryStore>> {
    if !sqlite_memory_enabled(memory_dir)? {
        return Ok(None);
    }
    MemoryStore::open(memory_dir).map(Some)
}

fn validate_product_procedure_slug(slug: &str) -> Result<(), ApiError> {
    if is_valid_procedure_slug(slug) {
        Ok(())
    } else {
        Err(ApiError::bad_request_with_code(
            ProductErrorCode::ProductMemoryInvalidSlug.as_str(),
            "invalid memory procedure slug",
        ))
    }
}

fn product_procedure_not_found() -> ApiError {
    ApiError::not_found_with_code(
        ProductErrorCode::ProductMemoryNotFound.as_str(),
        "memory procedure candidate was not found in the selected workspace",
    )
}

fn product_procedure_internal() -> ApiError {
    ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "memory procedure operation failed",
    )
    .into()
}

/// Reads, retirement and store-open failures. Corrupt or unsafe storage is a
/// conflict the operator resolves with the CLI migration path — the same
/// refusal shape as every other memory endpoint — while a missing row is
/// not-found and invalid input is a boundary rejection.
fn map_procedure_store_error(error: std::io::Error) -> ApiError {
    match error.kind() {
        ErrorKind::InvalidInput => ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "invalid memory procedure input",
        ),
        ErrorKind::NotFound => product_procedure_not_found(),
        ErrorKind::AlreadyExists | ErrorKind::InvalidData | ErrorKind::PermissionDenied => {
            ApiError::conflict_with_code(
                ProductErrorCode::ProductMemoryConflict.as_str(),
                "memory procedure storage is unsafe, corrupt, or requires explicit schema upgrade",
            )
        }
        _ => product_procedure_internal(),
    }
}

/// Mutation failures keep the store's authored refusal text for the cases
/// the operator must act on: a diverged file is the file-authority doctrine
/// and its reconciliation is manual, a retired candidate cannot publish, a
/// missing promoted file names its own remedy, and a linked procedure root
/// names the boundary it violates. Everything else is sanitized like any
/// other store failure — OS error text never shapes the contract.
fn map_procedure_mutation_error(error: std::io::Error) -> ApiError {
    match error.kind() {
        ErrorKind::InvalidInput => ApiError::bad_request_with_code(
            ProductErrorCode::ProductInvalidInput.as_str(),
            "invalid memory procedure input",
        ),
        ErrorKind::NotFound => ApiError::not_found_with_code(
            ProductErrorCode::ProductMemoryNotFound.as_str(),
            error.to_string(),
        ),
        ErrorKind::PermissionDenied | ErrorKind::AlreadyExists => ApiError::conflict_with_code(
            ProductErrorCode::ProductMemoryConflict.as_str(),
            error.to_string(),
        ),
        ErrorKind::InvalidData => ApiError::conflict_with_code(
            ProductErrorCode::ProductMemoryConflict.as_str(),
            "memory procedure storage is unsafe, corrupt, or requires explicit schema upgrade",
        ),
        _ => {
            tracing::warn!("memory procedure promotion failed: {error}");
            product_procedure_internal()
        }
    }
}

fn product_procedure_status(status: ProcedureCandidateStatus) -> ProductMemoryProcedureStatus {
    match status {
        ProcedureCandidateStatus::Observation => ProductMemoryProcedureStatus::Observation,
        ProcedureCandidateStatus::Candidate => ProductMemoryProcedureStatus::Candidate,
        ProcedureCandidateStatus::Promoted => ProductMemoryProcedureStatus::Promoted,
        ProcedureCandidateStatus::Retired => ProductMemoryProcedureStatus::Retired,
    }
}

fn product_procedure_mode(mode: ProcedureMode) -> ProductMemoryProcedureMode {
    match mode {
        ProcedureMode::Diagnose => ProductMemoryProcedureMode::Diagnose,
        ProcedureMode::Remediate => ProductMemoryProcedureMode::Remediate,
        ProcedureMode::Verify => ProductMemoryProcedureMode::Verify,
        ProcedureMode::General => ProductMemoryProcedureMode::General,
    }
}

fn product_procedure_risk_level(risk: ProcedureRiskLevel) -> ProductMemoryProcedureRiskLevel {
    match risk {
        ProcedureRiskLevel::Low => ProductMemoryProcedureRiskLevel::Low,
        ProcedureRiskLevel::Medium => ProductMemoryProcedureRiskLevel::Medium,
        ProcedureRiskLevel::High => ProductMemoryProcedureRiskLevel::High,
    }
}

fn procedure_row_summary(candidate: &ProcedureCandidate) -> ProductMemoryProcedure {
    ProductMemoryProcedure {
        slug: candidate.slug.clone(),
        status: product_procedure_status(candidate.status),
        revision: candidate.revision,
        title: candidate.title.clone(),
        mode: product_procedure_mode(candidate.mode),
        risk_level: product_procedure_risk_level(candidate.risk_level),
        evidence_count: candidate.evidence.len(),
        contributing_session_count: candidate.contributing_sessions.len(),
        created_at: candidate.created_at.clone(),
        updated_at: candidate.updated_at.clone(),
        status_note: candidate.status_note.clone(),
        promoted_path: candidate.promoted_path.clone(),
    }
}

/// The evidence link conversion is a serde round-trip because the store type
/// serializes its private fields and this contract re-declares them verbatim.
/// A mismatch is corrupt storage, never a silently dropped link: the operator
/// reviewing a candidate must see every attestation or know the row is broken.
fn procedure_row_detail(
    candidate: &ProcedureCandidate,
) -> Result<ProductMemoryProcedureDetailResponse, ApiError> {
    let mut evidence = Vec::with_capacity(candidate.evidence.len());
    for link in &candidate.evidence {
        evidence.push(procedure_evidence_link(link).map_err(map_procedure_store_error)?);
    }
    Ok(ProductMemoryProcedureDetailResponse {
        slug: candidate.slug.clone(),
        status: product_procedure_status(candidate.status),
        revision: candidate.revision,
        title: candidate.title.clone(),
        summary: candidate.summary.clone(),
        body: candidate.body.clone(),
        mode: product_procedure_mode(candidate.mode),
        risk_level: product_procedure_risk_level(candidate.risk_level),
        evidence,
        contributing_sessions: candidate.contributing_sessions.clone(),
        created_at: candidate.created_at.clone(),
        updated_at: candidate.updated_at.clone(),
        status_note: candidate.status_note.clone(),
        promoted_path: candidate.promoted_path.clone(),
    })
}

fn procedure_evidence_link(
    link: &MemoryEvidenceLink,
) -> std::io::Result<ProductMemoryProcedureEvidenceLink> {
    let value = serde_json::to_value(link).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidData,
            "procedure candidate evidence is corrupt",
        )
    })?;
    serde_json::from_value(value).map_err(|_| {
        std::io::Error::new(
            ErrorKind::InvalidData,
            "procedure candidate evidence is corrupt",
        )
    })
}
