//! Product contracts for operator-reviewed memory procedures.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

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

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductMemoryProcedurePromotionRequest {
    /// Revision shown in the operator review. A changed candidate must be reviewed again.
    pub expected_revision: u64,
}
