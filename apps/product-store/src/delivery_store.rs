//! SQLite persistence for local-delivery control state.
//!
//! Runtime transcripts and canonical `StreamEvent`s deliberately do not live
//! here. Every mutation runs on a blocking worker and multi-row invariants are
//! protected by an `IMMEDIATE` transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use crate::{
    DeliveryArtifactBaseline, DeliveryAttempt, DeliveryBatch, DeliveryBatchItem,
    DeliveryBatchStatus, DeliveryGroup, DeliveryItemStatus, DeliveryPlan, DeliveryPlanInput,
    DeliveryPreview, DeliveryRolloutPolicy, DeliveryValidationReport, DeliveryValidationStatus,
    DeliveryWorktree, DeliveryWorktreeStatus, ProductErrorCode, ProductStoreError,
    delivery_conflict, delivery_invalid, delivery_not_found, delivery_storage_error,
    validate_delivery_idempotency_key, validate_delivery_plan,
};

const MAX_PLAN_JSON_BYTES: usize = 4 * 1024 * 1024;
const MAX_SNAPSHOT_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_WORKTREE_JSON_BYTES: usize = 256 * 1024;
const MAX_PREVIEW_JSON_BYTES: usize = 8 * 1024 * 1024;
const MAX_VALIDATION_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_PARAMETERS_JSON_BYTES: usize = 256 * 1024;
const MAX_OPERATION_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_MERGE_JSON_BYTES: usize = 256 * 1024;
const MAX_LIST_BATCHES: usize = 200;
const RETRY_OPERATION_SCOPE: &str = "delivery.retry";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMergeIntentStatus {
    Merging,
    CommitRecorded,
    Finished,
    NeedsReview,
}

impl DeliveryMergeIntentStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merging => "merging",
            Self::CommitRecorded => "commit_recorded",
            Self::Finished => "finished",
            Self::NeedsReview => "needs_review",
        }
    }

    fn parse(value: &str) -> Result<Self, ProductStoreError> {
        Ok(match value {
            "merging" => Self::Merging,
            "commit_recorded" => Self::CommitRecorded,
            "finished" => Self::Finished,
            "needs_review" => Self::NeedsReview,
            _ => return Err(delivery_storage_error("invalid merge intent status")),
        })
    }

    fn active(self) -> bool {
        matches!(self, Self::Merging | Self::CommitRecorded)
    }
}

/// Durable evidence needed to reconcile a local merge after a restart.
/// `target_json` and `source_json` are bounded caller-defined JSON documents;
/// they normally contain the target branch/commit and source head/tree.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryMergeIntent {
    pub id: String,
    pub worktree_id: String,
    pub preview_id: String,
    pub preview_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub target_json: String,
    pub source_json: String,
    pub status: DeliveryMergeIntentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_commit: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

impl DeliveryMergeIntent {
    pub fn new(
        worktree_id: String,
        preview_id: String,
        preview_fingerprint: String,
        attempt_id: Option<String>,
        target_json: String,
        source_json: String,
    ) -> Self {
        let timestamp = now();
        Self {
            id: ulid::Ulid::new().to_string(),
            worktree_id,
            preview_id,
            preview_fingerprint,
            attempt_id,
            target_json,
            source_json,
            status: DeliveryMergeIntentStatus::Merging,
            delivered_commit: None,
            created_at: timestamp.clone(),
            updated_at: timestamp,
            finished_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DeliveryOperation {
    pub scope: String,
    pub idempotency_key: String,
    pub request_digest: String,
    pub response_json: String,
    pub created_at: String,
}

pub struct InterruptedDeliveryRun {
    pub attempt_id: String,
    pub run_id: String,
    pub product_session_id: String,
}

#[derive(Clone)]
pub struct DeliveryStore {
    path: PathBuf,
    lifetime_guard: Option<Arc<dyn std::fmt::Debug + Send + Sync>>,
}

impl DeliveryStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lifetime_guard: None,
        }
    }

    pub fn with_lifetime_guard(mut self, guard: Arc<dyn std::fmt::Debug + Send + Sync>) -> Self {
        self.lifetime_guard = Some(guard);
        self
    }

    async fn with_connection<T, F>(&self, operation: F) -> Result<T, ProductStoreError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, ProductStoreError> + Send + 'static,
    {
        let path = self.path.clone();
        let guard = self.lifetime_guard.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let mut connection = open_connection(&path)?;
            operation(&mut connection)
        })
        .await
        .map_err(|_| delivery_storage_error("delivery database task failed"))?
    }

    pub async fn create_plan(
        &self,
        input: DeliveryPlanInput,
    ) -> Result<DeliveryPlan, ProductStoreError> {
        validate_delivery_plan(&input)?;
        if input.expected_revision.is_some() {
            return Err(delivery_invalid(
                "expected_revision is only valid when updating a plan",
            ));
        }
        self.with_connection(move |conn| {
            let timestamp = now();
            let plan = DeliveryPlan {
                id: ulid::Ulid::new().to_string(),
                name: input.name,
                task: input.task,
                skill_refs: input.skill_refs,
                artifacts: input.artifacts,
                checks: input.checks,
                repositories: input.repositories,
                revision: 1,
                created_at: timestamp.clone(),
                updated_at: timestamp,
            };
            insert_plan(conn, &plan)?;
            Ok(plan)
        })
        .await
    }

    /// Every successful update increments the revision, including a
    /// byte-for-byte equivalent edit. A stale `expected_revision` never writes.
    pub async fn update_plan(
        &self,
        plan_id: impl Into<String>,
        input: DeliveryPlanInput,
    ) -> Result<DeliveryPlan, ProductStoreError> {
        validate_delivery_plan(&input)?;
        let plan_id = plan_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let current = read_plan(&tx, &plan_id)?
                .ok_or_else(|| delivery_not_found("delivery plan not found"))?;
            if input.expected_revision != Some(current.revision) {
                return Err(revision_conflict("delivery plan revision changed"));
            }
            let updated = DeliveryPlan {
                id: current.id,
                name: input.name,
                task: input.task,
                skill_refs: input.skill_refs,
                artifacts: input.artifacts,
                checks: input.checks,
                repositories: input.repositories,
                revision: current.revision.saturating_add(1),
                created_at: current.created_at,
                updated_at: now(),
            };
            write_plan(&tx, &updated)?;
            tx.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    pub async fn get_plan(
        &self,
        plan_id: impl Into<String>,
    ) -> Result<Option<DeliveryPlan>, ProductStoreError> {
        let plan_id = plan_id.into();
        self.with_connection(move |conn| read_plan(conn, &plan_id))
            .await
    }

    pub async fn list_plans(&self) -> Result<Vec<DeliveryPlan>, ProductStoreError> {
        self.with_connection(|conn| {
            let mut statement = conn
                .prepare("SELECT plan_id FROM product_delivery_plans ORDER BY updated_at DESC, plan_id ASC")
                .map_err(storage_error)?;
            let ids = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            let mut plans = Vec::with_capacity(ids.len());
            for id in ids {
                if let Some(plan) = read_plan(conn, &id)? {
                    plans.push(plan);
                }
            }
            Ok(plans)
        })
        .await
    }

    #[cfg(test)]
    async fn create_worktree(
        &self,
        worktree: DeliveryWorktree,
    ) -> Result<DeliveryWorktree, ProductStoreError> {
        validate_worktree(&worktree)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            if read_worktree(&tx, &worktree.id)?.is_some()
                || get_worktree_by_session_tx(&tx, &worktree.product_session_id)?.is_some()
            {
                return Err(delivery_conflict(
                    "delivery worktree id or product session already exists",
                ));
            }
            insert_worktree(&tx, &worktree)?;
            tx.commit().map_err(storage_error)?;
            Ok(worktree)
        })
        .await
    }

    pub async fn get_worktree(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Option<DeliveryWorktree>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| read_worktree(conn, &worktree_id))
            .await
    }

    pub async fn get_worktree_by_session(
        &self,
        product_session_id: impl Into<String>,
    ) -> Result<Option<DeliveryWorktree>, ProductStoreError> {
        let product_session_id = product_session_id.into();
        self.with_connection(move |conn| get_worktree_by_session_tx(conn, &product_session_id))
            .await
    }

    /// Resolve an execution workspace, including sessions created after the
    /// original isolated session (forks, retries and collaboration children).
    pub async fn get_worktree_by_workspace(
        &self,
        workspace_id: impl Into<String>,
    ) -> Result<Option<DeliveryWorktree>, ProductStoreError> {
        let workspace_id = workspace_id.into();
        self.with_connection(move |conn| {
            conn.query_row(
                "SELECT worktree_json FROM product_delivery_worktrees WHERE workspace_id=?1",
                [workspace_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?
            .map(|json| from_json(&json))
            .transpose()
        })
        .await
    }

    pub async fn list_worktrees(&self) -> Result<Vec<DeliveryWorktree>, ProductStoreError> {
        self.with_connection(|conn| {
            let mut statement = conn
                .prepare("SELECT worktree_json FROM product_delivery_worktrees ORDER BY updated_at DESC, worktree_id ASC")
                .map_err(storage_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(storage_error)?;
            let mut records = Vec::new();
            for row in rows {
                records.push(from_json(&row.map_err(storage_error)?)?);
            }
            Ok(records)
        })
        .await
    }

    pub async fn update_worktree_status(
        &self,
        worktree_id: impl Into<String>,
        expected_revision: u64,
        status: DeliveryWorktreeStatus,
    ) -> Result<DeliveryWorktree, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let current = read_worktree(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery worktree not found"))?;
            ensure_revision(current.revision, expected_revision, "delivery worktree")?;
            let mut updated = current;
            updated.status = status;
            updated.revision = expected_revision.saturating_add(1);
            updated.updated_at = now();
            write_worktree(&tx, &updated, expected_revision)?;
            tx.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    /// Update the mutable recovery/delivery/cleanup fields. Identity, paths,
    /// branches and `created_at` are retained. Only completing synchronization
    /// can advance the base commit.
    /// The supplied revision is ignored; `expected_revision` is authoritative.
    pub async fn update_worktree(
        &self,
        worktree: DeliveryWorktree,
        expected_revision: u64,
    ) -> Result<DeliveryWorktree, ProductStoreError> {
        validate_worktree(&worktree)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let current = read_worktree(&tx, &worktree.id)?
                .ok_or_else(|| delivery_not_found("delivery worktree not found"))?;
            ensure_revision(current.revision, expected_revision, "delivery worktree")?;
            let mut updated = current;
            if updated.status == DeliveryWorktreeStatus::Synchronizing
                && worktree.status == DeliveryWorktreeStatus::Active
            {
                required_text("synchronized base commit", &worktree.base_commit, 512)?;
                updated.base_commit = worktree.base_commit;
            }
            updated.status = worktree.status;
            updated.approval_policy = worktree.approval_policy;
            updated.delivered_commit = worktree.delivered_commit;
            updated.cleanup_status = worktree.cleanup_status;
            updated.recovery_reason = worktree.recovery_reason;
            updated.revision = expected_revision.saturating_add(1);
            updated.updated_at = now();
            write_worktree(&tx, &updated, expected_revision)?;
            tx.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    /// Reuse a preview when its Git capture and checks both match. Checks are
    /// independent evidence, so the same Git fingerprint may have multiple
    /// immutable historical rows with different check reports.
    pub async fn save_preview(
        &self,
        preview: DeliveryPreview,
    ) -> Result<DeliveryPreview, ProductStoreError> {
        let preview_json = bounded_json("delivery preview", &preview, MAX_PREVIEW_JSON_BYTES)?;
        required_text("preview id", &preview.id, 512)?;
        required_text("preview worktree id", &preview.worktree_id, 512)?;
        required_text("preview fingerprint", &preview.fingerprint, 512)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            if read_worktree(&tx, &preview.worktree_id)?.is_none() {
                return Err(delivery_not_found("delivery worktree not found"));
            }
            // Reuse only the latest evidence. A return to an older capture
            // after another preview must become the new review target.
            let existing = tx.query_row(
                "SELECT preview_json, rowid=(SELECT MAX(rowid) FROM product_delivery_previews WHERE worktree_id=?1)
                 FROM product_delivery_previews WHERE worktree_id=?1 AND fingerprint=?2 ORDER BY rowid DESC LIMIT 1",
                params![preview.worktree_id, preview.fingerprint],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            ).optional().map_err(storage_error)?;
            if let Some((json, latest)) = existing {
                let existing: DeliveryPreview = from_json(&json)?;
                if !same_preview_capture(&existing, &preview) {
                    return Err(delivery_conflict(
                        "preview fingerprint already exists with different Git content",
                    ));
                }
                if latest && existing.checks == preview.checks && existing.origin_changes == preview.origin_changes {
                    tx.commit().map_err(storage_error)?;
                    return Ok(existing);
                }
            }
            if get_preview_tx(&tx, &preview.id)?.is_some() {
                return Err(delivery_conflict("delivery preview id already exists"));
            }
            tx.execute(
                "INSERT INTO product_delivery_previews(preview_id, worktree_id, fingerprint, preview_json, created_at) VALUES (?1,?2,?3,?4,?5)",
                params![preview.id, preview.worktree_id, preview.fingerprint, preview_json, preview.created_at],
            )
            .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(preview)
        })
        .await
    }

    pub async fn get_preview(
        &self,
        preview_id: impl Into<String>,
    ) -> Result<Option<DeliveryPreview>, ProductStoreError> {
        let preview_id = preview_id.into();
        self.with_connection(move |conn| get_preview_tx(conn, &preview_id))
            .await
    }

    pub async fn latest_preview(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Option<DeliveryPreview>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            conn.query_row(
                "SELECT preview_json FROM product_delivery_previews WHERE worktree_id=?1 ORDER BY rowid DESC LIMIT 1",
                [worktree_id],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(storage_error)?
            .map(|json| from_json(&json))
            .transpose()
        })
        .await
    }

    pub async fn get_worktree_previews(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Vec<DeliveryPreview>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare("SELECT preview_json FROM product_delivery_previews WHERE worktree_id=?1 ORDER BY rowid DESC")
                .map_err(storage_error)?;
            let rows = statement
                .query_map([worktree_id], |row| row.get::<_, String>(0))
                .map_err(storage_error)?;
            let mut previews = Vec::new();
            for row in rows {
                previews.push(from_json(&row.map_err(storage_error)?)?);
            }
            Ok(previews)
        })
        .await
    }

    /// Insert a complete batch and its initial attempt history atomically.
    /// Replaying the key and request digest returns the originally stored batch.
    pub async fn create_batch(
        &self,
        batch: DeliveryBatch,
        request_digest: String,
    ) -> Result<DeliveryBatch, ProductStoreError> {
        validate_delivery_idempotency_key(&batch.idempotency_key)?;
        validate_digest(&request_digest)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            if let Some((existing_id, existing_digest)) =
                get_batch_key_tx(&tx, &batch.idempotency_key)?
            {
                if existing_digest != request_digest {
                    return Err(delivery_conflict(
                        "delivery batch idempotency key has a different request",
                    ));
                }
                let existing = read_batch(&tx, &existing_id)?
                    .ok_or_else(|| delivery_storage_error("stored delivery batch disappeared"))?;
                tx.commit().map_err(storage_error)?;
                return Ok(existing);
            }
            validate_batch(&batch)?;
            if read_plan(&tx, &batch.plan_id)?.is_none() {
                return Err(delivery_not_found("delivery plan not found"));
            }
            insert_batch(&tx, &batch, &request_digest)?;
            let stored = read_batch(&tx, &batch.id)?
                .ok_or_else(|| delivery_storage_error("inserted delivery batch missing"))?;
            tx.commit().map_err(storage_error)?;
            Ok(stored)
        })
        .await
    }

    pub async fn get_batch_by_idempotency_key(
        &self,
        idempotency_key: impl Into<String>,
    ) -> Result<Option<DeliveryBatch>, ProductStoreError> {
        let idempotency_key = idempotency_key.into();
        self.with_connection(move |conn| {
            let Some((batch_id, _)) = get_batch_key_tx(conn, &idempotency_key)? else {
                return Ok(None);
            };
            read_batch(conn, &batch_id)
        })
        .await
    }

    pub async fn get_batch(
        &self,
        batch_id: impl Into<String>,
    ) -> Result<Option<DeliveryBatch>, ProductStoreError> {
        let batch_id = batch_id.into();
        self.with_connection(move |conn| read_batch(conn, &batch_id))
            .await
    }

    /// Returns at most the 200 newest batches.
    pub async fn list_batches(&self) -> Result<Vec<DeliveryBatch>, ProductStoreError> {
        self.with_connection(|conn| {
            list_batches_tx(
                conn,
                "ORDER BY created_at DESC, batch_id DESC LIMIT ?1",
                params![MAX_LIST_BATCHES],
            )
        })
        .await
    }

    /// The dispatcher is independent of the bounded history and loads evidence
    /// only for the items it claims. Item transitions wake a dormant batch.
    pub async fn list_active_batch_ids(&self) -> Result<Vec<String>, ProductStoreError> {
        self.with_connection(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT batch_id FROM product_delivery_batches
                     WHERE status='running' ORDER BY updated_at DESC, batch_id ASC",
                )
                .map_err(storage_error)?;
            statement
                .query_map([], |row| row.get(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)
        })
        .await
    }

    pub async fn interrupted_runs(&self) -> Result<Vec<InterruptedDeliveryRun>, ProductStoreError> {
        self.with_connection(|conn| {
            let mut statement = conn
                .prepare(
                    "SELECT a.attempt_id, a.run_id, a.product_session_id
                     FROM product_delivery_attempts a
                     JOIN product_delivery_batch_items i ON i.current_attempt_id=a.attempt_id
                     WHERE a.status='interrupted' AND a.run_id IS NOT NULL
                       AND NOT EXISTS (SELECT 1 FROM product_delivery_validations v
                                       WHERE v.attempt_id=a.attempt_id)",
                )
                .map_err(storage_error)?;
            statement
                .query_map([], |row| {
                    Ok(InterruptedDeliveryRun {
                        attempt_id: row.get(0)?,
                        run_id: row.get(1)?,
                        product_session_id: row.get(2)?,
                    })
                })
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)
        })
        .await
    }

    pub async fn get_batch_item(
        &self,
        item_id: impl Into<String>,
    ) -> Result<Option<DeliveryBatchItem>, ProductStoreError> {
        let item_id = item_id.into();
        self.with_connection(move |conn| read_item(conn, &item_id))
            .await
    }

    pub async fn get_attempt(
        &self,
        attempt_id: impl Into<String>,
    ) -> Result<Option<DeliveryAttempt>, ProductStoreError> {
        let attempt_id = attempt_id.into();
        self.with_connection(move |conn| read_attempt(conn, &attempt_id))
            .await
    }

    /// Retries are numbered per item. The pointer avoids selecting a superseded
    /// attempt when two writes share a millisecond or the system clock moves.
    pub async fn latest_attempt_for_worktree(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Option<DeliveryAttempt>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            let id: Option<String> = conn
                .query_row(
                    "SELECT a.attempt_id FROM product_delivery_attempts a
                 JOIN product_delivery_batch_items i ON i.current_attempt_id=a.attempt_id
                 WHERE a.worktree_id=?1 ORDER BY a.attempt_no DESC LIMIT 1",
                    [worktree_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            match id {
                Some(id) => read_attempt(conn, &id),
                None => Ok(None),
            }
        })
        .await
    }

    pub async fn list_item_attempts(
        &self,
        item_id: impl Into<String>,
    ) -> Result<Vec<DeliveryAttempt>, ProductStoreError> {
        let item_id = item_id.into();
        self.with_connection(move |conn| list_attempts_tx(conn, &item_id))
            .await
    }

    pub async fn release_rollout(
        &self,
        batch_id: impl Into<String>,
    ) -> Result<DeliveryBatch, ProductStoreError> {
        let batch_id = batch_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let released: bool = tx
                .query_row(
                    "SELECT rollout_released FROM product_delivery_batches WHERE batch_id=?1",
                    [&batch_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?
                .ok_or_else(|| delivery_not_found("delivery batch not found"))?;
            if !batch_progress(&tx, &batch_id)?.pilots_passed {
                return Err(delivery_conflict(
                    "every pilot item must reach an accepted review state before rollout",
                ));
            }
            if !released {
                release_rollout_tx(&tx, &batch_id)?;
            }
            let released = read_batch(&tx, &batch_id)?
                .ok_or_else(|| delivery_storage_error("released delivery batch missing"))?;
            tx.commit().map_err(storage_error)?;
            Ok(released)
        })
        .await
    }

    pub async fn set_batch_paused(
        &self,
        batch_id: impl Into<String>,
        paused: bool,
    ) -> Result<DeliveryBatch, ProductStoreError> {
        let batch_id = batch_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let status: String = tx
                .query_row(
                    "SELECT status FROM product_delivery_batches WHERE batch_id=?1",
                    [&batch_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?
                .ok_or_else(|| delivery_not_found("delivery batch not found"))?;
            let current = DeliveryBatchStatus::parse(&status)?;
            if matches!(
                current,
                DeliveryBatchStatus::Completed | DeliveryBatchStatus::AwaitingReview
            ) {
                return Err(delivery_conflict(
                    "a finished delivery batch cannot be paused or resumed",
                ));
            }
            let next = if paused {
                DeliveryBatchStatus::Paused
            } else {
                DeliveryBatchStatus::Running
            };
            tx.execute(
                "UPDATE product_delivery_batches SET status=?2, updated_at=?3 WHERE batch_id=?1",
                params![batch_id, next.as_str(), now()],
            )
            .map_err(storage_error)?;
            let batch = read_batch(&tx, &batch_id)?
                .ok_or_else(|| delivery_storage_error("updated delivery batch missing"))?;
            tx.commit().map_err(storage_error)?;
            Ok(batch)
        })
        .await
    }

    /// Claim pending work while holding the write lock. Occupancy follows
    /// `DeliveryItemStatus::occupies_dispatch_slot`; waiting approval is free.
    pub async fn claim_next_items(
        &self,
        batch_id: impl Into<String>,
        limit: usize,
    ) -> Result<Vec<DeliveryBatchItem>, ProductStoreError> {
        if limit == 0 || limit > 64 {
            return Err(delivery_invalid("delivery claim limit must be in 1..=64"));
        }
        let batch_id = batch_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let header: Option<(String, usize, bool, String)> = tx
                .query_row(
                    "SELECT status, concurrency_limit, rollout_released, rollout_policy
                     FROM product_delivery_batches WHERE batch_id=?1",
                    [&batch_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()
                .map_err(storage_error)?;
            let Some((status, concurrency, mut rollout_released, policy)) = header else {
                return Err(delivery_not_found("delivery batch not found"));
            };
            if DeliveryBatchStatus::parse(&status)? != DeliveryBatchStatus::Running {
                tx.commit().map_err(storage_error)?;
                return Ok(Vec::new());
            }
            // Reconcile and claim under one lock so validation, pause and retry
            // cannot invalidate the pilot decision between reads and writes.
            let progress = batch_progress(&tx, &batch_id)?;
            let mut next_status = DeliveryBatchStatus::Running;
            if progress.all_terminal {
                next_status = if progress.awaiting_review {
                    DeliveryBatchStatus::AwaitingReview
                } else {
                    DeliveryBatchStatus::Completed
                };
            } else if !rollout_released && progress.pilots_passed {
                match DeliveryRolloutPolicy::parse(&policy)? {
                    DeliveryRolloutPolicy::Automatic => {
                        release_rollout_tx(&tx, &batch_id)?;
                        rollout_released = true;
                    }
                    DeliveryRolloutPolicy::Manual => next_status = DeliveryBatchStatus::AwaitingRollout,
                }
            }
            if next_status != DeliveryBatchStatus::Running {
                tx.execute(
                    "UPDATE product_delivery_batches SET status=?2, updated_at=?3 WHERE batch_id=?1",
                    params![batch_id, next_status.as_str(), now()],
                )
                .map_err(storage_error)?;
                tx.commit().map_err(storage_error)?;
                return Ok(Vec::new());
            }
            let available = concurrency.saturating_sub(progress.occupied).min(limit);
            if available == 0 {
                tx.commit().map_err(storage_error)?;
                return Ok(Vec::new());
            }
            // A pilot can fail revalidation after release, including while paused.
            let can_dispatch_rollout = rollout_released && (!progress.has_pilot || progress.pilots_passed);
            let mut statement = tx
                .prepare(
                    "SELECT item_id FROM product_delivery_batch_items
                     WHERE batch_id=?1 AND status='pending'
                       AND (delivery_group='pilot' OR (delivery_group='rollout' AND ?2=1))
                     ORDER BY CASE delivery_group WHEN 'pilot' THEN 0 ELSE 1 END,
                              created_at ASC, item_id ASC LIMIT ?3",
                )
                .map_err(storage_error)?;
            let ids = statement
                .query_map(params![batch_id, can_dispatch_rollout, available], |row| {
                    row.get::<_, String>(0)
                })
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            drop(statement);
            if ids.is_empty() {
                tx.commit().map_err(storage_error)?;
                return Ok(Vec::new());
            }
            let timestamp = now();
            for item_id in &ids {
                let current_attempt_id: Option<String> = tx
                    .query_row(
                        "SELECT current_attempt_id FROM product_delivery_batch_items WHERE item_id=?1 AND status='pending'",
                        [item_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?
                    .flatten();
                let changed = tx
                    .execute(
                        "UPDATE product_delivery_batch_items SET status='dispatched', revision=revision+1, updated_at=?2 WHERE item_id=?1 AND status='pending'",
                        params![item_id, timestamp],
                    )
                    .map_err(storage_error)?;
                if changed != 1 {
                    return Err(delivery_storage_error("delivery item claim changed concurrently"));
                }
                let attempt_id = current_attempt_id
                    .ok_or_else(|| delivery_storage_error("pending delivery item has no current attempt"))?;
                let attempt_changed = tx
                    .execute(
                        "UPDATE product_delivery_attempts SET status='dispatched', updated_at=?2 WHERE attempt_id=?1 AND status='pending'",
                        params![attempt_id, timestamp],
                    )
                    .map_err(storage_error)?;
                if attempt_changed != 1 {
                    return Err(delivery_storage_error(
                        "pending delivery item has a non-pending current attempt",
                    ));
                }
            }
            tx.execute(
                "UPDATE product_delivery_batches SET updated_at=?2 WHERE batch_id=?1",
                params![batch_id, timestamp],
            )
            .map_err(storage_error)?;
            let mut claimed = Vec::with_capacity(ids.len());
            for id in ids {
                claimed.push(
                    read_item(&tx, &id)?
                        .ok_or_else(|| delivery_storage_error("claimed delivery item missing"))?,
                );
            }
            tx.commit().map_err(storage_error)?;
            Ok(claimed)
        })
        .await
    }

    /// Create at most one successor per retryable item. Request identity is the
    /// sorted item set; replay returns the original attempt ids in that order.
    /// Each successor gets a fresh session on the same checkout, with the
    /// previous model configuration copied in this transaction.
    pub async fn create_retry_attempts(
        &self,
        item_ids: Vec<String>,
        idempotency_key: String,
    ) -> Result<Vec<DeliveryAttempt>, ProductStoreError> {
        validate_delivery_idempotency_key(&idempotency_key)?;
        if item_ids.is_empty() || item_ids.len() > 64 {
            return Err(delivery_invalid("retry requires 1..=64 delivery items"));
        }
        let mut item_ids = item_ids;
        for id in &item_ids {
            required_text("delivery item id", id, 512)?;
        }
        item_ids.sort();
        item_ids.dedup();
        let request_json = serde_json::to_string(&item_ids).map_err(storage_error)?;
        let request_digest = format!("sha256:{:x}", Sha256::digest(request_json.as_bytes()));
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            if let Some(operation) = get_operation_tx(&tx, RETRY_OPERATION_SCOPE, &idempotency_key)? {
                if operation.request_digest != request_digest {
                    return Err(delivery_conflict(
                        "delivery retry idempotency key has a different item set",
                    ));
                }
                let ids: Vec<String> = from_json(&operation.response_json)?;
                let mut attempts = Vec::with_capacity(ids.len());
                for id in ids {
                    attempts.push(
                        read_attempt(&tx, &id)?
                            .ok_or_else(|| delivery_storage_error("replayed retry attempt missing"))?,
                    );
                }
                tx.commit().map_err(storage_error)?;
                return Ok(attempts);
            }
            let timestamp = now();
            let retry_key = format!("retry:{:x}", Sha256::digest(idempotency_key.as_bytes()));
            let mut new_attempts = Vec::with_capacity(item_ids.len());
            let mut batches = BTreeSet::new();
            for item_id in &item_ids {
                let item = read_item(&tx, item_id)?
                    .ok_or_else(|| delivery_not_found("delivery batch item not found"))?;
                if !item.status.retryable() {
                    return Err(delivery_conflict("only retryable delivery items can be retried"));
                }
                let current_id = item
                    .current_attempt_id
                    .as_deref()
                    .ok_or_else(|| delivery_storage_error("delivery item has no current attempt"))?;
                let current = item
                    .attempts
                    .iter()
                    .find(|attempt| attempt.id == current_id)
                    .ok_or_else(|| delivery_storage_error("current delivery attempt missing"))?;
                if !current.status.retryable() {
                    return Err(delivery_conflict("current delivery attempt is not retryable"));
                }
                let worktree = read_worktree(&tx, &current.worktree_id)?
                    .ok_or_else(|| delivery_not_found("retry worktree not found"))?;
                let attempt_no = current.attempt_no.saturating_add(1);
                let session_id = crate::store::insert_delivery_retry_session(
                    &tx, &worktree, &current.product_session_id, attempt_no,
                )?;
                let attempt = DeliveryAttempt {
                    id: ulid::Ulid::new().to_string(),
                    item_id: item.id.clone(),
                    attempt_no,
                    product_session_id: session_id.to_string(),
                    worktree_id: current.worktree_id.clone(),
                    status: DeliveryItemStatus::Pending,
                    plan_snapshot: current.plan_snapshot.clone(),
                    artifact_baseline: current.artifact_baseline.clone(),
                    job_id: None,
                    run_id: None,
                    agent_completed_at: None,
                    validation: None,
                    preview_id: None,
                    delivered_commit: None,
                    error_code: None,
                    error_message: None,
                    idempotency_key: retry_key.clone(),
                    created_at: timestamp.clone(),
                    updated_at: timestamp.clone(),
                };
                insert_attempt(&tx, &attempt)?;
                tx.execute(
                    "UPDATE product_delivery_batch_items SET status='pending', current_attempt_id=?2, revision=revision+1, updated_at=?3 WHERE item_id=?1",
                    params![item.id, attempt.id, timestamp],
                )
                .map_err(storage_error)?;
                batches.insert(item.batch_id);
                new_attempts.push(attempt);
            }
            for batch_id in batches {
                tx.execute(
                    "UPDATE product_delivery_batches SET updated_at=?2,
                     status=CASE WHEN status IN ('completed','awaiting_review','awaiting_rollout') THEN 'running' ELSE status END
                     WHERE batch_id=?1",
                    params![batch_id, timestamp],
                )
                .map_err(storage_error)?;
            }
            let response_json = bounded_json(
                "retry response",
                &new_attempts.iter().map(|attempt| attempt.id.clone()).collect::<Vec<_>>(),
                MAX_OPERATION_RESPONSE_BYTES,
            )?;
            put_operation_tx(
                &tx,
                RETRY_OPERATION_SCOPE,
                &idempotency_key,
                &request_digest,
                &response_json,
                &timestamp,
            )?;
            tx.commit().map_err(storage_error)?;
            Ok(new_attempts)
        })
        .await
    }

    pub async fn list_attempt_validations(
        &self,
        attempt_id: impl Into<String>,
    ) -> Result<Vec<DeliveryValidationReport>, ProductStoreError> {
        let attempt_id = attempt_id.into();
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare("SELECT report_json FROM product_delivery_validations WHERE attempt_id=?1 ORDER BY rowid ASC")
                .map_err(storage_error)?;
            let rows = statement
                .query_map([attempt_id], |row| row.get::<_, String>(0))
                .map_err(storage_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage_error)?;
            rows.into_iter().map(|json| from_json(&json)).collect()
        })
        .await
    }

    /// Freeze the actual disk state at dispatch, including on a retry that
    /// reuses a checkout containing the prior attempt's unmerged changes.
    pub async fn set_attempt_artifact_baseline(
        &self,
        attempt_id: impl Into<String>,
        baseline: BTreeMap<String, DeliveryArtifactBaseline>,
    ) -> Result<(), ProductStoreError> {
        let attempt_id = attempt_id.into();
        let baseline_json = bounded_json(
            "delivery artifact baseline",
            &baseline,
            MAX_PARAMETERS_JSON_BYTES,
        )?;
        self.with_connection(move |conn| {
            let changed = conn.execute(
                "UPDATE product_delivery_attempts SET artifact_baseline_json=?2, updated_at=?3
                 WHERE attempt_id=?1 AND status='dispatched' AND job_id IS NULL AND run_id IS NULL
                   AND EXISTS(SELECT 1 FROM product_delivery_batch_items WHERE current_attempt_id=?1 AND status='dispatched')",
                params![attempt_id, baseline_json, now()],
            ).map_err(storage_error)?;
            if changed != 1 {
                return Err(delivery_conflict("only a dispatched, unbound attempt can capture its baseline"));
            }
            Ok(())
        }).await
    }

    /// The supervisor registers a job after the product transaction commits.
    /// A stop in between cannot cancel that job in memory yet.
    pub async fn attempt_run_active(
        &self,
        run_id: String,
    ) -> Result<Option<bool>, ProductStoreError> {
        self.with_connection(move |conn| {
            conn.query_row(
                "SELECT a.status IN ('running','waiting_approval') AND EXISTS (
                     SELECT 1 FROM product_delivery_batch_items i
                     WHERE i.current_attempt_id=a.attempt_id AND i.status=a.status
                 ) FROM product_delivery_attempts a WHERE a.run_id=?1",
                [run_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)
        })
        .await
    }

    #[cfg(test)]
    async fn bind_attempt_run(
        &self,
        product_session_id: String,
        job_id: String,
        run_id: String,
    ) -> Result<bool, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let attempt_id = tx
                .query_row(
                    "SELECT a.attempt_id FROM product_delivery_attempts a
                     JOIN product_delivery_batch_items i ON i.current_attempt_id=a.attempt_id
                     WHERE a.product_session_id=?1 AND a.job_id IS NULL
                       AND a.status='dispatched' AND i.status='dispatched'
                     ORDER BY a.attempt_no DESC LIMIT 1",
                    [product_session_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            let Some(attempt_id) = attempt_id else {
                tx.commit().map_err(storage_error)?;
                return Ok(false);
            };
            bind_dispatched_attempt(&tx, &attempt_id, &job_id, &run_id)?;
            tx.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    pub async fn set_attempt_waiting_approval(
        &self,
        run_id: String,
        waiting: bool,
    ) -> Result<bool, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let status = if waiting {
                DeliveryItemStatus::WaitingApproval
            } else {
                DeliveryItemStatus::Running
            };
            let timestamp = now();
            let changed = tx
                .execute(
                    "UPDATE product_delivery_attempts SET status=?2, updated_at=?3 WHERE run_id=?1 AND status IN ('running','waiting_approval') AND status<>?2",
                    params![run_id, status.as_str(), timestamp],
                )
                .map_err(storage_error)?;
            if changed == 0 {
                tx.commit().map_err(storage_error)?;
                return Ok(false);
            }
            tx.execute(
                "UPDATE product_delivery_batch_items SET status=?2, revision=revision+1, updated_at=?3 WHERE current_attempt_id=(SELECT attempt_id FROM product_delivery_attempts WHERE run_id=?1)",
                params![run_id, status.as_str(), timestamp],
            )
            .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    /// Attach preview evidence without changing execution state. A non-delivered
    /// attempt may move to a newer preview after its target changes; old preview
    /// rows remain immutable and available for audit.
    pub async fn set_attempt_preview(
        &self,
        attempt_id: String,
        preview_id: String,
    ) -> Result<DeliveryAttempt, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let attempt = read_attempt(&tx, &attempt_id)?
                .ok_or_else(|| delivery_not_found("delivery attempt not found"))?;
            let preview = get_preview_tx(&tx, &preview_id)?
                .ok_or_else(|| delivery_not_found("delivery preview not found"))?;
            if attempt.worktree_id != preview.worktree_id {
                return Err(delivery_conflict(
                    "delivery attempt and preview belong to different worktrees",
                ));
            }
            let worktree_delivered = read_worktree(&tx, &attempt.worktree_id)?
                .is_some_and(|worktree| worktree.status == DeliveryWorktreeStatus::Delivered);
            if (attempt.status == DeliveryItemStatus::Delivered || worktree_delivered)
                && attempt.preview_id.as_deref() != Some(preview_id.as_str())
            {
                return Err(delivery_conflict(
                    "a delivered attempt or worktree cannot replace its preview",
                ));
            }
            if attempt.preview_id.as_deref() != Some(preview_id.as_str()) {
                tx.execute(
                    "UPDATE product_delivery_attempts SET preview_id=?2, updated_at=?3 WHERE attempt_id=?1",
                    params![attempt_id, preview_id, now()],
                )
                .map_err(storage_error)?;
            }
            let attempt = read_attempt(&tx, &attempt_id)?
                .ok_or_else(|| delivery_storage_error("updated delivery attempt missing"))?;
            tx.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    /// Record agent completion only; validation and review own later states.
    pub async fn complete_attempt_agent(&self, run_id: String) -> Result<bool, ProductStoreError> {
        self.with_connection(move |conn| {
            let changed = conn
                .execute(
                    "UPDATE product_delivery_attempts SET agent_completed_at=COALESCE(agent_completed_at,?2), updated_at=?2
                     WHERE run_id=?1 AND status IN ('running','waiting_approval','interrupted')
                       AND EXISTS (SELECT 1 FROM product_delivery_batch_items WHERE current_attempt_id=product_delivery_attempts.attempt_id)",
                    params![run_id, now()],
                )
                .map_err(storage_error)?;
            Ok(changed != 0)
        })
        .await
    }

    pub async fn set_attempt_status(
        &self,
        attempt_id: String,
        status: DeliveryItemStatus,
        error_code: Option<String>,
        error_message: Option<String>,
    ) -> Result<DeliveryAttempt, ProductStoreError> {
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let current = read_attempt(&tx, &attempt_id)?
                .ok_or_else(|| delivery_not_found("delivery attempt not found"))?;
            let status = next_attempt_status(&current, status)?;
            let (error_code, error_message) = if status == DeliveryItemStatus::Stopped {
                (Some("stopped"), Some("repository stopped by user"))
            } else {
                (error_code.as_deref(), error_message.as_deref())
            };
            let timestamp = now();
            update_attempt_status(
                &tx,
                &attempt_id,
                status,
                error_code,
                error_message,
                &timestamp,
            )?;
            let attempt = read_attempt(&tx, &attempt_id)?
                .ok_or_else(|| delivery_not_found("delivery attempt not found"))?;
            tx.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    /// Persist evidence and move only the current item to its validation result
    /// state in the same transaction. Historical attempt reports stay attached.
    pub async fn save_validation(
        &self,
        report: DeliveryValidationReport,
    ) -> Result<DeliveryAttempt, ProductStoreError> {
        let report_json = bounded_json(
            "delivery validation report",
            &report,
            MAX_VALIDATION_JSON_BYTES,
        )?;
        required_text("validation id", &report.id, 512)?;
        required_text("validation attempt id", &report.attempt_id, 512)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let attempt = read_attempt(&tx, &report.attempt_id)?
                .ok_or_else(|| delivery_not_found("delivery attempt not found"))?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT report_json FROM product_delivery_validations WHERE validation_id=?1",
                    [&report.id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            if let Some(existing) = existing {
                if existing != report_json {
                    return Err(delivery_conflict(
                        "delivery validation id already exists with different content",
                    ));
                }
                tx.commit().map_err(storage_error)?;
                return Ok(attempt);
            }
            if attempt.status != DeliveryItemStatus::Validating || attempt.agent_completed_at.is_none() {
                return Err(delivery_conflict("this attempt is no longer validating"));
            }
            tx.execute(
                "INSERT INTO product_delivery_validations(validation_id, attempt_id, status, report_json, started_at, finished_at) VALUES (?1,?2,?3,?4,?5,?6)",
                params![report.id, report.attempt_id, report.status.as_str(), report_json, report.started_at, report.finished_at],
            )
            .map_err(storage_error)?;
            let status = match report.status {
                DeliveryValidationStatus::Passed if report.no_change => DeliveryItemStatus::NoChange,
                DeliveryValidationStatus::Passed => DeliveryItemStatus::AwaitingReview,
                DeliveryValidationStatus::Failed => DeliveryItemStatus::ValidationFailed,
                DeliveryValidationStatus::NeedsReview => DeliveryItemStatus::NeedsReview,
            };
            let error_code = match report.status {
                DeliveryValidationStatus::Failed => Some("validation_failed"),
                DeliveryValidationStatus::NeedsReview => Some("validation_needs_review"),
                DeliveryValidationStatus::Passed => None,
            };
            let error_message = match report.status {
                DeliveryValidationStatus::Passed => None,
                _ if report.failure_reasons.is_empty() => None,
                _ => Some(report.failure_reasons.join("; ")),
            };
            let timestamp = now();
            update_attempt_status(
                &tx,
                &report.attempt_id,
                status,
                error_code,
                error_message.as_deref(),
                &timestamp,
            )?;
            let attempt = read_attempt(&tx, &report.attempt_id)?
                .ok_or_else(|| delivery_storage_error("validated delivery attempt missing"))?;
            tx.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    pub async fn start_merge_intent(
        &self,
        mut intent: DeliveryMergeIntent,
    ) -> Result<DeliveryMergeIntent, ProductStoreError> {
        validate_merge_intent(&intent)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let preview = get_preview_tx(&tx, &intent.preview_id)?
                .ok_or_else(|| delivery_not_found("delivery preview not found"))?;
            if preview.worktree_id != intent.worktree_id
                || preview.fingerprint != intent.preview_fingerprint
            {
                return Err(delivery_conflict(
                    "merge intent preview does not match its worktree and fingerprint",
                ));
            }
            if let Some(attempt_id) = intent.attempt_id.as_deref() {
                let attempt = read_attempt(&tx, attempt_id)?
                    .ok_or_else(|| delivery_not_found("delivery merge attempt not found"))?;
                if attempt.worktree_id != intent.worktree_id
                    || attempt
                        .preview_id
                        .as_deref()
                        .is_some_and(|preview_id| preview_id != intent.preview_id)
                {
                    return Err(delivery_conflict(
                        "merge intent attempt does not match its worktree and preview",
                    ));
                }
            }
            if let Some(existing) = latest_merge_intent_tx(&tx, &intent.worktree_id)?
                && (existing.status.active()
                    || read_worktree(&tx, &intent.worktree_id)?.is_some_and(|worktree| {
                        worktree.status == DeliveryWorktreeStatus::Delivered
                    }))
            {
                if same_merge_request(&existing, &intent) {
                    tx.commit().map_err(storage_error)?;
                    return Ok(existing);
                }
                return Err(delivery_conflict(
                    "worktree already has a different active or delivered merge intent",
                ));
            }
            let timestamp = now();
            if intent.id.trim().is_empty() {
                intent.id = ulid::Ulid::new().to_string();
            }
            intent.status = DeliveryMergeIntentStatus::Merging;
            intent.delivered_commit = None;
            intent.created_at = timestamp.clone();
            intent.updated_at = timestamp;
            intent.finished_at = None;
            insert_merge_intent(&tx, &intent)?;
            let worktree = read_worktree(&tx, &intent.worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery worktree not found"))?;
            if worktree.status == DeliveryWorktreeStatus::Delivered {
                return Err(delivery_conflict(
                    "delivered worktree cannot start a new merge intent",
                ));
            }
            let expected_revision = worktree.revision;
            let mut merging = worktree;
            merging.status = DeliveryWorktreeStatus::Merging;
            merging.revision = expected_revision.saturating_add(1);
            merging.updated_at = intent.updated_at.clone();
            write_worktree(&tx, &merging, expected_revision)?;
            tx.commit().map_err(storage_error)?;
            Ok(intent)
        })
        .await
    }

    pub async fn get_merge_intent(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Option<DeliveryMergeIntent>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| latest_merge_intent_tx(conn, &worktree_id))
            .await
    }

    /// Retain an aborted preparation as evidence, freeing its active-intent
    /// slot only while publication is still impossible.
    pub async fn mark_merge_needs_review(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<(), ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let mut intent = latest_merge_intent_tx(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery merge intent not found"))?;
            if intent.delivered_commit.is_some()
                || intent.status == DeliveryMergeIntentStatus::Finished
            {
                return Err(delivery_conflict("recorded merge requires reconciliation"));
            }
            intent.status = DeliveryMergeIntentStatus::NeedsReview;
            intent.updated_at = now();
            write_merge_intent(&tx, &intent)?;
            tx.commit().map_err(storage_error)
        })
        .await
    }

    /// The target has advanced to history that excludes this prepared commit.
    /// Keep its evidence and release only the intent just checked against Git.
    pub async fn retire_diverged_merge(
        &self,
        worktree_id: &str,
        intent_id: String,
    ) -> Result<(), ProductStoreError> {
        let worktree_id = worktree_id.to_owned();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let mut intent = latest_merge_intent_tx(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery merge intent not found"))?;
            if intent.id != intent_id || intent.status != DeliveryMergeIntentStatus::CommitRecorded
            {
                return Err(delivery_conflict("merge evidence changed during recovery"));
            }
            let mut worktree = read_worktree(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery worktree not found"))?;
            let revision = worktree.revision;
            worktree.revision += 1;
            worktree.status = DeliveryWorktreeStatus::NeedsReview;
            worktree.recovery_reason = Some(
                "Target moved before delivery. Synchronize and review a fresh preview.".into(),
            );
            worktree.updated_at = now();
            intent.status = DeliveryMergeIntentStatus::NeedsReview;
            intent.updated_at = worktree.updated_at.clone();
            write_merge_intent(&tx, &intent)?;
            write_worktree(&tx, &worktree, revision)?;
            tx.commit().map_err(storage_error)
        })
        .await
    }

    pub async fn record_merge_commit(
        &self,
        worktree_id: impl Into<String>,
        delivered_commit: String,
    ) -> Result<DeliveryMergeIntent, ProductStoreError> {
        let worktree_id = worktree_id.into();
        required_text("delivered commit", &delivered_commit, 512)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let mut intent = latest_merge_intent_tx(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery merge intent not found"))?;
            if intent.status == DeliveryMergeIntentStatus::NeedsReview {
                return Err(delivery_conflict("merge preparation was cancelled"));
            }
            if intent.status == DeliveryMergeIntentStatus::Finished {
                if intent.delivered_commit.as_deref() == Some(delivered_commit.as_str()) {
                    tx.commit().map_err(storage_error)?;
                    return Ok(intent);
                }
                return Err(delivery_conflict(
                    "finished merge intent has a different commit",
                ));
            }
            if let Some(existing) = intent.delivered_commit.as_deref()
                && existing != delivered_commit
            {
                return Err(delivery_conflict(
                    "merge intent already recorded a different commit",
                ));
            }
            intent.status = DeliveryMergeIntentStatus::CommitRecorded;
            intent.delivered_commit = Some(delivered_commit);
            intent.updated_at = now();
            write_merge_intent(&tx, &intent)?;
            tx.commit().map_err(storage_error)?;
            Ok(intent)
        })
        .await
    }

    /// Finish once. If the target worktree is already delivered, this reconciles
    /// the intent without incrementing its revision or repeating item delivery.
    pub async fn finish_merge_intent_idempotent(
        &self,
        worktree_id: impl Into<String>,
    ) -> Result<Option<DeliveryMergeIntent>, ProductStoreError> {
        let worktree_id = worktree_id.into();
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let worktree = read_worktree(&tx, &worktree_id)?
                .ok_or_else(|| delivery_not_found("delivery worktree not found"))?;
            let Some(mut intent) = latest_merge_intent_tx(&tx, &worktree_id)? else {
                if worktree.status == DeliveryWorktreeStatus::Delivered {
                    tx.commit().map_err(storage_error)?;
                    return Ok(None);
                }
                return Err(delivery_not_found("delivery merge intent not found"));
            };
            if intent.status == DeliveryMergeIntentStatus::Finished {
                tx.commit().map_err(storage_error)?;
                return Ok(Some(intent));
            }
            if worktree.status == DeliveryWorktreeStatus::Delivered {
                if let (Some(left), Some(right)) = (
                    worktree.delivered_commit.as_deref(),
                    intent.delivered_commit.as_deref(),
                ) && left != right
                {
                    return Err(delivery_conflict(
                        "delivered worktree and merge intent have different commits",
                    ));
                }
                if intent.delivered_commit.is_none() {
                    intent.delivered_commit = worktree.delivered_commit.clone();
                }
            }
            let commit = intent
                .delivered_commit
                .clone()
                .ok_or_else(|| delivery_conflict("merge commit must be recorded before finishing"))?;
            let timestamp = now();
            intent.status = DeliveryMergeIntentStatus::Finished;
            intent.finished_at = Some(timestamp.clone());
            intent.updated_at = timestamp.clone();
            write_merge_intent(&tx, &intent)?;

            if worktree.status != DeliveryWorktreeStatus::Delivered {
                let expected_revision = worktree.revision;
                let mut delivered = worktree;
                delivered.status = DeliveryWorktreeStatus::Delivered;
                delivered.delivered_commit = Some(commit.clone());
                delivered.revision = expected_revision.saturating_add(1);
                delivered.updated_at = timestamp.clone();
                write_worktree(&tx, &delivered, expected_revision)?;
            }

            let attempt_ids = if let Some(attempt_id) = intent.attempt_id.as_deref() {
                vec![attempt_id.to_string()]
            } else {
                let mut statement = tx
                    .prepare("SELECT attempt_id FROM product_delivery_attempts WHERE worktree_id=?1 AND preview_id=?2")
                    .map_err(storage_error)?;
                statement
                    .query_map(params![worktree_id, intent.preview_id], |row| row.get::<_, String>(0))
                    .map_err(storage_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(storage_error)?
            };
            for attempt_id in attempt_ids {
                let item_id: Option<String> = tx
                    .query_row(
                        "SELECT item_id FROM product_delivery_attempts WHERE attempt_id=?1",
                        [&attempt_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage_error)?;
                let Some(item_id) = item_id else {
                    return Err(delivery_not_found("delivery merge attempt not found"));
                };
                tx.execute(
                    "UPDATE product_delivery_attempts SET status='delivered', delivered_commit=?2, error_code=NULL, error_message=NULL, updated_at=?3 WHERE attempt_id=?1",
                    params![attempt_id, commit, timestamp],
                )
                .map_err(storage_error)?;
                tx.execute(
                    "UPDATE product_delivery_batch_items SET status='delivered', revision=revision+1, updated_at=?3 WHERE item_id=?1 AND current_attempt_id=?2",
                    params![item_id, attempt_id, timestamp],
                )
                .map_err(storage_error)?;
                touch_attempt_batch(&tx, &item_id, &timestamp)?;
            }
            tx.commit().map_err(storage_error)?;
            Ok(Some(intent))
        })
        .await
    }

    pub async fn get_operation(
        &self,
        scope: impl Into<String>,
        idempotency_key: impl Into<String>,
    ) -> Result<Option<DeliveryOperation>, ProductStoreError> {
        let scope = scope.into();
        let idempotency_key = idempotency_key.into();
        self.with_connection(move |conn| get_operation_tx(conn, &scope, &idempotency_key))
            .await
    }

    /// First response wins. Same key/digest replays the stored response even if
    /// the caller supplies it again; a different digest is always a conflict.
    pub async fn put_operation(
        &self,
        scope: impl Into<String>,
        idempotency_key: impl Into<String>,
        request_digest: impl Into<String>,
        response_json: impl Into<String>,
    ) -> Result<DeliveryOperation, ProductStoreError> {
        let scope = scope.into();
        let idempotency_key = idempotency_key.into();
        let request_digest = request_digest.into();
        let response_json = response_json.into();
        validate_operation_fields(&scope, &idempotency_key, &request_digest, &response_json)?;
        self.with_connection(move |conn| {
            let tx = immediate(conn)?;
            let operation = put_operation_tx(
                &tx,
                &scope,
                &idempotency_key,
                &request_digest,
                &response_json,
                &now(),
            )?;
            tx.commit().map_err(storage_error)?;
            Ok(operation)
        })
        .await
    }

    /// Called by the host while holding exclusive startup ownership, before
    /// dispatch can issue new claims. Merge intents have their own Git recovery.
    pub fn recover_interrupted_blocking(&self) -> Result<usize, ProductStoreError> {
        recover_interrupted_tx(&mut open_connection(&self.path)?)
    }

    #[cfg(test)]
    async fn recover_interrupted(&self) -> Result<usize, ProductStoreError> {
        self.with_connection(recover_interrupted_tx).await
    }
}

fn open_connection(path: &std::path::Path) -> Result<Connection, ProductStoreError> {
    let connection = Connection::open(path).map_err(storage_error)?;
    connection
        .busy_timeout(Duration::from_millis(30_000))
        .map_err(storage_error)?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(storage_error)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(storage_error)?;
    Ok(connection)
}

fn recover_interrupted_tx(conn: &mut Connection) -> Result<usize, ProductStoreError> {
    if !table_exists(conn, "product_delivery_attempts")? {
        return Ok(0);
    }
    let tx = immediate(conn)?;
    let mut statement = tx
        .prepare(
            "SELECT attempt_id, status FROM product_delivery_attempts
         WHERE status IN ('dispatched','running','waiting_approval','validating','stopping')
           AND attempt_id IN (SELECT current_attempt_id FROM product_delivery_batch_items)",
        )
        .map_err(storage_error)?;
    let attempts = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    let timestamp = now();
    for (id, status) in &attempts {
        let recovered = match status.as_str() {
            "validating" => DeliveryItemStatus::NeedsReview,
            "stopping" => DeliveryItemStatus::Stopped,
            _ => DeliveryItemStatus::Interrupted,
        };
        update_attempt_status(
            &tx,
            id,
            recovered,
            Some("runtime_restarted"),
            Some("Delivery was interrupted. Inspect the evidence before explicitly retrying."),
            &timestamp,
        )?;
    }
    let mut statement = tx
        .prepare(
            "SELECT w.worktree_json FROM product_delivery_worktrees w WHERE w.status='synchronizing'
             OR (w.status='merging' AND (SELECT i.status FROM product_delivery_merge_intents i
                 WHERE i.worktree_id=w.worktree_id ORDER BY i.rowid DESC LIMIT 1)='needs_review')",
        )
        .map_err(storage_error)?;
    let worktrees = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    let count = attempts.len() + worktrees.len();
    for json in worktrees {
        let mut worktree: DeliveryWorktree = from_json(&json)?;
        let revision = worktree.revision;
        let reason = if worktree.status == DeliveryWorktreeStatus::Synchronizing {
            "Synchronization was interrupted. Inspect the checkout before continuing."
        } else {
            "Merge preparation stopped. Review the checkout before approving again."
        };
        worktree.status = DeliveryWorktreeStatus::NeedsReview;
        worktree.recovery_reason = Some(reason.to_string());
        worktree.revision = revision.saturating_add(1);
        worktree.updated_at = timestamp.clone();
        write_worktree(&tx, &worktree, revision)?;
    }
    tx.commit().map_err(storage_error)?;
    Ok(count)
}

fn insert_plan(conn: &Connection, plan: &DeliveryPlan) -> Result<(), ProductStoreError> {
    let json = bounded_json("delivery plan", plan, MAX_PLAN_JSON_BYTES)?;
    conn.execute(
        "INSERT INTO product_delivery_plans(plan_id, name, plan_json, revision, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![plan.id, plan.name, json, plan.revision, plan.created_at, plan.updated_at],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn write_plan(conn: &Connection, plan: &DeliveryPlan) -> Result<(), ProductStoreError> {
    let json = bounded_json("delivery plan", plan, MAX_PLAN_JSON_BYTES)?;
    conn.execute(
        "UPDATE product_delivery_plans SET name=?2, plan_json=?3, revision=?4, updated_at=?5 WHERE plan_id=?1",
        params![plan.id, plan.name, json, plan.revision, plan.updated_at],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn read_plan(conn: &Connection, plan_id: &str) -> Result<Option<DeliveryPlan>, ProductStoreError> {
    conn.query_row(
        "SELECT plan_json FROM product_delivery_plans WHERE plan_id=?1",
        [plan_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(storage_error)?
    .map(|json| from_json(&json))
    .transpose()
}

fn validate_worktree(worktree: &DeliveryWorktree) -> Result<(), ProductStoreError> {
    required_text("worktree id", &worktree.id, 512)?;
    required_text(
        "worktree origin workspace id",
        &worktree.origin_workspace_id,
        512,
    )?;
    required_text("worktree session id", &worktree.product_session_id, 512)?;
    required_text("worktree workspace id", &worktree.workspace_id, 512)?;
    if worktree.revision == 0 {
        return Err(delivery_invalid(
            "delivery worktree revision must be positive",
        ));
    }
    bounded_json("delivery worktree", worktree, MAX_WORKTREE_JSON_BYTES).map(|_| ())
}

pub(crate) fn insert_worktree(
    conn: &Connection,
    worktree: &DeliveryWorktree,
) -> Result<(), ProductStoreError> {
    validate_worktree(worktree)?;
    let json = bounded_json("delivery worktree", worktree, MAX_WORKTREE_JSON_BYTES)?;
    conn.execute(
        "INSERT INTO product_delivery_worktrees(worktree_id, workspace_id, product_session_id, status, worktree_json, revision, created_at, updated_at, origin_workspace_id) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![worktree.id, worktree.workspace_id, worktree.product_session_id, worktree.status.as_str(), json, worktree.revision, worktree.created_at, worktree.updated_at, worktree.origin_workspace_id],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn write_worktree(
    conn: &Connection,
    worktree: &DeliveryWorktree,
    expected_revision: u64,
) -> Result<(), ProductStoreError> {
    if matches!(
        worktree.status,
        DeliveryWorktreeStatus::Cleaning
            | DeliveryWorktreeStatus::Synchronizing
            | DeliveryWorktreeStatus::Merging
    ) {
        let busy: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM product_sessions s
             JOIN product_turn_claims c ON s.product_session_id=c.product_session_id
             WHERE s.workspace_id=?1)",
                [&worktree.workspace_id],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if busy {
            return Err(delivery_conflict("isolated workspace has active turns"));
        }
    }
    let json = bounded_json("delivery worktree", worktree, MAX_WORKTREE_JSON_BYTES)?;
    let changed = conn
        .execute(
            "UPDATE product_delivery_worktrees SET workspace_id=?2, product_session_id=?3, status=?4, worktree_json=?5, revision=?6, updated_at=?7 WHERE worktree_id=?1 AND revision=?8",
            params![worktree.id, worktree.workspace_id, worktree.product_session_id, worktree.status.as_str(), json, worktree.revision, worktree.updated_at, expected_revision],
        )
        .map_err(storage_error)?;
    if changed != 1 {
        return Err(revision_conflict("delivery worktree revision changed"));
    }
    Ok(())
}

pub(crate) fn read_worktree(
    conn: &Connection,
    worktree_id: &str,
) -> Result<Option<DeliveryWorktree>, ProductStoreError> {
    conn.query_row(
        "SELECT worktree_json FROM product_delivery_worktrees WHERE worktree_id=?1",
        [worktree_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(storage_error)?
    .map(|json| from_json(&json))
    .transpose()
}

pub(crate) fn get_worktree_by_session_tx(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<DeliveryWorktree>, ProductStoreError> {
    if let Some(worktree) = conn
        .query_row(
            "SELECT worktree_json FROM product_delivery_worktrees
             WHERE product_session_id=?1 OR workspace_id=(
                 SELECT workspace_id FROM product_sessions WHERE product_session_id=?1
             )",
            [session_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?
    {
        return Ok(Some(from_json(&worktree)?));
    }
    conn.query_row(
        "SELECT w.worktree_json FROM product_delivery_attempts a
         JOIN product_delivery_worktrees w ON w.worktree_id=a.worktree_id
         WHERE a.product_session_id=?1 ORDER BY a.attempt_no DESC LIMIT 1",
        [session_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(storage_error)?
    .map(|json| from_json(&json))
    .transpose()
}

fn same_preview_capture(left: &DeliveryPreview, right: &DeliveryPreview) -> bool {
    left.worktree_id == right.worktree_id
        && left.target_commit == right.target_commit
        && left.worktree_head == right.worktree_head
        && left.source_tree == right.source_tree
        && left.fingerprint == right.fingerprint
        && left.files == right.files
        && left.diff == right.diff
        && left.diff_truncated == right.diff_truncated
        && left.merge_blockers == right.merge_blockers
        && left.conflict_files == right.conflict_files
}

fn get_preview_tx(
    conn: &Connection,
    preview_id: &str,
) -> Result<Option<DeliveryPreview>, ProductStoreError> {
    conn.query_row(
        "SELECT preview_json FROM product_delivery_previews WHERE preview_id=?1",
        [preview_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(storage_error)?
    .map(|json| from_json(&json))
    .transpose()
}

fn validate_batch(batch: &DeliveryBatch) -> Result<(), ProductStoreError> {
    required_text("batch id", &batch.id, 512)?;
    required_text("batch plan id", &batch.plan_id, 512)?;
    if batch.plan_revision == 0
        || batch.concurrency_limit == 0
        || batch.concurrency_limit > 64
        || batch.items.is_empty()
        || batch.items.len() > 64
        || batch.snapshot.plan.id != batch.plan_id
        || batch.snapshot.plan.revision != batch.plan_revision
    {
        return Err(delivery_invalid(
            "invalid delivery batch identity, size, or concurrency",
        ));
    }
    bounded_json(
        "delivery plan snapshot",
        &batch.snapshot,
        MAX_SNAPSHOT_JSON_BYTES,
    )?;
    crate::validate_delivery_skills(&batch.snapshot.resolved_skills)?;
    let has_pilot = batch
        .items
        .iter()
        .any(|item| item.group == DeliveryGroup::Pilot);
    let mut item_ids = BTreeSet::new();
    let mut attempt_ids = BTreeSet::new();
    for item in &batch.items {
        required_text("delivery item id", &item.id, 512)?;
        required_text("delivery item workspace id", &item.workspace_id, 512)?;
        required_text("delivery item target branch", &item.target_branch, 255)?;
        if !item_ids.insert(&item.id)
            || item.batch_id != batch.id
            || item.revision == 0
            || item.attempts.len() != 1
        {
            return Err(delivery_invalid(
                "invalid delivery batch item or initial history",
            ));
        }
        let expected_status = match item.group {
            DeliveryGroup::Pilot => DeliveryItemStatus::Pending,
            DeliveryGroup::Rollout if has_pilot => DeliveryItemStatus::WaitingPilot,
            DeliveryGroup::Rollout => DeliveryItemStatus::Pending,
        };
        if item.status != expected_status {
            return Err(delivery_invalid(
                "initial delivery item status does not match its group",
            ));
        }
        bounded_json(
            "delivery item parameters",
            &item.parameters,
            MAX_PARAMETERS_JSON_BYTES,
        )?;
        let attempt = &item.attempts[0];
        crate::validate_delivery_skills(&attempt.plan_snapshot.resolved_skills)?;
        required_text("delivery attempt id", &attempt.id, 512)?;
        required_text(
            "delivery attempt session id",
            &attempt.product_session_id,
            512,
        )?;
        required_text("delivery attempt worktree id", &attempt.worktree_id, 512)?;
        if attempt
            .validation
            .as_ref()
            .is_some_and(|report| report.attempt_id != attempt.id)
        {
            return Err(delivery_invalid(
                "initial delivery validation belongs to a different attempt",
            ));
        }
        if !attempt_ids.insert(&attempt.id)
            || attempt.item_id != item.id
            || attempt.attempt_no != 1
            || attempt.status != expected_status
            || item.current_attempt_id.as_deref() != Some(attempt.id.as_str())
            || serde_json::to_value(&attempt.plan_snapshot.plan).map_err(storage_error)?
                != serde_json::to_value(&batch.snapshot.plan).map_err(storage_error)?
        {
            return Err(delivery_invalid("invalid initial delivery attempt"));
        }
        validate_delivery_idempotency_key(&attempt.idempotency_key)?;
        bounded_json(
            "delivery attempt snapshot",
            &attempt.plan_snapshot,
            MAX_SNAPSHOT_JSON_BYTES,
        )?;
    }
    Ok(())
}

fn insert_batch(
    conn: &Connection,
    batch: &DeliveryBatch,
    request_digest: &str,
) -> Result<(), ProductStoreError> {
    let snapshot_json = bounded_json(
        "delivery plan snapshot",
        &batch.snapshot,
        MAX_SNAPSHOT_JSON_BYTES,
    )?;
    conn.execute(
        "INSERT INTO product_delivery_batches(batch_id, plan_id, plan_revision, snapshot_json, concurrency_limit, rollout_policy, rollout_released, status, idempotency_key, request_digest, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![batch.id, batch.plan_id, batch.plan_revision, snapshot_json, batch.concurrency_limit, batch.rollout_policy.as_str(), batch.rollout_released, batch.status.as_str(), batch.idempotency_key, request_digest, batch.created_at, batch.updated_at],
    )
    .map_err(storage_error)?;
    for item in &batch.items {
        let parameters_json = bounded_json(
            "delivery item parameters",
            &item.parameters,
            MAX_PARAMETERS_JSON_BYTES,
        )?;
        let approval_json = item
            .approval_policy
            .as_ref()
            .map(|policy| bounded_json("delivery approval policy", policy, 4096))
            .transpose()?;
        conn.execute(
            "INSERT INTO product_delivery_batch_items(item_id, batch_id, workspace_id, workspace_name, origin_root, delivery_group, target_branch, parameters_json, approval_policy_json, status, current_attempt_id, revision, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![item.id, item.batch_id, item.workspace_id, item.workspace_name, item.origin_root, item.group.as_str(), item.target_branch, parameters_json, approval_json, item.status.as_str(), item.current_attempt_id, item.revision, item.created_at, item.updated_at],
        )
        .map_err(storage_error)?;
        for attempt in &item.attempts {
            insert_attempt(conn, attempt)?;
        }
    }
    Ok(())
}

fn insert_attempt(conn: &Connection, attempt: &DeliveryAttempt) -> Result<(), ProductStoreError> {
    let snapshot_json = bounded_json(
        "delivery attempt snapshot",
        &attempt.plan_snapshot,
        MAX_SNAPSHOT_JSON_BYTES,
    )?;
    let baseline_json = bounded_json(
        "delivery artifact baseline",
        &attempt.artifact_baseline,
        MAX_PARAMETERS_JSON_BYTES,
    )?;
    conn.execute(
        "INSERT INTO product_delivery_attempts(attempt_id, item_id, attempt_no, product_session_id, worktree_id, status, plan_snapshot_json, artifact_baseline_json, job_id, run_id, agent_completed_at, preview_id, delivered_commit, error_code, error_message, idempotency_key, created_at, updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18)",
        params![attempt.id, attempt.item_id, attempt.attempt_no, attempt.product_session_id, attempt.worktree_id, attempt.status.as_str(), snapshot_json, baseline_json, attempt.job_id, attempt.run_id, attempt.agent_completed_at, attempt.preview_id, attempt.delivered_commit, attempt.error_code, attempt.error_message, attempt.idempotency_key, attempt.created_at, attempt.updated_at],
    )
    .map_err(storage_error)?;
    if let Some(report) = &attempt.validation {
        let report_json = bounded_json(
            "delivery validation report",
            report,
            MAX_VALIDATION_JSON_BYTES,
        )?;
        conn.execute(
            "INSERT INTO product_delivery_validations(validation_id, attempt_id, status, report_json, started_at, finished_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![report.id, report.attempt_id, report.status.as_str(), report_json, report.started_at, report.finished_at],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

#[derive(Debug)]
struct BatchRow {
    id: String,
    plan_id: String,
    plan_revision: u64,
    snapshot_json: String,
    concurrency_limit: u32,
    rollout_policy: String,
    rollout_released: bool,
    status: String,
    idempotency_key: String,
    created_at: String,
    updated_at: String,
}

fn batch_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BatchRow> {
    Ok(BatchRow {
        id: row.get(0)?,
        plan_id: row.get(1)?,
        plan_revision: row.get(2)?,
        snapshot_json: row.get(3)?,
        concurrency_limit: row.get(4)?,
        rollout_policy: row.get(5)?,
        rollout_released: row.get(6)?,
        status: row.get(7)?,
        idempotency_key: row.get(8)?,
        created_at: row.get(9)?,
        updated_at: row.get(10)?,
    })
}

const BATCH_SELECT: &str = "SELECT batch_id, plan_id, plan_revision, snapshot_json, concurrency_limit, rollout_policy, rollout_released, status, idempotency_key, created_at, updated_at FROM product_delivery_batches";

fn read_batch(
    conn: &Connection,
    batch_id: &str,
) -> Result<Option<DeliveryBatch>, ProductStoreError> {
    let row = conn
        .query_row(
            &format!("{BATCH_SELECT} WHERE batch_id=?1"),
            [batch_id],
            batch_row,
        )
        .optional()
        .map_err(storage_error)?;
    row.map(|row| materialize_batch(conn, row)).transpose()
}

fn materialize_batch(conn: &Connection, row: BatchRow) -> Result<DeliveryBatch, ProductStoreError> {
    let mut statement = conn
        .prepare("SELECT item_id FROM product_delivery_batch_items WHERE batch_id=?1 ORDER BY created_at ASC, item_id ASC")
        .map_err(storage_error)?;
    let ids = statement
        .query_map([&row.id], |item| item.get::<_, String>(0))
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    let mut items = Vec::with_capacity(ids.len());
    for id in ids {
        items.push(
            read_item(conn, &id)?
                .ok_or_else(|| delivery_storage_error("delivery batch item disappeared"))?,
        );
    }
    Ok(DeliveryBatch {
        id: row.id,
        plan_id: row.plan_id,
        plan_revision: row.plan_revision,
        snapshot: from_json(&row.snapshot_json)?,
        concurrency_limit: row.concurrency_limit,
        rollout_policy: DeliveryRolloutPolicy::parse(&row.rollout_policy)?,
        rollout_released: row.rollout_released,
        status: DeliveryBatchStatus::parse(&row.status)?,
        items,
        idempotency_key: row.idempotency_key,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn list_batches_tx<P: rusqlite::Params>(
    conn: &Connection,
    suffix: &str,
    parameters: P,
) -> Result<Vec<DeliveryBatch>, ProductStoreError> {
    let mut statement = conn
        .prepare(&format!(
            "SELECT batch_id FROM product_delivery_batches {suffix}"
        ))
        .map_err(storage_error)?;
    let ids = statement
        .query_map(parameters, |row| row.get::<_, String>(0))
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    read_batches_by_id(conn, ids)
}

fn read_batches_by_id(
    conn: &Connection,
    ids: Vec<String>,
) -> Result<Vec<DeliveryBatch>, ProductStoreError> {
    let mut batches = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(batch) = read_batch(conn, &id)? {
            batches.push(batch);
        }
    }
    Ok(batches)
}

fn get_batch_key_tx(
    conn: &Connection,
    key: &str,
) -> Result<Option<(String, String)>, ProductStoreError> {
    conn.query_row(
        "SELECT batch_id, request_digest FROM product_delivery_batches WHERE idempotency_key=?1",
        [key],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
    .map_err(storage_error)
}

#[derive(Debug)]
struct ItemRow {
    id: String,
    batch_id: String,
    workspace_id: String,
    workspace_name: String,
    origin_root: String,
    group: String,
    target_branch: String,
    parameters_json: String,
    approval_policy_json: Option<String>,
    status: String,
    current_attempt_id: Option<String>,
    revision: u64,
    created_at: String,
    updated_at: String,
}

fn item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ItemRow> {
    Ok(ItemRow {
        id: row.get(0)?,
        batch_id: row.get(1)?,
        workspace_id: row.get(2)?,
        workspace_name: row.get(3)?,
        origin_root: row.get(4)?,
        group: row.get(5)?,
        target_branch: row.get(6)?,
        parameters_json: row.get(7)?,
        approval_policy_json: row.get(8)?,
        status: row.get(9)?,
        current_attempt_id: row.get(10)?,
        revision: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

const ITEM_SELECT: &str = "SELECT item_id, batch_id, workspace_id, workspace_name, origin_root, delivery_group, target_branch, parameters_json, approval_policy_json, status, current_attempt_id, revision, created_at, updated_at FROM product_delivery_batch_items";

fn read_item(
    conn: &Connection,
    item_id: &str,
) -> Result<Option<DeliveryBatchItem>, ProductStoreError> {
    let row = conn
        .query_row(
            &format!("{ITEM_SELECT} WHERE item_id=?1"),
            [item_id],
            item_row,
        )
        .optional()
        .map_err(storage_error)?;
    row.map(|row| {
        let attempts = list_attempts_tx(conn, &row.id)?;
        Ok(DeliveryBatchItem {
            id: row.id,
            batch_id: row.batch_id,
            workspace_id: row.workspace_id,
            workspace_name: row.workspace_name,
            origin_root: row.origin_root,
            group: DeliveryGroup::parse(&row.group)?,
            target_branch: row.target_branch,
            parameters: from_json(&row.parameters_json)?,
            approval_policy: row
                .approval_policy_json
                .as_deref()
                .map(from_json)
                .transpose()?,
            status: DeliveryItemStatus::parse(&row.status)?,
            current_attempt_id: row.current_attempt_id,
            attempts,
            revision: row.revision,
            created_at: row.created_at,
            updated_at: row.updated_at,
        })
    })
    .transpose()
}

#[derive(Debug)]
struct AttemptRow {
    id: String,
    item_id: String,
    attempt_no: u32,
    product_session_id: String,
    worktree_id: String,
    status: String,
    plan_snapshot_json: String,
    artifact_baseline_json: String,
    job_id: Option<String>,
    run_id: Option<String>,
    agent_completed_at: Option<String>,
    preview_id: Option<String>,
    delivered_commit: Option<String>,
    error_code: Option<String>,
    error_message: Option<String>,
    idempotency_key: String,
    created_at: String,
    updated_at: String,
}

fn attempt_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AttemptRow> {
    Ok(AttemptRow {
        id: row.get(0)?,
        item_id: row.get(1)?,
        attempt_no: row.get(2)?,
        product_session_id: row.get(3)?,
        worktree_id: row.get(4)?,
        status: row.get(5)?,
        plan_snapshot_json: row.get(6)?,
        artifact_baseline_json: row.get(7)?,
        job_id: row.get(8)?,
        run_id: row.get(9)?,
        agent_completed_at: row.get(10)?,
        preview_id: row.get(11)?,
        delivered_commit: row.get(12)?,
        error_code: row.get(13)?,
        error_message: row.get(14)?,
        idempotency_key: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
    })
}

const ATTEMPT_SELECT: &str = "SELECT attempt_id, item_id, attempt_no, product_session_id, worktree_id, status, plan_snapshot_json, artifact_baseline_json, job_id, run_id, agent_completed_at, preview_id, delivered_commit, error_code, error_message, idempotency_key, created_at, updated_at FROM product_delivery_attempts";

fn read_attempt(
    conn: &Connection,
    attempt_id: &str,
) -> Result<Option<DeliveryAttempt>, ProductStoreError> {
    let row = conn
        .query_row(
            &format!("{ATTEMPT_SELECT} WHERE attempt_id=?1"),
            [attempt_id],
            attempt_row,
        )
        .optional()
        .map_err(storage_error)?;
    row.map(|row| materialize_attempt(conn, row)).transpose()
}

fn list_attempts_tx(
    conn: &Connection,
    item_id: &str,
) -> Result<Vec<DeliveryAttempt>, ProductStoreError> {
    let mut statement = conn
        .prepare(&format!(
            "{ATTEMPT_SELECT} WHERE item_id=?1 ORDER BY attempt_no ASC"
        ))
        .map_err(storage_error)?;
    let rows = statement
        .query_map([item_id], attempt_row)
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    drop(statement);
    let mut attempts = Vec::with_capacity(rows.len());
    for row in rows {
        attempts.push(materialize_attempt(conn, row)?);
    }
    Ok(attempts)
}

fn materialize_attempt(
    conn: &Connection,
    row: AttemptRow,
) -> Result<DeliveryAttempt, ProductStoreError> {
    let validation = conn
        .query_row(
            "SELECT report_json FROM product_delivery_validations WHERE attempt_id=?1 ORDER BY rowid DESC LIMIT 1",
            [&row.id],
            |report| report.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?
        .map(|json| from_json(&json))
        .transpose()?;
    Ok(DeliveryAttempt {
        id: row.id,
        item_id: row.item_id,
        attempt_no: row.attempt_no,
        product_session_id: row.product_session_id,
        worktree_id: row.worktree_id,
        status: DeliveryItemStatus::parse(&row.status)?,
        plan_snapshot: from_json(&row.plan_snapshot_json)?,
        artifact_baseline: from_json(&row.artifact_baseline_json)?,
        job_id: row.job_id,
        run_id: row.run_id,
        agent_completed_at: row.agent_completed_at,
        validation,
        preview_id: row.preview_id,
        delivered_commit: row.delivered_commit,
        error_code: row.error_code,
        error_message: row.error_message,
        idempotency_key: row.idempotency_key,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

// Job, stop and validation callbacks may arrive in any order. Resolve them
// against the persisted attempt inside the same transaction as the item update.
fn next_attempt_status(
    current: &DeliveryAttempt,
    requested: DeliveryItemStatus,
) -> Result<DeliveryItemStatus, ProductStoreError> {
    use DeliveryItemStatus as Status;

    let active_run = matches!(current.status, Status::Running | Status::WaitingApproval);
    match requested {
        Status::Stopping if !current.status.terminal() && current.job_id.is_none() => {
            Ok(Status::Stopped)
        }
        Status::Stopping if !current.status.terminal() => Ok(Status::Stopping),
        Status::Stopped | Status::Failed | Status::NeedsReview
            if current.status == Status::Stopping =>
        {
            Ok(Status::Stopped)
        }
        Status::Stopped if active_run || current.status == Status::Stopped => Ok(Status::Stopped),
        Status::Failed if active_run || current.status == Status::Dispatched => Ok(Status::Failed),
        Status::Validating
            if current.agent_completed_at.is_some()
                && (active_run || current.status.can_revalidate()) =>
        {
            Ok(Status::Validating)
        }
        Status::NeedsReview
            if matches!(current.status, Status::Validating | Status::Interrupted) =>
        {
            Ok(Status::NeedsReview)
        }
        _ => Err(delivery_conflict("delivery attempt state changed")),
    }
}

/// A batch owns only the message it enqueued. Other messages in the same
/// product session can be ordinary continuations with the same runtime job id.
pub(crate) enum DeliveryDispatch {
    Unrelated,
    Ready(String),
    Closed,
}

impl DeliveryDispatch {
    pub(crate) fn claimable(self) -> Result<Option<String>, ProductStoreError> {
        match self {
            Self::Unrelated => Ok(None),
            Self::Ready(id) => Ok(Some(id)),
            Self::Closed => Err(ProductStoreError::new(
                ProductErrorCode::ProductControlRejected,
                "delivery attempt is no longer dispatchable; retry it from the batch",
            )),
        }
    }
}

pub(crate) fn delivery_dispatch(
    conn: &Connection,
    session_id: &crate::ProductSessionId,
    control_id: &crate::ProductControlId,
) -> Result<DeliveryDispatch, ProductStoreError> {
    let dispatch = conn
        .query_row(
            "SELECT a.attempt_id,
                    a.status='dispatched' AND a.job_id IS NULL AND a.run_id IS NULL AND
                    i.current_attempt_id IS a.attempt_id AND i.status='dispatched'
             FROM product_session_controls c
             JOIN product_delivery_attempts a ON a.product_session_id=c.product_session_id
                 AND a.idempotency_key=c.idempotency_key
             JOIN product_delivery_batch_items i ON i.item_id=a.item_id
             WHERE c.product_session_id=?1 AND c.control_id=?2 AND c.kind='followup'",
            params![session_id.as_str(), control_id.as_str()],
            |row| {
                Ok(if row.get::<_, bool>(1)? {
                    DeliveryDispatch::Ready(row.get(0)?)
                } else {
                    DeliveryDispatch::Closed
                })
            },
        )
        .optional()
        .map_err(storage_error)?;
    Ok(dispatch.unwrap_or(DeliveryDispatch::Unrelated))
}

pub(crate) fn bind_dispatched_attempt(
    conn: &Connection,
    attempt_id: &str,
    job_id: &str,
    run_id: &str,
) -> Result<(), ProductStoreError> {
    let changed = conn
        .execute(
            "UPDATE product_delivery_attempts SET job_id=?2, run_id=?3
             WHERE attempt_id=?1 AND status='dispatched' AND job_id IS NULL AND run_id IS NULL",
            params![attempt_id, job_id, run_id],
        )
        .map_err(storage_error)?;
    if changed != 1 {
        return Err(delivery_conflict(
            "delivery attempt is no longer dispatchable",
        ));
    }
    update_attempt_status(
        conn,
        attempt_id,
        DeliveryItemStatus::Running,
        None,
        None,
        &now(),
    )
}

/// An abandoned or revoked message cannot start a run. Release its batch
/// slot in the transaction that terminates the message, before any redrive.
pub(crate) fn fail_unstarted_dispatches(
    conn: &Connection,
    session_id: &crate::ProductSessionId,
) -> Result<(), ProductStoreError> {
    let mut statement = conn
        .prepare(
            "SELECT a.attempt_id FROM product_delivery_attempts a
             JOIN product_delivery_batch_items i ON i.current_attempt_id=a.attempt_id
             JOIN product_session_controls c ON c.product_session_id=a.product_session_id
                 AND c.idempotency_key=a.idempotency_key
             WHERE a.product_session_id=?1 AND a.status='dispatched' AND i.status='dispatched'
                 AND a.job_id IS NULL AND a.run_id IS NULL AND c.kind='followup'
                 AND c.status IN ('abandoned','revoked','dropped')",
        )
        .map_err(storage_error)?;
    let ids = statement
        .query_map([session_id.as_str()], |row| row.get::<_, String>(0))
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    for id in ids {
        update_attempt_status(
            conn,
            &id,
            DeliveryItemStatus::Failed,
            Some("message_start_failed"),
            Some("The queued delivery message could not start a run."),
            &now(),
        )?;
    }
    Ok(())
}

fn update_attempt_status(
    conn: &Connection,
    attempt_id: &str,
    status: DeliveryItemStatus,
    error_code: Option<&str>,
    error_message: Option<&str>,
    timestamp: &str,
) -> Result<(), ProductStoreError> {
    let item_id: String = conn
        .query_row(
            "SELECT item_id FROM product_delivery_attempts WHERE attempt_id=?1",
            [attempt_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage_error)?
        .ok_or_else(|| delivery_not_found("delivery attempt not found"))?;
    conn.execute(
        "UPDATE product_delivery_attempts SET status=?2, error_code=?3, error_message=?4, updated_at=?5 WHERE attempt_id=?1",
        params![attempt_id, status.as_str(), error_code, error_message, timestamp],
    )
    .map_err(storage_error)?;
    let changed = conn.execute(
        "UPDATE product_delivery_batch_items SET status=?2, revision=revision+1, updated_at=?3 WHERE item_id=?1 AND current_attempt_id=?4",
        params![item_id, status.as_str(), timestamp, attempt_id],
    )
    .map_err(storage_error)?;
    if changed != 1 {
        return Err(delivery_conflict("delivery attempt was superseded"));
    }
    if matches!(
        status,
        DeliveryItemStatus::Stopped | DeliveryItemStatus::Interrupted | DeliveryItemStatus::Failed
    ) {
        conn.execute(
            "UPDATE product_session_controls SET status='abandoned',
                    abandoned_reason='Delivery attempt ended before launch. Retry from the batch.'
             WHERE kind='followup' AND status='pending'
               AND (product_session_id, idempotency_key)=(
                   SELECT product_session_id, idempotency_key FROM product_delivery_attempts
                   WHERE attempt_id=?1 AND run_id IS NULL
               )",
            [attempt_id],
        )
        .map_err(storage_error)?;
    }
    touch_attempt_batch(conn, &item_id, timestamp)
}

struct BatchProgress {
    has_pilot: bool,
    pilots_passed: bool,
    all_terminal: bool,
    awaiting_review: bool,
    occupied: usize,
}

fn batch_progress(conn: &Connection, batch_id: &str) -> Result<BatchProgress, ProductStoreError> {
    let mut statement = conn
        .prepare(
            "SELECT delivery_group, status FROM product_delivery_batch_items WHERE batch_id=?1",
        )
        .map_err(storage_error)?;
    let mut rows = statement.query([batch_id]).map_err(storage_error)?;
    let mut progress = BatchProgress {
        has_pilot: false,
        pilots_passed: true,
        all_terminal: true,
        awaiting_review: false,
        occupied: 0,
    };
    while let Some(row) = rows.next().map_err(storage_error)? {
        let group = DeliveryGroup::parse(&row.get::<_, String>(0).map_err(storage_error)?)?;
        let status = DeliveryItemStatus::parse(&row.get::<_, String>(1).map_err(storage_error)?)?;
        if group == DeliveryGroup::Pilot {
            progress.has_pilot = true;
            progress.pilots_passed &= status.accepted_for_pilot();
        }
        progress.all_terminal &= status.terminal();
        progress.awaiting_review |= status == DeliveryItemStatus::AwaitingReview;
        progress.occupied += usize::from(status.occupies_dispatch_slot());
    }
    progress.pilots_passed &= progress.has_pilot;
    Ok(progress)
}

fn release_rollout_tx(conn: &Connection, batch_id: &str) -> Result<(), ProductStoreError> {
    let timestamp = now();
    conn.execute(
        "UPDATE product_delivery_batches SET rollout_released=1, status=CASE WHEN status='awaiting_rollout' THEN 'running' ELSE status END, updated_at=?2 WHERE batch_id=?1",
        params![batch_id, timestamp],
    )
    .map_err(storage_error)?;
    conn.execute(
        "UPDATE product_delivery_batch_items SET status='pending', revision=revision+1, updated_at=?2 WHERE batch_id=?1 AND delivery_group='rollout' AND status='waiting_pilot'",
        params![batch_id, timestamp],
    )
    .map_err(storage_error)?;
    conn.execute(
        "UPDATE product_delivery_attempts SET status='pending', updated_at=?2 WHERE status='waiting_pilot' AND item_id IN (SELECT item_id FROM product_delivery_batch_items WHERE batch_id=?1 AND delivery_group='rollout')",
        params![batch_id, timestamp],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn touch_attempt_batch(
    conn: &Connection,
    item_id: &str,
    timestamp: &str,
) -> Result<(), ProductStoreError> {
    conn.execute(
        "UPDATE product_delivery_batches SET updated_at=?2,
             status=CASE WHEN status='paused' THEN status ELSE 'running' END
         WHERE batch_id=(SELECT batch_id FROM product_delivery_batch_items WHERE item_id=?1)",
        params![item_id, timestamp],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn validate_merge_intent(intent: &DeliveryMergeIntent) -> Result<(), ProductStoreError> {
    required_text("merge worktree id", &intent.worktree_id, 512)?;
    required_text("merge preview id", &intent.preview_id, 512)?;
    required_text(
        "merge preview fingerprint",
        &intent.preview_fingerprint,
        512,
    )?;
    if intent.id.len() > 512 || intent.id.chars().any(char::is_control) {
        return Err(delivery_invalid("invalid merge intent id"));
    }
    validate_json_document(
        "merge target_json",
        &intent.target_json,
        MAX_MERGE_JSON_BYTES,
    )?;
    validate_json_document(
        "merge source_json",
        &intent.source_json,
        MAX_MERGE_JSON_BYTES,
    )
}

fn insert_merge_intent(
    conn: &Connection,
    intent: &DeliveryMergeIntent,
) -> Result<(), ProductStoreError> {
    conn.execute(
        "INSERT INTO product_delivery_merge_intents(intent_id, worktree_id, preview_id, preview_fingerprint, attempt_id, target_json, source_json, status, delivered_commit, created_at, updated_at, finished_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
        params![intent.id, intent.worktree_id, intent.preview_id, intent.preview_fingerprint, intent.attempt_id, intent.target_json, intent.source_json, intent.status.as_str(), intent.delivered_commit, intent.created_at, intent.updated_at, intent.finished_at],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn write_merge_intent(
    conn: &Connection,
    intent: &DeliveryMergeIntent,
) -> Result<(), ProductStoreError> {
    conn.execute(
        "UPDATE product_delivery_merge_intents SET status=?2, delivered_commit=?3, updated_at=?4, finished_at=?5 WHERE intent_id=?1",
        params![intent.id, intent.status.as_str(), intent.delivered_commit, intent.updated_at, intent.finished_at],
    )
    .map_err(storage_error)?;
    Ok(())
}

#[derive(Debug)]
struct MergeRow {
    id: String,
    worktree_id: String,
    preview_id: String,
    preview_fingerprint: String,
    attempt_id: Option<String>,
    target_json: String,
    source_json: String,
    status: String,
    delivered_commit: Option<String>,
    created_at: String,
    updated_at: String,
    finished_at: Option<String>,
}

fn latest_merge_intent_tx(
    conn: &Connection,
    worktree_id: &str,
) -> Result<Option<DeliveryMergeIntent>, ProductStoreError> {
    conn.query_row(
        "SELECT intent_id, worktree_id, preview_id, preview_fingerprint, attempt_id, target_json, source_json, status, delivered_commit, created_at, updated_at, finished_at FROM product_delivery_merge_intents WHERE worktree_id=?1 ORDER BY rowid DESC LIMIT 1",
        [worktree_id],
        |row| {
            Ok(MergeRow {
                id: row.get(0)?,
                worktree_id: row.get(1)?,
                preview_id: row.get(2)?,
                preview_fingerprint: row.get(3)?,
                attempt_id: row.get(4)?,
                target_json: row.get(5)?,
                source_json: row.get(6)?,
                status: row.get(7)?,
                delivered_commit: row.get(8)?,
                created_at: row.get(9)?,
                updated_at: row.get(10)?,
                finished_at: row.get(11)?,
            })
        },
    )
    .optional()
    .map_err(storage_error)?
    .map(|row| {
        Ok(DeliveryMergeIntent {
            id: row.id,
            worktree_id: row.worktree_id,
            preview_id: row.preview_id,
            preview_fingerprint: row.preview_fingerprint,
            attempt_id: row.attempt_id,
            target_json: row.target_json,
            source_json: row.source_json,
            status: DeliveryMergeIntentStatus::parse(&row.status)?,
            delivered_commit: row.delivered_commit,
            created_at: row.created_at,
            updated_at: row.updated_at,
            finished_at: row.finished_at,
        })
    })
    .transpose()
}

fn same_merge_request(left: &DeliveryMergeIntent, right: &DeliveryMergeIntent) -> bool {
    left.worktree_id == right.worktree_id
        && left.preview_id == right.preview_id
        && left.preview_fingerprint == right.preview_fingerprint
        && left.attempt_id == right.attempt_id
        && left.target_json == right.target_json
        && left.source_json == right.source_json
}

fn validate_operation_fields(
    scope: &str,
    key: &str,
    digest: &str,
    response_json: &str,
) -> Result<(), ProductStoreError> {
    required_text("delivery operation scope", scope, 128)?;
    validate_delivery_idempotency_key(key)?;
    validate_digest(digest)?;
    validate_json_document(
        "delivery operation response_json",
        response_json,
        MAX_OPERATION_RESPONSE_BYTES,
    )
}

fn get_operation_tx(
    conn: &Connection,
    scope: &str,
    key: &str,
) -> Result<Option<DeliveryOperation>, ProductStoreError> {
    conn.query_row(
        "SELECT scope, idempotency_key, request_digest, response_json, created_at FROM product_delivery_operations WHERE scope=?1 AND idempotency_key=?2",
        params![scope, key],
        |row| {
            Ok(DeliveryOperation {
                scope: row.get(0)?,
                idempotency_key: row.get(1)?,
                request_digest: row.get(2)?,
                response_json: row.get(3)?,
                created_at: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(storage_error)
}

fn put_operation_tx(
    conn: &Connection,
    scope: &str,
    key: &str,
    digest: &str,
    response_json: &str,
    timestamp: &str,
) -> Result<DeliveryOperation, ProductStoreError> {
    if let Some(existing) = get_operation_tx(conn, scope, key)? {
        if existing.request_digest != digest {
            return Err(delivery_conflict(
                "delivery operation idempotency key has a different request",
            ));
        }
        return Ok(existing);
    }
    conn.execute(
        "INSERT INTO product_delivery_operations(scope, idempotency_key, request_digest, response_json, created_at) VALUES (?1,?2,?3,?4,?5)",
        params![scope, key, digest, response_json, timestamp],
    )
    .map_err(storage_error)?;
    Ok(DeliveryOperation {
        scope: scope.to_string(),
        idempotency_key: key.to_string(),
        request_digest: digest.to_string(),
        response_json: response_json.to_string(),
        created_at: timestamp.to_string(),
    })
}

fn immediate(conn: &mut Connection) -> Result<rusqlite::Transaction<'_>, ProductStoreError> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)
}

fn ensure_revision(actual: u64, expected: u64, entity: &str) -> Result<(), ProductStoreError> {
    if actual != expected {
        return Err(revision_conflict(format!("{entity} revision changed")));
    }
    Ok(())
}

fn revision_conflict(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductRevisionConflict, message)
}

fn required_text(field: &str, value: &str, max: usize) -> Result<(), ProductStoreError> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(delivery_invalid(format!("{field} is invalid or too large")));
    }
    Ok(())
}

fn validate_digest(value: &str) -> Result<(), ProductStoreError> {
    required_text("delivery request digest", value, 256)
}

fn validate_json_document(field: &str, value: &str, max: usize) -> Result<(), ProductStoreError> {
    if value.len() > max {
        return Err(delivery_invalid(format!("{field} exceeds its byte limit")));
    }
    serde_json::from_str::<serde_json::Value>(value)
        .map(|_| ())
        .map_err(|_| delivery_invalid(format!("{field} must contain valid JSON")))
}

fn bounded_json<T: Serialize>(
    field: &str,
    value: &T,
    max: usize,
) -> Result<String, ProductStoreError> {
    let json = serde_json::to_string(value).map_err(storage_error)?;
    if json.len() > max {
        return Err(delivery_invalid(format!("{field} exceeds its byte limit")));
    }
    Ok(json)
}

fn from_json<T: serde::de::DeserializeOwned>(json: &str) -> Result<T, ProductStoreError> {
    serde_json::from_str(json).map_err(storage_error)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, ProductStoreError> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
        [name],
        |row| row.get(0),
    )
    .map_err(storage_error)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn storage_error(_: impl std::fmt::Display) -> ProductStoreError {
    delivery_storage_error("delivery store operation failed")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use rove_foundation::types::{JobId, RunId, SessionId};

    use super::*;
    use crate::{
        CommitProductRunBinding, CreateProductMessageRequest, CreateProductSessionRequest,
        CreateProductWorkspaceRequest, DeliveryPlanRepositoryInput, DeliveryPlanSnapshot,
        NewIsolatedSession, ProductControlId, ProductControlStatus, ProductSessionId,
        ProductSessionStatus, ProductStore, ProductWorkspaceKind,
    };

    struct Fixture {
        temp: tempfile::TempDir,
        product: Arc<dyn ProductStore>,
        delivery: DeliveryStore,
        plan: DeliveryPlan,
    }

    fn plan_input(expected_revision: Option<u64>) -> DeliveryPlanInput {
        DeliveryPlanInput {
            name: "Local rollout".to_string(),
            task: "Implement and validate the change".to_string(),
            skill_refs: Vec::new(),
            artifacts: Vec::new(),
            checks: Vec::new(),
            repositories: vec![DeliveryPlanRepositoryInput {
                workspace_id: "workspace-0".to_string(),
                target_branch: "main".to_string(),
                parameters: BTreeMap::new(),
                approval_policy: None,
            }],
            expected_revision,
        }
    }

    async fn fixture() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("product.sqlite");
        let product = crate::store::open_product_store(path.clone(), 5_000).unwrap();
        let delivery = DeliveryStore::new(path);
        let plan = delivery.create_plan(plan_input(None)).await.unwrap();
        Fixture {
            temp,
            product,
            delivery,
            plan,
        }
    }

    fn snapshot(plan: &DeliveryPlan) -> DeliveryPlanSnapshot {
        DeliveryPlanSnapshot {
            plan: plan.clone(),
            resolved_skills: Vec::new(),
            snapshot_digest: "sha256:test-snapshot".to_string(),
        }
    }

    fn batch(plan: &DeliveryPlan, id: &str, key: &str, groups: &[DeliveryGroup]) -> DeliveryBatch {
        let timestamp = "2026-12-11T00:00:00.000Z".to_string();
        let snapshot = snapshot(plan);
        let has_pilot = groups.contains(&DeliveryGroup::Pilot);
        let items = groups
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let item_id = format!("{id}-item-{index}");
                let attempt_id = format!("{id}-attempt-{index}-1");
                let status = if *group == DeliveryGroup::Rollout && has_pilot {
                    DeliveryItemStatus::WaitingPilot
                } else {
                    DeliveryItemStatus::Pending
                };
                let attempt = DeliveryAttempt {
                    id: attempt_id.clone(),
                    item_id: item_id.clone(),
                    attempt_no: 1,
                    product_session_id: format!("{id}-session-{index}"),
                    worktree_id: format!("{id}-worktree-{index}"),
                    status,
                    plan_snapshot: snapshot.clone(),
                    artifact_baseline: BTreeMap::new(),
                    job_id: None,
                    run_id: None,
                    agent_completed_at: None,
                    validation: None,
                    preview_id: None,
                    delivered_commit: None,
                    error_code: None,
                    error_message: None,
                    idempotency_key: format!("{key}-attempt-{index}"),
                    created_at: timestamp.clone(),
                    updated_at: timestamp.clone(),
                };
                DeliveryBatchItem {
                    id: item_id,
                    batch_id: id.to_string(),
                    workspace_id: format!("workspace-{index}"),
                    workspace_name: format!("Workspace {index}"),
                    origin_root: format!("/workspace/{index}"),
                    group: *group,
                    target_branch: "main".to_string(),
                    parameters: BTreeMap::new(),
                    approval_policy: None,
                    status,
                    current_attempt_id: Some(attempt_id),
                    attempts: vec![attempt],
                    revision: 1,
                    created_at: timestamp.clone(),
                    updated_at: timestamp.clone(),
                }
            })
            .collect();
        DeliveryBatch {
            id: id.to_string(),
            plan_id: plan.id.clone(),
            plan_revision: plan.revision,
            snapshot,
            concurrency_limit: 2,
            rollout_policy: DeliveryRolloutPolicy::Manual,
            rollout_released: !has_pilot || !groups.contains(&DeliveryGroup::Rollout),
            status: DeliveryBatchStatus::Running,
            items,
            idempotency_key: key.to_string(),
            created_at: timestamp.clone(),
            updated_at: timestamp,
        }
    }

    fn worktree(id: &str) -> DeliveryWorktree {
        DeliveryWorktree {
            id: id.to_string(),
            origin_workspace_id: "workspace-0".to_string(),
            workspace_id: format!("{id}-isolated-workspace"),
            workspace_name: "Workspace 0".to_string(),
            product_session_id: format!("{id}-session"),
            origin_root: "/workspace/origin".to_string(),
            worktree_path: format!("/workspace/{id}"),
            target_branch: "main".to_string(),
            base_commit: "base-commit".to_string(),
            worktree_branch: format!("delivery/{id}"),
            status: DeliveryWorktreeStatus::Active,
            approval_policy: None,
            delivered_commit: None,
            cleanup_status: None,
            recovery_reason: None,
            revision: 1,
            created_at: "2026-12-11T00:00:00.000Z".to_string(),
            updated_at: "2026-12-11T00:00:00.000Z".to_string(),
        }
    }

    fn preview(id: &str, worktree_id: &str, fingerprint: &str) -> DeliveryPreview {
        DeliveryPreview {
            id: id.to_string(),
            worktree_id: worktree_id.to_string(),
            target_commit: "target-commit".to_string(),
            worktree_head: "source-commit".to_string(),
            source_tree: "source-tree".to_string(),
            fingerprint: fingerprint.to_string(),
            files: Vec::new(),
            diff: "diff --git a/file b/file".to_string(),
            diff_truncated: false,
            origin_changes: Vec::new(),
            merge_blockers: Vec::new(),
            conflict_files: Vec::new(),
            checks: Vec::new(),
            created_at: "2026-12-11T00:00:00.000Z".to_string(),
        }
    }

    fn validation(
        attempt_id: &str,
        status: DeliveryValidationStatus,
        no_change: bool,
    ) -> DeliveryValidationReport {
        DeliveryValidationReport {
            id: format!("validation-{attempt_id}"),
            attempt_id: attempt_id.to_string(),
            status,
            artifacts: Vec::new(),
            checks: Vec::new(),
            failure_reasons: if status == DeliveryValidationStatus::Passed {
                Vec::new()
            } else {
                vec!["check failed".to_string()]
            },
            no_change,
            target_commit: "target-commit".to_string(),
            worktree_head: "source-commit".to_string(),
            source_tree: "source-tree".to_string(),
            started_at: "2026-12-11T00:00:00.000Z".to_string(),
            finished_at: "2026-12-11T00:00:01.000Z".to_string(),
        }
    }

    async fn begin_validation(store: &DeliveryStore, attempt: &DeliveryAttempt) {
        let run_id = format!("run-{}", attempt.id);
        assert!(
            store
                .bind_attempt_run(
                    attempt.product_session_id.clone(),
                    format!("job-{}", attempt.id),
                    run_id.clone(),
                )
                .await
                .unwrap()
        );
        assert!(store.complete_attempt_agent(run_id).await.unwrap());
        store
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn plan_cas_allows_one_writer_and_same_content_still_revises() {
        let fixture = fixture().await;
        let original = fixture.plan.clone();
        let (left, right) = tokio::join!(
            fixture
                .delivery
                .update_plan(original.id.clone(), plan_input(Some(original.revision))),
            fixture
                .delivery
                .update_plan(original.id.clone(), plan_input(Some(original.revision))),
        );
        assert_ne!(left.is_ok(), right.is_ok());
        assert_eq!(
            left.err().or_else(|| right.err()).unwrap().code,
            ProductErrorCode::ProductRevisionConflict
        );
        let current = fixture
            .delivery
            .get_plan(original.id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.revision, original.revision + 1);
        let same = fixture
            .delivery
            .update_plan(current.id.clone(), plan_input(Some(current.revision)))
            .await
            .unwrap();
        assert_eq!(same.revision, current.revision + 1);
        assert_eq!(fixture.delivery.list_plans().await.unwrap().len(), 1);
    }

    #[test]
    fn sensitive_artifacts_and_plan_parameters_are_rejected_before_persistence() {
        for path in [
            ".env.local",
            "sub/.npmrc",
            "keys/private.Pem",
            ".git/config",
            "../file",
        ] {
            assert!(crate::validate_relative_path(path).is_err());
        }
        let mut input = plan_input(None);
        input.repositories[0].target_branch = "feature/task-42".into();
        validate_delivery_plan(&input).unwrap();
        input.repositories[0]
            .parameters
            .insert("X-API-Key".into(), "example".into());
        assert!(validate_delivery_plan(&input).is_err());
        input.repositories[0].parameters.clear();
        input.task = format!("Bearer {}", "synthetic-example");
        assert!(validate_delivery_plan(&input).is_err());
    }

    #[tokio::test]
    async fn isolated_registration_and_child_turns_share_the_worktree_fence() {
        let fixture = fixture().await;
        let product = &fixture.product;
        let origin_path = fixture.temp.path().join("origin");
        let checkout = fixture.temp.path().join("checkout");
        std::fs::create_dir_all(origin_path.join(".git")).unwrap();
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        let origin = product
            .create_workspace(CreateProductWorkspaceRequest {
                root: origin_path,
                kind: ProductWorkspaceKind::Repo,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let request = NewIsolatedSession {
            worktree_id: "isolated-registration".into(),
            origin_workspace_id: origin.id.clone(),
            checkout: checkout.canonicalize().unwrap(),
            title: None,
            target_branch: "main".into(),
            base_commit: "base".into(),
            worktree_branch: "rove/isolated".into(),
            approval_policy: None,
        };
        let mut invalid = request.clone();
        invalid.worktree_id = "".into();
        assert!(product.create_isolated_session(invalid).await.is_err());
        assert_eq!(product.list_workspaces().await.unwrap().len(), 1);
        let (left, right) = tokio::join!(
            product.create_isolated_session(request.clone()),
            product.create_isolated_session(request)
        );
        let tree = left.unwrap();
        assert_eq!(tree.product_session_id, right.unwrap().product_session_id);
        let bindings = product.list_delivery_workspace_bindings().await.unwrap();
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].origin_workspace_id, origin.id);
        assert_eq!(bindings[0].status, DeliveryWorktreeStatus::Creating);
        let execution = &bindings[0].workspace_id;
        let sessions = product.list_all_sessions(execution).await.unwrap();
        assert_eq!(sessions.len(), 1);
        let primary = &sessions[0].id;
        assert!(product.claim_session_turn(primary).await.is_err());
        assert!(product.delete_session(primary).await.is_err());
        assert!(product.delete_workspace(&origin.id).await.is_err());
        assert!(product.delete_workspace(execution).await.is_err());
        let tree = fixture
            .delivery
            .update_worktree_status(tree.id, tree.revision, DeliveryWorktreeStatus::Active)
            .await
            .unwrap();
        let child = product
            .create_session(CreateProductSessionRequest {
                workspace_id: execution.clone(),
                title: Some("Second session".into()),
            })
            .await
            .unwrap();
        let managed = fixture
            .delivery
            .get_worktree_by_session(child.id.to_string())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(managed.id, tree.id);
        let claim = product.claim_session_turn(&child.id).await.unwrap();
        for status in [
            DeliveryWorktreeStatus::Cleaning,
            DeliveryWorktreeStatus::Merging,
            DeliveryWorktreeStatus::Synchronizing,
        ] {
            let error = fixture
                .delivery
                .update_worktree_status(&tree.id, tree.revision, status)
                .await
                .unwrap_err();
            assert_eq!(error.code, ProductErrorCode::ProductControlConflict);
        }
        product
            .finish_session_turn(&claim.claim_id, ProductSessionStatus::Idle)
            .await
            .unwrap();
        let cleaning = fixture
            .delivery
            .update_worktree_status(&tree.id, tree.revision, DeliveryWorktreeStatus::Cleaning)
            .await
            .unwrap();
        assert!(product.claim_session_turn(&child.id).await.is_err());
        fixture
            .delivery
            .update_worktree_status(&tree.id, cleaning.revision, DeliveryWorktreeStatus::Cleaned)
            .await
            .unwrap();
        assert!(product.claim_session_turn(primary).await.is_err());
        product.delete_workspace(execution).await.unwrap();
        assert!(
            product
                .list_delivery_workspace_bindings()
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .delivery
                .get_worktree(tree.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryWorktreeStatus::Cleaned
        );
    }

    #[tokio::test]
    async fn worktree_status_and_generic_updates_use_revision_cas() {
        let fixture = fixture().await;
        let record = fixture
            .delivery
            .create_worktree(worktree("worktree-cas"))
            .await
            .unwrap();
        let mut recovery = record.clone();
        recovery.status = DeliveryWorktreeStatus::NeedsReview;
        recovery.base_commit = "untrusted".into();
        recovery.recovery_reason = Some("reconcile git".to_string());
        recovery.cleanup_status = Some("retained".to_string());
        let updated = fixture
            .delivery
            .update_worktree(recovery, record.revision)
            .await
            .unwrap();
        assert_eq!(updated.revision, 2);
        assert_eq!(updated.base_commit, record.base_commit);
        assert_eq!(updated.recovery_reason.as_deref(), Some("reconcile git"));
        let error = fixture
            .delivery
            .update_worktree_status(record.id.clone(), 1, DeliveryWorktreeStatus::Cleaned)
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductRevisionConflict);
        let mut synchronized = fixture
            .delivery
            .update_worktree_status(&record.id, 2, DeliveryWorktreeStatus::Synchronizing)
            .await
            .unwrap();
        synchronized.status = DeliveryWorktreeStatus::Active;
        synchronized.base_commit = "synchronized-base".into();
        let updated = fixture
            .delivery
            .update_worktree(synchronized, 3)
            .await
            .unwrap();
        assert_eq!(updated.base_commit, "synchronized-base");
        let delivered = fixture
            .delivery
            .update_worktree_status(record.id.clone(), 4, DeliveryWorktreeStatus::Delivered)
            .await
            .unwrap();
        assert_eq!(delivered.revision, 5);
        assert_eq!(
            fixture
                .delivery
                .get_worktree_by_session(record.product_session_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryWorktreeStatus::Delivered
        );
    }

    #[tokio::test]
    async fn preview_fingerprint_reuses_content_and_rejects_mismatch() {
        let fixture = fixture().await;
        fixture
            .delivery
            .create_worktree(worktree("preview-worktree"))
            .await
            .unwrap();
        let first = fixture
            .delivery
            .save_preview(preview("preview-1", "preview-worktree", "fingerprint-1"))
            .await
            .unwrap();
        let mut retry = preview("preview-regenerated", "preview-worktree", "fingerprint-1");
        retry.created_at = "2026-12-11T01:00:00.000Z".to_string();
        let replay = fixture.delivery.save_preview(retry).await.unwrap();
        assert_eq!(replay.id, first.id);
        let mut changed = preview("preview-2", "preview-worktree", "fingerprint-1");
        changed.diff.push_str("\n+different");
        assert_eq!(
            fixture
                .delivery
                .save_preview(changed)
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        let mut checked = preview("preview-with-checks", "preview-worktree", "fingerprint-1");
        checked.checks.push(crate::DeliveryCheckResult {
            command: "cargo test".to_string(),
            exit_code: Some(0),
            stdout: "ok".to_string(),
            stderr: String::new(),
            truncated: false,
            duration_ms: 1,
            failure_reason: None,
        });
        let checked = fixture.delivery.save_preview(checked).await.unwrap();
        assert_ne!(checked.id, first.id);
        assert_eq!(
            fixture
                .delivery
                .get_preview(checked.id)
                .await
                .unwrap()
                .unwrap()
                .checks
                .len(),
            1
        );
        let mut unrelated = first.clone();
        unrelated.id = "preview-unrelated".into();
        unrelated.origin_changes.push(crate::DeliveryOriginChange {
            path: "unrelated.txt".into(),
            staged: false,
            unstaged: false,
            untracked: true,
        });
        fixture.delivery.save_preview(unrelated).await.unwrap();
        let mut restored = first.clone();
        restored.id = "preview-after-revert".into();
        let saved = fixture.delivery.save_preview(restored).await.unwrap();
        assert_eq!(saved.id, "preview-after-revert");
        assert_eq!(
            fixture
                .delivery
                .latest_preview("preview-worktree")
                .await
                .unwrap()
                .unwrap()
                .id,
            saved.id
        );
        let mut second_capture = preview("preview-3", "preview-worktree", "fingerprint-2");
        second_capture.created_at = "2026-12-11T02:00:00.000Z".to_string();
        fixture.delivery.save_preview(second_capture).await.unwrap();
        assert_eq!(
            fixture
                .delivery
                .get_worktree_previews("preview-worktree")
                .await
                .unwrap()
                .len(),
            5
        );
        assert_eq!(
            fixture
                .delivery
                .latest_preview("preview-worktree")
                .await
                .unwrap()
                .unwrap()
                .fingerprint,
            "fingerprint-2"
        );
    }

    #[tokio::test]
    async fn batch_creation_is_atomic_and_idempotent_by_request_digest() {
        let fixture = fixture().await;
        let original = batch(
            &fixture.plan,
            "batch-idem",
            "batch-key",
            &[DeliveryGroup::Pilot, DeliveryGroup::Rollout],
        );
        let created = fixture
            .delivery
            .create_batch(original.clone(), "digest-1".to_string())
            .await
            .unwrap();
        assert_eq!(created.items.len(), 2);
        assert!(created.items.iter().all(|item| item.attempts.len() == 1));
        let mut replay_request = original.clone();
        replay_request.id = "caller-regenerated-id".to_string();
        let replay = fixture
            .delivery
            .create_batch(replay_request, "digest-1".to_string())
            .await
            .unwrap();
        assert_eq!(replay.id, created.id);
        assert_eq!(
            fixture
                .delivery
                .create_batch(original, "digest-2".to_string())
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        assert_eq!(
            fixture
                .delivery
                .get_batch_by_idempotency_key("batch-key")
                .await
                .unwrap()
                .unwrap()
                .id,
            created.id
        );
        assert_eq!(fixture.delivery.list_batches().await.unwrap().len(), 1);
        assert_eq!(
            fixture.delivery.list_active_batch_ids().await.unwrap(),
            [created.id.as_str()]
        );
        fixture
            .delivery
            .set_batch_paused(&created.id, true)
            .await
            .unwrap();
        assert!(
            fixture
                .delivery
                .list_active_batch_ids()
                .await
                .unwrap()
                .is_empty()
        );
        fixture
            .delivery
            .set_batch_paused(&created.id, false)
            .await
            .unwrap();
        assert_eq!(
            fixture.delivery.list_active_batch_ids().await.unwrap(),
            [created.id]
        );
    }

    #[tokio::test]
    async fn rollout_waits_for_every_pilot_and_validation_updates_attempt_and_item() {
        let fixture = fixture().await;
        let mut value = batch(
            &fixture.plan,
            "batch-gate",
            "gate-key",
            &[DeliveryGroup::Pilot, DeliveryGroup::Rollout],
        );
        value.concurrency_limit = 1;
        fixture
            .delivery
            .create_batch(value, "gate-digest".to_string())
            .await
            .unwrap();
        assert_eq!(
            fixture
                .delivery
                .release_rollout("batch-gate")
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        let claimed = fixture
            .delivery
            .claim_next_items("batch-gate", 1)
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].group, DeliveryGroup::Pilot);
        let attempt = &claimed[0].attempts[0];
        assert!(
            fixture
                .delivery
                .bind_attempt_run(
                    attempt.product_session_id.clone(),
                    "pilot-job".to_string(),
                    "pilot-run".to_string(),
                )
                .await
                .unwrap()
        );
        assert!(
            fixture
                .delivery
                .complete_attempt_agent("pilot-run".to_string())
                .await
                .unwrap()
        );
        let completed = fixture
            .delivery
            .get_attempt(attempt.id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.status, DeliveryItemStatus::Running);
        assert!(completed.agent_completed_at.is_some());
        fixture
            .delivery
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
        fixture
            .delivery
            .save_validation(validation(
                &attempt.id,
                DeliveryValidationStatus::Passed,
                false,
            ))
            .await
            .unwrap();
        let pilot = fixture
            .delivery
            .get_batch_item(claimed[0].id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pilot.status, DeliveryItemStatus::AwaitingReview);
        assert_eq!(
            pilot.attempts[0].validation.as_ref().unwrap().status,
            DeliveryValidationStatus::Passed
        );
        let released = fixture
            .delivery
            .release_rollout("batch-gate")
            .await
            .unwrap();
        assert!(released.rollout_released);
        assert_eq!(released.items[1].status, DeliveryItemStatus::Pending);
        assert_eq!(
            released.items[1].attempts[0].status,
            DeliveryItemStatus::Pending
        );
        let rollout = fixture
            .delivery
            .claim_next_items("batch-gate", 1)
            .await
            .unwrap();
        assert_eq!(rollout.len(), 1);
        assert_eq!(rollout[0].group, DeliveryGroup::Rollout);
    }

    #[tokio::test]
    async fn rollout_without_pilots_dispatches_immediately() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let value = batch(
            &fixture.plan,
            "direct",
            "direct-key",
            &[DeliveryGroup::Rollout],
        );
        store
            .create_batch(value, "direct-digest".into())
            .await
            .unwrap();
        assert!(store.release_rollout("direct").await.is_err());
        let claimed = store.claim_next_items("direct", 1).await.unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].group, DeliveryGroup::Rollout);
    }

    #[tokio::test]
    async fn released_rollout_waits_for_a_failed_pilot_recheck_to_pass() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let value = batch(
            &fixture.plan,
            "released",
            "released-key",
            &[DeliveryGroup::Pilot, DeliveryGroup::Rollout],
        );
        store
            .create_batch(value, "released-digest".into())
            .await
            .unwrap();
        let pilots = store.claim_next_items("released", 2).await.unwrap();
        let attempt = &pilots[0].attempts[0];
        begin_validation(store, attempt).await;
        store
            .save_validation(validation(
                &attempt.id,
                DeliveryValidationStatus::Passed,
                false,
            ))
            .await
            .unwrap();
        store.set_batch_paused("released", true).await.unwrap();
        let released = store.release_rollout("released").await.unwrap();
        assert_eq!(released.status, DeliveryBatchStatus::Paused);
        assert_eq!(released.items[1].status, DeliveryItemStatus::Pending);

        for status in [
            DeliveryValidationStatus::Failed,
            DeliveryValidationStatus::Passed,
        ] {
            store
                .set_attempt_status(
                    attempt.id.clone(),
                    DeliveryItemStatus::Validating,
                    None,
                    None,
                )
                .await
                .unwrap();
            let mut recheck = validation(&attempt.id, status, false);
            recheck.id = format!("recheck-{status:?}");
            store.save_validation(recheck).await.unwrap();
            if status == DeliveryValidationStatus::Failed {
                store.set_batch_paused("released", false).await.unwrap();
                assert!(
                    store
                        .claim_next_items("released", 2)
                        .await
                        .unwrap()
                        .is_empty()
                );
            }
        }
        let claimed = store.claim_next_items("released", 2).await.unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].group, DeliveryGroup::Rollout);
    }

    #[tokio::test]
    async fn automatic_rollout_claims_once_after_the_last_pilot_passes() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let mut value = batch(
            &fixture.plan,
            "automatic",
            "automatic-key",
            &[
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
                DeliveryGroup::Rollout,
            ],
        );
        value.rollout_policy = DeliveryRolloutPolicy::Automatic;
        store
            .create_batch(value, "automatic-digest".into())
            .await
            .unwrap();
        let pilots = store.claim_next_items("automatic", 3).await.unwrap();
        assert_eq!(pilots.len(), 2);
        for item in pilots {
            assert_eq!(item.group, DeliveryGroup::Pilot);
            let attempt = &item.attempts[0];
            begin_validation(store, attempt).await;
            assert!(
                store
                    .claim_next_items("automatic", 3)
                    .await
                    .unwrap()
                    .is_empty()
            );
            store
                .save_validation(validation(
                    &attempt.id,
                    DeliveryValidationStatus::Passed,
                    true,
                ))
                .await
                .unwrap();
        }
        let (first, second) = tokio::join!(
            store.claim_next_items("automatic", 3),
            store.claim_next_items("automatic", 3),
        );
        let mut claimed = first.unwrap();
        claimed.extend(second.unwrap());
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].group, DeliveryGroup::Rollout);
        let attempt = &claimed[0].attempts[0];
        begin_validation(store, attempt).await;
        store
            .save_validation(validation(
                &attempt.id,
                DeliveryValidationStatus::Passed,
                false,
            ))
            .await
            .unwrap();
        assert!(
            store
                .claim_next_items("automatic", 3)
                .await
                .unwrap()
                .is_empty()
        );
        let waiting = store.get_batch("automatic").await.unwrap().unwrap();
        assert!(waiting.rollout_released);
        assert_eq!(waiting.status, DeliveryBatchStatus::AwaitingReview);
        assert!(store.list_active_batch_ids().await.unwrap().is_empty());
        store
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(store.list_active_batch_ids().await.unwrap(), ["automatic"]);
    }

    #[tokio::test]
    async fn concurrent_claims_do_not_duplicate_and_approval_does_not_occupy_a_slot() {
        let fixture = fixture().await;
        let mut value = batch(
            &fixture.plan,
            "batch-claim",
            "claim-key",
            &[
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
            ],
        );
        value.concurrency_limit = 2;
        fixture
            .delivery
            .create_batch(value, "claim-digest".to_string())
            .await
            .unwrap();
        let (left, right) = tokio::join!(
            fixture.delivery.claim_next_items("batch-claim", 3),
            fixture.delivery.claim_next_items("batch-claim", 3),
        );
        let mut claimed = left.unwrap();
        claimed.extend(right.unwrap());
        assert_eq!(claimed.len(), 2);
        let unique = claimed
            .iter()
            .map(|item| item.id.clone())
            .collect::<BTreeSet<_>>();
        assert_eq!(unique.len(), 2);
        assert!(
            fixture
                .delivery
                .claim_next_items("batch-claim", 3)
                .await
                .unwrap()
                .is_empty()
        );

        let first = claimed[0].attempts[0].clone();
        fixture
            .delivery
            .bind_attempt_run(
                first.product_session_id.clone(),
                "claim-job".to_string(),
                "claim-run".to_string(),
            )
            .await
            .unwrap();
        assert!(
            fixture
                .delivery
                .set_attempt_waiting_approval("claim-run".to_string(), true)
                .await
                .unwrap()
        );
        assert!(!DeliveryItemStatus::WaitingApproval.occupies_dispatch_slot());
        let remaining = fixture
            .delivery
            .claim_next_items("batch-claim", 3)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(!unique.contains(&remaining[0].id));
        let paused = fixture
            .delivery
            .set_batch_paused("batch-claim", true)
            .await
            .unwrap();
        assert_eq!(paused.status, DeliveryBatchStatus::Paused);
        assert!(
            fixture
                .delivery
                .claim_next_items("batch-claim", 1)
                .await
                .unwrap()
                .is_empty()
        );
    }

    async fn prepare_retry_session(
        fixture: &Fixture,
        value: &mut DeliveryBatch,
    ) -> crate::ProductWorkspaceId {
        let checkout = fixture.temp.path().join("retry-checkout");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        let workspace = fixture
            .product
            .create_workspace(CreateProductWorkspaceRequest {
                root: checkout,
                kind: ProductWorkspaceKind::Repo,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let session = fixture
            .product
            .create_session(CreateProductSessionRequest {
                workspace_id: workspace.id.clone(),
                title: None,
            })
            .await
            .unwrap();
        fixture
            .product
            .update_session_model_config(
                &session.id,
                crate::UpdateProductSessionModelConfigRequest {
                    max_model_turns: None,
                    profile_id: None,
                    model: "chosen-model".into(),
                    reasoning: crate::ProductReasoningPreference::High,
                    max_steps: 17,
                    expected_revision: None,
                },
            )
            .await
            .unwrap();
        let mut tree = worktree(&value.items[0].attempts[0].worktree_id);
        tree.product_session_id = session.id.to_string();
        tree.workspace_id = workspace.id.to_string();
        fixture.delivery.create_worktree(tree).await.unwrap();
        value.items[0].attempts[0].product_session_id = session.id.to_string();
        workspace.id
    }

    async fn dispatch_fixture() -> (Fixture, ProductSessionId, DeliveryAttempt) {
        let fixture = fixture().await;
        let mut value = batch(
            &fixture.plan,
            "dispatch",
            "dispatch-key",
            &[DeliveryGroup::Pilot, DeliveryGroup::Pilot],
        );
        value.concurrency_limit = 1;
        prepare_retry_session(&fixture, &mut value).await;
        fixture
            .delivery
            .create_batch(value, "digest".into())
            .await
            .unwrap();
        let claimed = fixture
            .delivery
            .claim_next_items("dispatch", 1)
            .await
            .unwrap();
        let attempt = claimed[0].attempts[0].clone();
        (
            fixture,
            attempt.product_session_id.parse().unwrap(),
            attempt,
        )
    }

    async fn queue_message(
        fixture: &Fixture,
        session_id: &ProductSessionId,
        key: &str,
    ) -> ProductControlId {
        let (message, _) = fixture
            .product
            .create_message(
                session_id,
                CreateProductMessageRequest {
                    content: "queued task".into(),
                    idempotency_key: Some(key.into()),
                    attachments: Vec::new(),
                    workbench: None,
                },
            )
            .await
            .unwrap();
        message.id
    }

    async fn reserve_message(
        fixture: &Fixture,
        session_id: &ProductSessionId,
    ) -> CommitProductRunBinding {
        let claim = fixture
            .product
            .claim_next_followup_turn(session_id)
            .await
            .unwrap()
            .unwrap();
        let run_id = RunId::new();
        fixture
            .product
            .reserve_followup_run(&claim.turn.claim_id, &claim.control.id, run_id)
            .await
            .unwrap();
        CommitProductRunBinding {
            claim_id: claim.turn.claim_id,
            product_session_id: session_id.clone(),
            runtime_session_id: SessionId::new(),
            runtime_job_id: JobId::new(),
            runtime_run_id: run_id,
            resumed_from_run_id: None,
            followup_control_id: Some(claim.control.id),
            model_config: claim.turn.model_config,
            run_model_snapshot: None,
        }
    }

    #[tokio::test]
    async fn delivery_dispatch_blocks_archive_until_the_batch_message_is_revoked() {
        let (fixture, session_id, attempt) = dispatch_fixture().await;
        let message_id = queue_message(&fixture, &session_id, &attempt.idempotency_key).await;
        let archive = crate::UpdateProductSessionRequest {
            title: None,
            archived: Some(true),
        };
        let error = fixture
            .product
            .update_session(&session_id, archive.clone())
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductSessionActive);
        let claim = fixture
            .product
            .claim_next_followup_turn(&session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.control.id, message_id);
        fixture
            .product
            .requeue_followup_turn(&claim.turn.claim_id, &message_id)
            .await
            .unwrap();
        fixture
            .product
            .revoke_message(&session_id, &message_id)
            .await
            .unwrap();
        queue_message(&fixture, &session_id, "ordinary").await;
        let updated = fixture
            .product
            .update_session(&session_id, archive)
            .await
            .unwrap();
        assert_eq!(updated.status, ProductSessionStatus::Archived);
    }

    #[tokio::test]
    async fn delivery_abandonment_or_revocation_releases_slot_and_requires_batch_retry() {
        for revoke in [false, true] {
            let (fixture, session_id, attempt) = dispatch_fixture().await;
            let message_id = queue_message(&fixture, &session_id, &attempt.idempotency_key).await;
            if revoke {
                fixture
                    .product
                    .revoke_message(&session_id, &message_id)
                    .await
                    .unwrap();
            } else {
                let claim = fixture
                    .product
                    .claim_next_followup_turn(&session_id)
                    .await
                    .unwrap()
                    .unwrap();
                fixture
                    .product
                    .requeue_followup_turn(&claim.turn.claim_id, &message_id)
                    .await
                    .unwrap();
                assert!(
                    fixture
                        .delivery
                        .claim_next_items("dispatch", 1)
                        .await
                        .unwrap()
                        .is_empty()
                );
                let claim = fixture
                    .product
                    .claim_next_followup_turn(&session_id)
                    .await
                    .unwrap()
                    .unwrap();
                fixture
                    .product
                    .abandon_followup_turn(&claim.turn.claim_id, &message_id, "start failed")
                    .await
                    .unwrap();
                assert!(
                    fixture
                        .product
                        .confirm_abandoned_followup(&session_id, &message_id)
                        .await
                        .is_err()
                );
            }
            let failed = fixture
                .delivery
                .get_attempt(&attempt.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(failed.status, DeliveryItemStatus::Failed);
            assert_eq!(failed.error_code.as_deref(), Some("message_start_failed"));
            assert_eq!(
                fixture
                    .delivery
                    .claim_next_items("dispatch", 1)
                    .await
                    .unwrap()
                    .len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn delivery_restart_with_unreserved_claim_abandons_only_its_message() {
        let (fixture, session_id, attempt) = dispatch_fixture().await;
        let message_id = queue_message(&fixture, &session_id, &attempt.idempotency_key).await;
        let other = queue_message(&fixture, &session_id, "ordinary").await;
        let claim = fixture
            .product
            .claim_next_followup_turn(&session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.control.id, message_id);
        fixture.product.recover_stale_turn_claims().await.unwrap();
        fixture.delivery.recover_interrupted().await.unwrap();
        assert_eq!(
            fixture
                .product
                .get_control(&session_id, &message_id)
                .await
                .unwrap()
                .status,
            ProductControlStatus::Abandoned
        );
        let binding = reserve_message(&fixture, &session_id).await;
        assert_eq!(binding.followup_control_id, Some(other));
        fixture.product.commit_run_binding(binding).await.unwrap();
        let interrupted = fixture
            .delivery
            .get_attempt(attempt.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.status, DeliveryItemStatus::Interrupted);
        assert!(interrupted.run_id.is_none());
    }

    #[tokio::test]
    async fn delivery_binding_owns_only_the_dispatched_message_and_observes_stop() {
        for ordinary in [true, false] {
            let (fixture, session_id, attempt) = dispatch_fixture().await;
            let key = if ordinary {
                "ordinary"
            } else {
                &attempt.idempotency_key
            };
            queue_message(&fixture, &session_id, key).await;
            let binding = reserve_message(&fixture, &session_id).await;
            let run_id = binding.runtime_run_id.to_string();
            fixture
                .product
                .commit_run_binding(binding.clone())
                .await
                .unwrap();
            fixture
                .product
                .commit_run_binding(binding.clone())
                .await
                .unwrap();
            let current = fixture
                .delivery
                .get_attempt(&attempt.id)
                .await
                .unwrap()
                .unwrap();
            if ordinary {
                assert_eq!(current.status, DeliveryItemStatus::Dispatched);
                assert!(current.run_id.is_none());
                assert_eq!(
                    fixture.delivery.attempt_run_active(run_id).await.unwrap(),
                    None
                );
            } else {
                assert_eq!(current.status, DeliveryItemStatus::Running);
                assert_eq!(current.run_id.as_ref(), Some(&run_id));
                assert_eq!(current.job_id, Some(binding.runtime_job_id.to_string()));
                assert_eq!(
                    fixture
                        .delivery
                        .attempt_run_active(run_id.clone())
                        .await
                        .unwrap(),
                    Some(true)
                );
                fixture
                    .delivery
                    .set_attempt_status(attempt.id, DeliveryItemStatus::Stopping, None, None)
                    .await
                    .unwrap();
                assert_eq!(
                    fixture.delivery.attempt_run_active(run_id).await.unwrap(),
                    Some(false)
                );
            }
        }
    }

    #[tokio::test]
    async fn delivery_stop_prevents_launch_before_and_after_reservation() {
        for reserved in [false, true] {
            let (fixture, session_id, attempt) = dispatch_fixture().await;
            let message_id = queue_message(&fixture, &session_id, &attempt.idempotency_key).await;
            let claim_id = if reserved {
                let binding = reserve_message(&fixture, &session_id).await;
                fixture
                    .delivery
                    .set_attempt_status(
                        attempt.id.clone(),
                        DeliveryItemStatus::Stopping,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                assert!(
                    fixture
                        .product
                        .commit_run_binding(binding.clone())
                        .await
                        .is_err()
                );
                assert!(
                    fixture
                        .product
                        .list_run_bindings(&session_id)
                        .await
                        .unwrap()
                        .is_empty()
                );
                binding.claim_id
            } else {
                let claim = fixture
                    .product
                    .claim_next_followup_turn(&session_id)
                    .await
                    .unwrap()
                    .unwrap();
                fixture
                    .delivery
                    .set_attempt_status(
                        attempt.id.clone(),
                        DeliveryItemStatus::Stopping,
                        None,
                        None,
                    )
                    .await
                    .unwrap();
                assert!(
                    fixture
                        .product
                        .reserve_followup_run(&claim.turn.claim_id, &message_id, RunId::new())
                        .await
                        .is_err()
                );
                claim.turn.claim_id
            };
            fixture
                .product
                .abandon_followup_turn(&claim_id, &message_id, "stopped")
                .await
                .unwrap();
            assert_eq!(
                fixture
                    .delivery
                    .get_attempt(attempt.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                DeliveryItemStatus::Stopped
            );
        }
    }

    #[tokio::test]
    async fn retry_is_atomic_idempotent_and_preserves_snapshot_and_history() {
        let fixture = fixture().await;
        let mut value = batch(
            &fixture.plan,
            "batch-retry",
            "retry-batch",
            &[DeliveryGroup::Pilot],
        );
        let workspace_id = prepare_retry_session(&fixture, &mut value).await;
        value.items[0].attempts[0].artifact_baseline.insert(
            "result.txt".to_string(),
            crate::DeliveryArtifactBaseline {
                exists: true,
                sha256: Some("baseline-hash".to_string()),
            },
        );
        fixture
            .delivery
            .create_batch(value, "retry-batch-digest".to_string())
            .await
            .unwrap();
        let claimed = fixture
            .delivery
            .claim_next_items("batch-retry", 1)
            .await
            .unwrap();
        let original = claimed[0].attempts[0].clone();
        assert_eq!(
            original
                .artifact_baseline
                .get("result.txt")
                .and_then(|baseline| baseline.sha256.as_deref()),
            Some("baseline-hash")
        );
        fixture
            .delivery
            .set_attempt_status(
                original.id.clone(),
                DeliveryItemStatus::Failed,
                Some("agent_failed".to_string()),
                Some("failed".to_string()),
            )
            .await
            .unwrap();
        assert!(
            fixture
                .delivery
                .claim_next_items("batch-retry", 1)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .delivery
                .get_batch("batch-retry")
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryBatchStatus::Completed
        );
        assert!(
            fixture
                .delivery
                .list_active_batch_ids()
                .await
                .unwrap()
                .is_empty()
        );
        let (left, right) = tokio::join!(
            fixture
                .delivery
                .create_retry_attempts(vec![claimed[0].id.clone()], "retry-operation".to_string()),
            fixture
                .delivery
                .create_retry_attempts(vec![claimed[0].id.clone()], "retry-operation".to_string()),
        );
        let created = left.unwrap();
        let concurrent_replay = right.unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(concurrent_replay[0].id, created[0].id);
        assert_eq!(created[0].attempt_no, 2);
        assert_ne!(created[0].product_session_id, original.product_session_id);
        let retry_id = created[0].product_session_id.parse().unwrap();
        let retry_config = fixture
            .product
            .get_session_model_config(&retry_id)
            .await
            .unwrap();
        assert_eq!(retry_config.model, "chosen-model");
        assert_eq!(
            retry_config.reasoning,
            crate::ProductReasoningPreference::High
        );
        assert_eq!(retry_config.max_steps, 17);
        assert_eq!(
            fixture
                .product
                .list_all_sessions(&workspace_id)
                .await
                .unwrap()
                .len(),
            2
        );
        assert!(fixture.product.delete_session(&retry_id).await.is_err());
        assert_eq!(
            fixture
                .delivery
                .get_batch("batch-retry")
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryBatchStatus::Running
        );
        assert_eq!(created[0].status, DeliveryItemStatus::Pending);
        assert_eq!(
            serde_json::to_value(&created[0].plan_snapshot).unwrap(),
            serde_json::to_value(&original.plan_snapshot).unwrap()
        );
        assert_eq!(
            serde_json::to_value(&created[0].artifact_baseline).unwrap(),
            serde_json::to_value(&original.artifact_baseline).unwrap()
        );
        let replay = fixture
            .delivery
            .create_retry_attempts(vec![claimed[0].id.clone()], "retry-operation".to_string())
            .await
            .unwrap();
        assert_eq!(replay[0].id, created[0].id);
        assert_eq!(
            fixture
                .delivery
                .create_retry_attempts(
                    vec!["different-item".to_string()],
                    "retry-operation".to_string()
                )
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        assert_eq!(
            fixture
                .delivery
                .create_retry_attempts(vec![claimed[0].id.clone()], "another-retry".to_string())
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        let retry = &created[0];
        assert!(
            fixture
                .delivery
                .set_attempt_artifact_baseline(&retry.id, BTreeMap::new())
                .await
                .is_err()
        );
        fixture
            .delivery
            .claim_next_items("batch-retry", 1)
            .await
            .unwrap();
        let baseline = BTreeMap::from([(
            "result.txt".into(),
            DeliveryArtifactBaseline {
                exists: true,
                sha256: Some("retry-baseline".into()),
            },
        )]);
        fixture
            .delivery
            .set_attempt_artifact_baseline(&retry.id, baseline)
            .await
            .unwrap();
        assert!(
            fixture
                .delivery
                .bind_attempt_run(
                    retry.product_session_id.clone(),
                    "retry-job".into(),
                    "retry-run".into()
                )
                .await
                .unwrap()
        );
        assert!(
            fixture
                .delivery
                .set_attempt_artifact_baseline(&retry.id, BTreeMap::new())
                .await
                .is_err()
        );
        let history = fixture
            .delivery
            .list_item_attempts(claimed[0].id.clone())
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].status, DeliveryItemStatus::Failed);
        assert_eq!(history[0].id, original.id);
        assert_eq!(
            history[0].artifact_baseline["result.txt"].sha256.as_deref(),
            Some("baseline-hash")
        );
        assert_eq!(
            history[1].artifact_baseline["result.txt"].sha256.as_deref(),
            Some("retry-baseline")
        );
    }

    #[tokio::test]
    async fn stopping_a_validation_blocks_late_results_and_survives_restart() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let batch = batch(
            &fixture.plan,
            "batch-stop",
            "stop-batch",
            &[
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
                DeliveryGroup::Rollout,
            ],
        );
        store
            .create_batch(batch, "stop-digest".into())
            .await
            .unwrap();
        let claimed = store.claim_next_items("batch-stop", 2).await.unwrap();
        assert_eq!(claimed.len(), 2);
        for item in &claimed {
            let attempt = &item.attempts[0];
            begin_validation(store, attempt).await;
            store
                .set_attempt_status(attempt.id.clone(), DeliveryItemStatus::Stopping, None, None)
                .await
                .unwrap();
            let report = validation(&attempt.id, DeliveryValidationStatus::Passed, false);
            assert_eq!(
                store.save_validation(report).await.unwrap_err().code,
                ProductErrorCode::ProductControlConflict
            );
            assert!(
                !store
                    .complete_attempt_agent(format!("run-{}", attempt.id))
                    .await
                    .unwrap()
            );
        }
        // One checker returns an error, while the other is lost at shutdown.
        let stopped = store
            .set_attempt_status(
                claimed[0].attempts[0].id.clone(),
                DeliveryItemStatus::NeedsReview,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(stopped.status, DeliveryItemStatus::Stopped);
        assert_eq!(store.recover_interrupted().await.unwrap(), 1);
        for item in claimed {
            let current = store.get_batch_item(item.id).await.unwrap().unwrap();
            let attempt = &current.attempts[0];
            assert_eq!(current.status, DeliveryItemStatus::Stopped);
            assert_eq!(attempt.status, DeliveryItemStatus::Stopped);
            assert!(attempt.validation.is_none());
            assert!(
                store
                    .set_attempt_status(
                        attempt.id.clone(),
                        DeliveryItemStatus::Validating,
                        None,
                        None
                    )
                    .await
                    .is_err()
            );
        }
        assert!(store.release_rollout("batch-stop").await.is_err());
    }

    #[tokio::test]
    async fn retry_after_a_failed_pilot_recheck_reopens_dispatch_and_respects_pause() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let mut batch = batch(
            &fixture.plan,
            "batch-recheck",
            "recheck-batch",
            &[DeliveryGroup::Pilot, DeliveryGroup::Rollout],
        );
        prepare_retry_session(&fixture, &mut batch).await;
        store
            .create_batch(batch, "recheck-digest".into())
            .await
            .unwrap();
        let claimed = store.claim_next_items("batch-recheck", 2).await.unwrap();
        let pilot = &claimed[0];
        let attempt = &pilot.attempts[0];
        begin_validation(store, attempt).await;
        let passed = validation(&attempt.id, DeliveryValidationStatus::Passed, false);
        store.save_validation(passed.clone()).await.unwrap();
        assert!(
            store
                .claim_next_items("batch-recheck", 2)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .get_batch("batch-recheck")
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryBatchStatus::AwaitingRollout
        );
        assert!(store.list_active_batch_ids().await.unwrap().is_empty());
        store
            .set_attempt_status(
                attempt.id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
        let mut failed = validation(&attempt.id, DeliveryValidationStatus::Failed, false);
        failed.id.push_str("-recheck");
        store.save_validation(failed).await.unwrap();
        assert_eq!(
            store.save_validation(passed).await.unwrap().status,
            DeliveryItemStatus::ValidationFailed
        );
        assert!(store.release_rollout("batch-recheck").await.is_err());
        let retry = store
            .create_retry_attempts(vec![pilot.id.clone()], "retry-pilot".into())
            .await
            .unwrap();
        assert!(
            store
                .set_attempt_status(
                    attempt.id.clone(),
                    DeliveryItemStatus::Validating,
                    None,
                    None
                )
                .await
                .is_err()
        );
        let claimed = store.claim_next_items("batch-recheck", 2).await.unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].current_attempt_id.as_ref(), Some(&retry[0].id));
        assert_eq!(claimed[0].group, DeliveryGroup::Pilot);
        store.set_batch_paused("batch-recheck", true).await.unwrap();
        store
            .set_attempt_status(retry[0].id.clone(), DeliveryItemStatus::Failed, None, None)
            .await
            .unwrap();
        store
            .create_retry_attempts(vec![pilot.id.clone()], "retry-paused".into())
            .await
            .unwrap();
        assert!(
            store
                .claim_next_items("batch-recheck", 2)
                .await
                .unwrap()
                .is_empty()
        );
        let paused = store.get_batch("batch-recheck").await.unwrap().unwrap();
        assert_eq!(paused.status, DeliveryBatchStatus::Paused);
        assert!(!paused.rollout_released);
        assert_eq!(paused.items[1].status, DeliveryItemStatus::WaitingPilot);
    }

    #[tokio::test]
    async fn failed_and_no_change_validation_have_distinct_terminal_states() {
        let fixture = fixture().await;
        let value = batch(
            &fixture.plan,
            "batch-validation",
            "validation-batch",
            &[DeliveryGroup::Pilot, DeliveryGroup::Pilot],
        );
        fixture
            .delivery
            .create_batch(value, "validation-digest".to_string())
            .await
            .unwrap();
        let claimed = fixture
            .delivery
            .claim_next_items("batch-validation", 2)
            .await
            .unwrap();
        for item in &claimed {
            begin_validation(&fixture.delivery, &item.attempts[0]).await;
        }
        fixture
            .delivery
            .save_validation(validation(
                &claimed[0].attempts[0].id,
                DeliveryValidationStatus::Failed,
                false,
            ))
            .await
            .unwrap();
        fixture
            .delivery
            .save_validation(validation(
                &claimed[1].attempts[0].id,
                DeliveryValidationStatus::Passed,
                true,
            ))
            .await
            .unwrap();
        assert_eq!(
            fixture
                .delivery
                .get_batch_item(claimed[0].id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryItemStatus::ValidationFailed
        );
        assert_eq!(
            fixture
                .delivery
                .get_batch_item(claimed[1].id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryItemStatus::NoChange
        );
        let mut resolved = validation(
            &claimed[0].attempts[0].id,
            DeliveryValidationStatus::Passed,
            false,
        );
        resolved.id.push_str("-resolved");
        resolved.finished_at = "2026-12-11T00:00:02.000Z".into();
        fixture
            .delivery
            .set_attempt_status(
                claimed[0].attempts[0].id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
        fixture.delivery.save_validation(resolved).await.unwrap();
        let history = fixture
            .delivery
            .list_attempt_validations(&claimed[0].attempts[0].id)
            .await
            .unwrap();
        assert_eq!(history.len(), 2);
        let current = fixture
            .delivery
            .get_attempt(&claimed[0].attempts[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            current.validation.unwrap().status,
            DeliveryValidationStatus::Passed
        );
        assert_eq!(current.status, DeliveryItemStatus::AwaitingReview);
    }

    #[tokio::test]
    async fn cancelled_merge_can_be_reviewed_again_until_commit_is_recorded() {
        let fixture = fixture().await;
        let store = &fixture.delivery;
        let tree = store
            .create_worktree(worktree("cancelled-merge"))
            .await
            .unwrap();
        let preview = store
            .save_preview(preview("p", &tree.id, "capture"))
            .await
            .unwrap();
        let make_intent = || {
            DeliveryMergeIntent::new(
                tree.id.clone(),
                preview.id.clone(),
                preview.fingerprint.clone(),
                None,
                "null".into(),
                "null".into(),
            )
        };
        let first = store.start_merge_intent(make_intent()).await.unwrap();
        store.mark_merge_needs_review(&tree.id).await.unwrap();
        assert!(
            store
                .record_merge_commit(&tree.id, "cancelled".into())
                .await
                .is_err()
        );
        assert_eq!(store.recover_interrupted().await.unwrap(), 1);
        assert_eq!(
            store.get_worktree(&tree.id).await.unwrap().unwrap().status,
            DeliveryWorktreeStatus::NeedsReview
        );
        let second = store.start_merge_intent(make_intent()).await.unwrap();
        assert_ne!(first.id, second.id);
        store
            .record_merge_commit(&tree.id, "approved".into())
            .await
            .unwrap();
        assert!(store.mark_merge_needs_review(&tree.id).await.is_err());
        assert!(
            store
                .retire_diverged_merge(&tree.id, first.id)
                .await
                .is_err()
        );
        assert_eq!(
            store
                .get_merge_intent(&tree.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryMergeIntentStatus::CommitRecorded
        );
        store
            .retire_diverged_merge(&tree.id, second.id)
            .await
            .unwrap();
        let prior = store.get_merge_intent(&tree.id).await.unwrap().unwrap();
        assert_eq!(prior.delivered_commit.as_deref(), Some("approved"));
        assert_eq!(prior.status, DeliveryMergeIntentStatus::NeedsReview);
        assert_eq!(
            store.get_worktree(&tree.id).await.unwrap().unwrap().status,
            DeliveryWorktreeStatus::NeedsReview
        );
        let fresh = store.start_merge_intent(make_intent()).await.unwrap();
        assert_ne!(prior.id, fresh.id);
    }

    #[tokio::test]
    async fn merge_intent_records_commit_and_finishes_delivery_only_once() {
        let fixture = fixture().await;
        let value = batch(
            &fixture.plan,
            "batch-merge",
            "merge-batch",
            &[DeliveryGroup::Pilot],
        );
        fixture
            .delivery
            .create_batch(value.clone(), "merge-batch-digest".to_string())
            .await
            .unwrap();
        let attempt = value.items[0].attempts[0].clone();
        let mut tree = worktree(&attempt.worktree_id);
        tree.product_session_id = attempt.product_session_id.clone();
        fixture.delivery.create_worktree(tree).await.unwrap();
        fixture
            .delivery
            .save_preview(preview(
                "merge-preview",
                &attempt.worktree_id,
                "merge-fingerprint",
            ))
            .await
            .unwrap();
        fixture
            .delivery
            .set_attempt_preview(attempt.id.clone(), "merge-preview".to_string())
            .await
            .unwrap();
        fixture
            .delivery
            .save_preview(preview(
                "merge-preview-new-target",
                &attempt.worktree_id,
                "merge-fingerprint-new-target",
            ))
            .await
            .unwrap();
        let rebound = fixture
            .delivery
            .set_attempt_preview(attempt.id.clone(), "merge-preview-new-target".to_string())
            .await
            .unwrap();
        assert_eq!(
            rebound.preview_id.as_deref(),
            Some("merge-preview-new-target")
        );
        assert_eq!(
            fixture
                .delivery
                .get_worktree_previews(attempt.worktree_id.clone())
                .await
                .unwrap()
                .len(),
            2,
            "replacing an attempt preview must retain the old evidence row"
        );
        fixture
            .delivery
            .set_attempt_preview(attempt.id.clone(), "merge-preview".to_string())
            .await
            .unwrap();
        let intent = DeliveryMergeIntent::new(
            attempt.worktree_id.clone(),
            "merge-preview".to_string(),
            "merge-fingerprint".to_string(),
            Some(attempt.id.clone()),
            serde_json::json!({"branch":"main","commit":"target-commit"}).to_string(),
            serde_json::json!({"commit":"source-commit","tree":"source-tree"}).to_string(),
        );
        let started = fixture
            .delivery
            .start_merge_intent(intent.clone())
            .await
            .unwrap();
        assert_eq!(started.status, DeliveryMergeIntentStatus::Merging);
        assert_eq!(
            fixture
                .delivery
                .get_worktree(attempt.worktree_id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryWorktreeStatus::Merging
        );
        fixture
            .delivery
            .record_merge_commit(attempt.worktree_id.clone(), "merge-commit".to_string())
            .await
            .unwrap();
        let finished = fixture
            .delivery
            .finish_merge_intent_idempotent(attempt.worktree_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.status, DeliveryMergeIntentStatus::Finished);
        let delivered = fixture
            .delivery
            .get_worktree(attempt.worktree_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivered.status, DeliveryWorktreeStatus::Delivered);
        assert_eq!(delivered.delivered_commit.as_deref(), Some("merge-commit"));
        assert_eq!(
            fixture
                .delivery
                .get_batch_item(value.items[0].id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryItemStatus::Delivered
        );
        assert_eq!(
            fixture
                .delivery
                .set_attempt_preview(attempt.id.clone(), "merge-preview-new-target".to_string())
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        let revision = delivered.revision;
        let replay = fixture
            .delivery
            .finish_merge_intent_idempotent(attempt.worktree_id.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(replay.finished_at, finished.finished_at);
        assert_eq!(
            fixture
                .delivery
                .get_worktree(attempt.worktree_id.clone())
                .await
                .unwrap()
                .unwrap()
                .revision,
            revision
        );
        let delivered_replay = fixture.delivery.start_merge_intent(intent).await.unwrap();
        assert_eq!(delivered_replay.status, DeliveryMergeIntentStatus::Finished);
    }

    #[tokio::test]
    async fn generic_operations_replay_response_and_reject_key_reuse() {
        let fixture = fixture().await;
        let first = fixture
            .delivery
            .put_operation("merge", "operation-key", "request-1", "{\"accepted\":true}")
            .await
            .unwrap();
        let replay = fixture
            .delivery
            .put_operation("merge", "operation-key", "request-1", "{\"ignored\":true}")
            .await
            .unwrap();
        assert_eq!(replay.response_json, first.response_json);
        assert_eq!(
            fixture
                .delivery
                .get_operation("merge", "operation-key")
                .await
                .unwrap()
                .unwrap()
                .created_at,
            first.created_at
        );
        assert_eq!(
            fixture
                .delivery
                .put_operation("merge", "operation-key", "request-2", "null")
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductControlConflict
        );
        assert!(
            fixture
                .delivery
                .put_operation(
                    "bounded",
                    "large-response",
                    "request",
                    "x".repeat(MAX_OPERATION_RESPONSE_BYTES + 1)
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn recovery_interrupts_validation_and_preserves_merge_reconciliation_state() {
        let fixture = fixture().await;
        let mut value = batch(
            &fixture.plan,
            "batch-recovery",
            "recovery-batch",
            &[
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
                DeliveryGroup::Pilot,
            ],
        );
        value.concurrency_limit = 3;
        fixture
            .delivery
            .create_batch(value, "recovery-digest".to_string())
            .await
            .unwrap();
        let claimed = fixture
            .delivery
            .claim_next_items("batch-recovery", 3)
            .await
            .unwrap();
        for (index, item) in claimed.iter().enumerate() {
            fixture
                .delivery
                .bind_attempt_run(
                    item.attempts[0].product_session_id.clone(),
                    format!("recovery-job-{index}"),
                    format!("recovery-run-{index}"),
                )
                .await
                .unwrap();
        }
        assert!(
            fixture
                .delivery
                .complete_attempt_agent("recovery-run-1".into())
                .await
                .unwrap()
        );
        let mut synchronizing = worktree("sync-recovery");
        synchronizing.status = DeliveryWorktreeStatus::Synchronizing;
        fixture
            .delivery
            .create_worktree(synchronizing)
            .await
            .unwrap();
        fixture
            .delivery
            .set_attempt_status(
                claimed[1].attempts[0].id.clone(),
                DeliveryItemStatus::Validating,
                None,
                None,
            )
            .await
            .unwrap();
        fixture
            .delivery
            .create_worktree(worktree("recovery-merge-tree"))
            .await
            .unwrap();
        fixture
            .delivery
            .save_preview(preview(
                "recovery-preview",
                "recovery-merge-tree",
                "recovery-fingerprint",
            ))
            .await
            .unwrap();
        fixture
            .delivery
            .start_merge_intent(DeliveryMergeIntent::new(
                "recovery-merge-tree".to_string(),
                "recovery-preview".to_string(),
                "recovery-fingerprint".to_string(),
                None,
                "null".to_string(),
                "null".to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(fixture.delivery.recover_interrupted().await.unwrap(), 4);
        assert_eq!(fixture.delivery.recover_interrupted().await.unwrap(), 0);
        let interrupted = fixture.delivery.interrupted_runs().await.unwrap();
        assert_eq!(interrupted.len(), 2);
        assert!(interrupted.iter().all(|run| run.run_id != "recovery-run-1"));
        assert_eq!(
            fixture
                .delivery
                .get_attempt(claimed[0].attempts[0].id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryItemStatus::Interrupted
        );
        let recovered = fixture
            .delivery
            .get_attempt(&claimed[1].attempts[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered.status, DeliveryItemStatus::NeedsReview);
        assert!(recovered.agent_completed_at.is_some());
        let item = fixture
            .delivery
            .get_batch_item(&claimed[1].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(item.status, DeliveryItemStatus::NeedsReview);
        let tree = fixture
            .delivery
            .get_worktree("sync-recovery")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tree.status, DeliveryWorktreeStatus::NeedsReview);
        assert_eq!(tree.revision, 2);
        assert!(tree.recovery_reason.is_some());
        assert_eq!(
            fixture
                .delivery
                .get_attempt(claimed[2].attempts[0].id.clone())
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryItemStatus::Interrupted
        );
        assert_eq!(
            fixture
                .delivery
                .get_merge_intent("recovery-merge-tree")
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryMergeIntentStatus::Merging
        );
        assert_eq!(
            fixture
                .delivery
                .get_worktree("recovery-merge-tree")
                .await
                .unwrap()
                .unwrap()
                .status,
            DeliveryWorktreeStatus::Merging
        );
    }

    #[tokio::test]
    async fn schema_30_database_upgrades_without_losing_delivery_or_catalog() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("product.sqlite");
        let product = crate::store::open_product_store(path.clone(), 5_000).unwrap();
        drop(product);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "DROP TABLE product_delivery_operations;
                 DROP TABLE product_delivery_merge_intents;
                 DROP TABLE product_delivery_validations;
                 DROP TABLE product_delivery_attempts;
                 DROP TABLE product_delivery_batch_items;
                 DROP TABLE product_delivery_batches;
                 DROP TABLE product_delivery_previews;
                 DROP TABLE product_delivery_worktrees;
                 DROP TABLE product_delivery_plans;
                 ALTER TABLE product_session_model_configs DROP COLUMN max_model_turns;
                 ALTER TABLE product_session_run_models DROP COLUMN max_model_turns;
                 DELETE FROM product_schema_migrations WHERE version IN (31, 32);",
            )
            .unwrap();
        // Use the ordinary catalog as preservation evidence across the upgrade.
        connection
            .execute(
                "UPDATE product_preferences SET theme='dark' WHERE singleton=1",
                [],
            )
            .unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT MAX(version) FROM product_schema_migrations",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            30
        );
        drop(connection);
        let _reopened = crate::store::open_product_store(path.clone(), 5_000).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT MAX(version) FROM product_schema_migrations",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            32
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT theme FROM product_preferences WHERE singleton=1",
                    [],
                    |row| row.get::<_, String>(0)
                )
                .unwrap(),
            "dark"
        );
        drop(connection);
        let delivery = DeliveryStore::new(path);
        let plan = delivery.create_plan(plan_input(None)).await.unwrap();
        assert_eq!(
            delivery
                .get_plan(plan.id.clone())
                .await
                .unwrap()
                .unwrap()
                .id,
            plan.id
        );
    }
}
