//! Local Git isolation, reusable upgrade plans, and durable batch delivery.
//!
//! These are product-control records. Canonical agent events remain in the
//! ordinary product sessions and their runtime stores. Bounded previews and
//! validation reports are stored alongside the batch records in SQLite.

use std::collections::BTreeMap;

use rove_foundation::{secret_patterns, secrets};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{ProductApprovalPreference, ProductErrorCode, ProductStoreError};

pub const MAX_DELIVERY_REPOSITORIES: usize = 64;
pub const MAX_DELIVERY_CHECKS: usize = 16;
pub const MAX_DELIVERY_ARTIFACTS: usize = 64;
pub const MAX_DELIVERY_DIFF_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_DELIVERY_ARTIFACT_BYTES: usize = 1024 * 1024;
pub const MAX_DELIVERY_CHECK_OUTPUT_BYTES: usize = 64 * 1024;
pub const MAX_DELIVERY_IDEMPOTENCY_KEY_BYTES: usize = 160;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryWorktreeStatus {
    Creating,
    Cleaning,
    Synchronizing,
    Active,
    Conflicted,
    AwaitingReview,
    MergeApproved,
    Merging,
    Delivered,
    NeedsReview,
    Discarded,
    Cleaned,
}

impl DeliveryWorktreeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Cleaning => "cleaning",
            Self::Synchronizing => "synchronizing",
            Self::Active => "active",
            Self::Conflicted => "conflicted",
            Self::AwaitingReview => "awaiting_review",
            Self::MergeApproved => "merge_approved",
            Self::Merging => "merging",
            Self::Delivered => "delivered",
            Self::NeedsReview => "needs_review",
            Self::Discarded => "discarded",
            Self::Cleaned => "cleaned",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "creating" => Self::Creating,
            "cleaning" => Self::Cleaning,
            "synchronizing" => Self::Synchronizing,
            "active" => Self::Active,
            "conflicted" => Self::Conflicted,
            "awaiting_review" => Self::AwaitingReview,
            "merge_approved" => Self::MergeApproved,
            "merging" => Self::Merging,
            "delivered" => Self::Delivered,
            "needs_review" => Self::NeedsReview,
            "discarded" => Self::Discarded,
            "cleaned" => Self::Cleaned,
            _ => return Err(delivery_storage_error("invalid worktree status")),
        })
    }

    pub const fn retains_worktree(self) -> bool {
        !matches!(self, Self::Discarded | Self::Cleaned)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryBatchStatus {
    Running,
    Paused,
    AwaitingRollout,
    AwaitingReview,
    Completed,
}

impl DeliveryBatchStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::AwaitingRollout => "awaiting_rollout",
            Self::AwaitingReview => "awaiting_review",
            Self::Completed => "completed",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "running" => Self::Running,
            "paused" => Self::Paused,
            "awaiting_rollout" => Self::AwaitingRollout,
            "awaiting_review" => Self::AwaitingReview,
            "completed" => Self::Completed,
            _ => return Err(delivery_storage_error("invalid batch status")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryGroup {
    Pilot,
    Rollout,
}

impl DeliveryGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pilot => "pilot",
            Self::Rollout => "rollout",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "pilot" => Self::Pilot,
            "rollout" => Self::Rollout,
            _ => return Err(delivery_storage_error("invalid delivery group")),
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryRolloutPolicy {
    #[default]
    Manual,
    Automatic,
}

impl DeliveryRolloutPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Automatic => "automatic",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "manual" => Self::Manual,
            "automatic" => Self::Automatic,
            _ => return Err(delivery_storage_error("invalid rollout policy")),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryItemStatus {
    Pending,
    WaitingPilot,
    Dispatched,
    Running,
    WaitingApproval,
    Validating,
    AwaitingReview,
    ValidationFailed,
    Failed,
    Stopping,
    Stopped,
    Interrupted,
    NeedsReview,
    NoChange,
    Delivered,
    Skipped,
}

impl DeliveryItemStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::WaitingPilot => "waiting_pilot",
            Self::Dispatched => "dispatched",
            Self::Running => "running",
            Self::WaitingApproval => "waiting_approval",
            Self::Validating => "validating",
            Self::AwaitingReview => "awaiting_review",
            Self::ValidationFailed => "validation_failed",
            Self::Failed => "failed",
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
            Self::NeedsReview => "needs_review",
            Self::NoChange => "no_change",
            Self::Delivered => "delivered",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "pending" => Self::Pending,
            "waiting_pilot" => Self::WaitingPilot,
            "dispatched" => Self::Dispatched,
            "running" => Self::Running,
            "waiting_approval" => Self::WaitingApproval,
            "validating" => Self::Validating,
            "awaiting_review" => Self::AwaitingReview,
            "validation_failed" => Self::ValidationFailed,
            "failed" => Self::Failed,
            "stopping" => Self::Stopping,
            "stopped" => Self::Stopped,
            "interrupted" => Self::Interrupted,
            "needs_review" => Self::NeedsReview,
            "no_change" => Self::NoChange,
            "delivered" => Self::Delivered,
            "skipped" => Self::Skipped,
            _ => return Err(delivery_storage_error("invalid batch item status")),
        })
    }

    pub const fn occupies_dispatch_slot(self) -> bool {
        matches!(self, Self::Dispatched | Self::Running | Self::Validating)
    }

    pub const fn retryable(self) -> bool {
        matches!(
            self,
            Self::ValidationFailed
                | Self::Failed
                | Self::Stopped
                | Self::Interrupted
                | Self::NeedsReview
        )
    }

    pub const fn terminal(self) -> bool {
        matches!(
            self,
            Self::ValidationFailed
                | Self::Failed
                | Self::Stopped
                | Self::Interrupted
                | Self::NeedsReview
                | Self::NoChange
                | Self::Delivered
                | Self::Skipped
                | Self::AwaitingReview
        )
    }

    pub const fn accepted_for_pilot(self) -> bool {
        matches!(
            self,
            Self::AwaitingReview | Self::NoChange | Self::Delivered
        )
    }

    pub const fn can_revalidate(self) -> bool {
        matches!(
            self,
            Self::AwaitingReview | Self::NoChange | Self::NeedsReview | Self::ValidationFailed
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryValidationStatus {
    Passed,
    Failed,
    NeedsReview,
}

impl DeliveryValidationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::NeedsReview => "needs_review",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "passed" => Self::Passed,
            "failed" => Self::Failed,
            "needs_review" => Self::NeedsReview,
            _ => return Err(delivery_storage_error("invalid validation status")),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryArtifactRule {
    pub path: String,
    #[serde(default)]
    pub required_text: Vec<String>,
    #[serde(default)]
    pub must_change: bool,
    #[serde(default = "default_artifact_max_bytes")]
    pub max_bytes: usize,
}

const fn default_artifact_max_bytes() -> usize {
    MAX_DELIVERY_ARTIFACT_BYTES
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryCheckRule {
    pub command: String,
    #[serde(default = "default_check_timeout_ms")]
    pub timeout_ms: u64,
}

const fn default_check_timeout_ms() -> u64 {
    30_000
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPlanRepositoryInput {
    pub workspace_id: String,
    pub target_branch: String,
    #[serde(default)]
    pub parameters: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ProductApprovalPreference>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPlanInput {
    pub name: String,
    pub task: String,
    #[serde(default)]
    pub skill_refs: Vec<String>,
    #[serde(default)]
    pub artifacts: Vec<DeliveryArtifactRule>,
    #[serde(default)]
    pub checks: Vec<DeliveryCheckRule>,
    #[serde(default)]
    pub repositories: Vec<DeliveryPlanRepositoryInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryPlan {
    pub id: String,
    pub name: String,
    pub task: String,
    pub skill_refs: Vec<String>,
    pub artifacts: Vec<DeliveryArtifactRule>,
    pub checks: Vec<DeliveryCheckRule>,
    pub repositories: Vec<DeliveryPlanRepositoryInput>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryPlansResponse {
    pub plans: Vec<DeliveryPlan>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryResolvedSkill {
    pub skill_ref: String,
    pub name: String,
    pub version: String,
    pub content_hash: String,
    pub source_label: String,
    pub body: String,
    pub resources_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryPlanSnapshot {
    pub plan: DeliveryPlan,
    pub resolved_skills: Vec<DeliveryResolvedSkill>,
    pub snapshot_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDeliveryBatchItem {
    pub workspace_id: String,
    pub group: DeliveryGroup,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDeliveryBatchRequest {
    pub plan_id: String,
    pub expected_revision: u64,
    pub concurrency_limit: u32,
    #[serde(default)]
    pub rollout_policy: DeliveryRolloutPolicy,
    pub items: Vec<CreateDeliveryBatchItem>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateIsolatedSessionRequest {
    pub title: Option<String>,
    pub target_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ProductApprovalPreference>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryWorktree {
    pub id: String,
    pub origin_workspace_id: String,
    pub workspace_id: String,
    pub workspace_name: String,
    pub product_session_id: String,
    pub origin_root: String,
    pub worktree_path: String,
    pub target_branch: String,
    pub base_commit: String,
    pub worktree_branch: String,
    pub status: DeliveryWorktreeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ProductApprovalPreference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_reason: Option<String>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryWorktreeDetail {
    pub worktree: DeliveryWorktree,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_preview: Option<DeliveryPreview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_validation: Option<DeliveryValidationReport>,
    pub agent_completed: bool,
    pub is_batch: bool,
    pub can_revalidate: bool,
    pub merge_approved: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeliveryChangedFile {
    pub path: String,
    pub status: String,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeliveryOriginChange {
    pub path: String,
    pub staged: bool,
    pub unstaged: bool,
    pub untracked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryPreview {
    pub id: String,
    pub worktree_id: String,
    pub target_commit: String,
    pub worktree_head: String,
    pub source_tree: String,
    pub fingerprint: String,
    pub files: Vec<DeliveryChangedFile>,
    pub diff: String,
    pub diff_truncated: bool,
    pub origin_changes: Vec<DeliveryOriginChange>,
    pub merge_blockers: Vec<DeliveryOriginChange>,
    pub conflict_files: Vec<String>,
    #[serde(default)]
    pub checks: Vec<DeliveryCheckResult>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDeliveryPreviewRequest {
    #[serde(default)]
    pub check_commands: Vec<DeliveryCheckRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApproveDeliveryMergeRequest {
    pub preview_id: String,
    pub preview_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CleanupDeliveryWorktreeRequest {
    #[serde(default)]
    pub acknowledge_unmerged_changes: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryArtifactResult {
    pub path: String,
    pub exists: bool,
    pub regular_file: bool,
    pub byte_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub changed_from_baseline: bool,
    pub missing_required_text: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    pub content_truncated: bool,
    pub failure_reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DeliveryCheckResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub duration_ms: u64,
    pub failure_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryValidationReport {
    pub id: String,
    pub attempt_id: String,
    pub status: DeliveryValidationStatus,
    pub artifacts: Vec<DeliveryArtifactResult>,
    pub checks: Vec<DeliveryCheckResult>,
    pub failure_reasons: Vec<String>,
    pub no_change: bool,
    #[serde(default)]
    pub target_commit: String,
    #[serde(default)]
    pub worktree_head: String,
    #[serde(default)]
    pub source_tree: String,
    pub started_at: String,
    pub finished_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryArtifactBaseline {
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryAttempt {
    pub id: String,
    pub item_id: String,
    pub attempt_no: u32,
    pub product_session_id: String,
    pub worktree_id: String,
    pub status: DeliveryItemStatus,
    pub plan_snapshot: DeliveryPlanSnapshot,
    #[serde(default)]
    pub artifact_baseline: BTreeMap<String, DeliveryArtifactBaseline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<DeliveryValidationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub idempotency_key: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryBatchItem {
    pub id: String,
    pub batch_id: String,
    pub workspace_id: String,
    pub workspace_name: String,
    pub origin_root: String,
    pub group: DeliveryGroup,
    pub target_branch: String,
    pub parameters: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_policy: Option<ProductApprovalPreference>,
    pub status: DeliveryItemStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_attempt_id: Option<String>,
    pub attempts: Vec<DeliveryAttempt>,
    pub revision: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryBatch {
    pub id: String,
    pub plan_id: String,
    pub plan_revision: u64,
    pub snapshot: DeliveryPlanSnapshot,
    pub concurrency_limit: u32,
    pub rollout_policy: DeliveryRolloutPolicy,
    pub rollout_released: bool,
    pub status: DeliveryBatchStatus,
    pub items: Vec<DeliveryBatchItem>,
    pub idempotency_key: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryBatchesResponse {
    pub batches: Vec<DeliveryBatch>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryDeliveryItemsRequest {
    pub item_ids: Vec<String>,
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryBatchActionRequest {
    pub idempotency_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryCompareRow {
    pub workspace_id: String,
    pub workspace_name: String,
    pub left: Option<DeliveryBatchItem>,
    pub right: Option<DeliveryBatchItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryCompareResponse {
    pub left_batch_id: String,
    pub right_batch_id: String,
    pub rows: Vec<DeliveryCompareRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryBatchExport {
    pub schema_version: u32,
    pub generated_at: String,
    pub batch: DeliveryBatch,
    pub worktrees: Vec<DeliveryWorktree>,
    pub previews: Vec<DeliveryPreview>,
    #[serde(default)]
    pub validations: Vec<DeliveryValidationReport>,
}

/// The shared detector also sees `sk-` inside ordinary identifiers such as
/// `task-42`. Only that prefix needs a token boundary for plan text. Registered
/// credentials are checked against the unmodified input first.
pub(crate) fn contains_delivery_secret(value: &str) -> bool {
    if secrets::registry().redact_text_with_count(value).1 > 0 {
        return true;
    }
    if !secret_patterns::contains_secret_pattern(value) {
        return false;
    }
    let mut rest = value;
    while let Some((prefix, suffix)) = rest.split_once("sk-") {
        if !prefix.ends_with(|ch: char| ch.is_ascii_alphabetic())
            || secret_patterns::contains_secret_pattern(prefix)
        {
            return true;
        }
        rest = suffix;
    }
    secret_patterns::contains_secret_pattern(rest)
}

fn validate_delivery_content(value: &impl Serialize) -> Result<(), ProductStoreError> {
    let text = serde_json::to_string(value)
        .map_err(|_| delivery_invalid("unable to inspect delivery content"))?;
    if contains_delivery_secret(&text) || secrets::registry().redact_json_text(&text) != text {
        return Err(delivery_invalid("delivery content contains credentials"));
    }
    Ok(())
}

pub fn validate_delivery_skills(skills: &[DeliveryResolvedSkill]) -> Result<(), ProductStoreError> {
    validate_delivery_content(&skills)
}

pub fn validate_delivery_idempotency_key(value: &str) -> Result<(), ProductStoreError> {
    if value.trim().is_empty()
        || value.len() > MAX_DELIVERY_IDEMPOTENCY_KEY_BYTES
        || contains_delivery_secret(value)
        || value.chars().any(char::is_control)
    {
        return Err(delivery_invalid("invalid delivery idempotency key"));
    }
    Ok(())
}

pub fn validate_delivery_plan(input: &DeliveryPlanInput) -> Result<(), ProductStoreError> {
    if input.name.trim().is_empty() || input.name.len() > 160 {
        return Err(delivery_invalid("plan name must contain 1..=160 bytes"));
    }
    if input.task.trim().is_empty() || input.task.len() > 64 * 1024 {
        return Err(delivery_invalid("plan task must contain 1..=65536 bytes"));
    }
    crate::normalize_skill_refs(input.skill_refs.clone())?;
    if input.repositories.is_empty() || input.repositories.len() > MAX_DELIVERY_REPOSITORIES {
        return Err(delivery_invalid("a plan requires 1..=64 repositories"));
    }
    if input.artifacts.len() > MAX_DELIVERY_ARTIFACTS || input.checks.len() > MAX_DELIVERY_CHECKS {
        return Err(delivery_invalid("too many delivery checks or artifacts"));
    }
    let mut workspace_ids = std::collections::BTreeSet::new();
    for repository in &input.repositories {
        if repository.workspace_id.trim().is_empty()
            || !workspace_ids.insert(repository.workspace_id.trim())
        {
            return Err(delivery_invalid(
                "a repository can appear only once in a plan",
            ));
        }
        validate_branch(&repository.target_branch)?;
        if repository.parameters.len() > 64
            || repository.parameters.iter().any(|(key, value)| {
                key.trim().is_empty()
                    || key.len() > 128
                    || secrets::is_declared_secret_field_name(key)
                    || secrets::is_credential_bearing_header_name(key)
                    || value.len() > 16 * 1024
                    || key.chars().any(char::is_control)
            })
        {
            return Err(delivery_invalid("invalid repository parameters"));
        }
    }
    for artifact in &input.artifacts {
        validate_relative_path(&artifact.path)?;
        if artifact.max_bytes == 0 || artifact.max_bytes > MAX_DELIVERY_ARTIFACT_BYTES {
            return Err(delivery_invalid(
                "artifact max_bytes exceeds the 1 MiB limit",
            ));
        }
        if artifact.required_text.len() > 32
            || artifact
                .required_text
                .iter()
                .any(|text| text.len() > 16 * 1024)
        {
            return Err(delivery_invalid("artifact required_text is too large"));
        }
    }
    for check in &input.checks {
        if check.command.trim().is_empty()
            || check.command.len() > 32 * 1024
            || !(1..=3_600_000).contains(&check.timeout_ms)
        {
            return Err(delivery_invalid("invalid delivery check command"));
        }
    }
    validate_delivery_content(input)
}

pub fn validate_branch(value: &str) -> Result<(), ProductStoreError> {
    let branch = value;
    if branch.is_empty()
        || branch == "HEAD"
        || branch == "@"
        || branch.ends_with('.')
        || branch
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || branch.len() > 255
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains("@{")
        || contains_delivery_secret(branch)
        || branch
            .chars()
            .any(|ch| ch.is_control() || " ~^:?*[\\".contains(ch))
    {
        return Err(delivery_invalid("invalid local target branch"));
    }
    Ok(())
}

pub fn validate_relative_path(value: &str) -> Result<(), ProductStoreError> {
    let path = std::path::Path::new(value);
    if value.is_empty()
        || value.len() > 4096
        || path.is_absolute()
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || rove_foundation::environment::is_sensitive_traversal_path(value)
        || value
            .split('/')
            .any(crate::attachment_paths::is_secret_filename)
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(delivery_invalid(
            "artifact path must be a safe workspace-relative path",
        ));
    }
    Ok(())
}

pub fn delivery_invalid(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductInvalidInput, message)
}

pub fn delivery_conflict(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductControlConflict, message)
}

pub fn delivery_not_found(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductNotFound, message)
}

pub fn delivery_storage_error(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductStorageFailure, message)
}
