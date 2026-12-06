//! SQLite persistence for versioned canvas documents.
//!
//! The parent ProductStore migration owns the tables. This module opens the
//! existing `product.sqlite` path per operation, performs work on Tokio's
//! blocking pool, and treats every row in `product_canvas_versions` as immutable.

use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::canvas::{
    CANVAS_INITIAL_VERSION, CANVAS_VERSION_DEFAULT_PAGE_LIMIT, CANVAS_VERSION_MAX_PAGE_LIMIT,
    CanvasDocument, CanvasError, CanvasMutation, CanvasProvenance, CanvasRecord, CanvasResponse,
    CanvasVersionMetadata, CanvasVersionPage,
};
use crate::{ProductErrorCode, ProductStoreError};

const CREATE_CHANGE_SUMMARY: &str = "Created canvas";
const MAX_STORE_ID_BYTES: usize = 256;
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 256;
const MAX_CHANGE_SUMMARY_BYTES: usize = 2_000;

/// Async canvas persistence over the API-global `product.sqlite` database.
#[derive(Clone)]
pub struct CanvasStore {
    path: PathBuf,
    lifetime_guard: Option<std::sync::Arc<dyn std::fmt::Debug + Send + Sync>>,
}

impl CanvasStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lifetime_guard: None,
        }
    }

    /// Keep a host resource alive until each blocking database worker finishes.
    pub fn with_lifetime_guard(
        mut self,
        guard: std::sync::Arc<dyn std::fmt::Debug + Send + Sync>,
    ) -> Self {
        self.lifetime_guard = Some(guard);
        self
    }

    /// Create version 1, or replay an identical create key without another write.
    pub async fn create(
        &self,
        canvas_id: String,
        workspace_id: String,
        product_session_id: String,
        document: CanvasDocument,
        create_idempotency_key: String,
        provenance: CanvasProvenance,
    ) -> Result<CanvasResponse, ProductStoreError> {
        self.with_connection(move |conn| {
            validate_create_input(
                &canvas_id,
                &workspace_id,
                &product_session_id,
                &document,
                &create_idempotency_key,
                &provenance,
            )?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;

            let existing_id = tx
                .query_row(
                    "SELECT canvas_id FROM product_canvases WHERE create_idempotency_key=?1",
                    [&create_idempotency_key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            if let Some(existing_id) = existing_id {
                let response = response_at(&tx, &existing_id, CANVAS_INITIAL_VERSION)?
                    .ok_or_else(|| storage_error("canvas create key has no version 1"))?;
                let matches = existing_id == canvas_id
                    && response.canvas.workspace_id == workspace_id
                    && response.canvas.product_session_id == product_session_id
                    && response.document == document
                    && response.version.created_by_run_id.as_deref()
                        == provenance.run_id.as_deref()
                    && response.version.created_by_call_id.as_deref()
                        == provenance.call_id.as_deref();
                if !matches {
                    return Err(idempotency_conflict(
                        "canvas create key was already used for different content",
                    ));
                }
                return Ok(response);
            }

            let id_exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM product_canvases WHERE canvas_id=?1)",
                    [&canvas_id],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if id_exists {
                return Err(idempotency_conflict("canvas id already exists"));
            }

            let timestamp = now();
            let document_json = serialize_document(&document)?;
            tx.execute(
                r#"INSERT INTO product_canvases(
                    canvas_id, workspace_id, product_session_id, title, current_version,
                    created_at, updated_at, created_by_run_id, create_idempotency_key
                ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)"#,
                params![
                    canvas_id,
                    workspace_id,
                    product_session_id,
                    document.title,
                    CANVAS_INITIAL_VERSION,
                    timestamp,
                    timestamp,
                    provenance.run_id,
                    create_idempotency_key,
                ],
            )
            .map_err(storage_error)?;
            tx.execute(
                r#"INSERT INTO product_canvas_versions(
                    canvas_id, version, document_json, change_summary,
                    created_by_run_id, created_by_call_id, created_at
                ) VALUES (?1,?2,?3,?4,?5,?6,?7)"#,
                params![
                    canvas_id,
                    CANVAS_INITIAL_VERSION,
                    document_json,
                    CREATE_CHANGE_SUMMARY,
                    provenance.run_id,
                    provenance.call_id,
                    timestamp,
                ],
            )
            .map_err(storage_error)?;
            let response = response_at(&tx, &canvas_id, CANVAS_INITIAL_VERSION)?
                .ok_or_else(|| storage_error("new canvas version could not be read"))?;
            tx.commit().map_err(storage_error)?;
            Ok(response)
        })
        .await
    }

    /// Find the immutable version-1 response for a create idempotency key.
    pub async fn get_create_by_idempotency_key(
        &self,
        create_idempotency_key: String,
    ) -> Result<Option<CanvasResponse>, ProductStoreError> {
        self.with_connection(move |conn| {
            let canvas_id = conn
                .query_row(
                    "SELECT canvas_id FROM product_canvases WHERE create_idempotency_key=?1",
                    [&create_idempotency_key],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            canvas_id
                .map(|canvas_id| response_at(conn, &canvas_id, CANVAS_INITIAL_VERSION))
                .transpose()
                .map(Option::flatten)
        })
        .await
    }

    /// List each canvas in a workspace exactly once, most recently updated first.
    pub async fn list_by_workspace(
        &self,
        workspace_id: String,
    ) -> Result<Vec<CanvasRecord>, ProductStoreError> {
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare(
                    r#"SELECT canvas_id, workspace_id, product_session_id, title,
                              current_version, created_at, updated_at, created_by_run_id
                       FROM product_canvases
                       WHERE workspace_id=?1
                       ORDER BY updated_at DESC, canvas_id ASC"#,
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map([workspace_id], record_from_row)
                .map_err(storage_error)?;
            collect_records(rows)
        })
        .await
    }

    /// List a session's canvases within its expected workspace, without joins.
    pub async fn list_by_session(
        &self,
        workspace_id: String,
        product_session_id: String,
    ) -> Result<Vec<CanvasRecord>, ProductStoreError> {
        self.with_connection(move |conn| {
            let mut statement = conn
                .prepare(
                    r#"SELECT canvas_id, workspace_id, product_session_id, title,
                              current_version, created_at, updated_at, created_by_run_id
                       FROM product_canvases
                       WHERE workspace_id=?1 AND product_session_id=?2
                       ORDER BY updated_at DESC, canvas_id ASC"#,
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map(params![workspace_id, product_session_id], record_from_row)
                .map_err(storage_error)?;
            collect_records(rows)
        })
        .await
    }

    /// Read and validate the current immutable document snapshot.
    pub async fn get_current(
        &self,
        canvas_id: String,
    ) -> Result<Option<CanvasResponse>, ProductStoreError> {
        self.with_connection(move |conn| {
            let Some(version) = current_version(conn, &canvas_id)? else {
                return Ok(None);
            };
            response_at(conn, &canvas_id, version)
        })
        .await
    }

    /// Read and validate any retained document version.
    pub async fn get_version(
        &self,
        canvas_id: String,
        version: u64,
    ) -> Result<Option<CanvasResponse>, ProductStoreError> {
        self.with_connection(move |conn| response_at(conn, &canvas_id, version))
            .await
    }

    /// Find one snapshot through the `(canvas_id, created_by_call_id)` index.
    pub async fn get_version_by_call_id(
        &self,
        canvas_id: String,
        call_id: String,
    ) -> Result<Option<CanvasResponse>, ProductStoreError> {
        self.with_connection(move |conn| response_by_call_id(conn, &canvas_id, &call_id))
            .await
    }

    /// Return a capped first page for compatibility. Use
    /// [`CanvasStore::list_versions_page`] to observe and traverse additional history.
    pub async fn list_versions(
        &self,
        canvas_id: String,
    ) -> Result<Vec<CanvasVersionMetadata>, ProductStoreError> {
        let page = self
            .list_versions_page(canvas_id, None, CANVAS_VERSION_DEFAULT_PAGE_LIMIT)
            .await?;
        Ok(page.versions)
    }

    /// List at most `limit` metadata rows newest first using a keyset cursor.
    ///
    /// The opaque cursor is the last returned version from the prior page. The
    /// query fetches one extra row so `has_more` and `next_cursor` are exact.
    pub async fn list_versions_page(
        &self,
        canvas_id: String,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<CanvasVersionPage, ProductStoreError> {
        self.with_connection(move |conn| {
            if limit == 0 || limit > CANVAS_VERSION_MAX_PAGE_LIMIT {
                return Err(invalid(format!(
                    "canvas version page limit must be 1..={CANVAS_VERSION_MAX_PAGE_LIMIT}"
                )));
            }
            let before_version = cursor
                .map(|cursor| {
                    cursor
                        .parse::<u64>()
                        .ok()
                        .filter(|version| *version > 0)
                        .ok_or_else(|| invalid("invalid canvas version cursor"))
                })
                .transpose()?;
            let query_limit = i64::try_from(limit + 1)
                .map_err(|_| invalid("canvas version page limit is too large"))?;
            let mut versions = Vec::with_capacity(limit + 1);
            if let Some(before_version) = before_version {
                let mut statement = conn
                    .prepare(
                        r#"SELECT canvas_id, version, change_summary, created_by_run_id,
                                  created_by_call_id, created_at
                           FROM product_canvas_versions
                           WHERE canvas_id=?1 AND version<?2
                           ORDER BY version DESC LIMIT ?3"#,
                    )
                    .map_err(storage_error)?;
                let rows = statement
                    .query_map(
                        params![canvas_id, before_version, query_limit],
                        version_from_row,
                    )
                    .map_err(storage_error)?;
                for row in rows {
                    versions.push(row.map_err(storage_error)?);
                }
            } else {
                let mut statement = conn
                    .prepare(
                        r#"SELECT canvas_id, version, change_summary, created_by_run_id,
                                  created_by_call_id, created_at
                           FROM product_canvas_versions
                           WHERE canvas_id=?1
                           ORDER BY version DESC LIMIT ?2"#,
                    )
                    .map_err(storage_error)?;
                let rows = statement
                    .query_map(params![canvas_id, query_limit], version_from_row)
                    .map_err(storage_error)?;
                for row in rows {
                    versions.push(row.map_err(storage_error)?);
                }
            }
            let has_more = versions.len() > limit;
            if has_more {
                versions.truncate(limit);
            }
            let next_cursor = if has_more {
                versions.last().map(|version| version.version.to_string())
            } else {
                None
            };
            Ok(CanvasVersionPage {
                versions,
                next_cursor,
                has_more,
            })
        })
        .await
    }

    /// Apply a base-version CAS and append one complete immutable snapshot.
    ///
    /// A repeated non-empty call ID replays only when the mutation, summary, run,
    /// and resulting document all match the originally recorded request.
    pub async fn apply(
        &self,
        canvas_id: String,
        mutation: CanvasMutation,
        change_summary: String,
        provenance: CanvasProvenance,
    ) -> Result<CanvasResponse, ProductStoreError> {
        self.with_connection(move |conn| {
            validate_required("canvas_id", &canvas_id, MAX_STORE_ID_BYTES)?;
            validate_required(
                "change_summary",
                &change_summary,
                MAX_CHANGE_SUMMARY_BYTES,
            )?;
            validate_provenance(&provenance)?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage_error)?;

            if let Some(replayed) = replay_apply(
                &tx,
                &canvas_id,
                &mutation,
                &change_summary,
                &provenance,
            )? {
                return Ok(replayed);
            }

            let current_version = current_version(&tx, &canvas_id)?.ok_or_else(not_found)?;
            if mutation.base_version != current_version {
                return Err(revision_conflict(
                    "canvas base version does not match the stored current version",
                ));
            }
            let current = response_at(&tx, &canvas_id, current_version)?
                .ok_or_else(|| storage_error("canvas current version has no snapshot"))?;
            let max_version: u64 = tx
                .query_row(
                    "SELECT COALESCE(MAX(version),0) FROM product_canvas_versions WHERE canvas_id=?1",
                    [&canvas_id],
                    |row| row.get(0),
                )
                .map_err(storage_error)?;
            if max_version != current_version {
                return Err(storage_error(
                    "canvas current version is not the highest stored version",
                ));
            }

            let next = mutation
                .apply(&current.document, current_version)
                .map_err(canvas_input_error)?;
            if next.version != current_version + 1 {
                return Err(storage_error("canvas mutation did not advance by one version"));
            }
            let document_json = serialize_document(&next)?;
            let timestamp = now();
            let changed = tx
                .execute(
                    r#"UPDATE product_canvases
                       SET title=?2, current_version=?3, updated_at=?4
                       WHERE canvas_id=?1 AND current_version=?5"#,
                    params![
                        canvas_id,
                        next.title,
                        next.version,
                        timestamp,
                        current_version,
                    ],
                )
                .map_err(storage_error)?;
            if changed != 1 {
                return Err(revision_conflict(
                    "canvas changed concurrently; reload before applying the mutation",
                ));
            }
            tx.execute(
                r#"INSERT INTO product_canvas_versions(
                    canvas_id, version, document_json, change_summary,
                    created_by_run_id, created_by_call_id, created_at
                ) VALUES (?1,?2,?3,?4,?5,?6,?7)"#,
                params![
                    canvas_id,
                    next.version,
                    document_json,
                    change_summary,
                    provenance.run_id,
                    provenance.call_id,
                    timestamp,
                ],
            )
            .map_err(storage_error)?;
            let response = response_at(&tx, &canvas_id, next.version)?
                .ok_or_else(|| storage_error("new canvas mutation could not be read"))?;
            tx.commit().map_err(storage_error)?;
            Ok(response)
        })
        .await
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
                "canvas database task failed",
            )
        })?
    }
}

fn validate_create_input(
    canvas_id: &str,
    workspace_id: &str,
    product_session_id: &str,
    document: &CanvasDocument,
    create_idempotency_key: &str,
    provenance: &CanvasProvenance,
) -> Result<(), ProductStoreError> {
    validate_required("canvas_id", canvas_id, MAX_STORE_ID_BYTES)?;
    validate_required("workspace_id", workspace_id, MAX_STORE_ID_BYTES)?;
    validate_required("product_session_id", product_session_id, MAX_STORE_ID_BYTES)?;
    validate_required(
        "create_idempotency_key",
        create_idempotency_key,
        MAX_IDEMPOTENCY_KEY_BYTES,
    )?;
    validate_provenance(provenance)?;
    document.validate().map_err(canvas_input_error)?;
    if document.version != CANVAS_INITIAL_VERSION {
        return Err(invalid("a new canvas document must have version 1"));
    }
    Ok(())
}

fn validate_provenance(provenance: &CanvasProvenance) -> Result<(), ProductStoreError> {
    if let Some(run_id) = &provenance.run_id {
        validate_required("run_id", run_id, MAX_STORE_ID_BYTES)?;
    }
    if let Some(call_id) = &provenance.call_id {
        validate_required("call_id", call_id, MAX_STORE_ID_BYTES)?;
    }
    Ok(())
}

fn validate_required(field: &str, value: &str, max_bytes: usize) -> Result<(), ProductStoreError> {
    if value.trim().is_empty() || value.len() > max_bytes {
        return Err(invalid(format!(
            "{field} must contain 1..={max_bytes} bytes"
        )));
    }
    Ok(())
}

fn serialize_document(document: &CanvasDocument) -> Result<String, ProductStoreError> {
    document.validate().map_err(canvas_input_error)?;
    serde_json::to_string(document).map_err(storage_error)
}

fn current_version(conn: &Connection, canvas_id: &str) -> Result<Option<u64>, ProductStoreError> {
    conn.query_row(
        "SELECT current_version FROM product_canvases WHERE canvas_id=?1",
        [canvas_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(storage_error)
}

struct RawCanvasResponse {
    canvas_id: String,
    workspace_id: String,
    product_session_id: String,
    title: String,
    current_version: u64,
    canvas_created_at: String,
    updated_at: String,
    canvas_created_by_run_id: Option<String>,
    version: u64,
    document_json: String,
    change_summary: String,
    created_by_run_id: Option<String>,
    created_by_call_id: Option<String>,
    version_created_at: String,
}

fn response_at(
    conn: &Connection,
    canvas_id: &str,
    version: u64,
) -> Result<Option<CanvasResponse>, ProductStoreError> {
    let raw = conn
        .query_row(
            r#"SELECT c.canvas_id, c.workspace_id, c.product_session_id, c.title,
                      c.current_version, c.created_at, c.updated_at, c.created_by_run_id,
                      v.version, v.document_json, v.change_summary, v.created_by_run_id,
                      v.created_by_call_id, v.created_at
               FROM product_canvases c
               JOIN product_canvas_versions v
                 ON v.canvas_id=c.canvas_id AND v.version=?2
               WHERE c.canvas_id=?1"#,
            params![canvas_id, version],
            |row| {
                Ok(RawCanvasResponse {
                    canvas_id: row.get(0)?,
                    workspace_id: row.get(1)?,
                    product_session_id: row.get(2)?,
                    title: row.get(3)?,
                    current_version: row.get(4)?,
                    canvas_created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                    canvas_created_by_run_id: row.get(7)?,
                    version: row.get(8)?,
                    document_json: row.get(9)?,
                    change_summary: row.get(10)?,
                    created_by_run_id: row.get(11)?,
                    created_by_call_id: row.get(12)?,
                    version_created_at: row.get(13)?,
                })
            },
        )
        .optional()
        .map_err(storage_error)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let document: CanvasDocument =
        serde_json::from_str(&raw.document_json).map_err(storage_error)?;
    document.validate().map_err(storage_error)?;
    if document.version != raw.version {
        return Err(storage_error(
            "canvas document version differs from its snapshot metadata",
        ));
    }
    if raw.version == raw.current_version && document.title != raw.title {
        return Err(storage_error(
            "canvas current title differs from its current document",
        ));
    }
    Ok(Some(CanvasResponse {
        canvas: CanvasRecord {
            canvas_id: raw.canvas_id.clone(),
            workspace_id: raw.workspace_id,
            product_session_id: raw.product_session_id,
            title: raw.title,
            current_version: raw.current_version,
            created_at: raw.canvas_created_at,
            updated_at: raw.updated_at,
            created_by_run_id: raw.canvas_created_by_run_id,
        },
        version: CanvasVersionMetadata {
            canvas_id: raw.canvas_id.clone(),
            version: raw.version,
            change_summary: raw.change_summary,
            created_by_run_id: raw.created_by_run_id,
            created_by_call_id: raw.created_by_call_id,
            created_at: raw.version_created_at,
        },
        document,
    }))
}

fn response_by_call_id(
    conn: &Connection,
    canvas_id: &str,
    call_id: &str,
) -> Result<Option<CanvasResponse>, ProductStoreError> {
    let version = conn
        .query_row(
            "SELECT version FROM product_canvas_versions WHERE canvas_id=?1 AND created_by_call_id=?2",
            params![canvas_id, call_id],
            |row| row.get::<_, u64>(0),
        )
        .optional()
        .map_err(storage_error)?;
    version
        .map(|version| response_at(conn, canvas_id, version))
        .transpose()
        .map(Option::flatten)
}

fn replay_apply(
    conn: &Connection,
    canvas_id: &str,
    mutation: &CanvasMutation,
    change_summary: &str,
    provenance: &CanvasProvenance,
) -> Result<Option<CanvasResponse>, ProductStoreError> {
    let Some(call_id) = provenance.call_id.as_deref() else {
        return Ok(None);
    };
    let Some(response) = response_by_call_id(conn, canvas_id, call_id)? else {
        return Ok(None);
    };
    let existing_version = response.version.version;
    let provenance_matches = response.version.change_summary == change_summary
        && response.version.created_by_run_id.as_deref() == provenance.run_id.as_deref();
    if !provenance_matches || mutation.base_version.checked_add(1) != Some(existing_version) {
        return Err(idempotency_conflict(
            "canvas call id was already used for a different mutation",
        ));
    }
    let previous = response_at(conn, canvas_id, mutation.base_version)?
        .ok_or_else(|| storage_error("canvas replay base version is missing"))?;
    let expected = mutation
        .apply(&previous.document, mutation.base_version)
        .map_err(|_| idempotency_conflict("canvas call id does not match the recorded mutation"))?;
    if expected != response.document {
        return Err(idempotency_conflict(
            "canvas call id was already used for different document content",
        ));
    }
    Ok(Some(response))
}

fn record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CanvasRecord> {
    Ok(CanvasRecord {
        canvas_id: row.get(0)?,
        workspace_id: row.get(1)?,
        product_session_id: row.get(2)?,
        title: row.get(3)?,
        current_version: row.get(4)?,
        created_at: row.get(5)?,
        updated_at: row.get(6)?,
        created_by_run_id: row.get(7)?,
    })
}

fn version_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CanvasVersionMetadata> {
    Ok(CanvasVersionMetadata {
        canvas_id: row.get(0)?,
        version: row.get(1)?,
        change_summary: row.get(2)?,
        created_by_run_id: row.get(3)?,
        created_by_call_id: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn collect_records(
    rows: rusqlite::MappedRows<
        '_,
        impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<CanvasRecord>,
    >,
) -> Result<Vec<CanvasRecord>, ProductStoreError> {
    let mut records = Vec::new();
    for row in rows {
        records.push(row.map_err(storage_error)?);
    }
    Ok(records)
}

fn canvas_input_error(error: CanvasError) -> ProductStoreError {
    let code = match error {
        CanvasError::VersionMismatch { .. }
        | CanvasError::CurrentVersionMismatch { .. }
        | CanvasError::VersionOverflow { .. } => ProductErrorCode::ProductRevisionConflict,
        _ => ProductErrorCode::ProductInvalidInput,
    };
    ProductStoreError::new(code, error.to_string())
}

fn invalid(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductInvalidInput, message)
}

fn not_found() -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductNotFound, "canvas not found")
}

fn revision_conflict(message: &str) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductRevisionConflict, message)
}

fn idempotency_conflict(message: &str) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductControlConflict, message)
}

fn storage_error(error: impl std::fmt::Display) -> ProductStoreError {
    tracing::warn!("canvas store database error: {error}");
    ProductStoreError::new(
        ProductErrorCode::ProductStorageFailure,
        "canvas store operation failed",
    )
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::canvas::{CanvasBlock, CanvasTextFormat};

    fn document(title: &str) -> CanvasDocument {
        CanvasDocument::try_new(
            title,
            Some("store test".to_owned()),
            vec![text_block("initial")],
            Vec::new(),
        )
        .unwrap()
    }

    fn text_block(id: &str) -> CanvasBlock {
        CanvasBlock::Text {
            id: id.to_owned(),
            format: CanvasTextFormat::Plain,
            text: format!("Text for {id}"),
        }
    }

    fn provenance(run_id: &str, call_id: &str) -> CanvasProvenance {
        CanvasProvenance {
            run_id: Some(run_id.to_owned()),
            call_id: Some(call_id.to_owned()),
        }
    }

    fn fixture() -> (tempfile::TempDir, CanvasStore) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("product.sqlite");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE product_canvases(
                    canvas_id TEXT PRIMARY KEY,
                    workspace_id TEXT NOT NULL,
                    product_session_id TEXT NOT NULL,
                    title TEXT NOT NULL,
                    current_version INTEGER NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    created_by_run_id TEXT,
                    create_idempotency_key TEXT NOT NULL UNIQUE
                );
                CREATE TABLE product_canvas_versions(
                    canvas_id TEXT NOT NULL,
                    version INTEGER NOT NULL,
                    document_json TEXT NOT NULL,
                    change_summary TEXT NOT NULL,
                    created_by_run_id TEXT,
                    created_by_call_id TEXT,
                    created_at TEXT NOT NULL,
                    PRIMARY KEY(canvas_id, version)
                );
                CREATE UNIQUE INDEX idx_product_canvas_versions_call
                    ON product_canvas_versions(canvas_id, created_by_call_id)
                    WHERE created_by_call_id IS NOT NULL;
                "#,
            )
            .unwrap();
        (temp, CanvasStore::new(path))
    }

    #[tokio::test]
    async fn create_list_update_cas_replay_and_versions_survive_reopen() {
        let (temp, store) = fixture();
        let created = store
            .create(
                "canvas-1".to_owned(),
                "workspace".to_owned(),
                "session-1".to_owned(),
                document("Initial"),
                "create-1".to_owned(),
                provenance("run-1", "call-1"),
            )
            .await
            .unwrap();
        assert_eq!(created.document.version, 1);
        assert_eq!(created.version.change_summary, CREATE_CHANGE_SUMMARY);

        let replayed = store
            .create(
                "canvas-1".to_owned(),
                "workspace".to_owned(),
                "session-1".to_owned(),
                document("Initial"),
                "create-1".to_owned(),
                provenance("run-1", "call-1"),
            )
            .await
            .unwrap();
        assert_eq!(replayed, created);

        let conflict = store
            .create(
                "canvas-1".to_owned(),
                "workspace".to_owned(),
                "session-1".to_owned(),
                document("Different"),
                "create-1".to_owned(),
                provenance("run-1", "call-1"),
            )
            .await
            .unwrap_err();
        assert_eq!(conflict.code, ProductErrorCode::ProductControlConflict);

        for (canvas_id, session_id, key) in [
            ("canvas-2", "session-1", "create-2"),
            ("canvas-3", "session-2", "create-3"),
        ] {
            store
                .create(
                    canvas_id.to_owned(),
                    "workspace".to_owned(),
                    session_id.to_owned(),
                    document(canvas_id),
                    key.to_owned(),
                    CanvasProvenance::default(),
                )
                .await
                .unwrap();
        }
        let session_ids: BTreeSet<String> = store
            .list_by_session("workspace".to_owned(), "session-1".to_owned())
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.canvas_id)
            .collect();
        assert_eq!(
            session_ids,
            BTreeSet::from(["canvas-1".to_owned(), "canvas-2".to_owned()])
        );
        assert_eq!(
            store
                .list_by_workspace("workspace".to_owned())
                .await
                .unwrap()
                .len(),
            3
        );

        let mut add = CanvasMutation::new(1);
        add.add_blocks.push(text_block("added"));
        let updated = store
            .apply(
                "canvas-1".to_owned(),
                add.clone(),
                "Add a text block".to_owned(),
                provenance("run-2", "call-2"),
            )
            .await
            .unwrap();
        assert_eq!(updated.document.version, 2);
        assert_eq!(updated.canvas.current_version, 2);
        assert_eq!(updated.document.blocks.len(), 2);
        assert_eq!(
            store
                .get_version_by_call_id("canvas-1".to_owned(), "call-2".to_owned())
                .await
                .unwrap(),
            Some(updated.clone())
        );
        assert_eq!(
            store
                .get_create_by_idempotency_key("create-1".to_owned())
                .await
                .unwrap()
                .unwrap()
                .document,
            created.document.clone()
        );

        let update_replay = store
            .apply(
                "canvas-1".to_owned(),
                add,
                "Add a text block".to_owned(),
                provenance("run-2", "call-2"),
            )
            .await
            .unwrap();
        assert_eq!(update_replay, updated);

        let stale = store
            .apply(
                "canvas-1".to_owned(),
                CanvasMutation::new(1),
                "Stale write".to_owned(),
                provenance("run-3", "call-stale"),
            )
            .await
            .unwrap_err();
        assert_eq!(stale.code, ProductErrorCode::ProductRevisionConflict);
        assert_eq!(
            store
                .get_current("canvas-1".to_owned())
                .await
                .unwrap()
                .unwrap()
                .document
                .version,
            2
        );

        let mut next = CanvasMutation::new(2);
        next.title = Some("Current".to_owned());
        next.remove_block_ids.push("initial".to_owned());
        let current = store
            .apply(
                "canvas-1".to_owned(),
                next,
                "Remove old introduction".to_owned(),
                provenance("run-3", "call-3"),
            )
            .await
            .unwrap();
        assert_eq!(current.document.version, 3);
        assert_eq!(current.document.title, "Current");
        assert_eq!(current.document.blocks[0].id(), "added");

        let first_page = store
            .list_versions_page("canvas-1".to_owned(), None, 2)
            .await
            .unwrap();
        assert_eq!(
            first_page
                .versions
                .iter()
                .map(|version| version.version)
                .collect::<Vec<_>>(),
            [3, 2]
        );
        assert!(first_page.has_more);
        assert_eq!(first_page.next_cursor.as_deref(), Some("2"));
        let last_page = store
            .list_versions_page("canvas-1".to_owned(), first_page.next_cursor, 2)
            .await
            .unwrap();
        assert_eq!(last_page.versions.len(), 1);
        assert_eq!(last_page.versions[0].version, 1);
        assert!(!last_page.has_more);
        assert_eq!(last_page.next_cursor, None);
        for invalid_limit in [0, CANVAS_VERSION_MAX_PAGE_LIMIT + 1] {
            assert_eq!(
                store
                    .list_versions_page("canvas-1".to_owned(), None, invalid_limit)
                    .await
                    .unwrap_err()
                    .code,
                ProductErrorCode::ProductInvalidInput
            );
        }
        assert_eq!(
            store
                .list_versions_page("canvas-1".to_owned(), Some("bad".to_owned()), 2)
                .await
                .unwrap_err()
                .code,
            ProductErrorCode::ProductInvalidInput
        );

        let reopened = CanvasStore::new(temp.path().join("product.sqlite"));
        assert_eq!(
            reopened
                .get_current("canvas-1".to_owned())
                .await
                .unwrap()
                .unwrap(),
            current
        );
        assert_eq!(
            reopened
                .get_version("canvas-1".to_owned(), 1)
                .await
                .unwrap()
                .unwrap()
                .document,
            created.document
        );
        assert_eq!(
            reopened
                .get_version("canvas-1".to_owned(), 2)
                .await
                .unwrap()
                .unwrap()
                .document,
            updated.document
        );
        let versions = reopened.list_versions("canvas-1".to_owned()).await.unwrap();
        assert_eq!(
            versions
                .iter()
                .map(|version| version.version)
                .collect::<Vec<_>>(),
            [3, 2, 1]
        );
        assert_eq!(versions[1].created_by_call_id.as_deref(), Some("call-2"));
        assert_eq!(versions[0].change_summary, "Remove old introduction");

        let connection = Connection::open(temp.path().join("product.sqlite")).unwrap();
        let count: u64 = connection
            .query_row(
                "SELECT COUNT(*) FROM product_canvas_versions WHERE canvas_id='canvas-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 3);
        let current_version: u64 = connection
            .query_row(
                "SELECT current_version FROM product_canvases WHERE canvas_id='canvas-1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(current_version, 3);
    }

    #[tokio::test]
    async fn documents_are_validated_before_write_and_after_read() {
        let (temp, store) = fixture();
        let mut invalid_document = document("Invalid");
        invalid_document.title.clear();
        let error = store
            .create(
                "invalid".to_owned(),
                "workspace".to_owned(),
                "session".to_owned(),
                invalid_document,
                "invalid-create".to_owned(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductInvalidInput);

        store
            .create(
                "canvas".to_owned(),
                "workspace".to_owned(),
                "session".to_owned(),
                document("Valid"),
                "valid-create".to_owned(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap();
        let connection = Connection::open(temp.path().join("product.sqlite")).unwrap();
        connection
            .execute(
                "UPDATE product_canvas_versions SET document_json='{\"schema_version\":1}' WHERE canvas_id='canvas'",
                [],
            )
            .unwrap();
        drop(connection);

        let error = store.get_current("canvas".to_owned()).await.unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductStorageFailure);
    }

    #[tokio::test]
    async fn call_id_replay_rejects_changed_content() {
        let (_temp, store) = fixture();
        store
            .create(
                "canvas".to_owned(),
                "workspace".to_owned(),
                "session".to_owned(),
                document("Canvas"),
                "create".to_owned(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap();
        let mutation = CanvasMutation::new(1);
        store
            .apply(
                "canvas".to_owned(),
                mutation,
                "First summary".to_owned(),
                provenance("run", "call"),
            )
            .await
            .unwrap();
        let error = store
            .apply(
                "canvas".to_owned(),
                CanvasMutation::new(1),
                "Different summary".to_owned(),
                provenance("run", "call"),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductControlConflict);

        let mut changed = CanvasMutation::new(1);
        changed.title = Some("Changed content".to_owned());
        let error = store
            .apply(
                "canvas".to_owned(),
                changed,
                "First summary".to_owned(),
                provenance("run", "call"),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductControlConflict);
        assert_eq!(
            store
                .list_versions("canvas".to_owned())
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn update_refuses_to_skip_or_overwrite_an_existing_future_version() {
        let (temp, store) = fixture();
        let created = store
            .create(
                "canvas".to_owned(),
                "workspace".to_owned(),
                "session".to_owned(),
                document("Canvas"),
                "create".to_owned(),
                CanvasProvenance::default(),
            )
            .await
            .unwrap();
        let future_document = CanvasMutation::new(1).apply(&created.document, 1).unwrap();
        let future_json = serde_json::to_string(&future_document).unwrap();
        let connection = Connection::open(temp.path().join("product.sqlite")).unwrap();
        connection
            .execute(
                r#"INSERT INTO product_canvas_versions(
                    canvas_id, version, document_json, change_summary, created_at
                ) VALUES ('canvas',2,?1,'Future snapshot','2026-12-04T12:00:00Z')"#,
                [future_json.clone()],
            )
            .unwrap();
        drop(connection);

        let error = store
            .apply(
                "canvas".to_owned(),
                CanvasMutation::new(1),
                "Must not overwrite version 2".to_owned(),
                provenance("run", "new-call"),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ProductErrorCode::ProductStorageFailure);
        let connection = Connection::open(temp.path().join("product.sqlite")).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT current_version FROM product_canvases WHERE canvas_id='canvas'",
                    [],
                    |row| row.get::<_, u64>(0),
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT document_json FROM product_canvas_versions WHERE canvas_id='canvas' AND version=2",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .unwrap(),
            future_json
        );
    }

    #[test]
    fn call_id_lookup_uses_the_partial_unique_index() {
        let (temp, _store) = fixture();
        let connection = Connection::open(temp.path().join("product.sqlite")).unwrap();
        let mut statement = connection
            .prepare(
                "EXPLAIN QUERY PLAN SELECT version FROM product_canvas_versions WHERE canvas_id=?1 AND created_by_call_id=?2",
            )
            .unwrap();
        let details = statement
            .query_map(params!["canvas", "call"], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n");
        assert!(
            details.contains("idx_product_canvas_versions_call"),
            "lookup did not use the call index: {details}"
        );
    }
}
