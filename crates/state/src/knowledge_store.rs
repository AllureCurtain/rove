//! Direct-SQLite persistence for workspace knowledge sources and derived Wiki pages.
//!
//! The store shares the workspace's canonical `state.sqlite` and never opens a
//! sidecar knowledge database. Every public operation crosses a `spawn_blocking`
//! boundary; the optional lifetime guard is retained until that blocking worker
//! finishes, including when its async waiter is cancelled.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use ulid::Ulid;

use crate::knowledge::{
    MAX_WIKI_PAGE_BODY_BYTES, MAX_WIKI_PAGE_KEY_BYTES, MAX_WIKI_PAGE_SOURCES,
    MAX_WIKI_SEARCH_FILTERS, WikiAdjacency, WikiBacklink, WikiError, WikiJob, WikiJobAttempt,
    WikiJobDetail, WikiJobItem, WikiJobStatus, WikiLink, WikiNavigationSection, WikiPage,
    WikiPageInput, WikiReadRequest, WikiSearchQuery, WikiSource, WikiSourceFormat, WikiSourceGroup,
    WikiSourceMediaKind, WikiSourceStatus, WikiSourceStorageKind, build_wiki_navigation,
    new_wiki_page_id, validate_bounded_count, validate_page_id, validate_page_key,
    validate_page_path, validate_unique_page_keys, validate_workspace_relative_path, wiki_sha256,
};
use crate::state::index::StateIndex;

pub const WIKI_STORAGE_FAILURE: &str = "wiki_storage_failure";
pub const WIKI_STORE_NOT_FOUND: &str = "wiki_store_not_found";
pub const WIKI_SOURCE_NOT_FOUND: &str = "wiki_source_not_found";
pub const WIKI_PAGE_NOT_FOUND: &str = "wiki_page_not_found";
pub const WIKI_JOB_NOT_FOUND: &str = "wiki_job_not_found";
pub const WIKI_JOB_ITEM_NOT_FOUND: &str = "wiki_job_item_not_found";
pub const WIKI_REVISION_CONFLICT: &str = "wiki_revision_conflict";
pub const WIKI_JOB_STATE_CONFLICT: &str = "wiki_job_state_conflict";
pub const WIKI_CORRUPT_ROW: &str = "wiki_corrupt_row";
pub const WIKI_INVALID_SOURCE: &str = "wiki_invalid_source";
pub const WIKI_INVALID_JOB_REQUEST: &str = "wiki_invalid_job_request";
pub const WIKI_WORKSPACE_MISMATCH: &str = "wiki_workspace_mismatch";
pub const WIKI_PROVENANCE_CONFLICT: &str = "wiki_provenance_conflict";
pub const MAX_KNOWLEDGE_WATCH_DIRECTORIES: usize = 64;
pub const MAX_KNOWLEDGE_WATCH_DIRECTORY_PATH_BYTES: usize = crate::knowledge::MAX_WIKI_PATH_BYTES;

const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;
const MAX_SOURCE_BYTES: usize = 64 * 1_048_576;
const MAX_EXTRACTED_TEXT_BYTES: usize = 4 * 1_048_576;
const MAX_LIST_LIMIT: usize = 1_000;
const MAX_JOB_SOURCES: usize = 500;
const MAX_PAGES_PER_SOURCE: usize = 512;
const MAX_SNIPPET_CHARS: usize = 512;
pub const MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE: usize = 128;
const SOURCE_SELECT: &str = r#"
    SELECT source_id, workspace_id, group_name, display_name, path, format, media_kind,
           storage_kind, sha256, byte_size, current_revision, current_hash,
           processed_revision, processed_hash, status, parser, error_code, error_message,
           created_at, updated_at, processed_at
    FROM knowledge_sources
"#;
const PAGE_SELECT: &str = r#"
    SELECT page_id, page_key, logical_path, title, summary, body, metadata_json,
           revision, created_at, updated_at
    FROM knowledge_pages
"#;

pub type WikiStoreResult<T> = Result<T, WikiError>;

/// Common metadata for a managed import or linked workspace source.
#[derive(Debug, Clone)]
pub struct WikiSourceDescription {
    pub workspace_id: String,
    pub group_name: String,
    pub display_name: String,
    pub path: String,
    pub format: WikiSourceFormat,
    pub media_kind: WikiSourceMediaKind,
}

/// A new source whose original bytes live in the canonical state database.
#[derive(Debug, Clone)]
pub struct WikiManagedSourceImport {
    pub source: WikiSourceDescription,
    pub bytes: Vec<u8>,
}

/// A new external workspace file. The store records metadata but never reads,
/// writes, or deletes the linked path.
#[derive(Debug, Clone)]
pub struct WikiLinkedSourceImport {
    pub source: WikiSourceDescription,
    pub workspace_path: String,
    pub fingerprint: WikiSourceFingerprint,
}

/// Server-observed content identity for a linked source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiSourceFingerprint {
    pub sha256: String,
    pub byte_size: u64,
    pub current_hash: String,
}

/// Metadata-only source changes. Content changes use replace or fingerprint APIs.
#[derive(Debug, Clone, Default)]
pub struct WikiSourceUpdate {
    pub group_name: Option<String>,
    pub display_name: Option<String>,
    pub path: Option<String>,
}

/// Explicit extracted-text cache state and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WikiExtractionStatus {
    Pending,
    Ready,
    Error,
}

impl WikiExtractionStatus {
    fn parse(value: &str) -> WikiStoreResult<Self> {
        match value {
            "pending" => Ok(Self::Pending),
            "ready" => Ok(Self::Ready),
            "error" => Ok(Self::Error),
            _ => Err(corrupt("unknown extracted-text status")),
        }
    }
}

/// One source's extracted text cache entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiSourceText {
    pub source_id: String,
    pub source_hash: String,
    pub source_revision: u64,
    pub text: Option<String>,
    pub status: WikiExtractionStatus,
    pub parser: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Bounded source selection for a new processing batch.
#[derive(Debug, Clone)]
pub struct WikiProcessingJobRequest {
    pub workspace_id: String,
    pub group_name: Option<String>,
    pub source_ids: Vec<String>,
    pub limit: usize,
}

impl WikiProcessingJobRequest {
    pub fn new(workspace_id: impl Into<String>) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            group_name: None,
            source_ids: Vec::new(),
            limit: MAX_JOB_SOURCES,
        }
    }
}

/// Result of applying one source's complete derived page set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WikiApplyOutcome {
    Applied,
    AlreadyDone,
    /// The source changed or was deleted after the job pinned its fingerprint.
    Stale,
    /// Another job already completed this exact source fingerprint.
    Superseded,
}

/// Counts changed by startup recovery.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WikiRecovery {
    pub jobs: usize,
    pub attempts: usize,
    pub items: usize,
}

/// One bounded full-text or tag/provenance search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiSearchHit {
    pub page: WikiPage,
    pub snippet: String,
}

/// Independent key cursors for the three adjacency directions. A cursor is the
/// last stable target/source key from the previous page.
#[derive(Debug, Clone)]
pub struct WikiAdjacencyPageRequest {
    pub page_key: String,
    pub outgoing_after: Option<String>,
    pub unresolved_outgoing_after: Option<String>,
    pub backlinks_after: Option<String>,
    pub limit: usize,
}

impl WikiAdjacencyPageRequest {
    pub fn new(page_key: impl Into<String>) -> Self {
        Self {
            page_key: page_key.into(),
            outgoing_after: None,
            unresolved_outgoing_after: None,
            backlinks_after: None,
            limit: MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE,
        }
    }
}

/// One adjacency page plus the cursors that produce its successors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiAdjacencyPage {
    pub adjacency: WikiAdjacency,
    pub next_outgoing: Option<String>,
    pub next_unresolved_outgoing: Option<String>,
    pub next_backlink: Option<String>,
}

#[derive(Clone)]
pub struct KnowledgeStore {
    path: PathBuf,
    busy_timeout_ms: u64,
    lifetime_guard: Option<Arc<dyn fmt::Debug + Send + Sync>>,
}

impl fmt::Debug for KnowledgeStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KnowledgeStore")
            .field("path", &self.path)
            .field("busy_timeout_ms", &self.busy_timeout_ms)
            .field("has_lifetime_guard", &self.lifetime_guard.is_some())
            .finish()
    }
}

impl KnowledgeStore {
    /// Pin the store to an existing canonical state database. This constructor
    /// does not create the file; initialize [`StateIndex`] first for a new
    /// workspace, then this store can apply later additive migrations.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
            lifetime_guard: None,
        }
    }

    pub fn from_state_index(index: &StateIndex) -> Self {
        Self {
            path: index.path().to_path_buf(),
            busy_timeout_ms: index.busy_timeout_ms(),
            lifetime_guard: None,
        }
    }

    pub fn with_busy_timeout(mut self, busy_timeout_ms: u64) -> Self {
        self.busy_timeout_ms = busy_timeout_ms;
        self
    }

    pub fn with_lifetime_guard(mut self, guard: Arc<dyn fmt::Debug + Send + Sync>) -> Self {
        self.lifetime_guard = Some(guard);
        self
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn initialize(&self) -> WikiStoreResult<()> {
        self.with_connection(|_| Ok(())).await
    }

    /// Bind this canonical state database to exactly one workspace root. A
    /// reopened root may rekey its ProductWorkspaceId; a different root is
    /// refused before any knowledge source or graph operation should proceed.
    pub async fn bind_workspace(
        &self,
        workspace_id: &str,
        canonical_root: &str,
    ) -> WikiStoreResult<()> {
        let workspace_id = workspace_id.to_string();
        let canonical_root = canonical_root.to_string();
        self.with_connection(move |connection| {
            bind_workspace_in(connection, &workspace_id, &canonical_root)
        })
        .await
    }

    /// Synchronous constructor/startup counterpart to [`Self::bind_workspace`].
    pub fn bind_workspace_blocking(
        &self,
        workspace_id: &str,
        canonical_root: &str,
    ) -> WikiStoreResult<()> {
        let mut connection = self.open_connection()?;
        bind_workspace_in(&mut connection, workspace_id, canonical_root)
    }

    async fn with_connection<T, F>(&self, operation: F) -> WikiStoreResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> WikiStoreResult<T> + Send + 'static,
    {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            // The cloned store retains the host's lifetime guard until the
            // blocking worker finishes, even if its async waiter is cancelled.
            let mut connection = store.open_connection()?;
            operation(&mut connection)
        })
        .await
        .map_err(|error| storage_error(format!("knowledge database task failed: {error}")))?
    }

    fn open_connection(&self) -> WikiStoreResult<Connection> {
        let metadata = std::fs::symlink_metadata(&self.path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                WikiError::new(
                    WIKI_STORE_NOT_FOUND,
                    format!(
                        "canonical state database does not exist: {}",
                        self.path.display()
                    ),
                )
            } else {
                storage_error(error)
            }
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(WikiError::new(
                WIKI_STORE_NOT_FOUND,
                "canonical state database must be a regular, non-symlink file",
            ));
        }
        let state_dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        StateIndex::with_path(state_dir, self.path.clone(), self.busy_timeout_ms)
            .initialize()
            .map_err(storage_error)?;
        let connection = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(storage_error)?;
        connection
            .busy_timeout(Duration::from_millis(self.busy_timeout_ms))
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(storage_error)?;
        connection
            .pragma_update(None, "synchronous", "NORMAL")
            .map_err(storage_error)?;
        Ok(connection)
    }

    /// Return the explicit discovery allowlist, sorted by normalized path.
    /// Empty means discovery is disabled; this store never scans the workspace.
    pub async fn list_watch_directories(&self) -> WikiStoreResult<Vec<String>> {
        self.with_connection(|connection| load_watch_directories(connection))
            .await
    }

    /// Transactionally replace the complete discovery allowlist. Paths are
    /// validated, deduplicated, and sorted; retained entries keep created_at.
    pub async fn set_watch_directories(&self, paths: Vec<String>) -> WikiStoreResult<Vec<String>> {
        self.with_connection(move |connection| {
            let paths = normalize_watch_directories(paths)?;
            let transaction = immediate_transaction(connection)?;
            let current = load_watch_directories(&transaction)?;
            if current == paths {
                transaction.commit().map_err(storage_error)?;
                return Ok(current);
            }
            let desired = paths.iter().map(String::as_str).collect::<BTreeSet<_>>();
            for existing in &current {
                if !desired.contains(existing.as_str()) {
                    transaction
                        .execute(
                            "DELETE FROM knowledge_watch_directories WHERE path = ?1",
                            params![existing],
                        )
                        .map_err(storage_error)?;
                }
            }
            let now = now_text();
            for path in &paths {
                transaction
                    .execute(
                        r#"
                    INSERT OR IGNORE INTO knowledge_watch_directories(path, created_at)
                    VALUES (?1, ?2)
                    "#,
                        params![path, now],
                    )
                    .map_err(storage_error)?;
            }
            let stored = load_watch_directories(&transaction)?;
            transaction.commit().map_err(storage_error)?;
            Ok(stored)
        })
        .await
    }

    pub async fn upsert_source_group(
        &self,
        workspace_id: &str,
        group_name: &str,
        display_name: &str,
    ) -> WikiStoreResult<WikiSourceGroup> {
        let workspace_id = workspace_id.to_string();
        let group_name = group_name.to_string();
        let display_name = display_name.to_string();
        self.with_connection(move |connection| {
            validate_named_text("workspace ID", &workspace_id, MAX_WIKI_PAGE_KEY_BYTES)?;
            validate_named_text("group name", &group_name, MAX_WIKI_PAGE_KEY_BYTES)?;
            validate_named_text("group display name", &display_name, 256)?;
            let now = now_text();
            connection
                .execute(
                    r#"
                INSERT INTO knowledge_source_groups(
                    workspace_id, group_name, display_name, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?4)
                ON CONFLICT(workspace_id, group_name) DO UPDATE SET
                    display_name = excluded.display_name,
                    updated_at = excluded.updated_at
                "#,
                    params![workspace_id, group_name, display_name, now],
                )
                .map_err(storage_error)?;
            load_source_group(connection, &workspace_id, &group_name)?
                .ok_or_else(|| storage_error("upserted source group is missing"))
        })
        .await
    }

    pub async fn list_source_groups(
        &self,
        workspace_id: &str,
        limit: usize,
    ) -> WikiStoreResult<Vec<WikiSourceGroup>> {
        let workspace_id = workspace_id.to_string();
        self.with_connection(move |connection| {
            validate_named_text("workspace ID", &workspace_id, MAX_WIKI_PAGE_KEY_BYTES)?;
            let limit = validate_list_limit(limit)?;
            let mut statement = connection
                .prepare(
                    r#"
                SELECT workspace_id, group_name, display_name, created_at, updated_at
                FROM knowledge_source_groups
                WHERE workspace_id = ?1
                ORDER BY group_name ASC
                LIMIT ?2
                "#,
                )
                .map_err(storage_error)?;
            let rows = statement
                .query_map(params![workspace_id, limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(storage_error)?;
            rows.map(|row| {
                let (workspace_id, group_name, display_name, created_at, updated_at) =
                    row.map_err(storage_error)?;
                Ok(WikiSourceGroup {
                    workspace_id,
                    group_name,
                    display_name,
                    created_at: parse_time(&created_at)?,
                    updated_at: parse_time(&updated_at)?,
                })
            })
            .collect()
        })
        .await
    }

    pub async fn import_source(
        &self,
        input: WikiManagedSourceImport,
    ) -> WikiStoreResult<WikiSource> {
        self.with_connection(move |connection| {
            validate_source_description(&input.source)?;
            validate_source_bytes(&input.bytes)?;
            let transaction = immediate_transaction(connection)?;
            ensure_source_group(
                &transaction,
                &input.source.workspace_id,
                &input.source.group_name,
            )?;
            let now = now_text();
            let source_id = new_id();
            let sha256 = wiki_sha256(&input.bytes);
            let byte_size = u64_to_i64(input.bytes.len() as u64)?;
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_sources(
                    source_id, workspace_id, group_name, display_name, path, format, media_kind,
                    storage_kind, workspace_path, sha256, byte_size, current_hash,
                    current_revision, processed_revision, processed_hash, status, parser,
                    error_code, error_message, created_at, updated_at, processed_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'managed', NULL, ?8, ?9, ?8,
                    1, NULL, NULL, 'pending', '', NULL, NULL, ?10, ?10, NULL
                )
                "#,
                    params![
                        source_id,
                        input.source.workspace_id,
                        input.source.group_name,
                        input.source.display_name,
                        input.source.path,
                        source_format_name(input.source.format),
                        media_kind_name(input.source.media_kind),
                        sha256,
                        byte_size,
                        now,
                    ],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_source_blobs(
                    source_id, bytes, sha256, byte_size, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                "#,
                    params![source_id, input.bytes, sha256, byte_size, now],
                )
                .map_err(storage_error)?;
            insert_pending_text(&transaction, &source_id, &sha256, 1, &now)?;
            let source = load_source(&transaction, &source_id)?
                .ok_or_else(|| storage_error("imported source is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(source)
        })
        .await
    }

    pub async fn link_source(&self, input: WikiLinkedSourceImport) -> WikiStoreResult<WikiSource> {
        self.with_connection(move |connection| {
            validate_source_description(&input.source)?;
            validate_workspace_relative_path(&input.workspace_path)?;
            validate_fingerprint(&input.fingerprint)?;
            let transaction = immediate_transaction(connection)?;
            ensure_source_group(
                &transaction,
                &input.source.workspace_id,
                &input.source.group_name,
            )?;
            let now = now_text();
            let source_id = new_id();
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_sources(
                    source_id, workspace_id, group_name, display_name, path, format, media_kind,
                    storage_kind, workspace_path, sha256, byte_size, current_hash,
                    current_revision, processed_revision, processed_hash, status, parser,
                    error_code, error_message, created_at, updated_at, processed_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'linked', ?8, ?9, ?10, ?11,
                    1, NULL, NULL, 'pending', '', NULL, NULL, ?12, ?12, NULL
                )
                "#,
                    params![
                        source_id,
                        input.source.workspace_id,
                        input.source.group_name,
                        input.source.display_name,
                        input.source.path,
                        source_format_name(input.source.format),
                        media_kind_name(input.source.media_kind),
                        input.workspace_path,
                        input.fingerprint.sha256,
                        u64_to_i64(input.fingerprint.byte_size)?,
                        input.fingerprint.current_hash,
                        now,
                    ],
                )
                .map_err(storage_error)?;
            insert_pending_text(
                &transaction,
                &source_id,
                &input.fingerprint.current_hash,
                1,
                &now,
            )?;
            let source = load_source(&transaction, &source_id)?
                .ok_or_else(|| storage_error("linked source is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(source)
        })
        .await
    }

    pub async fn get_source(&self, source_id: &str) -> WikiStoreResult<Option<WikiSource>> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            load_source(connection, &source_id)
        })
        .await
    }

    pub async fn list_sources(
        &self,
        workspace_id: &str,
        group_name: Option<&str>,
        include_deleted: bool,
        limit: usize,
    ) -> WikiStoreResult<Vec<WikiSource>> {
        let workspace_id = workspace_id.to_string();
        let group_name = group_name.map(str::to_string);
        self.with_connection(move |connection| {
            validate_named_text("workspace ID", &workspace_id, MAX_WIKI_PAGE_KEY_BYTES)?;
            if let Some(group_name) = &group_name {
                validate_named_text("group name", group_name, MAX_WIKI_PAGE_KEY_BYTES)?;
            }
            let limit = validate_list_limit(limit)?;
            let mut statement = connection
                .prepare(&format!(
                    r#"
                {SOURCE_SELECT}
                WHERE workspace_id = ?1
                  AND (?2 IS NULL OR group_name = ?2)
                  AND (?3 OR status <> 'deleted')
                ORDER BY group_name ASC, path ASC, source_id ASC
                LIMIT ?4
                "#
                ))
                .map_err(storage_error)?;
            let rows = statement
                .query_map(
                    params![workspace_id, group_name, include_deleted, limit],
                    source_from_row,
                )
                .map_err(storage_error)?;
            rows.map(|row| row.map_err(storage_error)).collect()
        })
        .await
    }

    pub async fn update_source(
        &self,
        source_id: &str,
        update: WikiSourceUpdate,
    ) -> WikiStoreResult<WikiSource> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            if let Some(group_name) = &update.group_name {
                validate_named_text("group name", group_name, MAX_WIKI_PAGE_KEY_BYTES)?;
            }
            if let Some(display_name) = &update.display_name {
                validate_named_text("source display name", display_name, 256)?;
            }
            if let Some(path) = &update.path {
                validate_workspace_relative_path(path)?;
            }
            let transaction = immediate_transaction(connection)?;
            let current = load_source(&transaction, &source_id)?
                .ok_or_else(|| not_found(WIKI_SOURCE_NOT_FOUND, "source was not found"))?;
            if current.status == WikiSourceStatus::Deleted {
                return Err(conflict("a deleted source cannot be updated"));
            }
            if let Some(group_name) = &update.group_name {
                ensure_source_group(&transaction, &current.workspace_id, group_name)?;
            }
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET group_name = ?2, display_name = ?3, path = ?4, updated_at = ?5
                WHERE source_id = ?1
                "#,
                    params![
                        source_id,
                        update.group_name.unwrap_or(current.group_name),
                        update.display_name.unwrap_or(current.display_name),
                        update.path.unwrap_or(current.path),
                        now_text(),
                    ],
                )
                .map_err(storage_error)?;
            let source = load_source(&transaction, &source_id)?
                .ok_or_else(|| storage_error("updated source is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(source)
        })
        .await
    }

    /// Replace only a managed source's bytes. Identical bytes are a true no-op:
    /// neither the revision nor the processed fingerprint changes.
    pub async fn replace_source(
        &self,
        source_id: &str,
        bytes: Vec<u8>,
    ) -> WikiStoreResult<WikiSource> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            validate_source_bytes(&bytes)?;
            let transaction = immediate_transaction(connection)?;
            let current = load_source(&transaction, &source_id)?
                .ok_or_else(|| not_found(WIKI_SOURCE_NOT_FOUND, "source was not found"))?;
            if current.storage_kind != WikiSourceStorageKind::Managed
                || current.status == WikiSourceStatus::Deleted
            {
                return Err(conflict(
                    "only a live managed source accepts replacement bytes",
                ));
            }
            let sha256 = wiki_sha256(&bytes);
            if current.sha256 == sha256 && current.byte_size == bytes.len() as u64 {
                transaction.commit().map_err(storage_error)?;
                return Ok(current);
            }
            let now = now_text();
            let revision = current.current_revision.saturating_add(1);
            let byte_size = u64_to_i64(bytes.len() as u64)?;
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET sha256 = ?2, byte_size = ?3, current_hash = ?2, current_revision = ?4,
                    processed_hash = NULL, processed_revision = NULL, processed_at = NULL,
                    status = 'pending', parser = '', error_code = NULL, error_message = NULL,
                    updated_at = ?5
                WHERE source_id = ?1
                "#,
                    params![source_id, sha256, byte_size, u64_to_i64(revision)?, now],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_source_blobs(
                    source_id, bytes, sha256, byte_size, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                ON CONFLICT(source_id) DO UPDATE SET
                    bytes = excluded.bytes, sha256 = excluded.sha256,
                    byte_size = excluded.byte_size, updated_at = excluded.updated_at
                "#,
                    params![source_id, bytes, sha256, byte_size, now],
                )
                .map_err(storage_error)?;
            insert_pending_text(&transaction, &source_id, &sha256, revision, &now)?;
            let source = load_source(&transaction, &source_id)?
                .ok_or_else(|| storage_error("replaced source is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(source)
        })
        .await
    }

    /// Refresh a linked source from a server-observed fingerprint. No filesystem
    /// operation is performed. An unchanged fingerprint does not create work.
    pub async fn mark_source_fingerprint(
        &self,
        source_id: &str,
        fingerprint: WikiSourceFingerprint,
    ) -> WikiStoreResult<WikiSource> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            validate_fingerprint(&fingerprint)?;
            let transaction = immediate_transaction(connection)?;
            let current = load_source(&transaction, &source_id)?
                .ok_or_else(|| not_found(WIKI_SOURCE_NOT_FOUND, "source was not found"))?;
            if current.storage_kind != WikiSourceStorageKind::Linked
                || current.status == WikiSourceStatus::Deleted
            {
                return Err(conflict(
                    "only a live linked source accepts a file fingerprint",
                ));
            }
            if current.current_hash == fingerprint.current_hash
                && current.sha256 == fingerprint.sha256
                && current.byte_size == fingerprint.byte_size
            {
                transaction.commit().map_err(storage_error)?;
                return Ok(current);
            }
            let now = now_text();
            let revision = current.current_revision.saturating_add(1);
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET sha256 = ?2, byte_size = ?3, current_hash = ?4, current_revision = ?5,
                    processed_hash = NULL, processed_revision = NULL, processed_at = NULL,
                    status = 'pending', parser = '', error_code = NULL, error_message = NULL,
                    updated_at = ?6
                WHERE source_id = ?1
                "#,
                    params![
                        source_id,
                        fingerprint.sha256,
                        u64_to_i64(fingerprint.byte_size)?,
                        fingerprint.current_hash,
                        u64_to_i64(revision)?,
                        now,
                    ],
                )
                .map_err(storage_error)?;
            insert_pending_text(
                &transaction,
                &source_id,
                &fingerprint.current_hash,
                revision,
                &now,
            )?;
            let source = load_source(&transaction, &source_id)?
                .ok_or_else(|| storage_error("refreshed source is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(source)
        })
        .await
    }

    /// Return managed original bytes, or `None` for a linked/missing source.
    /// Missing or inconsistent managed blobs are corruption, not empty content.
    pub async fn read_source_raw(&self, source_id: &str) -> WikiStoreResult<Option<Vec<u8>>> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            let Some(source) = load_source(connection, &source_id)? else {
                return Ok(None);
            };
            if source.storage_kind == WikiSourceStorageKind::Linked {
                return Ok(None);
            }
            if source.status == WikiSourceStatus::Deleted {
                return Ok(None);
            }
            let metadata = connection.query_row(
                "SELECT sha256, byte_size, length(bytes) FROM knowledge_source_blobs WHERE source_id = ?1",
                params![source_id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
            ).optional().map_err(storage_error)?
                .ok_or_else(|| corrupt("managed source has no raw blob"))?;
            if metadata.0 != source.sha256
                || metadata.1 != metadata.2
                || metadata.1 < 0
                || metadata.2 as usize > MAX_SOURCE_BYTES
            {
                return Err(corrupt("managed source blob metadata is inconsistent"));
            }
            let bytes = connection.query_row(
                "SELECT bytes FROM knowledge_source_blobs WHERE source_id = ?1",
                params![source_id],
                |row| row.get::<_, Vec<u8>>(0),
            ).map_err(storage_error)?;
            if bytes.len() as u64 != source.byte_size || wiki_sha256(&bytes) != source.sha256 {
                return Err(corrupt("managed source blob failed its digest or size check"));
            }
            Ok(Some(bytes))
        }).await
    }

    /// Return the immutable linked-file provenance path for a live linked
    /// source. This is metadata only: callers must still enforce their workspace
    /// boundary and perform any filesystem read. Managed, deleted, and missing
    /// sources return `None`.
    pub async fn read_linked_source_path(
        &self,
        source_id: &str,
    ) -> WikiStoreResult<Option<String>> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            let row = connection
                .query_row(
                    r#"
                SELECT workspace_path FROM knowledge_sources
                WHERE source_id = ?1 AND storage_kind = 'linked' AND status <> 'deleted'
                "#,
                    params![source_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage_error)?;
            row.map(|path| {
                validate_workspace_relative_path(&path)
                    .map_err(|_| corrupt("linked source workspace path is unsafe"))?;
                Ok(path)
            })
            .transpose()
        })
        .await
    }

    pub async fn read_source_text(
        &self,
        source_id: &str,
    ) -> WikiStoreResult<Option<WikiSourceText>> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            if load_source(connection, &source_id)?.is_none() {
                return Ok(None);
            }
            load_source_text(connection, &source_id)
        })
        .await
    }

    /// Publish extracted text only if the source is still at the supplied
    /// fingerprint. A stale completion returns `false` and changes no source.
    pub async fn mark_source_text_ready(
        &self,
        source_id: &str,
        source_hash: &str,
        source_revision: u64,
        text: String,
        parser: &str,
    ) -> WikiStoreResult<bool> {
        let source_id = source_id.to_string();
        let source_hash = source_hash.to_string();
        let parser = parser.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            validate_hash("source hash", &source_hash)?;
            validate_named_text("parser", &parser, 128)?;
            if text.len() > MAX_EXTRACTED_TEXT_BYTES {
                return Err(WikiError::new(
                    WIKI_INVALID_SOURCE,
                    "extracted text exceeds its byte limit",
                ));
            }
            let transaction = immediate_transaction(connection)?;
            let Some(source) = load_source(&transaction, &source_id)? else {
                return Err(not_found(WIKI_SOURCE_NOT_FOUND, "source was not found"));
            };
            if source.status == WikiSourceStatus::Deleted
                || source.current_hash != source_hash
                || source.current_revision != source_revision
            {
                transaction.commit().map_err(storage_error)?;
                return Ok(false);
            }
            let now = now_text();
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_source_texts(
                    source_id, source_hash, source_revision, text, status, parser,
                    error_code, error_message, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, 'ready', ?5, NULL, NULL, ?6, ?6)
                ON CONFLICT(source_id) DO UPDATE SET
                    source_hash = excluded.source_hash,
                    source_revision = excluded.source_revision,
                    text = excluded.text,
                    status = 'ready', parser = excluded.parser,
                    error_code = NULL, error_message = NULL, updated_at = excluded.updated_at
                "#,
                    params![
                        source_id,
                        source_hash,
                        u64_to_i64(source_revision)?,
                        text,
                        parser,
                        now
                    ],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET status = 'ready', parser = ?2, error_code = NULL, error_message = NULL,
                    updated_at = ?3
                WHERE source_id = ?1
                "#,
                    params![source_id, parser, now],
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    /// Record an extraction failure for exactly one source and pin that handled
    /// fingerprint, preventing an unchanged failure from entering every new job.
    pub async fn mark_source_text_error(
        &self,
        source_id: &str,
        source_hash: &str,
        source_revision: u64,
        parser: &str,
        error: WikiError,
    ) -> WikiStoreResult<bool> {
        let source_id = source_id.to_string();
        let source_hash = source_hash.to_string();
        let parser = parser.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            validate_hash("source hash", &source_hash)?;
            if parser.len() > 128 || parser.chars().any(char::is_control) {
                return Err(WikiError::new(
                    WIKI_INVALID_SOURCE,
                    "parser name is invalid",
                ));
            }
            validate_diagnostic(&error)?;
            let transaction = immediate_transaction(connection)?;
            let Some(source) = load_source(&transaction, &source_id)? else {
                return Err(not_found(WIKI_SOURCE_NOT_FOUND, "source was not found"));
            };
            if source.status == WikiSourceStatus::Deleted
                || source.current_hash != source_hash
                || source.current_revision != source_revision
            {
                transaction.commit().map_err(storage_error)?;
                return Ok(false);
            }
            let now = now_text();
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_source_texts(
                    source_id, source_hash, source_revision, text, status, parser,
                    error_code, error_message, created_at, updated_at
                ) VALUES (?1, ?2, ?3, NULL, 'error', ?4, ?5, ?6, ?7, ?7)
                ON CONFLICT(source_id) DO UPDATE SET
                    source_hash = excluded.source_hash,
                    source_revision = excluded.source_revision,
                    text = NULL, status = 'error', parser = excluded.parser,
                    error_code = excluded.error_code,
                    error_message = excluded.error_message,
                    updated_at = excluded.updated_at
                "#,
                    params![
                        source_id,
                        source_hash,
                        u64_to_i64(source_revision)?,
                        parser,
                        error.code,
                        error.message,
                        now,
                    ],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET status = 'failed', parser = ?2, processed_hash = current_hash,
                    processed_revision = current_revision, processed_at = ?3,
                    error_code = ?4, error_message = ?5, updated_at = ?3
                WHERE source_id = ?1
                "#,
                    params![source_id, parser, now, error.code, error.message],
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    /// Soft-delete a source and remove only its raw cache and derived graph.
    /// Linked workspace files are never touched. Shared pages survive while any
    /// other live source still references them.
    pub async fn delete_source(&self, source_id: &str) -> WikiStoreResult<bool> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            let transaction = immediate_transaction(connection)?;
            let Some(source) = load_source(&transaction, &source_id)? else {
                return Ok(false);
            };
            if source.status == WikiSourceStatus::Deleted {
                return Ok(true);
            }
            let now = now_text();
            let page_ids = page_ids_for_source(&transaction, &source_id)?;
            transaction
                .execute(
                    "DELETE FROM knowledge_source_blobs WHERE source_id = ?1",
                    params![source_id],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    "DELETE FROM knowledge_source_texts WHERE source_id = ?1",
                    params![source_id],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    "DELETE FROM knowledge_page_sources WHERE source_id = ?1",
                    params![source_id],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    "DELETE FROM knowledge_page_links WHERE origin_source_id = ?1",
                    params![source_id],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    "DELETE FROM knowledge_pending_links WHERE origin_source_id = ?1",
                    params![source_id],
                )
                .map_err(storage_error)?;
            for page_id in page_ids {
                delete_page_if_orphan(&transaction, &page_id)?;
            }
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET status = 'deleted', error_code = NULL, error_message = NULL, updated_at = ?2
                WHERE source_id = ?1
                "#,
                    params![source_id, now],
                )
                .map_err(storage_error)?;
            let affected_jobs =
                skip_active_items_for_deleted_source(&transaction, &source_id, &now)?;
            for job_id in affected_jobs {
                finalize_job(&transaction, &job_id, &now)?;
            }
            transaction.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }
}

fn immediate_transaction(connection: &mut Connection) -> WikiStoreResult<Transaction<'_>> {
    connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)
}

fn bind_workspace_in(
    connection: &mut Connection,
    workspace_id: &str,
    canonical_root: &str,
) -> WikiStoreResult<()> {
    validate_named_text("workspace ID", workspace_id, MAX_WIKI_PAGE_KEY_BYTES)?;
    let root = Path::new(canonical_root);
    if canonical_root.is_empty()
        || canonical_root.len() > 4_096
        || canonical_root != canonical_root.trim()
        || canonical_root.chars().any(char::is_control)
        || !root.is_absolute()
        || root.components().any(|component| {
            matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
    {
        return Err(WikiError::new(
            crate::knowledge::WIKI_INVALID_PATH,
            "workspace binding requires an absolute canonical root",
        ));
    }
    let transaction = immediate_transaction(connection)?;
    // A v7/v8 database had no root singleton and could already contain sources
    // from several Product Workspaces. Never let the first post-upgrade caller
    // claim such a database for one of those roots.
    let existing_workspace_ids = bounded_string_query(
        &transaction,
        r#"
        SELECT DISTINCT workspace_id FROM knowledge_sources
        ORDER BY workspace_id ASC LIMIT 2
        "#,
        [],
    )?;
    if existing_workspace_ids.len() > 1 {
        return Err(WikiError::new(
            WIKI_WORKSPACE_MISMATCH,
            "legacy knowledge data contains multiple workspace IDs and cannot be bound safely",
        ));
    }
    let existing = transaction
        .query_row(
            "SELECT workspace_id, canonical_root FROM knowledge_workspace_identity WHERE singleton = 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(storage_error)?;
    if let Some((_, existing_root)) = &existing
        && existing_root != canonical_root
    {
        return Err(WikiError::new(
            WIKI_WORKSPACE_MISMATCH,
            "this StateIndex is already bound to a different canonical workspace root",
        ));
    }
    transaction
        .execute(
            r#"
        INSERT INTO knowledge_workspace_identity(singleton, workspace_id, canonical_root)
        VALUES (1, ?1, ?2)
        ON CONFLICT(singleton) DO UPDATE SET
            workspace_id = excluded.workspace_id
        "#,
            params![workspace_id, canonical_root],
        )
        .map_err(storage_error)?;
    transaction.commit().map_err(storage_error)?;
    Ok(())
}

fn normalize_watch_directories(paths: Vec<String>) -> WikiStoreResult<Vec<String>> {
    validate_bounded_count(
        "watch directories",
        paths.len(),
        MAX_KNOWLEDGE_WATCH_DIRECTORIES,
    )?;
    let mut normalized = BTreeSet::new();
    for path in paths {
        validate_workspace_relative_path(&path)?;
        normalized.insert(path);
    }
    Ok(normalized.into_iter().collect())
}

fn load_watch_directories(connection: &Connection) -> WikiStoreResult<Vec<String>> {
    let paths = bounded_string_query(
        connection,
        "SELECT path FROM knowledge_watch_directories ORDER BY path ASC LIMIT ?1",
        params![(MAX_KNOWLEDGE_WATCH_DIRECTORIES + 1) as i64],
    )?;
    validate_bounded_count(
        "stored watch directories",
        paths.len(),
        MAX_KNOWLEDGE_WATCH_DIRECTORIES,
    )?;
    for path in &paths {
        validate_workspace_relative_path(path)
            .map_err(|_| corrupt("stored watch directory path is unsafe"))?;
    }
    Ok(paths)
}

fn ensure_source_group(
    connection: &Connection,
    workspace_id: &str,
    group_name: &str,
) -> WikiStoreResult<()> {
    let exists = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM knowledge_source_groups WHERE workspace_id = ?1 AND group_name = ?2)",
        params![workspace_id, group_name],
        |row| row.get::<_, bool>(0),
    ).map_err(storage_error)?;
    if exists {
        Ok(())
    } else {
        Err(not_found(WIKI_INVALID_SOURCE, "source group was not found"))
    }
}

fn load_source_group(
    connection: &Connection,
    workspace_id: &str,
    group_name: &str,
) -> WikiStoreResult<Option<WikiSourceGroup>> {
    connection
        .query_row(
            r#"
        SELECT workspace_id, group_name, display_name, created_at, updated_at
        FROM knowledge_source_groups WHERE workspace_id = ?1 AND group_name = ?2
        "#,
            params![workspace_id, group_name],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage_error)?
        .map(
            |(workspace_id, group_name, display_name, created_at, updated_at)| {
                Ok(WikiSourceGroup {
                    workspace_id,
                    group_name,
                    display_name,
                    created_at: parse_time(&created_at)?,
                    updated_at: parse_time(&updated_at)?,
                })
            },
        )
        .transpose()
}

fn load_source(connection: &Connection, source_id: &str) -> WikiStoreResult<Option<WikiSource>> {
    connection
        .query_row(
            &format!("{SOURCE_SELECT} WHERE source_id = ?1"),
            params![source_id],
            source_from_row,
        )
        .optional()
        .map_err(storage_error)
}

fn source_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WikiSource> {
    let storage_kind = sql_value(parse_storage_kind(&row.get::<_, String>(7)?), 7)?;
    Ok(WikiSource {
        source_id: row.get(0)?,
        workspace_id: row.get(1)?,
        group_name: row.get(2)?,
        display_name: row.get(3)?,
        path: row.get(4)?,
        format: sql_value(parse_source_format(&row.get::<_, String>(5)?), 5)?,
        media_kind: sql_value(parse_media_kind(&row.get::<_, String>(6)?), 6)?,
        storage_kind,
        sha256: row.get(8)?,
        byte_size: sql_value(nonnegative_u64(row.get::<_, i64>(9)?), 9)?,
        current_revision: sql_value(positive_u64(row.get::<_, i64>(10)?), 10)?,
        current_hash: row.get(11)?,
        processed_revision: row
            .get::<_, Option<i64>>(12)?
            .map(|value| sql_value(positive_u64(value), 12))
            .transpose()?,
        processed_hash: row.get(13)?,
        status: sql_value(parse_source_status(&row.get::<_, String>(14)?), 14)?,
        parser: row.get(15)?,
        error_code: row.get(16)?,
        error_message: row.get(17)?,
        created_at: sql_value(parse_time(&row.get::<_, String>(18)?), 18)?,
        updated_at: sql_value(parse_time(&row.get::<_, String>(19)?), 19)?,
        processed_at: row
            .get::<_, Option<String>>(20)?
            .map(|value| sql_value(parse_time(&value), 20))
            .transpose()?,
    })
}

fn sql_value<T>(result: WikiStoreResult<T>, column: usize) -> rusqlite::Result<T> {
    result.map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn insert_pending_text(
    connection: &Connection,
    source_id: &str,
    source_hash: &str,
    source_revision: u64,
    now: &str,
) -> WikiStoreResult<()> {
    connection
        .execute(
            r#"
        INSERT INTO knowledge_source_texts(
            source_id, source_hash, source_revision, text, status, parser,
            error_code, error_message, created_at, updated_at
        ) VALUES (?1, ?2, ?3, NULL, 'pending', '', NULL, NULL, ?4, ?4)
        ON CONFLICT(source_id) DO UPDATE SET
            source_hash = excluded.source_hash,
            source_revision = excluded.source_revision,
            text = NULL, status = 'pending', parser = '',
            error_code = NULL, error_message = NULL, updated_at = excluded.updated_at
        "#,
            params![source_id, source_hash, u64_to_i64(source_revision)?, now],
        )
        .map_err(storage_error)?;
    Ok(())
}

fn load_source_text(
    connection: &Connection,
    source_id: &str,
) -> WikiStoreResult<Option<WikiSourceText>> {
    let row = connection
        .query_row(
            r#"
        SELECT source_id, source_hash, source_revision, text, status, parser,
               error_code, error_message, created_at, updated_at, length(CAST(text AS BLOB))
        FROM knowledge_source_texts WHERE source_id = ?1
        "#,
            params![source_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, Option<i64>>(10)?,
                ))
            },
        )
        .optional()
        .map_err(storage_error)?;
    row.map(
        |(
            source_id,
            source_hash,
            source_revision,
            text,
            status,
            parser,
            error_code,
            error_message,
            created_at,
            updated_at,
            text_bytes,
        )| {
            if text_bytes.is_some_and(|size| size < 0 || size as usize > MAX_EXTRACTED_TEXT_BYTES) {
                return Err(corrupt("extracted text exceeds the storage bound"));
            }
            let status = WikiExtractionStatus::parse(&status)?;
            if (status == WikiExtractionStatus::Ready) != text.is_some() {
                return Err(corrupt("extracted text status and payload disagree"));
            }
            Ok(WikiSourceText {
                source_id,
                source_hash,
                source_revision: positive_u64(source_revision)?,
                text,
                status,
                parser,
                error_code,
                error_message,
                created_at: parse_time(&created_at)?,
                updated_at: parse_time(&updated_at)?,
            })
        },
    )
    .transpose()
}

fn validate_source_description(source: &WikiSourceDescription) -> WikiStoreResult<()> {
    validate_named_text(
        "workspace ID",
        &source.workspace_id,
        MAX_WIKI_PAGE_KEY_BYTES,
    )?;
    validate_named_text("group name", &source.group_name, MAX_WIKI_PAGE_KEY_BYTES)?;
    validate_named_text("source display name", &source.display_name, 256)?;
    validate_workspace_relative_path(&source.path)?;
    Ok(())
}

fn validate_source_bytes(bytes: &[u8]) -> WikiStoreResult<()> {
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(WikiError::new(
            WIKI_INVALID_SOURCE,
            format!("source exceeds the {MAX_SOURCE_BYTES}-byte managed import limit"),
        ));
    }
    Ok(())
}

fn validate_fingerprint(fingerprint: &WikiSourceFingerprint) -> WikiStoreResult<()> {
    validate_hash("SHA-256", &fingerprint.sha256)?;
    validate_hash("current hash", &fingerprint.current_hash)?;
    u64_to_i64(fingerprint.byte_size)?;
    Ok(())
}

fn validate_hash(field: &str, value: &str) -> WikiStoreResult<()> {
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(WikiError::new(
            WIKI_INVALID_SOURCE,
            format!("{field} is empty, oversized, or invalid"),
        ));
    }
    Ok(())
}

fn validate_diagnostic(error: &WikiError) -> WikiStoreResult<()> {
    if error.code.is_empty()
        || error.code.len() > 128
        || error.message.len() > 8_192
        || error.code.chars().any(char::is_control)
    {
        return Err(WikiError::new(
            WIKI_INVALID_SOURCE,
            "error diagnostic is invalid",
        ));
    }
    Ok(())
}

fn validate_named_text(field: &str, value: &str, maximum: usize) -> WikiStoreResult<()> {
    if value.trim().is_empty()
        || value.len() > maximum
        || value != value.trim()
        || value.chars().any(char::is_control)
    {
        return Err(WikiError::new(
            WIKI_INVALID_SOURCE,
            format!("{field} is empty, oversized, or contains control characters"),
        ));
    }
    Ok(())
}

fn validate_list_limit(limit: usize) -> WikiStoreResult<i64> {
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(WikiError::new(
            WIKI_INVALID_JOB_REQUEST,
            format!("list limit must be in 1..={MAX_LIST_LIMIT}"),
        ));
    }
    Ok(limit as i64)
}

fn new_id() -> String {
    Ulid::new().to_string()
}

fn now_text() -> String {
    Utc::now().to_rfc3339()
}

fn parse_time(value: &str) -> WikiStoreResult<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| corrupt("stored timestamp is not RFC3339"))
}

fn nonnegative_u64(value: i64) -> WikiStoreResult<u64> {
    u64::try_from(value).map_err(|_| corrupt("stored integer is negative"))
}

fn positive_u64(value: i64) -> WikiStoreResult<u64> {
    let value = nonnegative_u64(value)?;
    if value == 0 {
        return Err(corrupt("stored revision or attempt number is zero"));
    }
    Ok(value)
}

fn u64_to_i64(value: u64) -> WikiStoreResult<i64> {
    i64::try_from(value).map_err(|_| {
        WikiError::new(
            WIKI_INVALID_SOURCE,
            "integer value exceeds SQLite's signed range",
        )
    })
}

fn storage_error(error: impl fmt::Display) -> WikiError {
    WikiError::new(WIKI_STORAGE_FAILURE, error.to_string())
}

fn corrupt(message: impl Into<String>) -> WikiError {
    WikiError::new(WIKI_CORRUPT_ROW, message)
}

fn not_found(code: &str, message: &str) -> WikiError {
    WikiError::new(code, message)
}

fn conflict(message: &str) -> WikiError {
    WikiError::new(WIKI_REVISION_CONFLICT, message)
}

fn source_format_name(format: WikiSourceFormat) -> &'static str {
    match format {
        WikiSourceFormat::Markdown => "markdown",
        WikiSourceFormat::PlainText => "plain_text",
        WikiSourceFormat::Html => "html",
        WikiSourceFormat::Json => "json",
        WikiSourceFormat::Csv => "csv",
        WikiSourceFormat::Tsv => "tsv",
        WikiSourceFormat::Pdf => "pdf",
        WikiSourceFormat::Binary => "binary",
    }
}

fn parse_source_format(value: &str) -> WikiStoreResult<WikiSourceFormat> {
    match value {
        "markdown" => Ok(WikiSourceFormat::Markdown),
        "plain_text" => Ok(WikiSourceFormat::PlainText),
        "html" => Ok(WikiSourceFormat::Html),
        "json" => Ok(WikiSourceFormat::Json),
        "csv" => Ok(WikiSourceFormat::Csv),
        "tsv" => Ok(WikiSourceFormat::Tsv),
        "pdf" => Ok(WikiSourceFormat::Pdf),
        "binary" => Ok(WikiSourceFormat::Binary),
        _ => Err(corrupt("unknown source format")),
    }
}

fn media_kind_name(kind: WikiSourceMediaKind) -> &'static str {
    match kind {
        WikiSourceMediaKind::Document => "document",
        WikiSourceMediaKind::Image => "image",
        WikiSourceMediaKind::Audio => "audio",
        WikiSourceMediaKind::Video => "video",
        WikiSourceMediaKind::Archive => "archive",
        WikiSourceMediaKind::Binary => "binary",
    }
}

fn parse_media_kind(value: &str) -> WikiStoreResult<WikiSourceMediaKind> {
    match value {
        "document" => Ok(WikiSourceMediaKind::Document),
        "image" => Ok(WikiSourceMediaKind::Image),
        "audio" => Ok(WikiSourceMediaKind::Audio),
        "video" => Ok(WikiSourceMediaKind::Video),
        "archive" => Ok(WikiSourceMediaKind::Archive),
        "binary" => Ok(WikiSourceMediaKind::Binary),
        _ => Err(corrupt("unknown source media kind")),
    }
}

fn parse_storage_kind(value: &str) -> WikiStoreResult<WikiSourceStorageKind> {
    match value {
        "managed" => Ok(WikiSourceStorageKind::Managed),
        "linked" => Ok(WikiSourceStorageKind::Linked),
        _ => Err(corrupt("unknown source storage kind")),
    }
}

fn parse_source_status(value: &str) -> WikiStoreResult<WikiSourceStatus> {
    match value {
        "pending" => Ok(WikiSourceStatus::Pending),
        "extracting" => Ok(WikiSourceStatus::Extracting),
        "ready" => Ok(WikiSourceStatus::Ready),
        "needs_attention" => Ok(WikiSourceStatus::NeedsAttention),
        "failed" => Ok(WikiSourceStatus::Failed),
        "interrupted" => Ok(WikiSourceStatus::Interrupted),
        "deleted" => Ok(WikiSourceStatus::Deleted),
        _ => Err(corrupt("unknown source status")),
    }
}

fn job_status_name(status: WikiJobStatus) -> &'static str {
    match status {
        WikiJobStatus::Queued => "queued",
        WikiJobStatus::Running => "running",
        WikiJobStatus::Done => "done",
        WikiJobStatus::Failed => "failed",
        WikiJobStatus::Interrupted => "interrupted",
        WikiJobStatus::Cancelled => "cancelled",
        WikiJobStatus::Skipped => "skipped",
    }
}

fn parse_job_status(value: &str) -> WikiStoreResult<WikiJobStatus> {
    match value {
        "queued" => Ok(WikiJobStatus::Queued),
        "running" => Ok(WikiJobStatus::Running),
        "done" => Ok(WikiJobStatus::Done),
        "failed" => Ok(WikiJobStatus::Failed),
        "interrupted" => Ok(WikiJobStatus::Interrupted),
        "cancelled" => Ok(WikiJobStatus::Cancelled),
        "skipped" => Ok(WikiJobStatus::Skipped),
        _ => Err(corrupt("unknown job status")),
    }
}

#[derive(Debug)]
struct PageRow {
    page_id: String,
    key: String,
    path: String,
    title: String,
    summary: String,
    body: String,
    metadata_json: String,
    revision: i64,
    created_at: String,
    updated_at: String,
}

impl KnowledgeStore {
    pub async fn read_page(&self, request: WikiReadRequest) -> WikiStoreResult<Option<WikiPage>> {
        self.with_connection(move |connection| {
            request.validate()?;
            match (request.page_id, request.path) {
                (Some(page_id), None) => load_page(connection, &page_id),
                (None, Some(path)) => load_page_by_path(connection, &path),
                _ => Err(storage_error("validated page read request changed shape")),
            }
        })
        .await
    }

    pub async fn get_page(&self, page_id: &str) -> WikiStoreResult<Option<WikiPage>> {
        let page_id = page_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&page_id)?;
            load_page(connection, &page_id)
        })
        .await
    }

    pub async fn page_by_key(&self, key: &str) -> WikiStoreResult<Option<WikiPage>> {
        let key = key.to_string();
        self.with_connection(move |connection| {
            validate_page_key(&key)?;
            load_page_by_key(connection, &key)
        })
        .await
    }

    pub async fn page_by_path(&self, path: &str) -> WikiStoreResult<Option<WikiPage>> {
        let path = path.to_string();
        self.with_connection(move |connection| {
            validate_page_path(&path)?;
            load_page_by_path(connection, &path)
        })
        .await
    }

    pub async fn list_pages(&self, limit: usize) -> WikiStoreResult<Vec<WikiPage>> {
        self.with_connection(move |connection| {
            let limit = validate_list_limit(limit)?;
            let ids = bounded_string_query(
                connection,
                "SELECT page_id FROM knowledge_pages ORDER BY logical_path ASC, page_id ASC LIMIT ?1",
                params![limit],
            )?;
            ids.iter().map(|id| load_page_required(connection, id)).collect()
        })
        .await
    }

    /// Return the complete current lineage for one source, independently of
    /// unrelated earlier pages. The 1,000-row bound exceeds the 512-page apply
    /// limit, so every valid committed source page set can be returned whole.
    pub async fn list_source_pages(
        &self,
        source_id: &str,
        limit: usize,
    ) -> WikiStoreResult<Vec<WikiPage>> {
        let source_id = source_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&source_id)?;
            let limit = validate_list_limit(limit)?;
            let ids = bounded_string_query(
                connection,
                r#"
                SELECT ps.page_id FROM knowledge_page_sources ps
                JOIN knowledge_pages p ON p.page_id = ps.page_id
                WHERE ps.source_id = ?1
                ORDER BY p.page_key ASC, p.page_id ASC LIMIT ?2
                "#,
                params![source_id, limit],
            )?;
            ids.iter()
                .map(|id| load_page_required(connection, id))
                .collect()
        })
        .await
    }

    /// Change display location only. Stable page ID/key and all graph edges stay
    /// unchanged; the path is not an FTS column, so no link rewrite is needed.
    pub async fn update_page_path(
        &self,
        page_id: &str,
        new_path: &str,
    ) -> WikiStoreResult<WikiPage> {
        let page_id = page_id.to_string();
        let new_path = new_path.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&page_id)?;
            validate_page_path(&new_path)?;
            let transaction = immediate_transaction(connection)?;
            let mut page = load_page_required(&transaction, &page_id)?;
            let original_path = page.path.clone();
            page.move_to(new_path, Utc::now())?;
            if page.path != original_path {
                transaction
                    .execute(
                        r#"
                    UPDATE knowledge_pages
                    SET logical_path = ?2, revision = ?3, updated_at = ?4
                    WHERE page_id = ?1
                    "#,
                        params![
                            page_id,
                            page.path,
                            u64_to_i64(page.revision)?,
                            page.updated_at.to_rfc3339(),
                        ],
                    )
                    .map_err(storage_error)?;
                replace_path_projection(&transaction, &page_id, &page.path)?;
            }
            let updated = load_page_required(&transaction, &page_id)?;
            transaction.commit().map_err(storage_error)?;
            Ok(updated)
        })
        .await
    }

    pub async fn navigation(&self, limit: usize) -> WikiStoreResult<Vec<WikiNavigationSection>> {
        self.with_connection(move |connection| {
            let limit = validate_list_limit(limit)?;
            let ids = bounded_string_query(
                connection,
                "SELECT page_id FROM knowledge_pages ORDER BY page_key ASC LIMIT ?1",
                params![limit],
            )?;
            let pages = ids
                .iter()
                .map(|id| load_page_required(connection, id))
                .collect::<WikiStoreResult<Vec<_>>>()?;
            build_wiki_navigation(&pages)
        })
        .await
    }

    /// Bounded first page of adjacency, with explicit per-direction has_more
    /// flags. Valid stored graphs never fail merely because they exceed a page.
    pub async fn adjacency(&self, page_key: &str) -> WikiStoreResult<WikiAdjacency> {
        self.adjacency_page(WikiAdjacencyPageRequest::new(page_key))
            .await
            .map(|page| page.adjacency)
    }

    pub async fn adjacency_page(
        &self,
        request: WikiAdjacencyPageRequest,
    ) -> WikiStoreResult<WikiAdjacencyPage> {
        self.with_connection(move |connection| load_adjacency_page(connection, &request))
            .await
    }

    /// Full-text search plus AND/OR tag and provenance filters. The complete
    /// query is a bound, quoted FTS phrase, never SQL or MATCH interpolation.
    pub async fn search_pages(
        &self,
        query: WikiSearchQuery,
    ) -> WikiStoreResult<Vec<WikiSearchHit>> {
        self.with_connection(move |connection| {
            let query = query.normalized()?;
            let has_fts = query.q.is_some();
            let mut sql = if has_fts {
                r#"
                SELECT p.page_id,
                       snippet(knowledge_pages_fts, 3, '[', ']', '…', 24)
                FROM knowledge_pages_fts
                JOIN knowledge_pages p ON p.page_id = knowledge_pages_fts.page_id
                WHERE knowledge_pages_fts MATCH ?
                "#
                .to_string()
            } else {
                r#"
                SELECT p.page_id, p.summary
                FROM knowledge_pages p
                WHERE 1 = 1
                "#
                .to_string()
            };
            let mut parameters = Vec::<rusqlite::types::Value>::new();
            if let Some(q) = &query.q {
                parameters.push(fts_phrase(q).into());
            }
            if !query.tags_any.is_empty() {
                sql.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM knowledge_page_tags t \
                     WHERE t.page_id = p.page_id AND t.tag IN ({}))",
                    placeholders(query.tags_any.len())
                ));
                parameters.extend(query.tags_any.iter().cloned().map(Into::into));
            }
            for tag in &query.tags_all {
                sql.push_str(
                    " AND EXISTS (SELECT 1 FROM knowledge_page_tags t \
                     WHERE t.page_id = p.page_id AND t.tag = ?)",
                );
                parameters.push(tag.clone().into());
            }
            if !query.group_names.is_empty() {
                sql.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM knowledge_page_sources ps \
                     JOIN knowledge_sources s ON s.source_id = ps.source_id \
                     WHERE ps.page_id = p.page_id AND s.status <> 'deleted' \
                     AND s.group_name IN ({}))",
                    placeholders(query.group_names.len())
                ));
                parameters.extend(query.group_names.iter().cloned().map(Into::into));
            }
            if !query.source_ids.is_empty() {
                sql.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM knowledge_page_sources ps \
                     JOIN knowledge_sources s ON s.source_id = ps.source_id \
                     WHERE ps.page_id = p.page_id AND s.status <> 'deleted' \
                     AND s.source_id IN ({}))",
                    placeholders(query.source_ids.len())
                ));
                parameters.extend(query.source_ids.iter().cloned().map(Into::into));
            }
            if has_fts {
                sql.push_str(" ORDER BY bm25(knowledge_pages_fts), p.page_key ASC");
            } else {
                sql.push_str(" ORDER BY p.logical_path ASC, p.page_id ASC");
            }
            sql.push_str(" LIMIT ?");
            parameters.push(i64::from(query.limit).into());
            let mut statement = connection.prepare(&sql).map_err(storage_error)?;
            let rows = statement
                .query_map(rusqlite::params_from_iter(parameters), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(storage_error)?;
            let hits = rows
                .map(|row| row.map_err(storage_error))
                .collect::<WikiStoreResult<Vec<_>>>()?;
            hits.into_iter()
                .map(|(page_id, snippet)| {
                    Ok(WikiSearchHit {
                        page: load_page_required(connection, &page_id)?,
                        snippet: bounded_snippet(&snippet),
                    })
                })
                .collect()
        })
        .await
    }
}

fn load_page(connection: &Connection, page_id: &str) -> WikiStoreResult<Option<WikiPage>> {
    let raw = connection
        .query_row(
            &format!("{PAGE_SELECT} WHERE page_id = ?1"),
            params![page_id],
            |row| {
                Ok(PageRow {
                    page_id: row.get(0)?,
                    key: row.get(1)?,
                    path: row.get(2)?,
                    title: row.get(3)?,
                    summary: row.get(4)?,
                    body: row.get(5)?,
                    metadata_json: row.get(6)?,
                    revision: row.get(7)?,
                    created_at: row.get(8)?,
                    updated_at: row.get(9)?,
                })
            },
        )
        .optional()
        .map_err(storage_error)?;
    raw.map(|raw| page_from_row(connection, raw)).transpose()
}

fn load_page_required(connection: &Connection, page_id: &str) -> WikiStoreResult<WikiPage> {
    load_page(connection, page_id)?
        .ok_or_else(|| not_found(WIKI_PAGE_NOT_FOUND, "page was not found"))
}

fn load_page_by_path(connection: &Connection, path: &str) -> WikiStoreResult<Option<WikiPage>> {
    let page_id = connection
        .query_row(
            "SELECT page_id FROM knowledge_pages WHERE logical_path = ?1",
            params![path],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?;
    page_id
        .map(|id| load_page_required(connection, &id))
        .transpose()
}

fn load_page_by_key(connection: &Connection, key: &str) -> WikiStoreResult<Option<WikiPage>> {
    let page_id = connection
        .query_row(
            "SELECT page_id FROM knowledge_pages WHERE page_key = ?1",
            params![key],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?;
    page_id
        .map(|id| load_page_required(connection, &id))
        .transpose()
}

fn page_from_row(connection: &Connection, raw: PageRow) -> WikiStoreResult<WikiPage> {
    if raw.body.len() > MAX_WIKI_PAGE_BODY_BYTES {
        return Err(corrupt("stored page body exceeds its contract bound"));
    }
    let tags = bounded_string_query(
        connection,
        "SELECT tag FROM knowledge_page_tags WHERE page_id = ?1 ORDER BY tag ASC LIMIT ?2",
        params![raw.page_id, MAX_WIKI_PAGE_SOURCES as i64],
    )?;
    let source_ids = bounded_string_query(
        connection,
        "SELECT source_id FROM knowledge_page_sources WHERE page_id = ?1 ORDER BY source_id ASC LIMIT ?2",
        params![raw.page_id, (MAX_WIKI_PAGE_SOURCES + 1) as i64],
    )?;
    let sections = bounded_string_query(
        connection,
        "SELECT section_path FROM knowledge_page_sections WHERE page_id = ?1 ORDER BY position ASC LIMIT 2",
        params![raw.page_id],
    )?;
    if sections.len() != 1 {
        return Err(corrupt(
            "page must have exactly one semantic section projection",
        ));
    }
    let path_projection = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_page_paths WHERE page_id = ?1 AND path = ?2)",
            params![raw.page_id, raw.path],
            |row| row.get::<_, bool>(0),
        )
        .map_err(storage_error)?;
    if !path_projection {
        return Err(corrupt("page path projection is missing or stale"));
    }
    let metadata: BTreeMap<String, String> = serde_json::from_str(&raw.metadata_json)
        .map_err(|_| corrupt("page metadata is not a string map"))?;
    let page = WikiPage {
        page_id: raw.page_id,
        key: raw.key,
        title: raw.title,
        summary: raw.summary,
        path: raw.path,
        body_markdown: raw.body,
        tags,
        source_ids,
        metadata,
        section: sections.into_iter().next().unwrap_or_default(),
        revision: positive_u64(raw.revision)?,
        created_at: parse_time(&raw.created_at)?,
        updated_at: parse_time(&raw.updated_at)?,
    };
    page.validate()?;
    Ok(page)
}

fn bounded_string_query<P>(
    connection: &Connection,
    sql: &str,
    parameters: P,
) -> WikiStoreResult<Vec<String>>
where
    P: rusqlite::Params,
{
    let mut statement = connection.prepare(sql).map_err(storage_error)?;
    let rows = statement
        .query_map(parameters, |row| row.get::<_, String>(0))
        .map_err(storage_error)?;
    rows.map(|row| row.map_err(storage_error)).collect()
}

struct LinkBatch<T> {
    items: Vec<T>,
    has_more: bool,
    next: Option<String>,
}

fn load_adjacency_page(
    connection: &Connection,
    request: &WikiAdjacencyPageRequest,
) -> WikiStoreResult<WikiAdjacencyPage> {
    validate_page_key(&request.page_key)?;
    for cursor in [
        request.outgoing_after.as_deref(),
        request.unresolved_outgoing_after.as_deref(),
        request.backlinks_after.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_page_key(cursor)?;
    }
    if request.limit == 0 || request.limit > MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE {
        return Err(WikiError::new(
            crate::knowledge::WIKI_INVALID_SEARCH_LIMIT,
            format!("adjacency limit must be in 1..={MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE}"),
        ));
    }
    let page = load_page_by_key(connection, &request.page_key)?
        .ok_or_else(|| not_found(WIKI_PAGE_NOT_FOUND, "page key was not found"))?;
    let outgoing = load_outgoing_links(
        connection,
        &page.page_id,
        request.outgoing_after.as_deref(),
        request.limit,
    )?;
    let unresolved = load_unresolved_outgoing_links(
        connection,
        &page.page_id,
        request.unresolved_outgoing_after.as_deref(),
        request.limit,
    )?;
    let backlinks = load_backlinks(
        connection,
        &page.page_id,
        request.backlinks_after.as_deref(),
        request.limit,
    )?;
    Ok(WikiAdjacencyPage {
        adjacency: WikiAdjacency {
            page_key: request.page_key.clone(),
            outgoing_has_more: outgoing.has_more,
            unresolved_outgoing_has_more: unresolved.has_more,
            backlinks_has_more: backlinks.has_more,
            outgoing: outgoing.items,
            unresolved_outgoing: unresolved.items,
            backlinks: backlinks.items,
        },
        next_outgoing: outgoing.next,
        next_unresolved_outgoing: unresolved.next,
        next_backlink: backlinks.next,
    })
}

fn finish_link_batch<T>(
    mut items: Vec<T>,
    limit: usize,
    cursor: impl Fn(&T) -> String,
) -> LinkBatch<T> {
    let has_more = items.len() > limit;
    items.truncate(limit);
    let next = if has_more {
        items.last().map(cursor)
    } else {
        None
    };
    LinkBatch {
        items,
        has_more,
        next,
    }
}

fn load_outgoing_links(
    connection: &Connection,
    page_id: &str,
    after: Option<&str>,
    limit: usize,
) -> WikiStoreResult<LinkBatch<WikiLink>> {
    let mut statement = connection
        .prepare(
            r#"
        SELECT DISTINCT source.page_id, source.page_key, target.page_key
        FROM knowledge_page_links links
        JOIN knowledge_pages source ON source.page_id = links.source_page_id
        JOIN knowledge_pages target ON target.page_id = links.target_page_id
        WHERE links.source_page_id = ?1
          AND (?2 IS NULL OR target.page_key > ?2)
        ORDER BY target.page_key ASC
        LIMIT ?3
        "#,
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![page_id, after, (limit + 1) as i64], |row| {
            Ok(WikiLink {
                source_page_id: row.get(0)?,
                source_key: row.get(1)?,
                target_key: row.get(2)?,
            })
        })
        .map_err(storage_error)?;
    let links = rows
        .map(|row| row.map_err(storage_error))
        .collect::<WikiStoreResult<Vec<_>>>()?;
    for link in &links {
        link.validate()?;
    }
    Ok(finish_link_batch(links, limit, |link| {
        link.target_key.clone()
    }))
}

fn load_unresolved_outgoing_links(
    connection: &Connection,
    page_id: &str,
    after: Option<&str>,
    limit: usize,
) -> WikiStoreResult<LinkBatch<WikiLink>> {
    let mut statement = connection
        .prepare(
            r#"
        SELECT DISTINCT source.page_id, source.page_key, pending.target_key
        FROM knowledge_pending_links pending
        JOIN knowledge_pages source ON source.page_id = pending.source_page_id
        WHERE pending.source_page_id = ?1
          AND (?2 IS NULL OR pending.target_key > ?2)
        ORDER BY pending.target_key ASC
        LIMIT ?3
        "#,
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![page_id, after, (limit + 1) as i64], |row| {
            Ok(WikiLink {
                source_page_id: row.get(0)?,
                source_key: row.get(1)?,
                target_key: row.get(2)?,
            })
        })
        .map_err(storage_error)?;
    let links = rows
        .map(|row| row.map_err(storage_error))
        .collect::<WikiStoreResult<Vec<_>>>()?;
    for link in &links {
        link.validate()?;
    }
    Ok(finish_link_batch(links, limit, |link| {
        link.target_key.clone()
    }))
}

fn load_backlinks(
    connection: &Connection,
    page_id: &str,
    after: Option<&str>,
    limit: usize,
) -> WikiStoreResult<LinkBatch<WikiBacklink>> {
    let mut statement = connection
        .prepare(
            r#"
        SELECT DISTINCT target.page_key, source.page_id, source.page_key
        FROM knowledge_page_links links
        JOIN knowledge_pages target ON target.page_id = links.target_page_id
        JOIN knowledge_pages source ON source.page_id = links.source_page_id
        WHERE links.target_page_id = ?1
          AND (?2 IS NULL OR source.page_key > ?2)
        ORDER BY source.page_key ASC
        LIMIT ?3
        "#,
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![page_id, after, (limit + 1) as i64], |row| {
            Ok(WikiBacklink {
                target_key: row.get(0)?,
                source_page_id: row.get(1)?,
                source_key: row.get(2)?,
            })
        })
        .map_err(storage_error)?;
    let links = rows
        .map(|row| row.map_err(storage_error))
        .collect::<WikiStoreResult<Vec<_>>>()?;
    Ok(finish_link_batch(links, limit, |link| {
        link.source_key.clone()
    }))
}

/// Atomically promote every pending reference to a newly committed stable key.
/// `INSERT OR IGNORE` makes repeated target application idempotent while the
/// transaction guarantees that no reader sees both representations.
fn resolve_pending_links_for_page(
    transaction: &Transaction<'_>,
    target_key: &str,
    target_page_id: &str,
) -> WikiStoreResult<()> {
    transaction
        .execute(
            r#"
        INSERT OR IGNORE INTO knowledge_page_links(
            source_page_id, target_page_id, origin_source_id, created_at
        )
        SELECT source_page_id, ?1, origin_source_id, created_at
        FROM knowledge_pending_links
        WHERE target_key = ?2
        "#,
            params![target_page_id, target_key],
        )
        .map_err(storage_error)?;
    transaction
        .execute(
            "DELETE FROM knowledge_pending_links WHERE target_key = ?1",
            params![target_key],
        )
        .map_err(storage_error)?;
    Ok(())
}

fn replace_page_projections(
    transaction: &Transaction<'_>,
    page_id: &str,
    input: &WikiPageInput,
) -> WikiStoreResult<()> {
    transaction
        .execute(
            "DELETE FROM knowledge_page_sections WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    let section = if input.section.trim().is_empty() {
        "General"
    } else {
        input.section.as_str()
    };
    transaction
        .execute(
            r#"
        INSERT INTO knowledge_page_sections(
            page_id, section_key, section_path, title, body, position
        ) VALUES (?1, 'primary', ?2, ?3, ?4, 0)
        "#,
            params![page_id, section, input.title, input.body],
        )
        .map_err(storage_error)?;
    transaction
        .execute(
            "DELETE FROM knowledge_page_tags WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    for tag in &input.tags {
        transaction
            .execute(
                "INSERT INTO knowledge_page_tags(page_id, tag) VALUES (?1, ?2)",
                params![page_id, tag],
            )
            .map_err(storage_error)?;
    }
    replace_path_projection(transaction, page_id, &input.path)?;
    transaction
        .execute(
            "DELETE FROM knowledge_pages_fts WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    transaction
        .execute(
            r#"
        INSERT INTO knowledge_pages_fts(page_id, title, summary, body, tags)
        VALUES (?1, ?2, ?3, ?4, ?5)
        "#,
            params![
                page_id,
                input.title,
                input.summary,
                input.body,
                input.tags.join(" ")
            ],
        )
        .map_err(storage_error)?;
    Ok(())
}

fn replace_path_projection(
    transaction: &Transaction<'_>,
    page_id: &str,
    path: &str,
) -> WikiStoreResult<()> {
    transaction
        .execute(
            "DELETE FROM knowledge_page_paths WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    let segments = path.split('/').collect::<Vec<_>>();
    for end in 1..=segments.len() {
        let projected_path = segments[..end].join("/");
        let parent_path = (end > 1).then(|| segments[..end - 1].join("/"));
        transaction
            .execute(
                r#"
            INSERT INTO knowledge_page_paths(page_id, path, parent_path, depth)
            VALUES (?1, ?2, ?3, ?4)
            "#,
                params![page_id, projected_path, parent_path, (end - 1) as i64],
            )
            .map_err(storage_error)?;
    }
    Ok(())
}

fn page_ids_for_source(connection: &Connection, source_id: &str) -> WikiStoreResult<Vec<String>> {
    let ids = bounded_string_query(
        connection,
        "SELECT page_id FROM knowledge_page_sources WHERE source_id = ?1 ORDER BY page_id ASC LIMIT ?2",
        params![source_id, (MAX_PAGES_PER_SOURCE + 1) as i64],
    )?;
    validate_bounded_count("source pages", ids.len(), MAX_PAGES_PER_SOURCE)?;
    Ok(ids)
}

fn delete_page_if_orphan(transaction: &Transaction<'_>, page_id: &str) -> WikiStoreResult<bool> {
    let referenced = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_page_sources WHERE page_id = ?1)",
            params![page_id],
            |row| row.get::<_, bool>(0),
        )
        .map_err(storage_error)?;
    if referenced {
        return Ok(false);
    }
    transaction
        .execute(
            "DELETE FROM knowledge_pages_fts WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    transaction
        .execute(
            "DELETE FROM knowledge_pages WHERE page_id = ?1",
            params![page_id],
        )
        .map_err(storage_error)?;
    Ok(true)
}

fn fts_phrase(query: &str) -> String {
    format!("\"{}\"", query.replace('"', "\"\""))
}

fn placeholders(count: usize) -> String {
    std::iter::repeat_n("?", count)
        .collect::<Vec<_>>()
        .join(", ")
}

fn bounded_snippet(value: &str) -> String {
    value.chars().take(MAX_SNIPPET_CHARS).collect()
}

#[derive(Debug)]
struct JobItemState {
    source_id: String,
    source_hash: String,
    source_revision: u64,
    attempt_id: Option<String>,
    status: WikiJobStatus,
}

impl KnowledgeStore {
    /// Create a batch containing only live sources whose current fingerprint
    /// differs from their processed fingerprint. No dirty sources produces a
    /// durable zero-item `done` job rather than a fake running job.
    pub async fn create_processing_job(
        &self,
        request: WikiProcessingJobRequest,
    ) -> WikiStoreResult<WikiJobDetail> {
        self.with_connection(move |connection| {
            validate_job_request(&request)?;
            let transaction = immediate_transaction(connection)?;
            let mut sql = format!(
                r#"
                {SOURCE_SELECT}
                WHERE workspace_id = ?
                  AND status <> 'deleted'
                  AND (
                      processed_hash IS NULL OR processed_revision IS NULL
                      OR processed_hash <> current_hash
                      OR processed_revision <> current_revision
                  )
                "#
            );
            let mut parameters = vec![rusqlite::types::Value::from(request.workspace_id.clone())];
            if let Some(group_name) = &request.group_name {
                sql.push_str(" AND group_name = ?");
                parameters.push(group_name.clone().into());
            }
            if !request.source_ids.is_empty() {
                sql.push_str(&format!(
                    " AND source_id IN ({})",
                    placeholders(request.source_ids.len())
                ));
                parameters.extend(request.source_ids.iter().cloned().map(Into::into));
            }
            sql.push_str(" ORDER BY group_name ASC, path ASC, source_id ASC LIMIT ?");
            parameters.push((request.limit as i64).into());
            let sources = {
                let mut statement = transaction.prepare(&sql).map_err(storage_error)?;
                let rows = statement
                    .query_map(rusqlite::params_from_iter(parameters), source_from_row)
                    .map_err(storage_error)?;
                rows.map(|row| row.map_err(storage_error))
                    .collect::<WikiStoreResult<Vec<_>>>()?
            };
            let now = now_text();
            let job_id = new_id();
            let status = if sources.is_empty() {
                WikiJobStatus::Done
            } else {
                WikiJobStatus::Queued
            };
            transaction
                .execute(
                    r#"
                INSERT INTO knowledge_processing_jobs(
                    job_id, workspace_id, status, error_code, error_message,
                    created_at, updated_at, started_at, completed_at
                ) VALUES (?1, ?2, ?3, NULL, NULL, ?4, ?4, NULL, ?5)
                "#,
                    params![
                        job_id,
                        request.workspace_id,
                        job_status_name(status),
                        now,
                        (status == WikiJobStatus::Done).then_some(&now),
                    ],
                )
                .map_err(storage_error)?;
            for source in sources {
                ensure_revision_not_active(
                    &transaction,
                    &job_id,
                    &source.source_id,
                    &source.current_hash,
                    source.current_revision,
                )?;
                transaction
                    .execute(
                        r#"
                    INSERT INTO knowledge_job_items(
                        item_id, job_id, source_id, source_hash, source_revision,
                        attempt_id, attempt_count, status, error_code, error_message,
                        created_at, updated_at, started_at, completed_at
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, NULL, 0, 'queued', NULL, NULL,
                        ?6, ?6, NULL, NULL
                    )
                    "#,
                        params![
                            new_id(),
                            job_id,
                            source.source_id,
                            source.current_hash,
                            u64_to_i64(source.current_revision)?,
                            now,
                        ],
                    )
                    .map_err(storage_error)?;
            }
            let detail = load_job_detail_required(&transaction, &job_id)?;
            transaction.commit().map_err(storage_error)?;
            Ok(detail)
        })
        .await
    }

    pub async fn get_processing_job(&self, job_id: &str) -> WikiStoreResult<Option<WikiJobDetail>> {
        let job_id = job_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            load_job_detail(connection, &job_id)
        })
        .await
    }

    pub async fn list_processing_jobs(
        &self,
        workspace_id: &str,
        limit: usize,
    ) -> WikiStoreResult<Vec<WikiJobDetail>> {
        let workspace_id = workspace_id.to_string();
        self.with_connection(move |connection| {
            validate_named_text("workspace ID", &workspace_id, MAX_WIKI_PAGE_KEY_BYTES)?;
            let limit = validate_list_limit(limit)?;
            let ids = bounded_string_query(
                connection,
                r#"
                SELECT job_id FROM knowledge_processing_jobs
                WHERE workspace_id = ?1
                ORDER BY created_at DESC, job_id DESC LIMIT ?2
                "#,
                params![workspace_id, limit],
            )?;
            ids.iter()
                .map(|job_id| load_job_detail_required(connection, job_id))
                .collect()
        })
        .await
    }

    /// Bind the first execution attempt to one Product Session and optional run.
    pub async fn start_processing_job(
        &self,
        job_id: &str,
        session_id: String,
        run_id: Option<String>,
    ) -> WikiStoreResult<WikiJobAttempt> {
        let job_id = job_id.to_string();
        self.with_connection(move |connection| {
            validate_attempt_binding(&session_id, run_id.as_deref())?;
            let transaction = immediate_transaction(connection)?;
            let status = load_job_status(&transaction, &job_id)?
                .ok_or_else(|| not_found(WIKI_JOB_NOT_FOUND, "processing job was not found"))?;
            if status != WikiJobStatus::Queued {
                return Err(job_state_conflict(
                    "only a queued job can start its first attempt",
                ));
            }
            let now = now_text();
            let attempt =
                insert_job_attempt(&transaction, &job_id, Some(session_id), run_id, &now)?;
            let changed = transaction
                .execute(
                    r#"
                UPDATE knowledge_job_items
                SET attempt_id = ?2, attempt_count = attempt_count + 1,
                    started_at = COALESCE(started_at, ?3), updated_at = ?3
                WHERE job_id = ?1 AND status = 'queued'
                "#,
                    params![job_id, attempt.attempt_id, now],
                )
                .map_err(storage_error)?;
            if changed == 0 {
                return Err(job_state_conflict("queued job has no queued source items"));
            }
            transaction
                .execute(
                    r#"
                UPDATE knowledge_processing_jobs
                SET status = 'running', started_at = COALESCE(started_at, ?2),
                    completed_at = NULL, updated_at = ?2,
                    error_code = NULL, error_message = NULL
                WHERE job_id = ?1
                "#,
                    params![job_id, now],
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    /// Resume an interrupted/failed/cancelled batch under a fresh batch attempt.
    /// Done items keep their original attempt binding. Stale and superseded
    /// fingerprints become explicitly skipped; active duplicates conflict.
    /// If no work remains, the new attempt itself is recorded as skipped.
    pub async fn resume_processing_job(
        &self,
        job_id: &str,
        session_id: String,
        run_id: Option<String>,
    ) -> WikiStoreResult<WikiJobAttempt> {
        self.resume_with_binding(job_id.to_string(), Some(session_id), run_id)
            .await
    }

    /// Atomically claim a safe resume before allocating a Product Session. The
    /// returned attempt initially has no session/run; attach them with
    /// [`Self::bind_attempt_run`] after launch allocation succeeds.
    pub async fn begin_processing_job_resume(
        &self,
        job_id: &str,
    ) -> WikiStoreResult<WikiJobAttempt> {
        self.resume_with_binding(job_id.to_string(), None, None)
            .await
    }

    async fn resume_with_binding(
        &self,
        job_id: String,
        session_id: Option<String>,
        run_id: Option<String>,
    ) -> WikiStoreResult<WikiJobAttempt> {
        let job_id = job_id.to_string();
        self.with_connection(move |connection| {
            if let Some(session_id) = &session_id {
                validate_attempt_binding(session_id, run_id.as_deref())?;
            } else if run_id.is_some() {
                return Err(job_state_conflict(
                    "a resume claim cannot bind a run before its session",
                ));
            }
            let transaction = immediate_transaction(connection)?;
            let status = load_job_status(&transaction, &job_id)?
                .ok_or_else(|| not_found(WIKI_JOB_NOT_FOUND, "processing job was not found"))?;
            if !matches!(
                status,
                WikiJobStatus::Interrupted | WikiJobStatus::Failed | WikiJobStatus::Cancelled
            ) {
                return Err(job_state_conflict(
                    "only an interrupted, failed, or cancelled job can resume",
                ));
            }
            let now = now_text();
            let selected_items = plan_resume_items(&transaction, &job_id, &now)?;
            transaction
                .execute(
                    r#"
                UPDATE knowledge_job_attempts
                SET status = 'interrupted', finished_at = COALESCE(finished_at, ?2),
                    error_code = COALESCE(error_code, 'wiki_attempt_superseded'),
                    error_message = COALESCE(error_message, 'a newer resume attempt owns the job')
                WHERE job_id = ?1 AND status IN ('queued', 'running')
                "#,
                    params![job_id, now],
                )
                .map_err(storage_error)?;
            let attempt = insert_job_attempt(&transaction, &job_id, session_id, run_id, &now)?;
            for item_id in &selected_items {
                transaction.execute(
                    r#"
                    UPDATE knowledge_job_items
                    SET attempt_id = ?3, attempt_count = attempt_count + 1,
                        status = 'queued', error_code = NULL, error_message = NULL,
                        started_at = ?4, completed_at = NULL, updated_at = ?4
                    WHERE job_id = ?1 AND item_id = ?2 AND status <> 'done'
                    "#,
                    params![job_id, item_id, attempt.attempt_id, now],
                ).map_err(storage_error)?;
            }
            if selected_items.is_empty() {
                transaction.execute(
                    r#"
                    UPDATE knowledge_job_attempts
                    SET status = 'skipped', finished_at = ?2,
                        error_code = 'wiki_no_resumable_items',
                        error_message = 'all remaining source fingerprints are stale or already processed'
                    WHERE attempt_id = ?1
                    "#,
                    params![attempt.attempt_id, now],
                ).map_err(storage_error)?;
                transaction.execute(
                    "UPDATE knowledge_processing_jobs SET error_code = NULL, error_message = NULL, completed_at = NULL WHERE job_id = ?1",
                    params![job_id],
                ).map_err(storage_error)?;
                finalize_job(&transaction, &job_id, &now)?;
            } else {
                transaction
                    .execute(
                        r#"
                    UPDATE knowledge_processing_jobs
                    SET status = 'running', started_at = COALESCE(started_at, ?2),
                        completed_at = NULL, updated_at = ?2,
                        error_code = NULL, error_message = NULL
                    WHERE job_id = ?1
                    "#,
                        params![job_id, now],
                    )
                    .map_err(storage_error)?;
            }
            let attempt = load_job_attempt(&transaction, &attempt.attempt_id)?
                .ok_or_else(|| storage_error("resume attempt disappeared during its transaction"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    pub async fn mark_job_item_running(
        &self,
        job_id: &str,
        item_id: &str,
        attempt_id: &str,
    ) -> WikiStoreResult<bool> {
        let job_id = job_id.to_string();
        let item_id = item_id.to_string();
        let attempt_id = attempt_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            validate_page_id(&item_id)?;
            validate_page_id(&attempt_id)?;
            let transaction = immediate_transaction(connection)?;
            let item = load_job_item_state(&transaction, &job_id, &item_id)?;
            if item.status == WikiJobStatus::Done {
                return Ok(false);
            }
            if item.status != WikiJobStatus::Queued
                || item.attempt_id.as_deref() != Some(&attempt_id)
            {
                return Err(job_state_conflict(
                    "item is not queued to the current batch attempt",
                ));
            }
            let changed = transaction
                .execute(
                    r#"
                UPDATE knowledge_job_items
                SET status = 'running', started_at = COALESCE(started_at, ?4), updated_at = ?4
                WHERE job_id = ?1 AND item_id = ?2 AND attempt_id = ?3 AND status = 'queued'
                  AND EXISTS (
                      SELECT 1 FROM knowledge_processing_jobs
                      WHERE job_id = ?1 AND status = 'running'
                  )
                "#,
                    params![job_id, item_id, attempt_id, now_text()],
                )
                .map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(changed == 1)
        })
        .await
    }

    /// Atomically replace one source's complete derived page set, stable-ID
    /// links, projections and FTS rows, then mark its processed fingerprint and
    /// job item done. Stale sources skip without touching derived content.
    pub async fn apply_source_pages(
        &self,
        job_id: &str,
        item_id: &str,
        attempt_id: &str,
        pages: Vec<WikiPageInput>,
    ) -> WikiStoreResult<WikiApplyOutcome> {
        let job_id = job_id.to_string();
        let item_id = item_id.to_string();
        let attempt_id = attempt_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            validate_page_id(&item_id)?;
            validate_page_id(&attempt_id)?;
            let pages = normalize_page_inputs(pages)?;
            let transaction = immediate_transaction(connection)?;
            let item = load_job_item_state(&transaction, &job_id, &item_id)?;
            if item.status == WikiJobStatus::Done {
                transaction.commit().map_err(storage_error)?;
                return Ok(WikiApplyOutcome::AlreadyDone);
            }
            if item.status != WikiJobStatus::Running
                || item.attempt_id.as_deref() != Some(&attempt_id)
                || load_job_status(&transaction, &job_id)? != Some(WikiJobStatus::Running)
            {
                return Err(job_state_conflict("item is not running under the supplied attempt"));
            }
            let source = load_source(&transaction, &item.source_id)?
                .ok_or_else(|| not_found(WIKI_SOURCE_NOT_FOUND, "job item source was not found"))?;
            let now = now_text();
            if source.status == WikiSourceStatus::Deleted
                || source.current_hash != item.source_hash
                || source.current_revision != item.source_revision
            {
                transaction.execute(
                    r#"
                    UPDATE knowledge_job_items
                    SET status = 'skipped', error_code = 'wiki_source_revision_changed',
                        error_message = 'source changed or was deleted after this job was created',
                        completed_at = ?4, updated_at = ?4
                    WHERE job_id = ?1 AND item_id = ?2 AND attempt_id = ?3 AND status = 'running'
                    "#,
                    params![job_id, item_id, attempt_id, now],
                ).map_err(storage_error)?;
                finalize_job(&transaction, &job_id, &now)?;
                transaction.commit().map_err(storage_error)?;
                return Ok(WikiApplyOutcome::Stale);
            }
            if let Some((owner_job_id, owner_item_id)) = completed_revision_owner(
                &transaction,
                &job_id,
                &item.source_id,
                &item.source_hash,
                item.source_revision,
            )? {
                transaction.execute(
                    r#"
                    UPDATE knowledge_job_items
                    SET status = 'skipped', error_code = 'wiki_revision_already_processed',
                        error_message = ?4, completed_at = ?5, updated_at = ?5
                    WHERE job_id = ?1 AND item_id = ?2 AND attempt_id = ?3 AND status = 'running'
                    "#,
                    params![
                        job_id,
                        item_id,
                        attempt_id,
                        format!("exact source revision was completed by job {owner_job_id}, item {owner_item_id}"),
                        now,
                    ],
                ).map_err(storage_error)?;
                finalize_job(&transaction, &job_id, &now)?;
                transaction.commit().map_err(storage_error)?;
                return Ok(WikiApplyOutcome::Superseded);
            }
            ensure_revision_not_active(
                &transaction,
                &job_id,
                &item.source_id,
                &item.source_hash,
                item.source_revision,
            )?;

            let previous_page_ids = page_ids_for_source(&transaction, &item.source_id)?;
            let mut page_ids_by_key = BTreeMap::new();
            let mut incoming_page_ids = BTreeSet::new();
            for input in &pages {
                let existing = transaction.query_row(
                    "SELECT page_id, revision, created_at FROM knowledge_pages WHERE page_key = ?1",
                    params![input.key],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?)),
                ).optional().map_err(storage_error)?;
                if let Some((path_page_id, path_key)) = transaction.query_row(
                    "SELECT page_id, page_key FROM knowledge_pages WHERE logical_path = ?1",
                    params![input.path],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                ).optional().map_err(storage_error)?
                    && (path_key != input.key
                        || existing.as_ref().is_some_and(|(page_id, _, _)| *page_id != path_page_id))
                {
                    return Err(conflict("page path already belongs to a different stable key"));
                }
                let existing_page = match &existing {
                    Some((page_id, _, _)) => Some(load_page_required(&transaction, page_id)?),
                    None => None,
                };
                let content_unchanged = existing_page
                    .as_ref()
                    .is_some_and(|page| page_contribution_matches(page, input));
                if existing_page.as_ref().is_some_and(|page| {
                    page.source_ids
                        .iter()
                        .any(|source_id| source_id != &item.source_id)
                }) && !content_unchanged
                {
                    return Err(WikiError::new(
                        WIKI_PROVENANCE_CONFLICT,
                        format!(
                            "shared page key '{}' has different canonical content from another source",
                            input.key
                        ),
                    ));
                }
                let (page_id, revision, created_at, updated_at, write_content) =
                    match existing {
                        Some((page_id, revision, created_at)) => {
                            let revision = positive_u64(revision)?;
                            if content_unchanged {
                                let page = existing_page
                                    .ok_or_else(|| storage_error("existing page was not loaded"))?;
                                (page_id, revision, created_at, page.updated_at.to_rfc3339(), false)
                            } else {
                                (
                                    page_id,
                                    revision.saturating_add(1),
                                    created_at,
                                    now.clone(),
                                    true,
                                )
                            }
                        }
                        None => (new_wiki_page_id(), 1, now.clone(), now.clone(), true),
                    };
                if write_content {
                    transaction.execute(
                    r#"
                    INSERT INTO knowledge_pages(
                        page_id, page_key, logical_path, title, summary, body, metadata_json,
                        revision, created_at, updated_at
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, '{}', ?7, ?8, ?9)
                    ON CONFLICT(page_key) DO UPDATE SET
                        logical_path = excluded.logical_path, title = excluded.title,
                        summary = excluded.summary, body = excluded.body,
                        metadata_json = excluded.metadata_json,
                        revision = excluded.revision, updated_at = excluded.updated_at
                    "#,
                    params![
                        page_id,
                        input.key,
                        input.path,
                        input.title,
                        input.summary,
                        input.body,
                        u64_to_i64(revision)?,
                        created_at,
                        updated_at,
                    ],
                ).map_err(storage_error)?;
                }
                transaction.execute(
                    "INSERT OR IGNORE INTO knowledge_page_sources(page_id, source_id, created_at) VALUES (?1, ?2, ?3)",
                    params![page_id, item.source_id, now],
                ).map_err(storage_error)?;
                let source_count = transaction.query_row(
                    "SELECT COUNT(*) FROM knowledge_page_sources WHERE page_id = ?1",
                    params![page_id],
                    |row| row.get::<_, i64>(0),
                ).map_err(storage_error)?;
                if source_count as usize > MAX_WIKI_PAGE_SOURCES {
                    return Err(WikiError::new(
                        crate::knowledge::WIKI_COUNT_EXCEEDED,
                        "page exceeds its source provenance bound",
                    ));
                }
                if write_content {
                    replace_page_projections(&transaction, &page_id, input)?;
                }
                page_ids_by_key.insert(input.key.clone(), page_id.clone());
                incoming_page_ids.insert(page_id.clone());
                resolve_pending_links_for_page(&transaction, &input.key, &page_id)?;
            }

            for previous_page_id in previous_page_ids {
                if incoming_page_ids.contains(&previous_page_id) {
                    continue;
                }
                transaction.execute(
                    "DELETE FROM knowledge_page_sources WHERE page_id = ?1 AND source_id = ?2",
                    params![previous_page_id, item.source_id],
                ).map_err(storage_error)?;
                transaction.execute(
                    "DELETE FROM knowledge_page_links WHERE source_page_id = ?1 AND origin_source_id = ?2",
                    params![previous_page_id, item.source_id],
                ).map_err(storage_error)?;
                transaction.execute(
                    "DELETE FROM knowledge_pending_links WHERE source_page_id = ?1 AND origin_source_id = ?2",
                    params![previous_page_id, item.source_id],
                ).map_err(storage_error)?;
                delete_page_if_orphan(&transaction, &previous_page_id)?;
            }

            for input in &pages {
                let source_page_id = page_ids_by_key
                    .get(&input.key)
                    .ok_or_else(|| storage_error("normalized page lost its stable ID"))?;
                transaction.execute(
                    "DELETE FROM knowledge_page_links WHERE source_page_id = ?1 AND origin_source_id = ?2",
                    params![source_page_id, item.source_id],
                ).map_err(storage_error)?;
                transaction.execute(
                    "DELETE FROM knowledge_pending_links WHERE source_page_id = ?1 AND origin_source_id = ?2",
                    params![source_page_id, item.source_id],
                ).map_err(storage_error)?;
                for link in &input.outgoing_links {
                    let target_page_id = match page_ids_by_key.get(&link.target_key) {
                        Some(page_id) => Some(page_id.clone()),
                        None => transaction.query_row(
                            "SELECT page_id FROM knowledge_pages WHERE page_key = ?1",
                            params![link.target_key],
                            |row| row.get::<_, String>(0),
                        ).optional().map_err(storage_error)?,
                    };
                    if let Some(target_page_id) = target_page_id {
                        transaction.execute(
                            r#"
                            INSERT OR IGNORE INTO knowledge_page_links(
                                source_page_id, target_page_id, origin_source_id, created_at
                            ) VALUES (?1, ?2, ?3, ?4)
                            "#,
                            params![source_page_id, target_page_id, item.source_id, now],
                        ).map_err(storage_error)?;
                        transaction.execute(
                            r#"
                            DELETE FROM knowledge_pending_links
                            WHERE source_page_id = ?1 AND target_key = ?2 AND origin_source_id = ?3
                            "#,
                            params![source_page_id, link.target_key, item.source_id],
                        ).map_err(storage_error)?;
                    } else {
                        transaction.execute(
                            r#"
                            INSERT OR IGNORE INTO knowledge_pending_links(
                                source_page_id, target_key, origin_source_id, created_at
                            ) VALUES (?1, ?2, ?3, ?4)
                            "#,
                            params![source_page_id, link.target_key, item.source_id, now],
                        ).map_err(storage_error)?;
                    }
                }
            }

            transaction.execute(
                r#"
                UPDATE knowledge_sources
                SET processed_hash = ?2, processed_revision = ?3, processed_at = ?4,
                    status = 'ready', error_code = NULL, error_message = NULL, updated_at = ?4
                WHERE source_id = ?1
                "#,
                params![
                    item.source_id,
                    item.source_hash,
                    u64_to_i64(item.source_revision)?,
                    now,
                ],
            ).map_err(storage_error)?;
            transaction.execute(
                r#"
                UPDATE knowledge_job_items
                SET status = 'done', error_code = NULL, error_message = NULL,
                    completed_at = ?4, updated_at = ?4
                WHERE job_id = ?1 AND item_id = ?2 AND attempt_id = ?3 AND status = 'running'
                "#,
                params![job_id, item_id, attempt_id, now],
            ).map_err(storage_error)?;
            finalize_job(&transaction, &job_id, &now)?;
            transaction.commit().map_err(storage_error)?;
            Ok(WikiApplyOutcome::Applied)
        })
        .await
    }

    /// Mark one running item failed without modifying any other source. The
    /// handled fingerprint prevents unchanged failures from spawning new jobs;
    /// explicit resume creates a fresh attempt for retry.
    pub async fn mark_job_item_failed(
        &self,
        job_id: &str,
        item_id: &str,
        attempt_id: &str,
        error: WikiError,
    ) -> WikiStoreResult<bool> {
        let job_id = job_id.to_string();
        let item_id = item_id.to_string();
        let attempt_id = attempt_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            validate_page_id(&item_id)?;
            validate_page_id(&attempt_id)?;
            validate_diagnostic(&error)?;
            let transaction = immediate_transaction(connection)?;
            let item = load_job_item_state(&transaction, &job_id, &item_id)?;
            if item.status == WikiJobStatus::Done {
                return Ok(false);
            }
            if item.status != WikiJobStatus::Running
                || item.attempt_id.as_deref() != Some(&attempt_id)
            {
                return Err(job_state_conflict("only the current running item can fail"));
            }
            let now = now_text();
            transaction
                .execute(
                    r#"
                UPDATE knowledge_job_items
                SET status = 'failed', error_code = ?4, error_message = ?5,
                    completed_at = ?6, updated_at = ?6
                WHERE job_id = ?1 AND item_id = ?2 AND attempt_id = ?3 AND status = 'running'
                "#,
                    params![job_id, item_id, attempt_id, error.code, error.message, now],
                )
                .map_err(storage_error)?;
            transaction
                .execute(
                    r#"
                UPDATE knowledge_sources
                SET status = 'failed', processed_hash = current_hash,
                    processed_revision = current_revision, processed_at = ?2,
                    error_code = ?3, error_message = ?4, updated_at = ?2
                WHERE source_id = ?1
                  AND current_hash = ?5 AND current_revision = ?6 AND status <> 'deleted'
                "#,
                    params![
                        item.source_id,
                        now,
                        error.code,
                        error.message,
                        item.source_hash,
                        u64_to_i64(item.source_revision)?,
                    ],
                )
                .map_err(storage_error)?;
            finalize_job(&transaction, &job_id, &now)?;
            transaction.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    pub async fn cancel_processing_job(&self, job_id: &str) -> WikiStoreResult<bool> {
        let job_id = job_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            let transaction = immediate_transaction(connection)?;
            let Some(status) = load_job_status(&transaction, &job_id)? else {
                return Ok(false);
            };
            if !matches!(status, WikiJobStatus::Queued | WikiJobStatus::Running) {
                return Ok(true);
            }
            let now = now_text();
            transaction.execute(
                r#"
                UPDATE knowledge_job_items
                SET status = 'interrupted', error_code = 'wiki_job_cancelled',
                    error_message = 'processing job was cancelled before this item completed',
                    completed_at = ?2, updated_at = ?2
                WHERE job_id = ?1 AND status IN ('queued', 'running')
                "#,
                params![job_id, now],
            ).map_err(storage_error)?;
            transaction.execute(
                r#"
                UPDATE knowledge_job_attempts
                SET status = 'cancelled', finished_at = COALESCE(finished_at, ?2),
                    error_code = COALESCE(error_code, 'wiki_job_cancelled'),
                    error_message = COALESCE(error_message, 'processing job was cancelled')
                WHERE job_id = ?1 AND status IN ('queued', 'running')
                "#,
                params![job_id, now],
            ).map_err(storage_error)?;
            transaction.execute(
                r#"
                UPDATE knowledge_processing_jobs
                SET status = 'cancelled', completed_at = ?2, updated_at = ?2,
                    error_code = 'wiki_job_cancelled', error_message = 'processing job was cancelled'
                WHERE job_id = ?1 AND status IN ('queued', 'running')
                "#,
                params![job_id, now],
            ).map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(true)
        })
        .await
    }

    /// Attach a Product Session/run after allocation. An unbound resume claim is
    /// bound once; a different established session or run is never overwritten.
    pub async fn bind_attempt_run(
        &self,
        attempt_id: &str,
        session_id: &str,
        run_id: &str,
    ) -> WikiStoreResult<WikiJobAttempt> {
        let attempt_id = attempt_id.to_string();
        let session_id = session_id.to_string();
        let run_id = run_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&attempt_id)?;
            validate_attempt_binding(&session_id, Some(&run_id))?;
            let transaction = immediate_transaction(connection)?;
            let current = load_job_attempt(&transaction, &attempt_id)?
                .ok_or_else(|| not_found(WIKI_JOB_NOT_FOUND, "job attempt was not found"))?;
            if current
                .session_id
                .as_deref()
                .is_some_and(|existing| existing != session_id)
                || current
                    .run_id
                    .as_deref()
                    .is_some_and(|existing| existing != run_id)
            {
                return Err(job_state_conflict(
                    "attempt session/run binding does not match its durable provenance",
                ));
            }
            let bound = transaction
                .execute(
                    r#"
                UPDATE knowledge_job_attempts
                SET product_session_id = ?2, run_id = ?3
                WHERE attempt_id = ?1
                  AND (product_session_id IS NULL OR product_session_id = ?2)
                  AND (run_id IS NULL OR run_id = ?3)
                "#,
                    params![attempt_id, session_id, run_id],
                )
                .map_err(storage_error)?;
            if bound != 1 {
                return Err(job_state_conflict(
                    "attempt binding changed before it could be committed",
                ));
            }
            let attempt = load_job_attempt(&transaction, &attempt_id)?
                .ok_or_else(|| storage_error("bound job attempt is missing"))?;
            transaction.commit().map_err(storage_error)?;
            Ok(attempt)
        })
        .await
    }

    /// Reconcile only one attempt after its Product Session/run becomes
    /// terminal. Items belonging to other attempts and all done/failed/skipped
    /// items are preserved exactly.
    pub async fn reconcile_attempt(
        &self,
        job_id: &str,
        attempt_id: &str,
    ) -> WikiStoreResult<usize> {
        let job_id = job_id.to_string();
        let attempt_id = attempt_id.to_string();
        self.with_connection(move |connection| {
            validate_page_id(&job_id)?;
            validate_page_id(&attempt_id)?;
            let transaction = immediate_transaction(connection)?;
            let attempt = load_job_attempt(&transaction, &attempt_id)?
                .ok_or_else(|| not_found(WIKI_JOB_NOT_FOUND, "job attempt was not found"))?;
            if attempt.job_id != job_id {
                return Err(job_state_conflict("attempt does not belong to the supplied job"));
            }
            let now = now_text();
            let items = transaction.execute(
                r#"
                UPDATE knowledge_job_items
                SET status = 'interrupted', error_code = 'wiki_attempt_interrupted',
                    error_message = 'the Product Session/run ended before this item completed',
                    completed_at = COALESCE(completed_at, ?3), updated_at = ?3
                WHERE job_id = ?1 AND attempt_id = ?2 AND status IN ('queued', 'running')
                "#,
                params![job_id, attempt_id, now],
            ).map_err(storage_error)?;
            transaction.execute(
                r#"
                UPDATE knowledge_job_attempts
                SET status = 'interrupted', finished_at = COALESCE(finished_at, ?3),
                    error_code = COALESCE(error_code, 'wiki_attempt_interrupted'),
                    error_message = COALESCE(error_message, 'the Product Session/run ended before this attempt completed')
                WHERE job_id = ?1 AND attempt_id = ?2 AND status IN ('queued', 'running')
                "#,
                params![job_id, attempt_id, now],
            ).map_err(storage_error)?;
            finalize_job(&transaction, &job_id, &now)?;
            transaction.commit().map_err(storage_error)?;
            Ok(items)
        })
        .await
    }

    /// Startup crash recovery. Queued and running jobs/attempts and their
    /// incomplete items are interrupted, including a kill before attempt start.
    /// Done and failed items and terminal jobs are left alone.
    pub async fn recover_interrupted(&self) -> WikiStoreResult<WikiRecovery> {
        self.with_connection(recover_interrupted_in).await
    }

    /// Synchronous startup counterpart using the exact same transaction as
    /// [`Self::recover_interrupted`]. The caller must initialize `StateIndex`
    /// first; like every store operation, this never creates a missing DB file.
    pub fn recover_interrupted_blocking(&self) -> WikiStoreResult<WikiRecovery> {
        let mut connection = self.open_connection()?;
        recover_interrupted_in(&mut connection)
    }

    /// Conservatively reconcile active items left under terminal jobs. They are
    /// interrupted, never promoted to done; already terminal items stay intact.
    pub async fn reconcile_terminal_jobs(&self) -> WikiStoreResult<usize> {
        self.with_connection(move |connection| {
            let transaction = immediate_transaction(connection)?;
            let now = now_text();
            let items = transaction.execute(
                r#"
                UPDATE knowledge_job_items
                SET status = 'interrupted',
                    error_code = COALESCE(error_code, 'wiki_terminal_item_incomplete'),
                    error_message = COALESCE(error_message, 'terminal job contained an incomplete item'),
                    completed_at = COALESCE(completed_at, ?1), updated_at = ?1
                WHERE status IN ('queued', 'running')
                  AND job_id IN (
                      SELECT job_id FROM knowledge_processing_jobs
                      WHERE status IN ('done', 'failed', 'cancelled', 'interrupted', 'skipped')
                  )
                "#,
                params![now],
            ).map_err(storage_error)?;
            transaction.execute(
                r#"
                UPDATE knowledge_job_attempts
                SET status = CASE WHEN EXISTS (
                        SELECT 1 FROM knowledge_processing_jobs j
                        WHERE j.job_id = knowledge_job_attempts.job_id AND j.status = 'cancelled'
                    ) THEN 'cancelled' ELSE 'interrupted' END,
                    finished_at = COALESCE(finished_at, ?1),
                    error_code = COALESCE(error_code, 'wiki_terminal_attempt_incomplete'),
                    error_message = COALESCE(error_message, 'terminal job contained an active attempt')
                WHERE status IN ('queued', 'running')
                  AND job_id IN (
                      SELECT job_id FROM knowledge_processing_jobs
                      WHERE status IN ('done', 'failed', 'cancelled', 'interrupted', 'skipped')
                  )
                "#,
                params![now],
            ).map_err(storage_error)?;
            // A previously successful job with an incomplete/failed item is not
            // still a success after reconciliation. Skipped items are compatible
            // with done; interrupted and failed items are not.
            transaction.execute(
                r#"
                UPDATE knowledge_processing_jobs
                SET status = CASE WHEN EXISTS (
                        SELECT 1 FROM knowledge_job_items i
                        WHERE i.job_id = knowledge_processing_jobs.job_id AND i.status = 'failed'
                    ) THEN 'failed' ELSE 'interrupted' END,
                    completed_at = COALESCE(completed_at, ?1), updated_at = ?1,
                    error_code = COALESCE(error_code, 'wiki_terminal_item_incomplete'),
                    error_message = COALESCE(error_message, 'a supposedly done job contained incomplete work')
                WHERE status = 'done'
                  AND EXISTS (
                      SELECT 1 FROM knowledge_job_items i
                      WHERE i.job_id = knowledge_processing_jobs.job_id
                        AND i.status IN ('failed', 'interrupted')
                  )
                "#,
                params![now],
            ).map_err(storage_error)?;
            transaction.commit().map_err(storage_error)?;
            Ok(items)
        })
        .await
    }
}

fn recover_interrupted_in(connection: &mut Connection) -> WikiStoreResult<WikiRecovery> {
    let transaction = immediate_transaction(connection)?;
    let now = now_text();
    let items = transaction
        .execute(
            r#"
        UPDATE knowledge_job_items
        SET status = 'interrupted', error_code = 'wiki_job_interrupted',
            error_message = 'process stopped before this item completed',
            completed_at = ?1, updated_at = ?1
        WHERE status IN ('queued', 'running')
          AND job_id IN (SELECT job_id FROM knowledge_processing_jobs WHERE status IN ('queued', 'running'))
        "#,
            params![now],
        )
        .map_err(storage_error)?;
    let attempts = transaction
        .execute(
            r#"
        UPDATE knowledge_job_attempts
        SET status = 'interrupted', finished_at = COALESCE(finished_at, ?1),
            error_code = COALESCE(error_code, 'wiki_job_interrupted'),
            error_message = COALESCE(error_message, 'process stopped before this attempt completed')
        WHERE status IN ('queued', 'running')
          AND job_id IN (SELECT job_id FROM knowledge_processing_jobs WHERE status IN ('queued', 'running'))
        "#,
            params![now],
        )
        .map_err(storage_error)?;
    let jobs = transaction
        .execute(
            r#"
        UPDATE knowledge_processing_jobs
        SET status = 'interrupted', completed_at = ?1, updated_at = ?1,
            error_code = 'wiki_job_interrupted',
            error_message = 'process stopped before the processing job completed'
        WHERE status IN ('queued', 'running')
        "#,
            params![now],
        )
        .map_err(storage_error)?;
    transaction.commit().map_err(storage_error)?;
    Ok(WikiRecovery {
        jobs,
        attempts,
        items,
    })
}

fn plan_resume_items(
    transaction: &Transaction<'_>,
    job_id: &str,
    now: &str,
) -> WikiStoreResult<Vec<String>> {
    let items = load_job_items(transaction, job_id)?;
    let mut selected = Vec::new();
    for item in items
        .into_iter()
        .filter(|item| item.status != WikiJobStatus::Done)
    {
        let source = load_source(transaction, &item.source_id)?;
        let stale = source.as_ref().is_none_or(|source| {
            source.status == WikiSourceStatus::Deleted
                || source.current_hash != item.source_hash
                || source.current_revision != item.source_revision
        });
        if stale {
            skip_resume_item(
                transaction,
                job_id,
                &item.item_id,
                "wiki_source_revision_changed",
                "source changed or was deleted; its current revision requires a new job",
                now,
            )?;
            continue;
        }
        if let Some((owner_job_id, owner_item_id)) = completed_revision_owner(
            transaction,
            job_id,
            &item.source_id,
            &item.source_hash,
            item.source_revision,
        )? {
            skip_resume_item(
                transaction,
                job_id,
                &item.item_id,
                "wiki_revision_already_processed",
                &format!(
                    "exact source revision was completed by job {owner_job_id}, item {owner_item_id}"
                ),
                now,
            )?;
            continue;
        }
        ensure_revision_not_active(
            transaction,
            job_id,
            &item.source_id,
            &item.source_hash,
            item.source_revision,
        )?;
        selected.push(item.item_id);
    }
    Ok(selected)
}

fn skip_resume_item(
    transaction: &Transaction<'_>,
    job_id: &str,
    item_id: &str,
    code: &str,
    message: &str,
    now: &str,
) -> WikiStoreResult<()> {
    transaction
        .execute(
            r#"
        UPDATE knowledge_job_items
        SET status = 'skipped', error_code = ?3, error_message = ?4,
            completed_at = COALESCE(completed_at, ?5), updated_at = ?5
        WHERE job_id = ?1 AND item_id = ?2 AND status <> 'done'
        "#,
            params![job_id, item_id, code, message, now],
        )
        .map_err(storage_error)?;
    Ok(())
}

fn completed_revision_owner(
    connection: &Connection,
    current_job_id: &str,
    source_id: &str,
    source_hash: &str,
    source_revision: u64,
) -> WikiStoreResult<Option<(String, String)>> {
    connection
        .query_row(
            r#"
        SELECT job_id, item_id FROM knowledge_job_items
        WHERE job_id <> ?1 AND source_id = ?2 AND source_hash = ?3
          AND source_revision = ?4 AND status = 'done'
        ORDER BY updated_at DESC, job_id DESC, item_id DESC LIMIT 1
        "#,
            params![
                current_job_id,
                source_id,
                source_hash,
                u64_to_i64(source_revision)?
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(storage_error)
}

fn ensure_revision_not_active(
    connection: &Connection,
    current_job_id: &str,
    source_id: &str,
    source_hash: &str,
    source_revision: u64,
) -> WikiStoreResult<()> {
    let owner = connection
        .query_row(
            r#"
        SELECT i.job_id, i.item_id
        FROM knowledge_job_items i
        JOIN knowledge_processing_jobs j ON j.job_id = i.job_id
        WHERE i.job_id <> ?1 AND i.source_id = ?2 AND i.source_hash = ?3
          AND i.source_revision = ?4 AND i.status IN ('queued', 'running')
          AND j.status IN ('queued', 'running')
        ORDER BY j.updated_at DESC, i.job_id DESC, i.item_id DESC LIMIT 1
        "#,
            params![
                current_job_id,
                source_id,
                source_hash,
                u64_to_i64(source_revision)?
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(storage_error)?;
    if let Some((job_id, item_id)) = owner {
        return Err(job_state_conflict(&format!(
            "source revision is already actively owned by job {job_id}, item {item_id}"
        )));
    }
    Ok(())
}

fn validate_job_request(request: &WikiProcessingJobRequest) -> WikiStoreResult<()> {
    validate_named_text(
        "workspace ID",
        &request.workspace_id,
        MAX_WIKI_PAGE_KEY_BYTES,
    )?;
    if let Some(group_name) = &request.group_name {
        validate_named_text("group name", group_name, MAX_WIKI_PAGE_KEY_BYTES)?;
    }
    validate_bounded_count(
        "job source filters",
        request.source_ids.len(),
        MAX_WIKI_SEARCH_FILTERS,
    )?;
    for source_id in &request.source_ids {
        validate_page_id(source_id)?;
    }
    if request.limit == 0 || request.limit > MAX_JOB_SOURCES {
        return Err(WikiError::new(
            WIKI_INVALID_JOB_REQUEST,
            format!("job source limit must be in 1..={MAX_JOB_SOURCES}"),
        ));
    }
    Ok(())
}

fn validate_attempt_binding(session_id: &str, run_id: Option<&str>) -> WikiStoreResult<()> {
    validate_named_text("Product Session ID", session_id, MAX_WIKI_PAGE_KEY_BYTES)?;
    if let Some(run_id) = run_id {
        validate_named_text("run ID", run_id, MAX_WIKI_PAGE_KEY_BYTES)?;
    }
    Ok(())
}

fn insert_job_attempt(
    transaction: &Transaction<'_>,
    job_id: &str,
    session_id: Option<String>,
    run_id: Option<String>,
    now: &str,
) -> WikiStoreResult<WikiJobAttempt> {
    let previous = transaction
        .query_row(
            "SELECT COALESCE(MAX(attempt_number), 0) FROM knowledge_job_attempts WHERE job_id = ?1",
            params![job_id],
            |row| row.get::<_, i64>(0),
        )
        .map_err(storage_error)?;
    let attempt_number = nonnegative_u64(previous)?.saturating_add(1);
    let attempt_id = new_id();
    transaction
        .execute(
            r#"
        INSERT INTO knowledge_job_attempts(
            attempt_id, job_id, attempt_number, product_session_id, run_id, status,
            error_code, error_message, created_at, started_at, finished_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, 'running', NULL, NULL, ?6, ?6, NULL)
        "#,
            params![
                attempt_id,
                job_id,
                u64_to_i64(attempt_number)?,
                session_id,
                run_id,
                now,
            ],
        )
        .map_err(storage_error)?;
    load_job_attempt(transaction, &attempt_id)?
        .ok_or_else(|| storage_error("inserted job attempt is missing"))
}

fn load_job_status(
    connection: &Connection,
    job_id: &str,
) -> WikiStoreResult<Option<WikiJobStatus>> {
    connection
        .query_row(
            "SELECT status FROM knowledge_processing_jobs WHERE job_id = ?1",
            params![job_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(storage_error)?
        .map(|status| parse_job_status(&status))
        .transpose()
}

fn load_job_item_state(
    connection: &Connection,
    job_id: &str,
    item_id: &str,
) -> WikiStoreResult<JobItemState> {
    let row = connection
        .query_row(
            r#"
        SELECT source_id, source_hash, source_revision, attempt_id, status
        FROM knowledge_job_items WHERE job_id = ?1 AND item_id = ?2
        "#,
            params![job_id, item_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage_error)?
        .ok_or_else(|| not_found(WIKI_JOB_ITEM_NOT_FOUND, "processing job item was not found"))?;
    Ok(JobItemState {
        source_id: row.0,
        source_hash: row.1,
        source_revision: positive_u64(row.2)?,
        attempt_id: row.3,
        status: parse_job_status(&row.4)?,
    })
}

fn load_job_detail(
    connection: &Connection,
    job_id: &str,
) -> WikiStoreResult<Option<WikiJobDetail>> {
    if load_job_status(connection, job_id)?.is_none() {
        return Ok(None);
    }
    load_job_detail_required(connection, job_id).map(Some)
}

fn load_job_detail_required(
    connection: &Connection,
    job_id: &str,
) -> WikiStoreResult<WikiJobDetail> {
    let job_row = connection
        .query_row(
            r#"
        SELECT job_id, workspace_id, status, error_code, error_message,
               created_at, updated_at, started_at, completed_at
        FROM knowledge_processing_jobs WHERE job_id = ?1
        "#,
            params![job_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, Option<String>>(8)?,
                ))
            },
        )
        .map_err(storage_error)?;
    let items = load_job_items(connection, job_id)?;
    let attempts = load_job_attempts(connection, job_id)?;
    let total_items = items.len() as u64;
    let finished_items = items
        .iter()
        .filter(|item| item.status.is_terminal())
        .count() as u64;
    let job = WikiJob {
        job_id: job_row.0,
        workspace_id: job_row.1,
        status: parse_job_status(&job_row.2)?,
        total_items,
        finished_items,
        error_code: job_row.3,
        error_message: job_row.4,
        created_at: parse_time(&job_row.5)?,
        updated_at: parse_time(&job_row.6)?,
        started_at: job_row.7.map(|value| parse_time(&value)).transpose()?,
        finished_at: job_row.8.map(|value| parse_time(&value)).transpose()?,
    };
    Ok(WikiJobDetail {
        job,
        items,
        attempts,
    })
}

fn load_job_items(connection: &Connection, job_id: &str) -> WikiStoreResult<Vec<WikiJobItem>> {
    let mut statement = connection
        .prepare(
            r#"
        SELECT item_id, job_id, source_id, source_revision, source_hash, status,
               attempt_count, error_code, error_message, created_at, updated_at,
               started_at, completed_at
        FROM knowledge_job_items WHERE job_id = ?1
        ORDER BY source_id ASC, source_revision ASC, source_hash ASC
        LIMIT 501
        "#,
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![job_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
            ))
        })
        .map_err(storage_error)?;
    let items = rows
        .map(|row| {
            let row = row.map_err(storage_error)?;
            Ok(WikiJobItem {
                item_id: row.0,
                job_id: row.1,
                source_id: row.2,
                source_revision: positive_u64(row.3)?,
                source_hash: row.4,
                status: parse_job_status(&row.5)?,
                attempt_count: u32::try_from(nonnegative_u64(row.6)?)
                    .map_err(|_| corrupt("job item attempt count exceeds u32"))?,
                error_code: row.7,
                error_message: row.8,
                created_at: parse_time(&row.9)?,
                updated_at: parse_time(&row.10)?,
                started_at: row.11.map(|value| parse_time(&value)).transpose()?,
                finished_at: row.12.map(|value| parse_time(&value)).transpose()?,
            })
        })
        .collect::<WikiStoreResult<Vec<_>>>()?;
    validate_bounded_count("job items", items.len(), MAX_JOB_SOURCES)?;
    Ok(items)
}

fn load_job_attempts(
    connection: &Connection,
    job_id: &str,
) -> WikiStoreResult<Vec<WikiJobAttempt>> {
    let mut statement = connection
        .prepare(
            r#"
        SELECT attempt_id, job_id, attempt_number, product_session_id, run_id, status,
               error_code, error_message, created_at, started_at, finished_at
        FROM knowledge_job_attempts WHERE job_id = ?1
        ORDER BY attempt_number ASC LIMIT 1001
        "#,
        )
        .map_err(storage_error)?;
    let rows = statement
        .query_map(params![job_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<String>>(10)?,
            ))
        })
        .map_err(storage_error)?;
    let attempts = rows
        .map(|row| {
            let row = row.map_err(storage_error)?;
            Ok(WikiJobAttempt {
                attempt_id: row.0,
                job_id: row.1,
                attempt_number: u32::try_from(positive_u64(row.2)?)
                    .map_err(|_| corrupt("job attempt number exceeds u32"))?,
                session_id: row.3,
                run_id: row.4,
                status: parse_job_status(&row.5)?,
                error_code: row.6,
                error_message: row.7,
                created_at: parse_time(&row.8)?,
                started_at: row.9.map(|value| parse_time(&value)).transpose()?,
                finished_at: row.10.map(|value| parse_time(&value)).transpose()?,
            })
        })
        .collect::<WikiStoreResult<Vec<_>>>()?;
    validate_bounded_count("job attempts", attempts.len(), MAX_LIST_LIMIT)?;
    Ok(attempts)
}

fn load_job_attempt(
    connection: &Connection,
    attempt_id: &str,
) -> WikiStoreResult<Option<WikiJobAttempt>> {
    load_job_attempt_by_id(connection, attempt_id)
}

fn load_job_attempt_by_id(
    connection: &Connection,
    attempt_id: &str,
) -> WikiStoreResult<Option<WikiJobAttempt>> {
    let row = connection
        .query_row(
            r#"
        SELECT attempt_id, job_id, attempt_number, product_session_id, run_id, status,
               error_code, error_message, created_at, started_at, finished_at
        FROM knowledge_job_attempts WHERE attempt_id = ?1
        "#,
            params![attempt_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, Option<String>>(10)?,
                ))
            },
        )
        .optional()
        .map_err(storage_error)?;
    row.map(|row| {
        Ok(WikiJobAttempt {
            attempt_id: row.0,
            job_id: row.1,
            attempt_number: u32::try_from(positive_u64(row.2)?)
                .map_err(|_| corrupt("job attempt number exceeds u32"))?,
            session_id: row.3,
            run_id: row.4,
            status: parse_job_status(&row.5)?,
            error_code: row.6,
            error_message: row.7,
            created_at: parse_time(&row.8)?,
            started_at: row.9.map(|value| parse_time(&value)).transpose()?,
            finished_at: row.10.map(|value| parse_time(&value)).transpose()?,
        })
    })
    .transpose()
}

fn finalize_job(transaction: &Transaction<'_>, job_id: &str, now: &str) -> WikiStoreResult<()> {
    let current_status = load_job_status(transaction, job_id)?
        .ok_or_else(|| not_found(WIKI_JOB_NOT_FOUND, "processing job was not found"))?;
    let (active, failed, interrupted) = transaction
        .query_row(
            r#"
        SELECT
            SUM(CASE WHEN status IN ('queued', 'running') THEN 1 ELSE 0 END),
            SUM(CASE WHEN status = 'failed' THEN 1 ELSE 0 END),
            SUM(CASE WHEN status = 'interrupted' THEN 1 ELSE 0 END)
        FROM knowledge_job_items WHERE job_id = ?1
        "#,
            params![job_id],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .map_err(storage_error)?;
    let active = active.unwrap_or(0);
    let failed = failed.unwrap_or(0);
    let interrupted = interrupted.unwrap_or(0);
    if active > 0 {
        return Ok(());
    }
    let status = if current_status == WikiJobStatus::Cancelled {
        WikiJobStatus::Cancelled
    } else if failed > 0 {
        WikiJobStatus::Failed
    } else if interrupted > 0 {
        WikiJobStatus::Interrupted
    } else {
        WikiJobStatus::Done
    };
    transaction.execute(
        r#"
        UPDATE knowledge_processing_jobs
        SET status = ?2, completed_at = COALESCE(completed_at, ?3), updated_at = ?3,
            error_code = CASE
                WHEN ?2 = 'failed' THEN COALESCE(error_code, 'wiki_job_item_failed')
                WHEN ?2 = 'interrupted' THEN COALESCE(error_code, 'wiki_job_interrupted')
                ELSE error_code END,
            error_message = CASE
                WHEN ?2 = 'failed' THEN COALESCE(error_message, 'one or more source items failed')
                WHEN ?2 = 'interrupted' THEN COALESCE(error_message, 'one or more source items were interrupted')
                ELSE error_message END
        WHERE job_id = ?1
        "#,
        params![job_id, job_status_name(status), now],
    ).map_err(storage_error)?;
    transaction.execute(
        r#"
        UPDATE knowledge_job_attempts
        SET status = ?2, finished_at = COALESCE(finished_at, ?3),
            error_code = CASE WHEN ?2 = 'failed' THEN COALESCE(error_code, 'wiki_job_item_failed') ELSE error_code END,
            error_message = CASE WHEN ?2 = 'failed' THEN COALESCE(error_message, 'one or more source items failed') ELSE error_message END
        WHERE job_id = ?1 AND status IN ('queued', 'running')
        "#,
        params![job_id, job_status_name(status), now],
    ).map_err(storage_error)?;
    Ok(())
}

fn skip_active_items_for_deleted_source(
    transaction: &Transaction<'_>,
    source_id: &str,
    now: &str,
) -> WikiStoreResult<Vec<String>> {
    let job_ids = bounded_string_query(
        transaction,
        r#"
        SELECT DISTINCT job_id FROM knowledge_job_items
        WHERE source_id = ?1 AND status IN ('queued', 'running')
        ORDER BY job_id ASC LIMIT 1001
        "#,
        params![source_id],
    )?;
    validate_bounded_count("affected jobs", job_ids.len(), MAX_LIST_LIMIT)?;
    transaction
        .execute(
            r#"
        UPDATE knowledge_job_items
        SET status = 'skipped', error_code = 'wiki_source_deleted',
            error_message = 'source was deleted before this item completed',
            completed_at = ?2, updated_at = ?2
        WHERE source_id = ?1 AND status IN ('queued', 'running')
        "#,
            params![source_id, now],
        )
        .map_err(storage_error)?;
    Ok(job_ids)
}

fn page_contribution_matches(page: &WikiPage, input: &WikiPageInput) -> bool {
    let section = if input.section.trim().is_empty() {
        "General"
    } else {
        input.section.as_str()
    };
    page.path == input.path
        && page.title == input.title
        && page.summary == input.summary
        && page.body_markdown == input.body
        && page.tags == input.tags
        && page.section == section
}

fn normalize_page_inputs(pages: Vec<WikiPageInput>) -> WikiStoreResult<Vec<WikiPageInput>> {
    validate_bounded_count("source pages", pages.len(), MAX_PAGES_PER_SOURCE)?;
    let pages = pages
        .into_iter()
        .map(WikiPageInput::normalized)
        .collect::<Result<Vec<_>, _>>()?;
    validate_unique_page_keys(pages.iter().map(|page| page.key.as_str()))?;
    let mut paths = BTreeSet::new();
    for page in &pages {
        if !paths.insert(page.path.as_str()) {
            return Err(conflict("a source page set contains duplicate paths"));
        }
    }
    Ok(pages)
}

fn job_state_conflict(message: &str) -> WikiError {
    WikiError::new(WIKI_JOB_STATE_CONFLICT, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::WikiPageLinkInput;
    use tempfile::TempDir;

    struct Harness {
        _temp: TempDir,
        store: KnowledgeStore,
    }

    async fn harness() -> Harness {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        index.initialize().unwrap();
        let store = KnowledgeStore::from_state_index(&index);
        store.initialize().await.unwrap();
        store
            .upsert_source_group("workspace", "docs", "Documentation")
            .await
            .unwrap();
        Harness { _temp: temp, store }
    }

    fn description(name: &str) -> WikiSourceDescription {
        WikiSourceDescription {
            workspace_id: "workspace".to_string(),
            group_name: "docs".to_string(),
            display_name: name.to_string(),
            path: format!("sources/{name}.md"),
            format: WikiSourceFormat::Markdown,
            media_kind: WikiSourceMediaKind::Document,
        }
    }

    async fn import(store: &KnowledgeStore, name: &str, bytes: &[u8]) -> WikiSource {
        store
            .import_source(WikiManagedSourceImport {
                source: description(name),
                bytes: bytes.to_vec(),
            })
            .await
            .unwrap()
    }

    fn page(key: &str, path: &str, tags: &[&str], section: &str) -> WikiPageInput {
        WikiPageInput {
            key: key.to_string(),
            title: format!("{key} title"),
            summary: format!("{key} summary"),
            path: path.to_string(),
            body: format!("# {key}\n\nneedle body for {key}\n"),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            section: section.to_string(),
            outgoing_links: Vec::new(),
        }
    }

    async fn try_create_job(store: &KnowledgeStore) -> WikiStoreResult<WikiJobDetail> {
        store
            .create_processing_job(WikiProcessingJobRequest::new("workspace"))
            .await
    }

    async fn create_job(store: &KnowledgeStore) -> WikiJobDetail {
        try_create_job(store).await.unwrap()
    }

    fn graph_row_counts(store: &KnowledgeStore) -> (i64, i64) {
        let connection = Connection::open(store.path()).unwrap();
        let resolved = connection
            .query_row("SELECT COUNT(*) FROM knowledge_page_links", [], |row| {
                row.get(0)
            })
            .unwrap();
        let pending = connection
            .query_row("SELECT COUNT(*) FROM knowledge_pending_links", [], |row| {
                row.get(0)
            })
            .unwrap();
        (resolved, pending)
    }

    async fn apply_next(
        store: &KnowledgeStore,
        source: &WikiSource,
        pages: Vec<WikiPageInput>,
    ) -> (WikiJobDetail, WikiApplyOutcome) {
        let mut request = WikiProcessingJobRequest::new("workspace");
        request.source_ids = vec![source.source_id.clone()];
        let job = store.create_processing_job(request).await.unwrap();
        assert_eq!(job.items.len(), 1, "source should have one dirty revision");
        apply_existing_job(store, &job, pages).await
    }

    async fn apply_existing_job(
        store: &KnowledgeStore,
        job: &WikiJobDetail,
        pages: Vec<WikiPageInput>,
    ) -> (WikiJobDetail, WikiApplyOutcome) {
        let attempt = store
            .start_processing_job(
                &job.job.job_id,
                "session-a".to_string(),
                Some("run-a".to_string()),
            )
            .await
            .unwrap();
        let item = &job.items[0];
        assert!(
            store
                .mark_job_item_running(&job.job.job_id, &item.item_id, &attempt.attempt_id)
                .await
                .unwrap()
        );
        let outcome = store
            .apply_source_pages(&job.job.job_id, &item.item_id, &attempt.attempt_id, pages)
            .await
            .unwrap();
        let detail = store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        (detail, outcome)
    }

    #[tokio::test]
    async fn migration_is_idempotent_and_bundled_fts5_supports_parameterized_match() {
        let harness = harness().await;
        harness.store.initialize().await.unwrap();
        let connection = Connection::open(harness.store.path()).unwrap();
        let version: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, crate::state::index::CURRENT_SCHEMA_VERSION);
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM knowledge_pages_fts WHERE knowledge_pages_fts MATCH ?1",
                params![fts_phrase("anything")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn store_never_creates_a_missing_database_file() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("state.sqlite");
        let store = KnowledgeStore::new(&path);
        assert_eq!(
            store.initialize().await.unwrap_err().code,
            WIKI_STORE_NOT_FOUND
        );
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn workspace_binding_rekeys_one_root_and_refuses_every_other_root() {
        let harness = harness().await;
        let root = harness._temp.path().canonicalize().unwrap();
        let root_text = root.to_string_lossy().into_owned();
        harness
            .store
            .bind_workspace_blocking("workspace-one", &root_text)
            .unwrap();
        harness
            .store
            .bind_workspace("workspace-two", &root_text)
            .await
            .unwrap();
        let reopened = KnowledgeStore::new(harness.store.path());
        reopened
            .bind_workspace("workspace-three", &root_text)
            .await
            .unwrap();

        let other = harness._temp.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let other = other.canonicalize().unwrap();
        assert_eq!(
            reopened
                .bind_workspace("workspace-three", other.to_string_lossy().as_ref())
                .await
                .unwrap_err()
                .code,
            WIKI_WORKSPACE_MISMATCH
        );
        assert!(
            reopened
                .bind_workspace("workspace", "relative/root")
                .await
                .is_err()
        );
        let connection = Connection::open(harness.store.path()).unwrap();
        let identity: (String, String) = connection
            .query_row(
                "SELECT workspace_id, canonical_root FROM knowledge_workspace_identity WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(identity, ("workspace-three".to_string(), root_text));
    }

    #[tokio::test]
    async fn legacy_mixed_workspace_sources_fail_closed_while_single_workspace_reopens() {
        let single = harness().await;
        import(&single.store, "legacy", b"legacy").await;
        let root = single._temp.path().canonicalize().unwrap();
        let root = root.to_string_lossy().into_owned();
        single
            .store
            .bind_workspace("workspace", &root)
            .await
            .unwrap();
        KnowledgeStore::new(single.store.path())
            .bind_workspace("rekeyed-workspace", &root)
            .await
            .unwrap();

        let mixed = harness().await;
        for (workspace_id, name) in [("legacy-a", "alpha"), ("legacy-b", "beta")] {
            mixed
                .store
                .upsert_source_group(workspace_id, "docs", "Documentation")
                .await
                .unwrap();
            let mut source = description(name);
            source.workspace_id = workspace_id.to_string();
            mixed
                .store
                .import_source(WikiManagedSourceImport {
                    source,
                    bytes: name.as_bytes().to_vec(),
                })
                .await
                .unwrap();
        }
        let root = mixed._temp.path().canonicalize().unwrap();
        let root = root.to_string_lossy().into_owned();
        let other_root = mixed._temp.path().join("other-root");
        for (workspace_id, attempted_root) in [
            ("legacy-a", root.clone()),
            ("legacy-b", root.clone()),
            ("legacy-a", other_root.to_string_lossy().into_owned()),
        ] {
            assert_eq!(
                mixed
                    .store
                    .bind_workspace(workspace_id, &attempted_root)
                    .await
                    .unwrap_err()
                    .code,
                WIKI_WORKSPACE_MISMATCH,
                "mixed legacy data must fail closed for every workspace and root"
            );
        }
        let connection = Connection::open(mixed.store.path()).unwrap();
        let identities: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM knowledge_workspace_identity",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(identities, 0, "a failed legacy bind must not claim a root");
    }

    #[tokio::test]
    async fn watch_directories_default_empty_validate_and_replace_as_a_bounded_set() {
        let harness = harness().await;
        assert!(
            harness
                .store
                .list_watch_directories()
                .await
                .unwrap()
                .is_empty()
        );

        let stored = harness
            .store
            .set_watch_directories(vec![
                "guides".to_string(),
                "docs".to_string(),
                "guides".to_string(),
            ])
            .await
            .unwrap();
        assert_eq!(stored, vec!["docs", "guides"]);
        assert!(
            !harness._temp.path().join("docs").exists(),
            "persisting an allowlist must not create directories"
        );
        let connection = Connection::open(harness.store.path()).unwrap();
        let docs_created: String = connection
            .query_row(
                "SELECT created_at FROM knowledge_watch_directories WHERE path = 'docs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let guides_created: String = connection
            .query_row(
                "SELECT created_at FROM knowledge_watch_directories WHERE path = 'guides'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        drop(connection);

        let replaced = harness
            .store
            .set_watch_directories(vec!["notes".to_string(), "guides".to_string()])
            .await
            .unwrap();
        assert_eq!(replaced, vec!["guides", "notes"]);
        assert!(
            harness
                .store
                .list_watch_directories()
                .await
                .unwrap()
                .iter()
                .all(|path| path != "docs")
        );
        let connection = Connection::open(harness.store.path()).unwrap();
        let retained_created: String = connection
            .query_row(
                "SELECT created_at FROM knowledge_watch_directories WHERE path = 'guides'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let docs_count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM knowledge_watch_directories WHERE path = 'docs'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        drop(connection);
        assert_eq!(retained_created, guides_created);
        assert!(!docs_created.is_empty());
        assert_eq!(docs_count, 0);

        for invalid in [
            "",
            ".",
            "../outside",
            "/absolute",
            "docs//nested",
            "docs\\nested",
            "docs/",
            " docs",
        ] {
            assert!(
                harness
                    .store
                    .set_watch_directories(vec![invalid.to_string()])
                    .await
                    .is_err(),
                "unsafe or non-normalized watch directory was accepted: {invalid:?}"
            );
        }
        let oversized = "a".repeat(MAX_KNOWLEDGE_WATCH_DIRECTORY_PATH_BYTES + 1);
        assert!(
            harness
                .store
                .set_watch_directories(vec![oversized])
                .await
                .is_err()
        );
        assert!(
            harness
                .store
                .set_watch_directories(
                    (0..=MAX_KNOWLEDGE_WATCH_DIRECTORIES)
                        .map(|index| format!("dir-{index}"))
                        .collect(),
                )
                .await
                .is_err()
        );
        assert_eq!(
            harness.store.list_watch_directories().await.unwrap(),
            vec!["guides", "notes"],
            "rejected replacements must leave the previous set intact"
        );
        assert!(
            harness
                .store
                .set_watch_directories(Vec::new())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            harness
                .store
                .list_watch_directories()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn incremental_jobs_select_only_new_and_changed_live_revisions() {
        let harness = harness().await;
        let alpha = import(&harness.store, "alpha", b"alpha one").await;
        let beta = import(&harness.store, "beta", b"beta one").await;
        let first = create_job(&harness.store).await;
        assert_eq!(first.items.len(), 2);
        let attempt = harness
            .store
            .start_processing_job(
                &first.job.job_id,
                "session-1".to_string(),
                Some("run-1".to_string()),
            )
            .await
            .unwrap();
        for (source, key) in [(&alpha, "alpha"), (&beta, "beta")] {
            let item = first
                .items
                .iter()
                .find(|item| item.source_id == source.source_id)
                .unwrap();
            harness
                .store
                .mark_job_item_running(&first.job.job_id, &item.item_id, &attempt.attempt_id)
                .await
                .unwrap();
            assert_eq!(
                harness
                    .store
                    .apply_source_pages(
                        &first.job.job_id,
                        &item.item_id,
                        &attempt.attempt_id,
                        vec![page(key, &format!("wiki/{key}.md"), &["rust"], "Guide")],
                    )
                    .await
                    .unwrap(),
                WikiApplyOutcome::Applied
            );
        }
        assert_eq!(create_job(&harness.store).await.job.total_items, 0);

        let unchanged = harness
            .store
            .replace_source(&alpha.source_id, b"alpha one".to_vec())
            .await
            .unwrap();
        assert_eq!(unchanged.current_revision, 1);
        assert_eq!(create_job(&harness.store).await.job.total_items, 0);

        let gamma = import(&harness.store, "gamma", b"gamma").await;
        let new_job = create_job(&harness.store).await;
        assert_eq!(new_job.items.len(), 1);
        assert_eq!(new_job.items[0].source_id, gamma.source_id);
        apply_existing_job(
            &harness.store,
            &new_job,
            vec![page("gamma", "wiki/gamma.md", &[], "General")],
        )
        .await;

        let changed = harness
            .store
            .replace_source(&alpha.source_id, b"alpha two".to_vec())
            .await
            .unwrap();
        assert_eq!(changed.current_revision, 2);
        assert!(changed.processed_revision.is_none());
        let changed_job = create_job(&harness.store).await;
        assert_eq!(changed_job.items.len(), 1);
        assert_eq!(changed_job.items[0].source_id, alpha.source_id);
        assert_eq!(changed_job.items[0].source_revision, 2);
        apply_existing_job(&harness.store, &changed_job, Vec::new()).await;
        assert!(harness.store.page_by_key("alpha").await.unwrap().is_none());
        assert!(harness.store.page_by_key("beta").await.unwrap().is_some());

        assert!(harness.store.delete_source(&beta.source_id).await.unwrap());
        assert_eq!(
            harness
                .store
                .get_source(&beta.source_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WikiSourceStatus::Deleted
        );
        assert!(harness.store.page_by_key("beta").await.unwrap().is_none());
        assert!(harness.store.page_by_key("gamma").await.unwrap().is_some());
        assert_eq!(create_job(&harness.store).await.job.total_items, 0);
        let groups = harness
            .store
            .list_source_groups("workspace", 10)
            .await
            .unwrap();
        assert_eq!(groups.len(), 1);
        let live = harness
            .store
            .list_sources("workspace", Some("docs"), false, 10)
            .await
            .unwrap();
        assert_eq!(live.len(), 2);
        let with_deleted = harness
            .store
            .list_sources("workspace", None, true, 10)
            .await
            .unwrap();
        assert_eq!(with_deleted.len(), 3);
    }

    #[tokio::test]
    async fn completed_apply_is_idempotent_and_unchanged_work_does_not_rerun() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"alpha").await;
        let input = page("alpha", "wiki/alpha.md", &["rust"], "Guide");
        let (detail, outcome) = apply_next(&harness.store, &source, vec![input.clone()]).await;
        assert_eq!(outcome, WikiApplyOutcome::Applied);
        assert_eq!(detail.job.status, WikiJobStatus::Done);
        let before = harness.store.page_by_key("alpha").await.unwrap().unwrap();
        let replay = harness
            .store
            .apply_source_pages(
                &detail.job.job_id,
                &detail.items[0].item_id,
                &detail.attempts[0].attempt_id,
                vec![input],
            )
            .await
            .unwrap();
        assert_eq!(replay, WikiApplyOutcome::AlreadyDone);
        assert_eq!(
            harness.store.page_by_key("alpha").await.unwrap().unwrap(),
            before
        );
        assert_eq!(create_job(&harness.store).await.items.len(), 0);
        assert!(
            harness
                .store
                .resume_processing_job(
                    &detail.job.job_id,
                    "session-2".to_string(),
                    Some("run-2".to_string()),
                )
                .await
                .is_err()
        );
        assert_eq!(
            harness
                .store
                .get_processing_job(&detail.job.job_id)
                .await
                .unwrap()
                .unwrap()
                .attempts
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn active_revision_ownership_conflicts_and_completed_lineage_supersedes_old_job() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"alpha").await;
        let first = create_job(&harness.store).await;
        assert!(
            try_create_job(&harness.store).await.is_err(),
            "a second queued owner of the same revision must conflict"
        );
        harness
            .store
            .start_processing_job(&first.job.job_id, "session-1".to_string(), None)
            .await
            .unwrap();
        assert!(
            try_create_job(&harness.store).await.is_err(),
            "a second running owner of the same revision must conflict"
        );
        harness.store.recover_interrupted_blocking().unwrap();

        let second = create_job(&harness.store).await;
        assert!(
            harness
                .store
                .begin_processing_job_resume(&first.job.job_id)
                .await
                .is_err(),
            "the pre-session resume claim must not steal an active revision"
        );
        let first_before = harness
            .store
            .get_processing_job(&first.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_before.attempts.len(), 1);
        assert_eq!(first_before.items[0].status, WikiJobStatus::Interrupted);
        apply_existing_job(
            &harness.store,
            &second,
            vec![page("winner", "wiki/winner.md", &[], "Guide")],
        )
        .await;
        let winning_page = harness.store.page_by_key("winner").await.unwrap().unwrap();

        let skipped_attempt = harness
            .store
            .resume_processing_job(&first.job.job_id, "session-resume".to_string(), None)
            .await
            .unwrap();
        assert_eq!(skipped_attempt.status, WikiJobStatus::Skipped);
        let superseded = harness
            .store
            .get_processing_job(&first.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(superseded.job.status, WikiJobStatus::Done);
        assert_eq!(superseded.items[0].status, WikiJobStatus::Skipped);
        assert_eq!(
            superseded.items[0].error_code.as_deref(),
            Some("wiki_revision_already_processed")
        );
        assert!(
            superseded.items[0]
                .error_message
                .as_deref()
                .is_some_and(|message| message.contains(&second.job.job_id))
        );
        assert_eq!(superseded.attempts.len(), 2);
        assert_eq!(
            harness.store.page_by_key("winner").await.unwrap().unwrap(),
            winning_page
        );
        assert!(
            harness
                .store
                .apply_source_pages(
                    &first.job.job_id,
                    &first.items[0].item_id,
                    &first_before.attempts[0].attempt_id,
                    vec![page("loser", "wiki/loser.md", &[], "Guide")],
                )
                .await
                .is_err(),
            "superseded work must never apply pages"
        );
        assert!(harness.store.page_by_key("loser").await.unwrap().is_none());
        assert_eq!(
            harness
                .store
                .get_source(&source.source_id)
                .await
                .unwrap()
                .unwrap()
                .processed_revision,
            Some(1)
        );
    }

    #[tokio::test]
    async fn resume_marks_changed_fingerprints_stale_and_requires_a_new_job() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"one").await;
        let old = create_job(&harness.store).await;
        harness.store.recover_interrupted_blocking().unwrap();
        let changed = harness
            .store
            .replace_source(&source.source_id, b"two".to_vec())
            .await
            .unwrap();
        let attempt = harness
            .store
            .resume_processing_job(&old.job.job_id, "session-old".to_string(), None)
            .await
            .unwrap();
        assert_eq!(attempt.status, WikiJobStatus::Skipped);
        let old = harness
            .store
            .get_processing_job(&old.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(old.items[0].status, WikiJobStatus::Skipped);
        assert_eq!(
            old.items[0].error_code.as_deref(),
            Some("wiki_source_revision_changed")
        );
        let new = create_job(&harness.store).await;
        assert_eq!(new.items.len(), 1);
        assert_eq!(new.items[0].source_revision, changed.current_revision);
        assert_eq!(new.items[0].source_hash, changed.current_hash);
    }

    #[tokio::test]
    async fn kill_before_attempt_start_recovers_queued_job_and_resumes_once() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"alpha").await;
        let job = create_job(&harness.store).await;
        assert_eq!(job.job.status, WikiJobStatus::Queued);
        assert!(job.attempts.is_empty());

        let recovered = harness.store.recover_interrupted_blocking().unwrap();
        assert_eq!(
            recovered,
            WikiRecovery {
                jobs: 1,
                attempts: 0,
                items: 1,
            }
        );
        let interrupted = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.job.status, WikiJobStatus::Interrupted);
        assert_eq!(interrupted.items[0].status, WikiJobStatus::Interrupted);

        let claimed = harness
            .store
            .begin_processing_job_resume(&job.job.job_id)
            .await
            .unwrap();
        assert_eq!(claimed.status, WikiJobStatus::Running);
        assert_eq!(claimed.session_id, None);
        assert_eq!(claimed.run_id, None);
        let attempt = harness
            .store
            .bind_attempt_run(
                &claimed.attempt_id,
                "session-after-crash",
                "run-after-crash",
            )
            .await
            .unwrap();
        assert_eq!(attempt.attempt_number, 1);
        assert!(
            harness
                .store
                .mark_job_item_running(&job.job.job_id, &job.items[0].item_id, &attempt.attempt_id)
                .await
                .unwrap()
        );
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &job.job.job_id,
                    &job.items[0].item_id,
                    &attempt.attempt_id,
                    vec![page("alpha", "wiki/alpha.md", &[], "Guide")],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::Applied
        );
        assert_eq!(
            harness
                .store
                .page_by_key("alpha")
                .await
                .unwrap()
                .unwrap()
                .source_ids,
            vec![source.source_id]
        );
        assert_eq!(
            harness.store.recover_interrupted().await.unwrap(),
            WikiRecovery::default(),
            "a completed resumed job must not re-enter recovery"
        );
    }

    #[tokio::test]
    async fn blocking_and_async_recovery_preserve_done_and_resume_appends_an_attempt() {
        let harness = harness().await;
        let alpha = import(&harness.store, "alpha", b"alpha").await;
        let beta = import(&harness.store, "beta", b"beta").await;
        let job = create_job(&harness.store).await;
        let first_attempt = harness
            .store
            .start_processing_job(
                &job.job.job_id,
                "session-1".to_string(),
                Some("run-1".to_string()),
            )
            .await
            .unwrap();
        let alpha_item = job
            .items
            .iter()
            .find(|item| item.source_id == alpha.source_id)
            .unwrap();
        let beta_item = job
            .items
            .iter()
            .find(|item| item.source_id == beta.source_id)
            .unwrap();
        harness
            .store
            .mark_job_item_running(
                &job.job.job_id,
                &alpha_item.item_id,
                &first_attempt.attempt_id,
            )
            .await
            .unwrap();
        harness
            .store
            .apply_source_pages(
                &job.job.job_id,
                &alpha_item.item_id,
                &first_attempt.attempt_id,
                vec![page("alpha", "wiki/alpha.md", &[], "Guide")],
            )
            .await
            .unwrap();
        harness
            .store
            .mark_job_item_running(
                &job.job.job_id,
                &beta_item.item_id,
                &first_attempt.attempt_id,
            )
            .await
            .unwrap();
        let completed_page = harness.store.page_by_key("alpha").await.unwrap().unwrap();

        let recovery = harness.store.recover_interrupted_blocking().unwrap();
        assert_eq!(
            recovery,
            WikiRecovery {
                jobs: 1,
                attempts: 1,
                items: 1
            }
        );
        assert_eq!(
            harness.store.recover_interrupted().await.unwrap(),
            WikiRecovery::default(),
            "async recovery shares the same idempotent transaction"
        );
        let interrupted = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.job.status, WikiJobStatus::Interrupted);
        assert_eq!(
            interrupted
                .items
                .iter()
                .find(|item| item.item_id == alpha_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Done
        );
        assert_eq!(
            interrupted
                .items
                .iter()
                .find(|item| item.item_id == beta_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Interrupted
        );
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &job.job.job_id,
                    &alpha_item.item_id,
                    &first_attempt.attempt_id,
                    vec![page("alpha", "wiki/alpha.md", &[], "Guide")],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::AlreadyDone
        );

        let second_attempt = harness
            .store
            .resume_processing_job(
                &job.job.job_id,
                "session-2".to_string(),
                Some("run-2".to_string()),
            )
            .await
            .unwrap();
        assert_ne!(first_attempt.attempt_id, second_attempt.attempt_id);
        let resumed = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.attempts.len(), 2);
        let resumed_alpha = resumed
            .items
            .iter()
            .find(|item| item.item_id == alpha_item.item_id)
            .unwrap();
        let resumed_beta = resumed
            .items
            .iter()
            .find(|item| item.item_id == beta_item.item_id)
            .unwrap();
        assert_eq!(resumed_alpha.attempt_count, 1);
        assert_eq!(resumed_alpha.status, WikiJobStatus::Done);
        assert_eq!(resumed_beta.attempt_count, 2);
        assert_eq!(resumed_beta.status, WikiJobStatus::Queued);
        harness
            .store
            .mark_job_item_running(
                &job.job.job_id,
                &beta_item.item_id,
                &second_attempt.attempt_id,
            )
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &job.job.job_id,
                    &beta_item.item_id,
                    &second_attempt.attempt_id,
                    vec![page("beta", "wiki/beta.md", &[], "Guide")],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::Applied
        );
        let finished = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(finished.job.status, WikiJobStatus::Done);
        assert_eq!(finished.job.finished_items, 2);
        assert_eq!(finished.attempts.len(), 2);
        assert_eq!(
            harness.store.page_by_key("alpha").await.unwrap().unwrap(),
            completed_page
        );
    }

    #[tokio::test]
    async fn stable_links_survive_moves_and_fts_tags_navigation_are_consistent() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"alpha").await;
        let mut alpha = page("alpha", "wiki/alpha.md", &["Rust", "local"], "Guide");
        alpha.outgoing_links = vec![WikiPageLinkInput::new("beta").unwrap()];
        let beta = page("beta", "wiki/beta.md", &["rust", "reference"], "Reference");
        apply_next(&harness.store, &source, vec![alpha, beta]).await;

        let hits = harness
            .store
            .search_pages(WikiSearchQuery {
                q: Some("alpha".to_string()),
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].page.key, "alpha");
        assert!(hits[0].snippet.contains("alpha"));
        let all_tags = harness
            .store
            .search_pages(WikiSearchQuery {
                tags_all: vec!["rust".to_string(), "local".to_string()],
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(all_tags.len(), 1);
        assert_eq!(all_tags[0].page.key, "alpha");
        let any_tags = harness
            .store
            .search_pages(WikiSearchQuery {
                tags_any: vec!["missing".to_string(), "reference".to_string()],
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(any_tags.len(), 1);
        assert_eq!(any_tags[0].page.key, "beta");
        let provenance = harness
            .store
            .search_pages(WikiSearchQuery {
                group_names: vec!["docs".to_string()],
                source_ids: vec![source.source_id.clone()],
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert_eq!(provenance.len(), 2);
        let navigation = harness.store.navigation(10).await.unwrap();
        assert_eq!(navigation.len(), 2);

        let beta_before = harness.store.page_by_key("beta").await.unwrap().unwrap();
        let moved = harness
            .store
            .update_page_path(&beta_before.page_id, "archive/beta.md")
            .await
            .unwrap();
        assert_eq!(moved.page_id, beta_before.page_id);
        assert_eq!(moved.key, beta_before.key);
        assert!(
            harness
                .store
                .page_by_path("wiki/beta.md")
                .await
                .unwrap()
                .is_none()
        );
        let adjacency = harness.store.adjacency("alpha").await.unwrap();
        assert_eq!(adjacency.outgoing[0].target_key, "beta");
        let backlinks = harness.store.adjacency("beta").await.unwrap();
        assert_eq!(backlinks.backlinks[0].source_key, "alpha");
        let malformed = harness
            .store
            .search_pages(WikiSearchQuery {
                q: Some("\" OR body:needle NEAR/(".to_string()),
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert!(malformed.is_empty());
    }

    #[tokio::test]
    async fn forward_links_resolve_later_and_reapply_move_update_delete_are_stable() {
        let harness = harness().await;
        let alpha_source = import(&harness.store, "alpha", b"alpha one").await;
        let mut alpha = page("alpha", "wiki/alpha.md", &["graph"], "Guide");
        alpha.outgoing_links = vec![
            WikiPageLinkInput::new("beta").unwrap(),
            WikiPageLinkInput::new("beta").unwrap(),
            WikiPageLinkInput::new("gamma").unwrap(),
        ];
        let (first_job, outcome) =
            apply_next(&harness.store, &alpha_source, vec![alpha.clone()]).await;
        assert_eq!(outcome, WikiApplyOutcome::Applied);
        assert_eq!(graph_row_counts(&harness.store), (0, 2));
        let pending = harness.store.adjacency("alpha").await.unwrap();
        assert!(pending.outgoing.is_empty());
        assert_eq!(
            pending
                .unresolved_outgoing
                .iter()
                .map(|link| link.target_key.as_str())
                .collect::<Vec<_>>(),
            vec!["beta", "gamma"]
        );

        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &first_job.job.job_id,
                    &first_job.items[0].item_id,
                    &first_job.attempts[0].attempt_id,
                    vec![alpha.clone()],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::AlreadyDone
        );
        assert_eq!(graph_row_counts(&harness.store), (0, 2));

        harness
            .store
            .replace_source(&alpha_source.source_id, b"alpha two".to_vec())
            .await
            .unwrap();
        apply_next(&harness.store, &alpha_source, vec![alpha.clone()]).await;
        assert_eq!(
            graph_row_counts(&harness.store),
            (0, 2),
            "a new revision replaces rather than duplicates pending edges"
        );

        let beta_source = import(&harness.store, "beta", b"beta").await;
        apply_next(
            &harness.store,
            &beta_source,
            vec![page("beta", "wiki/beta.md", &["graph"], "Guide")],
        )
        .await;
        assert_eq!(graph_row_counts(&harness.store), (1, 1));
        let resolved = harness.store.adjacency("alpha").await.unwrap();
        assert_eq!(resolved.outgoing.len(), 1);
        assert_eq!(resolved.outgoing[0].target_key, "beta");
        assert_eq!(resolved.unresolved_outgoing.len(), 1);
        assert_eq!(resolved.unresolved_outgoing[0].target_key, "gamma");
        assert_eq!(
            harness.store.adjacency("beta").await.unwrap().backlinks[0].source_key,
            "alpha"
        );

        // A delayed replay of the already completed origin item cannot turn the
        // resolved edge back into a pending one or duplicate it.
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &first_job.job.job_id,
                    &first_job.items[0].item_id,
                    &first_job.attempts[0].attempt_id,
                    vec![alpha.clone()],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::AlreadyDone
        );
        assert_eq!(graph_row_counts(&harness.store), (1, 1));

        harness
            .store
            .update_source(
                &alpha_source.source_id,
                WikiSourceUpdate {
                    display_name: Some("Renamed alpha".to_string()),
                    ..WikiSourceUpdate::default()
                },
            )
            .await
            .unwrap();
        let beta_page = harness.store.page_by_key("beta").await.unwrap().unwrap();
        harness
            .store
            .update_page_path(&beta_page.page_id, "archive/beta.md")
            .await
            .unwrap();
        let after_move = harness.store.adjacency("alpha").await.unwrap();
        assert_eq!(after_move.outgoing[0].target_key, "beta");
        assert_eq!(
            after_move.outgoing[0].source_page_id,
            resolved.outgoing[0].source_page_id
        );

        // Replacing the origin's complete page set removes its resolved edge
        // while retaining only the still-authored pending edge.
        let mut updated_alpha = page("alpha", "wiki/alpha.md", &["graph"], "Guide");
        updated_alpha.outgoing_links = vec![WikiPageLinkInput::new("gamma").unwrap()];
        harness
            .store
            .replace_source(&alpha_source.source_id, b"alpha three".to_vec())
            .await
            .unwrap();
        apply_next(&harness.store, &alpha_source, vec![updated_alpha]).await;
        assert_eq!(graph_row_counts(&harness.store), (0, 1));
        let after_update = harness.store.adjacency("alpha").await.unwrap();
        assert!(after_update.outgoing.is_empty());
        assert_eq!(after_update.unresolved_outgoing[0].target_key, "gamma");

        harness
            .store
            .delete_source(&alpha_source.source_id)
            .await
            .unwrap();
        assert_eq!(graph_row_counts(&harness.store), (0, 0));
        assert!(harness.store.page_by_key("alpha").await.unwrap().is_none());
        assert!(harness.store.page_by_key("beta").await.unwrap().is_some());
        assert!(
            harness
                .store
                .adjacency("beta")
                .await
                .unwrap()
                .backlinks
                .is_empty()
        );
    }

    #[tokio::test]
    async fn maximum_apply_has_paginated_adjacency_and_complete_source_lineage() {
        let harness = harness().await;
        let unrelated = import(&harness.store, "unrelated", b"unrelated").await;
        apply_next(
            &harness.store,
            &unrelated,
            vec![page("aaa-unrelated", "wiki/aaa-unrelated.md", &[], "Guide")],
        )
        .await;
        let source = import(&harness.store, "large", b"large").await;
        let mut pages = vec![page("target", "wiki/target.md", &[], "Guide")];
        for index in 0..511 {
            let key = format!("page-{index:03}");
            let mut input = page(&key, &format!("wiki/{key}.md"), &["large"], "Guide");
            input.outgoing_links = vec![WikiPageLinkInput::new("target").unwrap()];
            pages.push(input);
        }
        let (_, outcome) = apply_next(&harness.store, &source, pages).await;
        assert_eq!(outcome, WikiApplyOutcome::Applied);

        let lineage = harness
            .store
            .list_source_pages(&source.source_id, 512)
            .await
            .unwrap();
        assert_eq!(
            lineage.len(),
            512,
            "unrelated earlier global pages must not truncate this source's apply response"
        );
        assert!(lineage.iter().all(|page| page.key != "aaa-unrelated"));
        let first = harness.store.adjacency("target").await.unwrap();
        assert_eq!(first.backlinks.len(), MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE);
        assert!(first.backlinks_has_more);
        assert!(!first.outgoing_has_more);
        assert!(!first.unresolved_outgoing_has_more);

        let mut request = WikiAdjacencyPageRequest::new("target");
        let mut seen = BTreeSet::new();
        let mut page_count = 0;
        loop {
            let page = harness.store.adjacency_page(request.clone()).await.unwrap();
            page_count += 1;
            assert!(page.adjacency.backlinks.len() <= MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE);
            for link in page.adjacency.backlinks {
                assert!(
                    seen.insert(link.source_key),
                    "pagination repeated a backlink"
                );
            }
            if page.adjacency.backlinks_has_more {
                request.backlinks_after =
                    Some(page.next_backlink.expect("has_more requires a cursor"));
            } else {
                assert!(page.next_backlink.is_none());
                break;
            }
        }
        assert_eq!(page_count, 4);
        assert_eq!(seen.len(), 511);
        assert!(seen.contains("page-000"));
        assert!(seen.contains("page-510"));
        request.limit = MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE + 1;
        request.backlinks_after = None;
        assert!(harness.store.adjacency_page(request).await.is_err());
    }

    #[tokio::test]
    async fn shared_page_requires_identical_content_and_allows_only_sole_source_updates() {
        let harness = harness().await;
        let alpha = import(&harness.store, "alpha", b"alpha").await;
        let beta = import(&harness.store, "beta", b"beta").await;
        let shared = page("shared", "wiki/shared.md", &["shared"], "Guide");
        apply_next(&harness.store, &alpha, vec![shared.clone()]).await;

        let beta_job = create_job(&harness.store).await;
        let beta_attempt = harness
            .store
            .start_processing_job(&beta_job.job.job_id, "session-b".to_string(), None)
            .await
            .unwrap();
        let beta_item = &beta_job.items[0];
        harness
            .store
            .mark_job_item_running(
                &beta_job.job.job_id,
                &beta_item.item_id,
                &beta_attempt.attempt_id,
            )
            .await
            .unwrap();
        let mut different_title = shared.clone();
        different_title.title = "Different title".to_string();
        let mut different_body = shared.clone();
        different_body.body = "Different body".to_string();
        let mut different_path = shared.clone();
        different_path.path = "wiki/different.md".to_string();
        let mut different_tags = shared.clone();
        different_tags.tags = vec!["different".to_string()];
        let mut different_section = shared.clone();
        different_section.section = "Different".to_string();
        for different in [
            different_title,
            different_body,
            different_path,
            different_tags,
            different_section,
        ] {
            assert_eq!(
                harness
                    .store
                    .apply_source_pages(
                        &beta_job.job.job_id,
                        &beta_item.item_id,
                        &beta_attempt.attempt_id,
                        vec![different],
                    )
                    .await
                    .unwrap_err()
                    .code,
                WIKI_PROVENANCE_CONFLICT
            );
        }
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &beta_job.job.job_id,
                    &beta_item.item_id,
                    &beta_attempt.attempt_id,
                    vec![shared.clone()],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::Applied
        );
        let identical = harness.store.page_by_key("shared").await.unwrap().unwrap();
        assert_eq!(identical.source_ids.len(), 2);

        harness
            .store
            .replace_source(&alpha.source_id, b"alpha changed".to_vec())
            .await
            .unwrap();
        let alpha_job = create_job(&harness.store).await;
        let alpha_attempt = harness
            .store
            .start_processing_job(&alpha_job.job.job_id, "session-a2".to_string(), None)
            .await
            .unwrap();
        harness
            .store
            .mark_job_item_running(
                &alpha_job.job.job_id,
                &alpha_job.items[0].item_id,
                &alpha_attempt.attempt_id,
            )
            .await
            .unwrap();
        let mut alpha_changed = shared.clone();
        alpha_changed.body = "Alpha wants a shared-content change".to_string();
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &alpha_job.job.job_id,
                    &alpha_job.items[0].item_id,
                    &alpha_attempt.attempt_id,
                    vec![alpha_changed],
                )
                .await
                .unwrap_err()
                .code,
            WIKI_PROVENANCE_CONFLICT,
            "one shared source cannot rewrite another's contribution"
        );
        assert_eq!(
            harness.store.page_by_key("shared").await.unwrap().unwrap(),
            identical
        );

        harness.store.delete_source(&alpha.source_id).await.unwrap();
        let surviving = harness.store.page_by_key("shared").await.unwrap().unwrap();
        assert_eq!(surviving.source_ids, vec![beta.source_id.clone()]);
        harness
            .store
            .replace_source(&beta.source_id, b"beta changed".to_vec())
            .await
            .unwrap();
        let mut beta_changed = shared.clone();
        beta_changed.body = "The sole remaining source can update".to_string();
        apply_next(&harness.store, &beta, vec![beta_changed]).await;
        let updated = harness.store.page_by_key("shared").await.unwrap().unwrap();
        assert_eq!(
            updated.body_markdown,
            "The sole remaining source can update"
        );
        assert_eq!(updated.source_ids, vec![beta.source_id]);
    }

    #[tokio::test]
    async fn shared_pages_survive_until_the_last_live_source_is_deleted() {
        let harness = harness().await;
        let alpha = import(&harness.store, "alpha", b"alpha").await;
        let beta = import(&harness.store, "beta", b"beta").await;
        apply_next(
            &harness.store,
            &alpha,
            vec![page("shared", "wiki/shared.md", &["shared"], "Guide")],
        )
        .await;
        apply_next(
            &harness.store,
            &beta,
            vec![page("shared", "wiki/shared.md", &["shared"], "Guide")],
        )
        .await;
        assert_eq!(
            harness
                .store
                .page_by_key("shared")
                .await
                .unwrap()
                .unwrap()
                .source_ids
                .len(),
            2
        );
        harness.store.delete_source(&alpha.source_id).await.unwrap();
        let surviving = harness.store.page_by_key("shared").await.unwrap().unwrap();
        assert_eq!(surviving.source_ids, vec![beta.source_id.clone()]);
        harness.store.delete_source(&beta.source_id).await.unwrap();
        assert!(harness.store.page_by_key("shared").await.unwrap().is_none());
        let hits = harness
            .store
            .search_pages(WikiSearchQuery {
                q: Some("needle".to_string()),
                ..WikiSearchQuery::default()
            })
            .await
            .unwrap();
        assert!(hits.is_empty());
    }

    #[tokio::test]
    async fn managed_and_linked_sources_are_isolated_and_stale_extraction_is_ignored() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace_file = temp.path().join("linked.md");
        std::fs::write(&workspace_file, b"do not delete").unwrap();
        let harness = harness().await;
        let managed = import(&harness.store, "managed", b"managed bytes").await;
        let linked = harness
            .store
            .link_source(WikiLinkedSourceImport {
                source: WikiSourceDescription {
                    path: "linked.md".to_string(),
                    ..description("linked")
                },
                workspace_path: "linked.md".to_string(),
                fingerprint: WikiSourceFingerprint {
                    sha256: wiki_sha256(b"do not delete"),
                    byte_size: 13,
                    current_hash: "file-revision-1".to_string(),
                },
            })
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .read_source_raw(&managed.source_id)
                .await
                .unwrap(),
            Some(b"managed bytes".to_vec())
        );
        assert_eq!(
            harness
                .store
                .read_source_raw(&linked.source_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            harness
                .store
                .read_linked_source_path(&linked.source_id)
                .await
                .unwrap(),
            Some("linked.md".to_string())
        );
        assert!(
            harness
                .store
                .mark_source_text_ready(
                    &managed.source_id,
                    &managed.current_hash,
                    managed.current_revision,
                    "managed text".to_string(),
                    "markdown",
                )
                .await
                .unwrap()
        );
        assert!(
            harness
                .store
                .mark_source_text_error(
                    &linked.source_id,
                    &linked.current_hash,
                    linked.current_revision,
                    "pdf",
                    WikiError::new("pdf_password_required", "PDF requires a password"),
                )
                .await
                .unwrap()
        );
        assert_eq!(
            harness
                .store
                .get_source(&managed.source_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WikiSourceStatus::Ready
        );
        let linked_error = harness
            .store
            .get_source(&linked.source_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(linked_error.status, WikiSourceStatus::Failed);
        assert_eq!(
            linked_error.error_code.as_deref(),
            Some("pdf_password_required")
        );
        assert_eq!(
            harness
                .store
                .read_source_text(&linked.source_id)
                .await
                .unwrap()
                .unwrap()
                .error_message
                .as_deref(),
            Some("PDF requires a password")
        );

        let changed = harness
            .store
            .replace_source(&managed.source_id, b"new managed bytes".to_vec())
            .await
            .unwrap();
        assert!(
            !harness
                .store
                .mark_source_text_ready(
                    &managed.source_id,
                    &managed.current_hash,
                    managed.current_revision,
                    "stale".to_string(),
                    "markdown",
                )
                .await
                .unwrap()
        );
        assert_eq!(
            harness
                .store
                .read_source_text(&managed.source_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            WikiExtractionStatus::Pending
        );
        assert_eq!(changed.current_revision, 2);
        harness
            .store
            .delete_source(&linked.source_id)
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .read_linked_source_path(&linked.source_id)
                .await
                .unwrap(),
            None
        );
        assert_eq!(std::fs::read(&workspace_file).unwrap(), b"do not delete");
        harness
            .store
            .delete_source(&managed.source_id)
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .read_source_raw(&managed.source_id)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn stale_job_items_skip_without_overwriting_a_new_source_revision() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"one").await;
        let job = create_job(&harness.store).await;
        let attempt = harness
            .store
            .start_processing_job(&job.job.job_id, "session".to_string(), None)
            .await
            .unwrap();
        harness
            .store
            .mark_job_item_running(&job.job.job_id, &job.items[0].item_id, &attempt.attempt_id)
            .await
            .unwrap();
        let changed = harness
            .store
            .replace_source(&source.source_id, b"two".to_vec())
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .apply_source_pages(
                    &job.job.job_id,
                    &job.items[0].item_id,
                    &attempt.attempt_id,
                    vec![page("old", "wiki/old.md", &[], "Guide")],
                )
                .await
                .unwrap(),
            WikiApplyOutcome::Stale
        );
        assert!(harness.store.page_by_key("old").await.unwrap().is_none());
        let current = harness
            .store
            .get_source(&source.source_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.current_hash, changed.current_hash);
        assert!(current.processed_hash.is_none());
        let next = create_job(&harness.store).await;
        assert_eq!(next.items.len(), 1);
        assert_eq!(next.items[0].source_revision, 2);
    }

    #[tokio::test]
    async fn cancellation_and_terminal_reconciliation_never_promote_incomplete_items() {
        let harness = harness().await;
        let alpha = import(&harness.store, "alpha", b"alpha").await;
        let beta = import(&harness.store, "beta", b"beta").await;
        let job = create_job(&harness.store).await;
        let attempt = harness
            .store
            .start_processing_job(
                &job.job.job_id,
                "session".to_string(),
                Some("run".to_string()),
            )
            .await
            .unwrap();
        let alpha_item = job
            .items
            .iter()
            .find(|item| item.source_id == alpha.source_id)
            .unwrap();
        let beta_item = job
            .items
            .iter()
            .find(|item| item.source_id == beta.source_id)
            .unwrap();
        harness
            .store
            .mark_job_item_running(&job.job.job_id, &alpha_item.item_id, &attempt.attempt_id)
            .await
            .unwrap();
        harness
            .store
            .apply_source_pages(
                &job.job.job_id,
                &alpha_item.item_id,
                &attempt.attempt_id,
                vec![page("alpha", "wiki/alpha.md", &[], "Guide")],
            )
            .await
            .unwrap();
        assert!(
            harness
                .store
                .cancel_processing_job(&job.job.job_id)
                .await
                .unwrap()
        );
        let cancelled = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cancelled.job.status, WikiJobStatus::Cancelled);
        assert_eq!(
            cancelled
                .items
                .iter()
                .find(|item| item.item_id == alpha_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Done
        );
        assert_eq!(
            cancelled
                .items
                .iter()
                .find(|item| item.item_id == beta_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Interrupted
        );
        let connection = Connection::open(harness.store.path()).unwrap();
        connection.execute(
            "UPDATE knowledge_job_items SET status = 'queued', completed_at = NULL WHERE item_id = ?1",
            params![beta_item.item_id],
        ).unwrap();
        drop(connection);
        assert_eq!(harness.store.reconcile_terminal_jobs().await.unwrap(), 1);
        let reconciled = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            reconciled
                .items
                .iter()
                .find(|item| item.item_id == alpha_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Done
        );
        assert_eq!(
            reconciled
                .items
                .iter()
                .find(|item| item.item_id == beta_item.item_id)
                .unwrap()
                .status,
            WikiJobStatus::Interrupted
        );
    }

    #[tokio::test]
    async fn late_run_binding_and_attempt_reconciliation_preserve_newer_work() {
        let harness = harness().await;
        let source = import(&harness.store, "alpha", b"alpha").await;
        let mut request = WikiProcessingJobRequest::new("workspace");
        request.source_ids = vec![source.source_id.clone()];
        let job = harness.store.create_processing_job(request).await.unwrap();
        let first = harness
            .store
            .start_processing_job(&job.job.job_id, "session-1".to_string(), None)
            .await
            .unwrap();
        assert!(
            harness
                .store
                .bind_attempt_run(&first.attempt_id, "other-session", "run-1")
                .await
                .is_err()
        );
        let bound = harness
            .store
            .bind_attempt_run(&first.attempt_id, "session-1", "run-1")
            .await
            .unwrap();
        assert_eq!(bound.run_id.as_deref(), Some("run-1"));
        harness
            .store
            .mark_job_item_running(&job.job.job_id, &job.items[0].item_id, &first.attempt_id)
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .reconcile_attempt(&job.job.job_id, &first.attempt_id)
                .await
                .unwrap(),
            1
        );
        let interrupted = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(interrupted.job.status, WikiJobStatus::Interrupted);
        assert_eq!(interrupted.items[0].status, WikiJobStatus::Interrupted);

        let second = harness
            .store
            .resume_processing_job(&job.job.job_id, "session-2".to_string(), None)
            .await
            .unwrap();
        assert_eq!(
            harness
                .store
                .reconcile_attempt(&job.job.job_id, &first.attempt_id)
                .await
                .unwrap(),
            0
        );
        let current = harness
            .store
            .get_processing_job(&job.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(current.job.status, WikiJobStatus::Running);
        assert_eq!(current.items[0].status, WikiJobStatus::Queued);
        assert_eq!(current.attempts.len(), 2);
        assert_eq!(second.attempt_number, 2);
    }

    #[tokio::test]
    async fn missing_and_corrupt_rows_are_explicit_errors_or_absence() {
        let harness = harness().await;
        let missing = new_id();
        assert!(harness.store.get_source(&missing).await.unwrap().is_none());
        assert_eq!(harness.store.read_source_raw(&missing).await.unwrap(), None);
        assert!(
            harness
                .store
                .read_source_text(&missing)
                .await
                .unwrap()
                .is_none()
        );
        assert!(harness.store.get_page(&missing).await.unwrap().is_none());

        let source = import(&harness.store, "alpha", b"alpha").await;
        apply_next(
            &harness.store,
            &source,
            vec![page("alpha", "wiki/alpha.md", &[], "Guide")],
        )
        .await;
        let connection = Connection::open(harness.store.path()).unwrap();
        connection
            .execute(
                "DELETE FROM knowledge_source_blobs WHERE source_id = ?1",
                params![source.source_id],
            )
            .unwrap();
        drop(connection);
        assert_eq!(
            harness
                .store
                .read_source_raw(&source.source_id)
                .await
                .unwrap_err()
                .code,
            WIKI_CORRUPT_ROW
        );

        let page = harness.store.page_by_key("alpha").await.unwrap().unwrap();
        let connection = Connection::open(harness.store.path()).unwrap();
        connection
            .execute(
                "UPDATE knowledge_pages SET metadata_json = '[]' WHERE page_id = ?1",
                params![page.page_id],
            )
            .unwrap();
        drop(connection);
        assert_eq!(
            harness
                .store
                .get_page(&page.page_id)
                .await
                .unwrap_err()
                .code,
            WIKI_CORRUPT_ROW
        );

        let other = import(&harness.store, "other", b"other").await;
        let connection = Connection::open(harness.store.path()).unwrap();
        connection
            .execute(
                "DELETE FROM knowledge_source_texts WHERE source_id = ?1",
                params![other.source_id],
            )
            .unwrap();
        drop(connection);
        assert!(
            harness
                .store
                .read_source_text(&other.source_id)
                .await
                .unwrap()
                .is_none()
        );
    }
}
