//! Direct SQLite persistence for product workbench control state.
//!
//! The path is always the API-pinned `product.sqlite`; callers cannot select a
//! database per request. The optional host guard remains alive until blocking
//! workers finish, including when their async caller has been cancelled.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::workbench::{
    ProductTurnWorkbenchRecord, ProductTurnWorkbenchRequest, SkillDraftInput, SkillDraftPage,
    SkillDraftRecord, SkillDraftStatus, SkillRunSnapshot, SkillRunSnapshotInput,
    SkillRunSnapshotPage, SkillRunSnapshotSummary, WorkspaceKnowledgeSettings, WorkspaceSkillState,
    invalid, normalize_skill_refs, normalize_timestamp,
};
use crate::{
    ProductControlId, ProductErrorCode, ProductSessionId, ProductStoreError, ProductWorkspaceId,
};

const MAX_SKILL_NAME_BYTES: usize = 160;
const MAX_SKILL_DESCRIPTION_BYTES: usize = 4_000;
const MAX_SKILL_BODY_BYTES: usize = 1024 * 1024;
const MAX_SKILL_RESOURCES_BYTES: usize = 1024 * 1024;
const MAX_SNAPSHOT_IDENTITY_BYTES: usize = 512;

#[derive(Clone)]
pub struct WorkbenchControlStore {
    path: PathBuf,
    lifetime_guard: Option<Arc<dyn std::fmt::Debug + Send + Sync>>,
}

impl WorkbenchControlStore {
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
            let mut connection = Connection::open(path).map_err(storage_error)?;
            connection
                .busy_timeout(Duration::from_millis(30_000))
                .map_err(storage_error)?;
            connection
                .pragma_update(None, "foreign_keys", "ON")
                .map_err(storage_error)?;
            connection
                .pragma_update(None, "journal_mode", "WAL")
                .map_err(storage_error)?;
            operation(&mut connection)
        })
        .await
        .map_err(|_| {
            ProductStoreError::new(
                ProductErrorCode::ProductStorageFailure,
                "workbench database task failed",
            )
        })?
    }

    /// Delete snapshots whose run binding never committed. Startup calls this
    /// before any new launch; load rows cascade with their parent snapshot.
    pub fn recover_orphan_snapshots_blocking(&self) -> Result<usize, ProductStoreError> {
        let _guard = self.lifetime_guard.clone();
        let mut connection = Connection::open(&self.path).map_err(storage_error)?;
        connection
            .busy_timeout(Duration::from_millis(30_000))
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(storage_error)?;
        let transaction = immediate_transaction(&mut connection)?;
        let removed = transaction
            .execute(
                "DELETE FROM product_skill_run_snapshots AS snapshots
                 WHERE NOT EXISTS (
                    SELECT 1 FROM product_session_runs AS bindings
                    WHERE bindings.runtime_run_id=snapshots.run_id
                      AND bindings.product_session_id=snapshots.session_id
                 )",
                [],
            )
            .map_err(storage_error)?;
        transaction.commit().map_err(storage_error)?;
        Ok(removed)
    }

    /// Persist context for an existing message/control. An identical normalized
    /// replay returns the original record; a different request for the same key
    /// is an idempotency conflict rather than an overwrite.
    pub async fn put_context(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
        request: ProductTurnWorkbenchRequest,
    ) -> Result<ProductTurnWorkbenchRecord, ProductStoreError> {
        let request = request.normalized()?;
        let session_id = session_id.clone();
        let control_id = control_id.clone();
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let control_session: Option<String> = tx
                .query_row(
                    "SELECT product_session_id FROM product_session_controls WHERE control_id=?1",
                    [control_id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            if control_session.as_deref() != Some(session_id.to_string().as_str()) {
                return Err(not_found(
                    "product message/control was not found in this session",
                ));
            }
            if let Some(existing) = read_context(&tx, &session_id, &control_id)? {
                if existing.request() != request {
                    return Err(ProductStoreError::new(
                        ProductErrorCode::ProductMessageIdempotencyConflict,
                        "message workbench context already exists with different content",
                    ));
                }
                return Ok(existing);
            }
            let created_at = crate::workbench::now();
            insert_context_in_transaction(&tx, &session_id, &control_id, &request, &created_at)?;
            tx.commit().map_err(storage_error)?;
            Ok(ProductTurnWorkbenchRecord {
                product_session_id: session_id,
                control_id,
                skill_refs: request.skill_refs,
                action: request.action,
                created_at,
            })
        })
        .await
    }

    /// Read the normalized context. Missing context is an empty request, not an
    /// error and not a fabricated persistent record.
    pub async fn get_context(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
    ) -> Result<ProductTurnWorkbenchRequest, ProductStoreError> {
        Ok(self
            .get_context_record(session_id, control_id)
            .await?
            .map(|record| record.request())
            .unwrap_or_default())
    }

    pub async fn get_context_record(
        &self,
        session_id: &ProductSessionId,
        control_id: &ProductControlId,
    ) -> Result<Option<ProductTurnWorkbenchRecord>, ProductStoreError> {
        let session_id = session_id.clone();
        let control_id = control_id.clone();
        self.with_connection(move |conn| read_context(conn, &session_id, &control_id))
            .await
    }

    pub async fn get_knowledge_settings(
        &self,
        workspace_id: &ProductWorkspaceId,
    ) -> Result<WorkspaceKnowledgeSettings, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        self.with_connection(move |conn| {
            let settings = conn
                .query_row(
                    "SELECT auto_enabled, interval_seconds, last_scan_at
                     FROM product_knowledge_settings WHERE workspace_id=?1",
                    [workspace_id.to_string()],
                    |row| {
                        Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, u32>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(storage_error)?;
            Ok(match settings {
                Some((auto_enabled, interval_seconds, last_scan_at)) => {
                    WorkspaceKnowledgeSettings {
                        workspace_id,
                        auto_enabled,
                        interval_seconds,
                        last_scan_at,
                    }
                }
                None => WorkspaceKnowledgeSettings::disabled(workspace_id),
            })
        })
        .await
    }

    pub async fn set_knowledge_settings(
        &self,
        mut settings: WorkspaceKnowledgeSettings,
    ) -> Result<WorkspaceKnowledgeSettings, ProductStoreError> {
        settings.validated()?;
        settings.last_scan_at = settings
            .last_scan_at
            .as_deref()
            .map(normalize_timestamp)
            .transpose()?;
        self.with_connection(move |conn| {
            let workspace_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM product_workspaces WHERE workspace_id=?1)",
                    [settings.workspace_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if !workspace_exists {
                return Err(not_found("product workspace was not found"));
            }
            conn.execute(
                "INSERT INTO product_knowledge_settings(
                    workspace_id, auto_enabled, interval_seconds, last_scan_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(workspace_id) DO UPDATE SET
                    auto_enabled=excluded.auto_enabled,
                    interval_seconds=excluded.interval_seconds,
                    last_scan_at=excluded.last_scan_at,
                    updated_at=excluded.updated_at",
                params![
                    settings.workspace_id.to_string(),
                    settings.auto_enabled,
                    settings.interval_seconds,
                    settings.last_scan_at,
                    crate::workbench::now(),
                ],
            )
            .map_err(storage_error)?;
            Ok(settings)
        })
        .await
    }

    /// Mark a completed scan without rewriting auto_enabled or interval_seconds.
    /// The expected nullable timestamp provides CAS against a stale scheduler run.
    pub async fn mark_knowledge_scanned(
        &self,
        workspace_id: &ProductWorkspaceId,
        expected_previous_last_scan: Option<&str>,
        observed_at: &str,
    ) -> Result<WorkspaceKnowledgeSettings, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        let expected = expected_previous_last_scan
            .map(normalize_timestamp)
            .transpose()?;
        let observed_at = normalize_timestamp(observed_at)?;
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM product_knowledge_settings WHERE workspace_id=?1)",
                    [workspace_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if !exists {
                return Err(not_found("Knowledge settings were not found"));
            }
            let changed = tx
                .execute(
                    "UPDATE product_knowledge_settings
                     SET last_scan_at=?2, updated_at=?2
                     WHERE workspace_id=?1
                       AND ((last_scan_at IS NULL AND ?3 IS NULL) OR last_scan_at=?3)",
                    params![workspace_id.to_string(), observed_at, expected],
                )
                .map_err(storage_error)?;
            if changed != 1 {
                return Err(ProductStoreError::new(
                    ProductErrorCode::ProductRevisionConflict,
                    "Knowledge settings changed before the scan could be marked",
                ));
            }
            let (auto_enabled, interval_seconds, last_scan_at) = tx
                .query_row(
                    "SELECT auto_enabled, interval_seconds, last_scan_at
                     FROM product_knowledge_settings WHERE workspace_id=?1",
                    [workspace_id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(storage_error)?;
            tx.commit().map_err(storage_error)?;
            Ok(WorkspaceKnowledgeSettings {
                workspace_id,
                auto_enabled,
                interval_seconds,
                last_scan_at,
            })
        })
        .await
    }

    /// Enabled workspaces whose last scan is absent or older than their own
    /// interval. Enumeration is bounded by the existing workspace catalog cap.
    pub async fn list_due_knowledge_settings(
        &self,
        now: &str,
    ) -> Result<Vec<WorkspaceKnowledgeSettings>, ProductStoreError> {
        let now = normalize_timestamp(now)?;
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare(
                    "SELECT workspace_id, auto_enabled, interval_seconds, last_scan_at
                     FROM product_knowledge_settings WHERE auto_enabled=1
                     ORDER BY workspace_id",
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, u32>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(storage_error)?;
            let now = DateTime::parse_from_rfc3339(&now)
                .map_err(storage_error)?
                .with_timezone(&Utc);
            let mut due = Vec::new();
            for row in rows {
                let (workspace, auto_enabled, interval_seconds, last_scan_at) =
                    row.map_err(storage_error)?;
                let workspace_id = workspace.parse().map_err(storage_error)?;
                let is_due = match last_scan_at.as_deref() {
                    None => true,
                    Some(value) => {
                        let last = DateTime::parse_from_rfc3339(value)
                            .map_err(storage_error)?
                            .with_timezone(&Utc);
                        now.signed_duration_since(last).num_seconds() >= i64::from(interval_seconds)
                    }
                };
                if is_due {
                    due.push(WorkspaceKnowledgeSettings {
                        workspace_id,
                        auto_enabled,
                        interval_seconds,
                        last_scan_at,
                    });
                }
            }
            Ok(due)
        })
        .await
    }

    pub async fn set_skill_enabled(
        &self,
        workspace_id: &ProductWorkspaceId,
        skill_ref: &str,
        enabled: bool,
    ) -> Result<WorkspaceSkillState, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        let skill_ref = normalize_skill_refs(vec![skill_ref.to_string()])?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("skill_ref is required"))?;
        self.with_connection(move |conn| {
            let workspace_exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM product_workspaces WHERE workspace_id=?1)",
                    [workspace_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if !workspace_exists {
                return Err(not_found("product workspace was not found"));
            }
            let record = WorkspaceSkillState {
                workspace_id,
                skill_ref,
                enabled,
                updated_at: crate::workbench::now(),
            };
            conn.execute(
                "INSERT INTO product_skill_states(workspace_id, skill_ref, enabled, updated_at)
                 VALUES (?1,?2,?3,?4)
                 ON CONFLICT(workspace_id, skill_ref) DO UPDATE SET
                    enabled=excluded.enabled, updated_at=excluded.updated_at",
                params![
                    record.workspace_id.to_string(),
                    record.skill_ref,
                    record.enabled,
                    record.updated_at,
                ],
            )
            .map_err(storage_error)?;
            Ok(record)
        })
        .await
    }

    /// Missing state is enabled by default; only an explicit row can disable.
    pub async fn is_skill_enabled(
        &self,
        workspace_id: &ProductWorkspaceId,
        skill_ref: &str,
    ) -> Result<bool, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        let skill_ref = normalize_skill_refs(vec![skill_ref.to_string()])?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("skill_ref is required"))?;
        self.with_connection(move |conn| {
            conn.query_row(
                "SELECT enabled FROM product_skill_states WHERE workspace_id=?1 AND skill_ref=?2",
                params![workspace_id.to_string(), skill_ref],
                |row| row.get(0),
            )
            .optional()
            .map(|enabled| enabled.unwrap_or(true))
            .map_err(storage_error)
        })
        .await
    }

    pub async fn list_skill_states(
        &self,
        workspace_id: &ProductWorkspaceId,
    ) -> Result<Vec<WorkspaceSkillState>, ProductStoreError> {
        let workspace_id = workspace_id.clone();
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare(
                    "SELECT workspace_id, skill_ref, enabled, updated_at
                     FROM product_skill_states WHERE workspace_id=?1 ORDER BY skill_ref",
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([workspace_id.to_string()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })
                .map_err(storage_error)?;
            rows.map(|row| {
                let (workspace, skill_ref, enabled, updated_at) = row.map_err(storage_error)?;
                Ok(WorkspaceSkillState {
                    workspace_id: workspace.parse().map_err(storage_error)?,
                    skill_ref,
                    enabled,
                    updated_at,
                })
            })
            .collect()
        })
        .await
    }

    /// Validate and normalize refs for role or snapshot assembly, refusing any
    /// explicitly disabled ref in this workspace.
    pub async fn ensure_skill_refs_enabled(
        &self,
        workspace_id: &ProductWorkspaceId,
        refs: Vec<String>,
    ) -> Result<Vec<String>, ProductStoreError> {
        let refs = normalize_skill_refs(refs)?;
        let workspace_id = workspace_id.clone();
        self.with_connection(move |conn| {
            ensure_skill_refs_enabled_tx(conn, &workspace_id, &refs)?;
            Ok(refs)
        })
        .await
    }

    pub async fn create_skill_draft(
        &self,
        input: SkillDraftInput,
    ) -> Result<SkillDraftRecord, ProductStoreError> {
        validate_draft_input(&input)?;
        self.with_connection(move |conn| {
            let now = crate::workbench::now();
            let record = SkillDraftRecord {
                id: ulid::Ulid::new().to_string(),
                workspace_id: input.workspace_id,
                session_id: input.session_id,
                name: input.name.trim().to_string(),
                description: input.description.trim().to_string(),
                body: input.body,
                resources_json: input.resources_json,
                status: SkillDraftStatus::Draft,
                created_at: now.clone(),
                updated_at: now,
            };
            insert_skill_draft(conn, &record)?;
            Ok(record)
        })
        .await
    }

    pub async fn get_skill_draft(
        &self,
        skill_id: &str,
    ) -> Result<Option<SkillDraftRecord>, ProductStoreError> {
        let skill_id = skill_id.to_string();
        self.with_connection(move |conn| read_skill_draft(conn, &skill_id))
            .await
    }

    pub async fn list_skill_drafts(
        &self,
        workspace_id: &ProductWorkspaceId,
    ) -> Result<Vec<SkillDraftRecord>, ProductStoreError> {
        self.list_skill_drafts_scoped(workspace_id, None, 200).await
    }

    /// Bounded draft listing with workspace/session predicates applied in SQL.
    pub async fn list_skill_drafts_scoped(
        &self,
        workspace_id: &ProductWorkspaceId,
        session_id: Option<&ProductSessionId>,
        limit: usize,
    ) -> Result<Vec<SkillDraftRecord>, ProductStoreError> {
        if limit == 0 || limit > 200 {
            return Err(invalid("Skill draft list limit must be in 1..=200"));
        }
        let workspace_id = workspace_id.clone();
        let session_id = session_id.cloned();
        self.with_connection(move |conn| {
            let mut sql = format!("{SKILL_DRAFT_SELECT} WHERE workspace_id=?1");
            let mut parameters = vec![SqlValue::Text(workspace_id.to_string())];
            if let Some(session_id) = session_id {
                sql.push_str(" AND session_id=?2");
                parameters.push(SqlValue::Text(session_id.to_string()));
            }
            sql.push_str(" ORDER BY updated_at DESC, id LIMIT ?");
            parameters.push(SqlValue::Integer(limit as i64));
            let mut statement = conn.prepare(&sql).map_err(storage_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(parameters), skill_draft_from_row)
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
        })
        .await
    }

    /// Session-scoped keyset page. Workspace/session filtering precedes the
    /// cursor predicate and LIMIT, so unrelated sessions cannot consume a page.
    pub async fn list_skill_draft_page(
        &self,
        workspace_id: &ProductWorkspaceId,
        session_id: &ProductSessionId,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<SkillDraftPage, ProductStoreError> {
        if limit == 0 || limit > 200 {
            return Err(invalid("Skill draft page limit must be in 1..=200"));
        }
        let workspace_id = workspace_id.clone();
        let session_id = session_id.clone();
        let cursor = cursor
            .map(|raw| decode_draft_cursor(raw, &workspace_id, &session_id))
            .transpose()?;
        self.with_connection(move |conn| {
            let mut sql = format!("{SKILL_DRAFT_SELECT} WHERE workspace_id=?1 AND session_id=?2");
            let mut parameters = vec![
                SqlValue::Text(workspace_id.to_string()),
                SqlValue::Text(session_id.to_string()),
            ];
            if let Some(cursor) = cursor {
                sql.push_str(" AND (updated_at < ? OR (updated_at = ? AND id < ?))");
                parameters.push(SqlValue::Text(cursor.updated_at.clone()));
                parameters.push(SqlValue::Text(cursor.updated_at));
                parameters.push(SqlValue::Text(cursor.id));
            }
            sql.push_str(" ORDER BY updated_at DESC, id DESC LIMIT ?");
            parameters.push(SqlValue::Integer(limit as i64 + 1));
            let mut statement = conn.prepare(&sql).map_err(storage_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(parameters), skill_draft_from_row)
                .map_err(storage_error)?;
            let mut drafts = rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?;
            let has_more = drafts.len() > limit;
            drafts.truncate(limit);
            let next_cursor = if has_more {
                drafts
                    .last()
                    .map(|last| encode_draft_cursor(&workspace_id, &session_id, last))
                    .transpose()?
            } else {
                None
            };
            Ok(SkillDraftPage {
                drafts,
                next_cursor,
                has_more,
            })
        })
        .await
    }

    pub async fn update_skill_draft(
        &self,
        skill_id: &str,
        input: SkillDraftInput,
    ) -> Result<SkillDraftRecord, ProductStoreError> {
        validate_draft_input(&input)?;
        let skill_id = skill_id.to_string();
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let mut record = read_skill_draft(&tx, &skill_id)?
                .ok_or_else(|| not_found("Skill draft was not found"))?;
            record.workspace_id = input.workspace_id;
            record.session_id = input.session_id;
            record.name = input.name.trim().to_string();
            record.description = input.description.trim().to_string();
            record.body = input.body;
            record.resources_json = input.resources_json;
            record.updated_at = crate::workbench::now();
            write_skill_draft(&tx, &record)?;
            tx.commit().map_err(storage_error)?;
            Ok(record)
        })
        .await
    }

    pub async fn set_skill_draft_status(
        &self,
        skill_id: &str,
        status: SkillDraftStatus,
    ) -> Result<SkillDraftRecord, ProductStoreError> {
        let skill_id = skill_id.to_string();
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let mut record = read_skill_draft(&tx, &skill_id)?
                .ok_or_else(|| not_found("Skill draft was not found"))?;
            record.status = status;
            record.updated_at = crate::workbench::now();
            write_skill_draft(&tx, &record)?;
            tx.commit().map_err(storage_error)?;
            Ok(record)
        })
        .await
    }

    pub async fn save_skill_draft(
        &self,
        skill_id: &str,
    ) -> Result<SkillDraftRecord, ProductStoreError> {
        self.set_skill_draft_status(skill_id, SkillDraftStatus::Saved)
            .await
    }

    pub async fn delete_skill_draft(&self, skill_id: &str) -> Result<bool, ProductStoreError> {
        let skill_id = skill_id.to_string();
        self.with_connection(move |conn| {
            conn.execute("DELETE FROM product_skill_drafts WHERE id=?1", [skill_id])
                .map(|changed| changed != 0)
                .map_err(storage_error)
        })
        .await
    }

    /// Attach the complete set once. Replaying the identical inputs returns the
    /// original snapshots, including their load accounting. Any later attempt
    /// to replace or mutate the content is refused.
    pub async fn replace_run_skill_snapshots(
        &self,
        run_id: &str,
        session_id: &ProductSessionId,
        mut inputs: Vec<SkillRunSnapshotInput>,
    ) -> Result<Vec<SkillRunSnapshot>, ProductStoreError> {
        if run_id.trim().is_empty() || run_id.len() > MAX_SNAPSHOT_IDENTITY_BYTES {
            return Err(invalid("snapshot run_id is invalid"));
        }
        for input in &mut inputs {
            validate_snapshot_input(input)?;
        }
        inputs.sort_by(|left, right| left.skill_ref.cmp(&right.skill_ref));
        for pair in inputs.windows(2) {
            if pair[0].skill_ref == pair[1].skill_ref {
                return Err(invalid("a run cannot attach the same Skill ref twice"));
            }
        }
        let run_id = run_id.to_string();
        let session_id = session_id.clone();
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let existing = list_run_skill_snapshots_tx(&tx, &run_id)?;
            if !existing.is_empty() {
                let replay = existing
                    .iter()
                    .all(|snapshot| snapshot.session_id == session_id)
                    && existing.len() == inputs.len()
                    && existing
                        .iter()
                        .zip(&inputs)
                        .all(|(snapshot, input)| snapshot_matches_input(snapshot, input));
                if replay {
                    return Ok(existing);
                }
                return Err(ProductStoreError::new(
                    ProductErrorCode::ProductControlConflict,
                    "Skill snapshots for this run are immutable",
                ));
            }
            let workspace_id: Option<String> = tx
                .query_row(
                    "SELECT workspace_id FROM product_sessions WHERE product_session_id=?1",
                    [session_id.to_string()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(storage_error)?;
            let workspace_id: ProductWorkspaceId = workspace_id
                .ok_or_else(|| not_found("product session was not found"))?
                .parse()
                .map_err(storage_error)?;
            let refs = inputs
                .iter()
                .map(|input| input.skill_ref.clone())
                .collect::<Vec<_>>();
            ensure_skill_refs_enabled_tx(&tx, &workspace_id, &refs)?;
            let attached_at = crate::workbench::now();
            let snapshots = inputs
                .into_iter()
                .map(|input| SkillRunSnapshot {
                    run_id: run_id.clone(),
                    session_id: session_id.clone(),
                    skill_ref: input.skill_ref,
                    name: input.name,
                    version: input.version,
                    content_hash: input.content_hash,
                    source_label: input.source_label,
                    binding_reason: input.binding_reason,
                    body: input.body,
                    resources_json: input.resources_json,
                    attached_at: attached_at.clone(),
                    loaded_at: None,
                    load_count: 0,
                })
                .collect::<Vec<_>>();
            for snapshot in &snapshots {
                tx.execute(
                    "INSERT INTO product_skill_run_snapshots(
                        run_id, session_id, skill_ref, name, version, content_hash,
                        source_label, binding_reason, body, resources_json,
                        attached_at, loaded_at, load_count
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,0)",
                    params![
                        snapshot.run_id,
                        snapshot.session_id.to_string(),
                        snapshot.skill_ref,
                        snapshot.name,
                        snapshot.version,
                        snapshot.content_hash,
                        snapshot.source_label,
                        snapshot.binding_reason,
                        snapshot.body,
                        snapshot.resources_json,
                        snapshot.attached_at,
                    ],
                )
                .map_err(storage_error)?;
            }
            tx.commit().map_err(storage_error)?;
            Ok(snapshots)
        })
        .await
    }

    pub async fn list_run_skill_snapshots(
        &self,
        run_id: &str,
    ) -> Result<Vec<SkillRunSnapshot>, ProductStoreError> {
        let run_id = run_id.to_string();
        self.with_connection(move |conn| list_run_skill_snapshots_tx(conn, &run_id))
            .await
    }

    pub async fn list_skill_snapshots(
        &self,
        session_id: &ProductSessionId,
        run_id: Option<&str>,
    ) -> Result<Vec<SkillRunSnapshot>, ProductStoreError> {
        let session_id = session_id.clone();
        let run_id = run_id.map(str::to_string);
        self.with_connection(move |conn| {
            let (sql, parameters) = match run_id {
                Some(run_id) => (
                    format!("{SKILL_SNAPSHOT_SELECT} WHERE session_id=?1 AND run_id=?2 ORDER BY attached_at, skill_ref LIMIT 200"),
                    vec![session_id.to_string(), run_id],
                ),
                None => (
                    format!("{SKILL_SNAPSHOT_SELECT} WHERE session_id=?1 ORDER BY attached_at, run_id, skill_ref LIMIT 200"),
                    vec![session_id.to_string()],
                ),
            };
            let mut statement = conn.prepare(&sql).map_err(storage_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(parameters), skill_snapshot_from_row)
                .map_err(storage_error)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
        })
        .await
    }

    /// Record a canonical tool call once. Distinct call IDs always count as
    /// distinct loads, and loaded_at never moves backwards.
    pub async fn mark_run_skill_snapshot_loaded(
        &self,
        run_id: &str,
        skill_ref: &str,
        call_id: &str,
    ) -> Result<SkillRunSnapshot, ProductStoreError> {
        if run_id.trim().is_empty()
            || call_id.is_empty()
            || call_id.len() > 128
            || call_id.chars().any(char::is_control)
        {
            return Err(invalid("Skill load run_id or call_id is invalid"));
        }
        let run_id = run_id.to_string();
        let skill_ref = normalize_skill_refs(vec![skill_ref.to_string()])?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("skill_ref is required"))?;
        let call_id = call_id.to_string();
        self.with_connection(move |conn| {
            let tx = immediate_transaction(conn)?;
            let current = read_run_skill_snapshot(&tx, &run_id, &skill_ref)?
                .ok_or_else(|| not_found("Skill run snapshot was not found"))?;
            let observed_at = crate::workbench::now();
            let loaded_at = current
                .loaded_at
                .as_ref()
                .filter(|current| current.as_str() > observed_at.as_str())
                .cloned()
                .unwrap_or(observed_at);
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO product_skill_snapshot_loads(
                        run_id, skill_ref, call_id, loaded_at
                     ) VALUES (?1,?2,?3,?4)",
                    params![run_id, skill_ref, call_id, loaded_at],
                )
                .map_err(storage_error)?;
            if inserted == 0 {
                tx.commit().map_err(storage_error)?;
                return Ok(current);
            }
            tx.execute(
                "UPDATE product_skill_run_snapshots
                 SET loaded_at=?3, load_count=load_count+1
                 WHERE run_id=?1 AND skill_ref=?2",
                params![run_id, skill_ref, loaded_at],
            )
            .map_err(storage_error)?;
            let updated = read_run_skill_snapshot(&tx, &run_id, &skill_ref)?
                .ok_or_else(|| not_found("Skill run snapshot was not found"))?;
            tx.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    /// Compatibility for older callers: the timestamp itself is the replay key.
    pub async fn mark_run_skill_snapshot_loaded_at(
        &self,
        run_id: &str,
        skill_ref: &str,
        loaded_at: &str,
    ) -> Result<SkillRunSnapshot, ProductStoreError> {
        let loaded_at = normalize_timestamp(loaded_at)?;
        self.mark_run_skill_snapshot_loaded(run_id, skill_ref, &format!("timestamp:{loaded_at}"))
            .await
    }

    /// Projected, keyset-paginated history over committed run bindings only.
    pub async fn list_skill_snapshot_history(
        &self,
        session_id: &ProductSessionId,
        run_id: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<SkillRunSnapshotPage, ProductStoreError> {
        if limit == 0 || limit > 200 {
            return Err(invalid("Skill snapshot history limit must be in 1..=200"));
        }
        let session_id = session_id.clone();
        let run_id = run_id.map(str::to_string);
        let cursor = cursor
            .map(|raw| decode_snapshot_cursor(raw, &session_id, run_id.as_deref()))
            .transpose()?;
        self.with_connection(move |conn| {
            skill_snapshot_history_tx(conn, &session_id, run_id.as_deref(), cursor, limit)
        })
        .await
    }

    /// Exact committed-run detail; no list-then-filter or cross-run ambiguity.
    pub async fn get_run_skill_snapshot(
        &self,
        session_id: &ProductSessionId,
        run_id: &str,
        skill_ref: &str,
    ) -> Result<Option<SkillRunSnapshot>, ProductStoreError> {
        let session_id = session_id.clone();
        let run_id = run_id.to_string();
        let skill_ref = normalize_skill_refs(vec![skill_ref.to_string()])?
            .into_iter()
            .next()
            .ok_or_else(|| invalid("skill_ref is required"))?;
        self.with_connection(move |conn| {
            conn.query_row(
                &format!(
                    "{SKILL_SNAPSHOT_SELECT} JOIN product_session_runs AS committed
                    ON committed.runtime_run_id=product_skill_run_snapshots.run_id
                   AND committed.product_session_id=product_skill_run_snapshots.session_id
                 WHERE session_id=?1 AND run_id=?2 AND skill_ref=?3"
                ),
                params![session_id.to_string(), run_id, skill_ref],
                skill_snapshot_from_row,
            )
            .optional()
            .map_err(storage_error)
        })
        .await
    }
}

pub(crate) fn insert_context_in_transaction(
    transaction: &Transaction<'_>,
    session_id: &ProductSessionId,
    control_id: &ProductControlId,
    request: &ProductTurnWorkbenchRequest,
    created_at: &str,
) -> Result<(), ProductStoreError> {
    let workspace_id: ProductWorkspaceId = transaction
        .query_row(
            "SELECT workspace_id FROM product_sessions WHERE product_session_id=?1",
            [session_id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .map_err(storage_error)?
        .parse()
        .map_err(storage_error)?;
    ensure_skill_refs_enabled_tx(transaction, &workspace_id, &request.skill_refs)?;
    let request_json = serde_json::to_string(request).map_err(storage_error)?;
    transaction
        .execute(
            "INSERT INTO product_turn_workbench(
                product_session_id, control_id, request_json, created_at
             ) VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id.to_string(),
                control_id.to_string(),
                request_json,
                created_at
            ],
        )
        .map_err(storage_error)?;
    Ok(())
}

pub(crate) fn read_context_in_transaction(
    transaction: &Transaction<'_>,
    session_id: &ProductSessionId,
    control_id: &ProductControlId,
) -> Result<Option<ProductTurnWorkbenchRecord>, ProductStoreError> {
    read_context(transaction, session_id, control_id)
}

fn read_context(
    conn: &Connection,
    session_id: &ProductSessionId,
    control_id: &ProductControlId,
) -> Result<Option<ProductTurnWorkbenchRecord>, ProductStoreError> {
    let row = conn
        .query_row(
            "SELECT request_json, created_at FROM product_turn_workbench
             WHERE product_session_id=?1 AND control_id=?2",
            params![session_id.to_string(), control_id.to_string()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(storage_error)?;
    row.map(|(json, created_at)| {
        let request: ProductTurnWorkbenchRequest =
            serde_json::from_str(&json).map_err(storage_error)?;
        Ok(ProductTurnWorkbenchRecord {
            product_session_id: session_id.clone(),
            control_id: control_id.clone(),
            skill_refs: request.skill_refs,
            action: request.action,
            created_at,
        })
    })
    .transpose()
}

const SKILL_DRAFT_SELECT: &str = "SELECT id, workspace_id, session_id, name, description, body, resources_json, status, created_at, updated_at FROM product_skill_drafts";

fn insert_skill_draft(
    conn: &Connection,
    record: &SkillDraftRecord,
) -> Result<(), ProductStoreError> {
    conn.execute(
        "INSERT INTO product_skill_drafts(
            id, workspace_id, session_id, name, description, body, resources_json,
            status, created_at, updated_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            record.id,
            record.workspace_id.to_string(),
            record.session_id.to_string(),
            record.name,
            record.description,
            record.body,
            record.resources_json,
            record.status.as_str(),
            record.created_at,
            record.updated_at,
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn write_skill_draft(
    conn: &Connection,
    record: &SkillDraftRecord,
) -> Result<(), ProductStoreError> {
    conn.execute(
        "UPDATE product_skill_drafts SET
            workspace_id=?2, session_id=?3, name=?4, description=?5, body=?6,
            resources_json=?7, status=?8, created_at=?9, updated_at=?10
         WHERE id=?1",
        params![
            record.id,
            record.workspace_id.to_string(),
            record.session_id.to_string(),
            record.name,
            record.description,
            record.body,
            record.resources_json,
            record.status.as_str(),
            record.created_at,
            record.updated_at,
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn read_skill_draft(
    conn: &Connection,
    skill_id: &str,
) -> Result<Option<SkillDraftRecord>, ProductStoreError> {
    conn.query_row(
        &format!("{SKILL_DRAFT_SELECT} WHERE id=?1"),
        [skill_id],
        skill_draft_from_row,
    )
    .optional()
    .map_err(storage_error)
}

fn skill_draft_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SkillDraftRecord> {
    let status = SkillDraftStatus::parse(&row.get::<_, String>(7)?).map_err(|error| {
        rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            error,
        )))
    })?;
    Ok(SkillDraftRecord {
        id: row.get(0)?,
        workspace_id: row.get::<_, String>(1)?.parse().map_err(|error| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error,
            )))
        })?,
        session_id: row.get::<_, String>(2)?.parse().map_err(|error| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error,
            )))
        })?,
        name: row.get(3)?,
        description: row.get(4)?,
        body: row.get(5)?,
        resources_json: row.get(6)?,
        status,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

const SKILL_SNAPSHOT_SELECT: &str = "SELECT run_id, session_id, skill_ref, name, version, content_hash, source_label, binding_reason, body, resources_json, attached_at, loaded_at, load_count FROM product_skill_run_snapshots";

fn list_run_skill_snapshots_tx(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<SkillRunSnapshot>, ProductStoreError> {
    let mut statement = conn
        .prepare(&format!(
            "{SKILL_SNAPSHOT_SELECT} WHERE run_id=?1 ORDER BY skill_ref"
        ))
        .map_err(storage_error)?;
    let rows = statement
        .query_map([run_id], skill_snapshot_from_row)
        .map_err(storage_error)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)
}

fn read_run_skill_snapshot(
    conn: &Connection,
    run_id: &str,
    skill_ref: &str,
) -> Result<Option<SkillRunSnapshot>, ProductStoreError> {
    conn.query_row(
        &format!("{SKILL_SNAPSHOT_SELECT} WHERE run_id=?1 AND skill_ref=?2"),
        params![run_id, skill_ref],
        skill_snapshot_from_row,
    )
    .optional()
    .map_err(storage_error)
}

fn skill_snapshot_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SkillRunSnapshot> {
    Ok(SkillRunSnapshot {
        run_id: row.get(0)?,
        session_id: row.get::<_, String>(1)?.parse().map_err(|error| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error,
            )))
        })?,
        skill_ref: row.get(2)?,
        name: row.get(3)?,
        version: row.get(4)?,
        content_hash: row.get(5)?,
        source_label: row.get(6)?,
        binding_reason: row.get(7)?,
        body: row.get(8)?,
        resources_json: row.get(9)?,
        attached_at: row.get(10)?,
        loaded_at: row.get(11)?,
        load_count: row.get(12)?,
    })
}

#[derive(Serialize, Deserialize)]
struct SkillDraftCursor {
    workspace_id: String,
    session_id: String,
    updated_at: String,
    id: String,
}

fn decode_draft_cursor(
    raw: &str,
    workspace_id: &ProductWorkspaceId,
    session_id: &ProductSessionId,
) -> Result<SkillDraftCursor, ProductStoreError> {
    if raw.is_empty() || raw.len() > 4_096 {
        return Err(invalid("Skill draft cursor is invalid"));
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| invalid("Skill draft cursor is invalid"))?;
    let cursor: SkillDraftCursor =
        serde_json::from_slice(&bytes).map_err(|_| invalid("Skill draft cursor is invalid"))?;
    if cursor.workspace_id != workspace_id.to_string()
        || cursor.session_id != session_id.to_string()
    {
        return Err(invalid("Skill draft cursor belongs to a different session"));
    }
    Ok(cursor)
}

fn encode_draft_cursor(
    workspace_id: &ProductWorkspaceId,
    session_id: &ProductSessionId,
    last: &SkillDraftRecord,
) -> Result<String, ProductStoreError> {
    let cursor = SkillDraftCursor {
        workspace_id: workspace_id.to_string(),
        session_id: session_id.to_string(),
        updated_at: last.updated_at.clone(),
        id: last.id.clone(),
    };
    let bytes = serde_json::to_vec(&cursor).map_err(storage_error)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

#[derive(Serialize, Deserialize)]
struct SkillSnapshotCursor {
    session_id: String,
    run_filter: Option<String>,
    attached_at: String,
    run_id: String,
    skill_ref: String,
}

fn decode_snapshot_cursor(
    raw: &str,
    session_id: &ProductSessionId,
    run_filter: Option<&str>,
) -> Result<SkillSnapshotCursor, ProductStoreError> {
    if raw.is_empty() || raw.len() > 8_192 {
        return Err(invalid("Skill snapshot cursor is invalid"));
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| invalid("Skill snapshot cursor is invalid"))?;
    if bytes.len() > 4_096 {
        return Err(invalid("Skill snapshot cursor is invalid"));
    }
    let cursor: SkillSnapshotCursor =
        serde_json::from_slice(&bytes).map_err(|_| invalid("Skill snapshot cursor is invalid"))?;
    if cursor.session_id != session_id.to_string() || cursor.run_filter.as_deref() != run_filter {
        return Err(invalid(
            "Skill snapshot cursor belongs to a different query",
        ));
    }
    Ok(cursor)
}

fn encode_snapshot_cursor(
    session_id: &ProductSessionId,
    run_filter: Option<&str>,
    last: &SkillRunSnapshotSummary,
) -> Result<String, ProductStoreError> {
    let cursor = SkillSnapshotCursor {
        session_id: session_id.to_string(),
        run_filter: run_filter.map(str::to_string),
        attached_at: last.attached_at.clone(),
        run_id: last.run_id.clone(),
        skill_ref: last.skill_ref.clone(),
    };
    let bytes = serde_json::to_vec(&cursor).map_err(storage_error)?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

const SKILL_SNAPSHOT_HISTORY_SELECT: &str = "SELECT run_id, session_id, skill_ref, name, version, content_hash, source_label, binding_reason, attached_at, loaded_at, load_count, length(CAST(body AS BLOB)), COALESCE(json_array_length(resources_json), 0) FROM product_skill_run_snapshots";

fn skill_snapshot_history_tx(
    conn: &Connection,
    session_id: &ProductSessionId,
    run_id: Option<&str>,
    cursor: Option<SkillSnapshotCursor>,
    limit: usize,
) -> Result<SkillRunSnapshotPage, ProductStoreError> {
    let mut sql = format!(
        "{SKILL_SNAPSHOT_HISTORY_SELECT} JOIN product_session_runs AS committed
            ON committed.runtime_run_id=product_skill_run_snapshots.run_id
           AND committed.product_session_id=product_skill_run_snapshots.session_id
         WHERE session_id=?1"
    );
    let mut parameters = vec![SqlValue::Text(session_id.to_string())];
    if let Some(run_id) = run_id {
        sql.push_str(" AND run_id=?2");
        parameters.push(SqlValue::Text(run_id.to_string()));
    }
    if let Some(cursor) = cursor {
        sql.push_str(
            " AND (attached_at > ? OR (attached_at = ? AND run_id > ?)
                OR (attached_at = ? AND run_id = ? AND skill_ref > ?))",
        );
        for value in [
            cursor.attached_at.clone(),
            cursor.attached_at.clone(),
            cursor.run_id.clone(),
            cursor.attached_at,
            cursor.run_id,
            cursor.skill_ref,
        ] {
            parameters.push(SqlValue::Text(value));
        }
    }
    sql.push_str(" ORDER BY attached_at, run_id, skill_ref LIMIT ?");
    parameters.push(SqlValue::Integer(limit as i64 + 1));
    let mut statement = conn.prepare(&sql).map_err(storage_error)?;
    let rows = statement
        .query_map(
            rusqlite::params_from_iter(parameters),
            skill_snapshot_summary_from_row,
        )
        .map_err(storage_error)?;
    let mut snapshots = rows.collect::<Result<Vec<_>, _>>().map_err(storage_error)?;
    let has_more = snapshots.len() > limit;
    snapshots.truncate(limit);
    let next_cursor = if has_more {
        snapshots
            .last()
            .map(|last| encode_snapshot_cursor(session_id, run_id, last))
            .transpose()?
    } else {
        None
    };
    Ok(SkillRunSnapshotPage {
        snapshots,
        next_cursor,
    })
}

fn skill_snapshot_summary_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<SkillRunSnapshotSummary> {
    Ok(SkillRunSnapshotSummary {
        run_id: row.get(0)?,
        session_id: row.get::<_, String>(1)?.parse().map_err(|error| {
            rusqlite::Error::ToSqlConversionFailure(Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                error,
            )))
        })?,
        skill_ref: row.get(2)?,
        name: row.get(3)?,
        version: row.get(4)?,
        content_hash: row.get(5)?,
        source_label: row.get(6)?,
        binding_reason: row.get(7)?,
        attached_at: row.get(8)?,
        loaded_at: row.get(9)?,
        load_count: row.get(10)?,
        body_bytes: row.get(11)?,
        resource_count: row.get(12)?,
    })
}

fn validate_draft_input(input: &SkillDraftInput) -> Result<(), ProductStoreError> {
    validate_text_limit("Skill name", &input.name, MAX_SKILL_NAME_BYTES, true)?;
    validate_text_limit(
        "Skill description",
        &input.description,
        MAX_SKILL_DESCRIPTION_BYTES,
        false,
    )?;
    validate_content_bytes("Skill body", &input.body, MAX_SKILL_BODY_BYTES)?;
    validate_resources(&input.resources_json)
}

fn validate_snapshot_input(input: &mut SkillRunSnapshotInput) -> Result<(), ProductStoreError> {
    input.skill_ref = normalize_skill_refs(vec![input.skill_ref.clone()])?
        .into_iter()
        .next()
        .ok_or_else(|| invalid("snapshot skill_ref is required"))?;
    validate_text_limit("Skill name", &input.name, MAX_SKILL_NAME_BYTES, true)?;
    validate_text_limit("Skill version", &input.version, 128, true)?;
    validate_text_limit(
        "Skill content_hash",
        &input.content_hash,
        MAX_SNAPSHOT_IDENTITY_BYTES,
        true,
    )?;
    validate_text_limit(
        "Skill source_label",
        &input.source_label,
        MAX_SNAPSHOT_IDENTITY_BYTES,
        true,
    )?;
    validate_content_bytes(
        "Skill binding_reason",
        &input.binding_reason,
        MAX_SKILL_DESCRIPTION_BYTES,
    )?;
    validate_content_bytes("Skill body", &input.body, MAX_SKILL_BODY_BYTES)?;
    validate_resources(&input.resources_json)
}

fn validate_text_limit(
    field: &str,
    value: &str,
    max_bytes: usize,
    required: bool,
) -> Result<(), ProductStoreError> {
    if (required && value.trim().is_empty())
        || value.len() > max_bytes
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!(
            "{field} is invalid or exceeds its byte limit"
        )));
    }
    Ok(())
}

fn validate_content_bytes(
    field: &str,
    value: &str,
    max_bytes: usize,
) -> Result<(), ProductStoreError> {
    if value.len() > max_bytes {
        return Err(invalid(format!("{field} exceeds its byte limit")));
    }
    Ok(())
}

fn validate_resources(resources_json: &str) -> Result<(), ProductStoreError> {
    if resources_json.len() > MAX_SKILL_RESOURCES_BYTES {
        return Err(invalid("Skill resources_json exceeds its byte limit"));
    }
    serde_json::from_str::<serde_json::Value>(resources_json)
        .map(|_| ())
        .map_err(|_| invalid("Skill resources_json must contain valid JSON"))
}

fn snapshot_matches_input(snapshot: &SkillRunSnapshot, input: &SkillRunSnapshotInput) -> bool {
    snapshot.skill_ref == input.skill_ref
        && snapshot.name == input.name
        && snapshot.version == input.version
        && snapshot.content_hash == input.content_hash
        && snapshot.source_label == input.source_label
        && snapshot.binding_reason == input.binding_reason
        && snapshot.body == input.body
        && snapshot.resources_json == input.resources_json
}

fn ensure_skill_refs_enabled_tx(
    conn: &Connection,
    workspace_id: &ProductWorkspaceId,
    refs: &[String],
) -> Result<(), ProductStoreError> {
    for skill_ref in refs {
        let enabled: Option<bool> = conn
            .query_row(
                "SELECT enabled FROM product_skill_states WHERE workspace_id=?1 AND skill_ref=?2",
                params![workspace_id.to_string(), skill_ref],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage_error)?;
        if enabled == Some(false) {
            return Err(ProductStoreError::new(
                ProductErrorCode::ProductControlConflict,
                "a requested Skill is disabled for this workspace",
            ));
        }
    }
    Ok(())
}

fn immediate_transaction(conn: &mut Connection) -> Result<Transaction<'_>, ProductStoreError> {
    conn.transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)
}

fn not_found(message: &str) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductNotFound, message)
}

fn storage_error(error: impl std::fmt::Display) -> ProductStoreError {
    tracing::warn!("workbench store database error: {error}");
    ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "workbench store operation failed",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::ProductTurnWorkbenchAction;
    use crate::{
        CreateProductMessageRequest, CreateProductSessionRequest, CreateProductWorkspaceRequest,
        ProductStore, ProductWorkspaceKind,
    };

    struct Fixture {
        _temp: tempfile::TempDir,
        store: Arc<dyn ProductStore>,
        control: WorkbenchControlStore,
        workspace_id: ProductWorkspaceId,
        session_id: ProductSessionId,
        control_id: ProductControlId,
    }

    async fn fixture() -> Fixture {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("product.sqlite");
        let store = crate::store::open_product_store(path.clone(), 5_000).unwrap();
        let workspace = store
            .create_workspace(CreateProductWorkspaceRequest {
                root: std::fs::canonicalize(temp.path()).unwrap(),
                kind: ProductWorkspaceKind::Folder,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let session = store
            .create_session(CreateProductSessionRequest {
                workspace_id: workspace.id.clone(),
                title: None,
            })
            .await
            .unwrap();
        let (message, _) = store
            .create_message(
                &session.id,
                CreateProductMessageRequest {
                    content: "work with the local knowledge base".to_string(),
                    idempotency_key: Some("workbench-message".to_string()),
                    attachments: Vec::new(),
                    workbench: None,
                },
            )
            .await
            .unwrap();
        Fixture {
            _temp: temp,
            store,
            control: WorkbenchControlStore::new(path),
            workspace_id: workspace.id,
            session_id: session.id,
            control_id: message.id,
        }
    }

    fn draft_input(fixture: &Fixture, body: &str) -> SkillDraftInput {
        SkillDraftInput {
            workspace_id: fixture.workspace_id.clone(),
            session_id: fixture.session_id.clone(),
            name: "Local research".to_string(),
            description: "A draft work method".to_string(),
            body: body.to_string(),
            resources_json: "[]".to_string(),
        }
    }

    fn snapshot_input(body: &str) -> SkillRunSnapshotInput {
        SkillRunSnapshotInput {
            skill_ref: "workspace:local-research".to_string(),
            name: "Local research".to_string(),
            version: "1.0.0".to_string(),
            content_hash: "sha256:one".to_string(),
            source_label: "draft/local-research".to_string(),
            binding_reason: "role skill_refs".to_string(),
            body: body.to_string(),
            resources_json: "[]".to_string(),
        }
    }

    async fn create_workbench_message(
        fixture: &Fixture,
        key: &str,
        workbench: ProductTurnWorkbenchRequest,
    ) -> (crate::ProductMessage, bool) {
        fixture
            .store
            .create_message(
                &fixture.session_id,
                CreateProductMessageRequest {
                    content: "persist the complete workbench request".to_string(),
                    idempotency_key: Some(key.to_string()),
                    attachments: Vec::new(),
                    workbench: Some(workbench),
                },
            )
            .await
            .unwrap()
    }

    async fn attach_committed_snapshot(
        fixture: &Fixture,
        input: SkillRunSnapshotInput,
    ) -> SkillRunSnapshot {
        let run_id = rove_foundation::types::RunId::new();
        let mut attached = fixture
            .control
            .replace_run_skill_snapshots(
                &run_id.to_string(),
                &fixture.session_id,
                vec![input.clone()],
            )
            .await
            .unwrap();
        let claim = fixture
            .store
            .claim_session_turn(&fixture.session_id)
            .await
            .unwrap();
        let previous = claim.previous_binding.clone();
        fixture
            .store
            .commit_run_binding(crate::CommitProductRunBinding {
                claim_id: claim.claim_id.clone(),
                product_session_id: fixture.session_id.clone(),
                runtime_session_id: previous
                    .as_ref()
                    .map(|binding| binding.runtime_session_id)
                    .unwrap_or_else(rove_foundation::types::SessionId::new),
                runtime_job_id: previous
                    .as_ref()
                    .map(|binding| binding.latest_job_id)
                    .unwrap_or_else(rove_foundation::types::JobId::new),
                runtime_run_id: run_id,
                resumed_from_run_id: previous.map(|binding| binding.latest_run_id),
                followup_control_id: None,
                model_config: claim.model_config.clone(),
                run_model_snapshot: None,
            })
            .await
            .unwrap();
        fixture
            .store
            .finish_session_turn(&claim.claim_id, crate::ProductSessionStatus::Idle)
            .await
            .unwrap();
        attached.pop().unwrap()
    }

    #[tokio::test]
    async fn context_defaults_replays_and_rejects_conflicts() {
        let fixture = fixture().await;
        assert_eq!(
            fixture
                .control
                .get_context(&fixture.session_id, &fixture.control_id)
                .await
                .unwrap(),
            ProductTurnWorkbenchRequest::default()
        );
        let request = ProductTurnWorkbenchRequest {
            skill_refs: vec![
                " workspace:local-research ".to_string(),
                "global:source-review".to_string(),
                "global:source-review".to_string(),
            ],
            action: Some(ProductTurnWorkbenchAction::KnowledgeProcess {
                job_id: " job-1 ".to_string(),
            }),
        };
        let expected = request.clone().normalized().unwrap();
        let first = fixture
            .control
            .put_context(&fixture.session_id, &fixture.control_id, request.clone())
            .await
            .unwrap();
        assert_eq!(first.request(), expected);
        assert_eq!(first.skill_refs.len(), 2);
        let replay = fixture
            .control
            .put_context(&fixture.session_id, &fixture.control_id, request)
            .await
            .unwrap();
        assert_eq!(replay, first);
        let error = fixture
            .control
            .put_context(
                &fixture.session_id,
                &fixture.control_id,
                ProductTurnWorkbenchRequest {
                    skill_refs: Vec::new(),
                    action: Some(ProductTurnWorkbenchAction::SkillDistill),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            ProductErrorCode::ProductMessageIdempotencyConflict
        );
    }

    #[tokio::test]
    async fn create_message_persists_context_through_claim_and_reopen() {
        let fixture = fixture().await;
        let request = ProductTurnWorkbenchRequest {
            skill_refs: vec!["workspace:local-research".to_string()],
            action: Some(ProductTurnWorkbenchAction::SkillDistill),
        };
        let (message, replayed) =
            create_workbench_message(&fixture, "claim-reopen", request.clone()).await;
        assert!(!replayed);
        let control = fixture.control.clone();
        let session_id = fixture.session_id.clone();
        let message_id = message.id;
        assert_eq!(
            control.get_context(&session_id, &message_id).await.unwrap(),
            request.clone().normalized().unwrap()
        );
        fixture.store.claim_session_turn(&session_id).await.unwrap();
        drop(fixture.store);
        let _reopened = crate::store::open_product_store(control.path.clone(), 5_000).unwrap();
        assert_eq!(
            control.get_context(&session_id, &message_id).await.unwrap(),
            request.clone().normalized().unwrap()
        );
    }

    #[tokio::test]
    async fn create_message_rejects_conflicting_workbench_for_same_key() {
        let fixture = fixture().await;
        let original = ProductTurnWorkbenchRequest {
            skill_refs: vec!["global:source-review".to_string()],
            action: Some(ProductTurnWorkbenchAction::KnowledgeProcess {
                job_id: "job-1".to_string(),
            }),
        };
        let (message, _) =
            create_workbench_message(&fixture, "same-message-key", original.clone()).await;
        let error = fixture
            .store
            .create_message(
                &fixture.session_id,
                CreateProductMessageRequest {
                    content: "persist the complete workbench request".to_string(),
                    idempotency_key: Some("same-message-key".to_string()),
                    attachments: Vec::new(),
                    workbench: Some(ProductTurnWorkbenchRequest {
                        skill_refs: original.skill_refs.clone(),
                        action: Some(ProductTurnWorkbenchAction::SkillDistill),
                    }),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.code,
            ProductErrorCode::ProductMessageIdempotencyConflict
        );
        assert_eq!(
            fixture
                .control
                .get_context(&fixture.session_id, &message.id)
                .await
                .unwrap(),
            original.clone().normalized().unwrap()
        );
        let (_, replayed) = create_workbench_message(&fixture, "same-message-key", original).await;
        assert!(replayed);
    }

    #[tokio::test]
    async fn pending_message_reopen_never_recovers_default_workbench() {
        let fixture = fixture().await;
        let request = ProductTurnWorkbenchRequest {
            skill_refs: vec!["workspace:local-research".to_string()],
            action: Some(ProductTurnWorkbenchAction::KnowledgeProcess {
                job_id: "pending-job".to_string(),
            }),
        };
        let (message, _) =
            create_workbench_message(&fixture, "pending-crash", request.clone()).await;
        let control = fixture.control.clone();
        let session_id = fixture.session_id.clone();
        drop(fixture.store);
        let reopened = crate::store::open_product_store(control.path.clone(), 5_000).unwrap();
        let pending = reopened
            .get_message(&session_id, &message.id)
            .await
            .unwrap();
        assert_eq!(pending.status, crate::ProductMessageStatus::Queued);
        assert_eq!(
            control.get_context(&session_id, &message.id).await.unwrap(),
            request.normalized().unwrap()
        );
    }

    #[tokio::test]
    async fn knowledge_settings_are_bounded_and_drive_due_scans() {
        let fixture = fixture().await;
        let disabled = fixture
            .control
            .get_knowledge_settings(&fixture.workspace_id)
            .await
            .unwrap();
        assert!(!disabled.auto_enabled);
        assert_eq!(disabled.interval_seconds, 300);
        for interval_seconds in [14, 86_401] {
            let error = fixture
                .control
                .set_knowledge_settings(WorkspaceKnowledgeSettings {
                    workspace_id: fixture.workspace_id.clone(),
                    auto_enabled: true,
                    interval_seconds,
                    last_scan_at: None,
                })
                .await
                .unwrap_err();
            assert_eq!(error.code, ProductErrorCode::ProductInvalidInput);
        }
        fixture
            .control
            .set_knowledge_settings(WorkspaceKnowledgeSettings {
                workspace_id: fixture.workspace_id.clone(),
                auto_enabled: true,
                interval_seconds: 15,
                last_scan_at: Some("2026-01-01T00:00:00Z".to_string()),
            })
            .await
            .unwrap();
        let due = fixture
            .control
            .list_due_knowledge_settings("2026-01-01T00:00:15Z")
            .await
            .unwrap();
        assert_eq!(due.len(), 1);
        fixture
            .control
            .set_knowledge_settings(WorkspaceKnowledgeSettings {
                workspace_id: fixture.workspace_id.clone(),
                auto_enabled: true,
                interval_seconds: 15,
                last_scan_at: Some("2026-01-01T00:00:15Z".to_string()),
            })
            .await
            .unwrap();
        assert!(
            fixture
                .control
                .list_due_knowledge_settings("2026-01-01T00:00:15Z")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn knowledge_scan_cas_preserves_concurrent_user_settings() {
        let fixture = fixture().await;
        fixture
            .control
            .set_knowledge_settings(WorkspaceKnowledgeSettings {
                workspace_id: fixture.workspace_id.clone(),
                auto_enabled: true,
                interval_seconds: 60,
                last_scan_at: None,
            })
            .await
            .unwrap();
        let first = fixture
            .control
            .mark_knowledge_scanned(&fixture.workspace_id, None, "2026-01-01T00:00:00Z")
            .await
            .unwrap();
        fixture
            .control
            .set_knowledge_settings(WorkspaceKnowledgeSettings {
                workspace_id: fixture.workspace_id.clone(),
                auto_enabled: false,
                interval_seconds: 120,
                last_scan_at: first.last_scan_at.clone(),
            })
            .await
            .unwrap();
        let expected = first.last_scan_at.as_deref();
        let (left, right) = tokio::join!(
            fixture.control.mark_knowledge_scanned(
                &fixture.workspace_id,
                expected,
                "2026-01-01T00:01:00Z",
            ),
            fixture.control.mark_knowledge_scanned(
                &fixture.workspace_id,
                expected,
                "2026-01-01T00:02:00Z",
            )
        );
        assert_ne!(left.is_ok(), right.is_ok());
        let current = fixture
            .control
            .get_knowledge_settings(&fixture.workspace_id)
            .await
            .unwrap();
        assert!(!current.auto_enabled);
        assert_eq!(current.interval_seconds, 120);
        assert_ne!(current.last_scan_at, first.last_scan_at);
        let stale = fixture
            .control
            .mark_knowledge_scanned(&fixture.workspace_id, expected, "2026-01-01T00:03:00Z")
            .await
            .unwrap_err();
        assert_eq!(stale.code, ProductErrorCode::ProductRevisionConflict);
    }

    #[tokio::test]
    async fn drafts_support_crud_and_saved_state() {
        let fixture = fixture().await;
        let created = fixture
            .control
            .create_skill_draft(draft_input(&fixture, "first body"))
            .await
            .unwrap();
        assert_eq!(created.status, SkillDraftStatus::Draft);
        let updated = fixture
            .control
            .update_skill_draft(&created.id, draft_input(&fixture, "second body"))
            .await
            .unwrap();
        assert_eq!(updated.body, "second body");
        assert_eq!(updated.created_at, created.created_at);
        let saved = fixture.control.save_skill_draft(&created.id).await.unwrap();
        assert_eq!(saved.status, SkillDraftStatus::Saved);
        assert_eq!(
            fixture
                .control
                .list_skill_drafts(&fixture.workspace_id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            fixture
                .control
                .list_skill_drafts_scoped(&fixture.workspace_id, Some(&fixture.session_id), 1,)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            fixture
                .control
                .list_skill_drafts_scoped(&fixture.workspace_id, None, 0)
                .await
                .is_err()
        );
        assert!(
            fixture
                .control
                .delete_skill_draft(&created.id)
                .await
                .unwrap()
        );
        assert!(
            !fixture
                .control
                .delete_skill_draft(&created.id)
                .await
                .unwrap()
        );
        assert!(
            fixture
                .control
                .get_skill_draft(&created.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn snapshots_are_immutable_and_load_replay_is_idempotent() {
        let fixture = fixture().await;
        let draft = fixture
            .control
            .create_skill_draft(draft_input(&fixture, "snapshot body"))
            .await
            .unwrap();
        let input = snapshot_input(&draft.body);
        let attached = fixture
            .control
            .replace_run_skill_snapshots("run-1", &fixture.session_id, vec![input.clone()])
            .await
            .unwrap();
        let replay = fixture
            .control
            .replace_run_skill_snapshots("run-1", &fixture.session_id, vec![input.clone()])
            .await
            .unwrap();
        assert_eq!(replay, attached);

        fixture
            .control
            .update_skill_draft(&draft.id, draft_input(&fixture, "later draft body"))
            .await
            .unwrap();
        let stored = fixture
            .control
            .list_run_skill_snapshots("run-1")
            .await
            .unwrap();
        assert_eq!(stored[0].body, "snapshot body");
        assert_eq!(stored[0].load_count, 0);
        let mut changed = input.clone();
        changed.body = "replacement".to_string();
        let error = fixture
            .control
            .replace_run_skill_snapshots("run-1", &fixture.session_id, vec![changed])
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductControlConflict);

        let first_load = fixture
            .control
            .mark_run_skill_snapshot_loaded_at(
                "run-1",
                "workspace:local-research",
                "2026-01-01T00:00:00Z",
            )
            .await
            .unwrap();
        assert_eq!(first_load.load_count, 1);
        let same_load = fixture
            .control
            .mark_run_skill_snapshot_loaded_at(
                "run-1",
                "workspace:local-research",
                "2026-01-01T00:00:00Z",
            )
            .await
            .unwrap();
        assert_eq!(same_load, first_load);
        let second_load = fixture
            .control
            .mark_run_skill_snapshot_loaded_at(
                "run-1",
                "workspace:local-research",
                "2026-01-01T00:00:01Z",
            )
            .await
            .unwrap();
        assert_eq!(second_load.load_count, 2);
        assert_eq!(
            fixture
                .control
                .list_skill_snapshots(&fixture.session_id, Some("run-1"))
                .await
                .unwrap(),
            vec![second_load]
        );
        let _ = &fixture.store;
    }

    #[tokio::test]
    async fn skill_load_call_ids_dedupe_and_loaded_at_is_monotonic() {
        let fixture = fixture().await;
        fixture
            .control
            .replace_run_skill_snapshots(
                "call-id-run",
                &fixture.session_id,
                vec![snapshot_input("load body")],
            )
            .await
            .unwrap();
        let first = fixture
            .control
            .mark_run_skill_snapshot_loaded("call-id-run", "workspace:local-research", "call-a")
            .await
            .unwrap();
        assert_eq!(first.load_count, 1);
        let replay = fixture
            .control
            .mark_run_skill_snapshot_loaded("call-id-run", "workspace:local-research", "call-a")
            .await
            .unwrap();
        assert_eq!(replay, first);
        let second = fixture
            .control
            .mark_run_skill_snapshot_loaded("call-id-run", "workspace:local-research", "call-b")
            .await
            .unwrap();
        assert_eq!(second.load_count, 2);
        assert!(second.loaded_at >= first.loaded_at);

        rusqlite::Connection::open(&fixture.control.path)
            .unwrap()
            .execute(
                "UPDATE product_skill_run_snapshots SET loaded_at='2999-01-01T00:00:00.000Z' WHERE run_id='call-id-run'",
                [],
            )
            .unwrap();
        let third = fixture
            .control
            .mark_run_skill_snapshot_loaded("call-id-run", "workspace:local-research", "call-c")
            .await
            .unwrap();
        assert_eq!(third.loaded_at.as_deref(), Some("2999-01-01T00:00:00.000Z"));
        assert_eq!(third.load_count, 3);
    }

    #[tokio::test]
    async fn snapshot_history_is_paginated_committed_and_orphans_are_cleaned() {
        let fixture = fixture().await;
        let first = attach_committed_snapshot(&fixture, snapshot_input("first body")).await;
        let mut second_input = snapshot_input("second body with more bytes");
        second_input.skill_ref = "global:second-skill".to_string();
        let second = attach_committed_snapshot(&fixture, second_input).await;
        fixture
            .control
            .replace_run_skill_snapshots(
                "unbound-run",
                &fixture.session_id,
                vec![snapshot_input("orphan")],
            )
            .await
            .unwrap();

        let page_one = fixture
            .control
            .list_skill_snapshot_history(&fixture.session_id, None, None, 1)
            .await
            .unwrap();
        assert_eq!(page_one.snapshots.len(), 1);
        assert!(page_one.next_cursor.is_some());
        let page_two = fixture
            .control
            .list_skill_snapshot_history(
                &fixture.session_id,
                None,
                page_one.next_cursor.as_deref(),
                1,
            )
            .await
            .unwrap();
        assert_eq!(page_two.snapshots.len(), 1);
        assert!(page_two.next_cursor.is_none());
        assert_ne!(page_one.snapshots[0].run_id, page_two.snapshots[0].run_id);
        let expected_runs =
            std::collections::BTreeSet::from([first.run_id.clone(), second.run_id.clone()]);
        assert!(expected_runs.contains(&page_one.snapshots[0].run_id));
        assert!(expected_runs.contains(&page_two.snapshots[0].run_id));
        let detail = fixture
            .control
            .get_run_skill_snapshot(&fixture.session_id, &first.run_id, &first.skill_ref)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(detail.body, "first body");
        assert!(
            fixture
                .control
                .get_run_skill_snapshot(
                    &fixture.session_id,
                    "unbound-run",
                    "workspace:local-research",
                )
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            fixture.control.recover_orphan_snapshots_blocking().unwrap(),
            1
        );
        assert!(
            fixture
                .control
                .list_run_skill_snapshots("unbound-run")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fixture
                .control
                .list_run_skill_snapshots(&first.run_id)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn draft_pages_are_session_scoped_before_limit_and_complete() {
        let fixture = fixture().await;
        for index in 0..201 {
            let mut input = draft_input(&fixture, &format!("target-{index}"));
            input.name = format!("Target {index}");
            fixture.control.create_skill_draft(input).await.unwrap();
        }
        let other = fixture
            .store
            .create_session(CreateProductSessionRequest {
                workspace_id: fixture.workspace_id.clone(),
                title: Some("Other Skill session".to_string()),
            })
            .await
            .unwrap();
        for index in 0..201 {
            let mut input = draft_input(&fixture, &format!("other-{index}"));
            input.session_id = other.id.clone();
            input.name = format!("Other {index}");
            fixture.control.create_skill_draft(input).await.unwrap();
        }

        let mut cursor = None;
        let mut pages = 0;
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = fixture
                .control
                .list_skill_draft_page(
                    &fixture.workspace_id,
                    &fixture.session_id,
                    cursor.as_deref(),
                    100,
                )
                .await
                .unwrap();
            pages += 1;
            assert_eq!(page.has_more, page.next_cursor.is_some());
            assert!(page.drafts.len() <= 100);
            for draft in page.drafts {
                assert_eq!(draft.session_id, fixture.session_id);
                assert!(seen.insert(draft.id));
            }
            if pages == 1 {
                assert!(
                    fixture
                        .control
                        .list_skill_draft_page(
                            &fixture.workspace_id,
                            &other.id,
                            page.next_cursor.as_deref(),
                            100,
                        )
                        .await
                        .is_err()
                );
            }
            match page.next_cursor {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(pages, 3);
        assert_eq!(seen.len(), 201);
    }

    #[tokio::test]
    async fn snapshot_content_preserves_multiline_utf8_and_resource_json() {
        let fixture = fixture().await;
        let mut input = snapshot_input("# Method\n\nRead first.\n\n\tVerify second. 中文");
        input.binding_reason = "Selected by role\nand explicit user action".to_string();
        input.resources_json =
            "{\"notes\":[\"first line\\nsecond line\"],\"label\":\"中文\"}".to_string();
        let attached = fixture
            .control
            .replace_run_skill_snapshots("multiline-run", &fixture.session_id, vec![input.clone()])
            .await
            .unwrap();
        assert_eq!(attached[0].body, input.body);
        assert_eq!(attached[0].binding_reason, input.binding_reason);
        assert_eq!(attached[0].resources_json, input.resources_json);
        let stored = fixture
            .control
            .list_run_skill_snapshots("multiline-run")
            .await
            .unwrap();
        assert_eq!(stored, attached);
    }

    #[tokio::test]
    async fn skill_disable_persists_and_blocks_snapshot_attachment() {
        let fixture = fixture().await;
        assert!(
            fixture
                .control
                .is_skill_enabled(&fixture.workspace_id, "workspace:local-research")
                .await
                .unwrap()
        );
        fixture
            .control
            .set_skill_enabled(&fixture.workspace_id, "workspace:local-research", false)
            .await
            .unwrap();
        let reopened = WorkbenchControlStore::new(fixture.control.path.clone());
        assert!(
            !reopened
                .is_skill_enabled(&fixture.workspace_id, "workspace:local-research")
                .await
                .unwrap()
        );
        assert!(
            reopened
                .is_skill_enabled(&fixture.workspace_id, "global:other")
                .await
                .unwrap()
        );
        let states = reopened
            .list_skill_states(&fixture.workspace_id)
            .await
            .unwrap();
        assert_eq!(states.len(), 1);
        assert!(!states[0].enabled);
        let error = reopened
            .ensure_skill_refs_enabled(
                &fixture.workspace_id,
                vec!["workspace:local-research".to_string()],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductControlConflict);
        let error = reopened
            .replace_run_skill_snapshots(
                "disabled-run",
                &fixture.session_id,
                vec![snapshot_input("blocked")],
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductControlConflict);

        reopened
            .set_skill_enabled(&fixture.workspace_id, "workspace:local-research", true)
            .await
            .unwrap();
        assert!(
            reopened
                .is_skill_enabled(&fixture.workspace_id, "workspace:local-research")
                .await
                .unwrap()
        );
    }
}
