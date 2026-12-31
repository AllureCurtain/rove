use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::types::{JobId, RunId, SessionId, TaskState};
use rove_core::CallId;
use rove_foundation::events::StreamEvent;

pub const CURRENT_SCHEMA_VERSION: i64 = 10;
const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;
/// Upper bound on the durable events one `run_event_snapshot` read returns.
///
/// This is a load-time bound, not a data cap: every caller supplies its own
/// `limit` and the per-event / total payload byte limits below bound memory.
/// The old 2,000 clamp silently truncated the product transcript projection
/// mid-run — the reader asked for `MAX_EVENTS_PER_RUN` but the index returned
/// at most 2,000 rows, surfacing only as an unexplained `response_limit_reached`
/// partial that dropped late tool-call cards (issue #80). Delegated real runs
/// reach ~32k indexed events; 50k leaves headroom.
const MAX_SNAPSHOT_EVENTS: usize = 50_000;
const MAX_SNAPSHOT_EVENT_JSON_BYTES: usize = 1_048_576;
const MAX_SNAPSHOT_EVENT_JSON_TOTAL_BYTES: usize = 16 * 1_048_576;
const RUNS_BY_JOB_INDEX: &str = "idx_runs_job_started";
/// Upper bound on the successor claims one reconciliation read returns.
const MAX_STRANDED_SUCCESSOR_CLAIMS: usize = 64;
const MAX_INSPECTION_RUNTIME_ID_BYTES: i64 = 64;
const MAX_INSPECTION_STATUS_BYTES: i64 = 64;
const MAX_INSPECTION_PATH_BYTES: i64 = 64 * 1_024;
const MAX_EXTERNAL_COMMIT_JOB_RUNS: usize = 256;

const MIGRATION_001: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    applied_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    session_id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS jobs (
    job_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    status TEXT NOT NULL,
    run_id TEXT,
    message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    ttl_expires_at TEXT,
    FOREIGN KEY(session_id) REFERENCES sessions(session_id)
);

CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    status TEXT NOT NULL,
    run_dir TEXT NOT NULL,
    trace_path TEXT NOT NULL,
    task_state_path TEXT,
    report_path TEXT,
    started_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT,
    last_event_seq INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY(session_id) REFERENCES sessions(session_id),
    FOREIGN KEY(job_id) REFERENCES jobs(job_id)
);

CREATE TABLE IF NOT EXISTS task_states (
    run_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    job_id TEXT NOT NULL,
    path TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    goal TEXT NOT NULL,
    step INTEGER NOT NULL,
    summary TEXT,
    modified_at INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id),
    FOREIGN KEY(session_id) REFERENCES sessions(session_id),
    FOREIGN KEY(job_id) REFERENCES jobs(job_id)
);

CREATE TABLE IF NOT EXISTS reports (
    run_id TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    status TEXT NOT NULL,
    termination_reason TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);

CREATE TABLE IF NOT EXISTS events (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    event_name TEXT NOT NULL,
    event_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(run_id, seq),
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);

CREATE TABLE IF NOT EXISTS pending_approvals (
    call_id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    name TEXT NOT NULL,
    args_json TEXT NOT NULL,
    reason TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(job_id) REFERENCES jobs(job_id),
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);

CREATE TABLE IF NOT EXISTS pending_inputs (
    input_id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    prompt TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(job_id) REFERENCES jobs(job_id),
    FOREIGN KEY(run_id) REFERENCES runs(run_id)
);

CREATE INDEX IF NOT EXISTS idx_task_states_session_modified
    ON task_states(session_id, modified_at DESC, path DESC);
CREATE INDEX IF NOT EXISTS idx_task_states_modified
    ON task_states(modified_at DESC, path DESC);
CREATE INDEX IF NOT EXISTS idx_jobs_session_updated
    ON jobs(session_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_events_run_seq
    ON events(run_id, seq);
"#;

const MIGRATION_002: &str = r#"
CREATE INDEX IF NOT EXISTS idx_runs_job_started
    ON runs(job_id, started_at ASC, run_id ASC);
"#;

const MIGRATION_003: &str = r#"
CREATE TABLE IF NOT EXISTS conversation_messages (
    message_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    idempotency_key TEXT,
    content TEXT NOT NULL,
    requested_delivery TEXT NOT NULL CHECK(requested_delivery IN ('successor', 'current_run')),
    actual_delivery TEXT CHECK(actual_delivery IS NULL OR actual_delivery IN ('successor', 'current_run')),
    status TEXT NOT NULL CHECK(status IN (
        'queued', 'intervention_requested', 'applied_current_run',
        'claimed_successor', 'needs_attention', 'revoked'
    )),
    sequence INTEGER NOT NULL CHECK(sequence >= 1),
    target_run_id TEXT,
    reason TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(session_id, sequence),
    UNIQUE(session_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_conversation_messages_delivery
    ON conversation_messages(session_id, status, sequence);
"#;

/// `event_offsets` held exactly what
/// `runs.last_event_seq` holds.
///
/// Both were written in the same transaction, from the same `seq`, under the
/// same `MAX(...)` rule, and both carry a foreign key to `runs(run_id)` with
/// `PRAGMA foreign_keys = ON` — so neither could ever record a sequence the
/// other missed. One high-water mark per run is enough; keeping two invited a
/// silent divergence that no reader could arbitrate.
const MIGRATION_004: &str = r#"
DROP TABLE IF EXISTS event_offsets;
"#;

/// P4 decision-side authorization history: `decided_via` records which
/// surface resolved an approval (e.g. `job_api`, `job_cancel`). The column is
/// nullable; rows decided before this migration keep NULL, which readers must
/// render as "not recorded" instead of guessing an actor.
const MIGRATION_005: &str = r#"
ALTER TABLE pending_approvals ADD COLUMN decided_via TEXT;
"#;

const MIGRATION_006: &str = r#"
CREATE INDEX IF NOT EXISTS idx_runs_session_started ON runs(session_id, started_at, run_id);
"#;

/// Durable workspace knowledge sources, extracted wiki pages, and processing.
///
/// Knowledge tables deliberately do not reuse the runtime `jobs` table: a
/// knowledge processing job is a collection of source fingerprints, not an
/// agent lifecycle. Product session/run identifiers on attempts are opaque
/// bindings and intentionally have no runtime foreign keys. All mutable wiki
/// projections, including the manually maintained FTS rows, are written by
/// `KnowledgeStore` in the same transaction as their canonical rows.
const MIGRATION_007: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_source_groups (
    workspace_id TEXT NOT NULL,
    group_name TEXT NOT NULL,
    display_name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(workspace_id, group_name)
);

CREATE TABLE IF NOT EXISTS knowledge_sources (
    source_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    group_name TEXT NOT NULL,
    display_name TEXT NOT NULL,
    path TEXT NOT NULL,
    format TEXT NOT NULL,
    media_kind TEXT NOT NULL,
    storage_kind TEXT NOT NULL CHECK(storage_kind IN ('managed', 'linked')),
    workspace_path TEXT,
    sha256 TEXT NOT NULL,
    byte_size INTEGER NOT NULL CHECK(byte_size >= 0),
    current_hash TEXT NOT NULL,
    current_revision INTEGER NOT NULL CHECK(current_revision >= 1),
    processed_hash TEXT,
    processed_revision INTEGER CHECK(processed_revision IS NULL OR processed_revision >= 1),
    status TEXT NOT NULL CHECK(status IN (
        'pending', 'extracting', 'ready', 'needs_attention', 'failed', 'interrupted', 'deleted'
    )),
    parser TEXT NOT NULL,
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    processed_at TEXT,
    UNIQUE(workspace_id, group_name, path),
    FOREIGN KEY(workspace_id, group_name)
        REFERENCES knowledge_source_groups(workspace_id, group_name),
    CHECK(
        (storage_kind = 'managed' AND workspace_path IS NULL)
        OR (storage_kind = 'linked' AND workspace_path IS NOT NULL)
    ),
    CHECK(
        (processed_hash IS NULL AND processed_revision IS NULL)
        OR (processed_hash IS NOT NULL AND processed_revision IS NOT NULL)
    )
);

CREATE TABLE IF NOT EXISTS knowledge_source_blobs (
    source_id TEXT PRIMARY KEY,
    bytes BLOB NOT NULL,
    sha256 TEXT NOT NULL,
    byte_size INTEGER NOT NULL CHECK(byte_size >= 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS knowledge_source_texts (
    source_id TEXT PRIMARY KEY,
    source_hash TEXT NOT NULL,
    source_revision INTEGER NOT NULL CHECK(source_revision >= 1),
    text TEXT,
    status TEXT NOT NULL CHECK(status IN ('pending', 'ready', 'error')),
    parser TEXT,
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE,
    CHECK((status = 'ready' AND text IS NOT NULL) OR (status <> 'ready'))
);

CREATE TABLE IF NOT EXISTS knowledge_pages (
    page_id TEXT PRIMARY KEY,
    page_key TEXT NOT NULL UNIQUE,
    logical_path TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    summary TEXT NOT NULL,
    body TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 1),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS knowledge_page_sources (
    page_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(page_id, source_id),
    FOREIGN KEY(page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE,
    FOREIGN KEY(source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS knowledge_page_links (
    source_page_id TEXT NOT NULL,
    target_page_id TEXT NOT NULL,
    origin_source_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(source_page_id, target_page_id, origin_source_id),
    FOREIGN KEY(source_page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE,
    FOREIGN KEY(target_page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE,
    FOREIGN KEY(origin_source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS knowledge_processing_jobs (
    job_id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN (
        'queued', 'running', 'done', 'failed', 'cancelled', 'interrupted', 'skipped'
    )),
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT
);

CREATE TABLE IF NOT EXISTS knowledge_job_attempts (
    attempt_id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    attempt_number INTEGER NOT NULL CHECK(attempt_number >= 1),
    product_session_id TEXT,
    run_id TEXT,
    status TEXT NOT NULL CHECK(status IN (
        'queued', 'running', 'done', 'failed', 'cancelled', 'interrupted', 'skipped'
    )),
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    started_at TEXT,
    finished_at TEXT,
    FOREIGN KEY(job_id) REFERENCES knowledge_processing_jobs(job_id) ON DELETE CASCADE,
    UNIQUE(job_id, attempt_number)
);

CREATE TABLE IF NOT EXISTS knowledge_job_items (
    item_id TEXT NOT NULL UNIQUE,
    job_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    source_hash TEXT NOT NULL,
    source_revision INTEGER NOT NULL CHECK(source_revision >= 1),
    attempt_id TEXT,
    attempt_count INTEGER NOT NULL CHECK(attempt_count >= 0),
    status TEXT NOT NULL CHECK(status IN (
        'queued', 'running', 'done', 'failed', 'interrupted', 'skipped'
    )),
    error_code TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT,
    PRIMARY KEY(job_id, source_id, source_hash, source_revision),
    FOREIGN KEY(job_id) REFERENCES knowledge_processing_jobs(job_id) ON DELETE CASCADE,
    FOREIGN KEY(source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE,
    FOREIGN KEY(attempt_id) REFERENCES knowledge_job_attempts(attempt_id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS knowledge_page_sections (
    page_id TEXT NOT NULL,
    section_key TEXT NOT NULL,
    section_path TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    position INTEGER NOT NULL CHECK(position >= 0),
    PRIMARY KEY(page_id, section_key),
    FOREIGN KEY(page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS knowledge_page_paths (
    page_id TEXT NOT NULL,
    path TEXT NOT NULL,
    parent_path TEXT,
    depth INTEGER NOT NULL CHECK(depth >= 0),
    PRIMARY KEY(page_id, path),
    FOREIGN KEY(page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS knowledge_page_tags (
    page_id TEXT NOT NULL,
    tag TEXT NOT NULL,
    PRIMARY KEY(page_id, tag),
    FOREIGN KEY(page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE
);

CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_pages_fts USING fts5(
    page_id UNINDEXED,
    title,
    summary,
    body,
    tags,
    tokenize = 'unicode61'
);

CREATE INDEX IF NOT EXISTS idx_knowledge_sources_group
    ON knowledge_sources(workspace_id, group_name, path, source_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_sources_fingerprints
    ON knowledge_sources(current_hash, current_revision, processed_hash, processed_revision);
CREATE INDEX IF NOT EXISTS idx_knowledge_source_blobs_hash
    ON knowledge_source_blobs(sha256, byte_size);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_sources_source
    ON knowledge_page_sources(source_id, page_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_links_target
    ON knowledge_page_links(target_page_id, source_page_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_links_origin
    ON knowledge_page_links(origin_source_id, source_page_id, target_page_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_processing_jobs_status
    ON knowledge_processing_jobs(status, updated_at, job_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_job_attempts_session
    ON knowledge_job_attempts(product_session_id, run_id, attempt_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_job_items_status
    ON knowledge_job_items(job_id, status, source_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_job_items_source
    ON knowledge_job_items(source_id, job_id, status);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_sections_path
    ON knowledge_page_sections(section_path, page_id, position);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_paths_path
    ON knowledge_page_paths(path, page_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_paths_parent
    ON knowledge_page_paths(parent_path, page_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_page_tags_tag
    ON knowledge_page_tags(tag, page_id);
"#;

/// Stable-key forward references whose target page has not been committed yet.
/// Pending edges keep origin provenance separate so replacing or deleting one
/// source cannot remove another source's graph edges.
const MIGRATION_008: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_pending_links (
    source_page_id TEXT NOT NULL,
    target_key TEXT NOT NULL,
    origin_source_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(source_page_id, target_key, origin_source_id),
    FOREIGN KEY(source_page_id) REFERENCES knowledge_pages(page_id) ON DELETE CASCADE,
    FOREIGN KEY(origin_source_id) REFERENCES knowledge_sources(source_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_knowledge_pending_links_target
    ON knowledge_pending_links(target_key, source_page_id, origin_source_id);
CREATE INDEX IF NOT EXISTS idx_knowledge_pending_links_origin
    ON knowledge_pending_links(origin_source_id, source_page_id, target_key);
"#;

/// Explicit directory allowlist for authorized discovery outside the state
/// crate. Empty by default: no workspace scan is implied by installing this.
const MIGRATION_009: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_watch_directories (
    path TEXT PRIMARY KEY,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS knowledge_workspace_identity (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    workspace_id TEXT NOT NULL,
    canonical_root TEXT NOT NULL
);
"#;

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (1, "runtime_state_index", MIGRATION_001),
    (2, "runs_by_job_index", MIGRATION_002),
    (3, "conversation_messages", MIGRATION_003),
    (4, "drop_event_offsets", MIGRATION_004),
    (5, "pending_approvals_decided_via", MIGRATION_005),
    (6, "runs_by_session_index", MIGRATION_006),
    (7, "workspace_knowledge_wiki", MIGRATION_007),
    (8, "knowledge_pending_links", MIGRATION_008),
    (9, "knowledge_watch_directories", MIGRATION_009),
    (
        10,
        "approval_feedback",
        "ALTER TABLE pending_approvals ADD COLUMN feedback TEXT;",
    ),
];

#[derive(Debug, Clone)]
pub struct StateIndex {
    db_path: Arc<PathBuf>,
    state_dir: Arc<PathBuf>,
    busy_timeout_ms: u64,
    lifetime_guard: Option<Arc<dyn std::fmt::Debug + Send + Sync>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskStateIndexRecord {
    pub run_id: RunId,
    pub path: PathBuf,
}

/// A short-lived, atomic reservation made immediately before a TUI resume.
///
/// The previous status is retained so a failed run start can release the
/// reservation without overwriting a newer run that may have claimed the job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeJobClaim {
    pub job_id: JobId,
    pub previous_status: String,
    pub previous_run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobIndexRecord {
    pub job_id: JobId,
    pub session_id: SessionId,
    pub status: String,
    pub run_id: Option<RunId>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunIndexRecord {
    pub run_id: RunId,
    pub session_id: SessionId,
    pub job_id: JobId,
    pub status: String,
    pub run_dir: PathBuf,
    pub trace_path: PathBuf,
    pub task_state_path: Option<PathBuf>,
    pub report_path: Option<PathBuf>,
    pub last_event_seq: u64,
}

/// One successor claim in `conversation_messages` whose reserved run never
/// reached this index.
///
/// A surface commits the claim before it starts the run, so the `runs` row
/// [`StateIndex::record_run_started`] writes is the durable fact that says the
/// start happened; this read exists because `conversation_messages` and `runs`
/// share one database. `target_run_id` is `None` when the claim reserved no run
/// at all, which is ambiguous rather than an instruction to start anything: a
/// surface may have started a run under an identifier the claim never recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedSuccessorClaim {
    pub message_id: String,
    /// The queued prompt the claim reserved, as the user wrote it.
    pub content: String,
    pub sequence: i64,
    pub target_run_id: Option<RunId>,
}

/// One bounded, logically read-only view of an exact job/run pair.
///
/// This snapshot is intended for callers that must inspect existing runtime
/// state without creating a missing database, applying migrations, or changing
/// SQLite schema or journal settings. SQLite may still coordinate a WAL reader
/// through an existing `-shm` sidecar; the main database and WAL are never
/// opened for writes. `job_runs_truncated` is set when more matching runs exist
/// than the requested bounded prefix can represent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRunInspectionSnapshot {
    pub job: Option<JobRunInspectionJob>,
    pub run: Option<JobRunInspectionRun>,
    pub job_run_ids: Vec<RunId>,
    pub job_runs_truncated: bool,
    pub task_state_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRunInspectionJob {
    pub job_id: JobId,
    pub session_id: SessionId,
    pub status: String,
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRunInspectionRun {
    pub run_id: RunId,
    pub session_id: SessionId,
    pub job_id: JobId,
    pub status: String,
    pub run_dir: PathBuf,
    pub task_state_path: Option<PathBuf>,
}

/// A short-lived SQLite write reservation for exact terminal job/run pairs.
///
/// The guard does not mutate runtime rows. Holding the `BEGIN IMMEDIATE`
/// transaction prevents a concurrent run start or resume from changing the
/// validated identities while another local database commits their mapping.
/// Dropping the guard rolls the reservation back, including on process unwind.
pub struct ExternalJobRunCommitGuard {
    connection: Option<Connection>,
}

impl Drop for ExternalJobRunCommitGuard {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            let _ = connection.execute_batch("ROLLBACK");
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportIndexRecord {
    pub run_id: RunId,
    pub path: PathBuf,
    pub status: String,
    pub termination_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupResult {
    pub job_count: usize,
    pub run_count: usize,
    pub task_state_count: usize,
}

#[derive(Debug, Clone)]
struct ExpiredJobRecord {
    job_id: JobId,
    run_id: Option<RunId>,
    run_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventIndexRecord {
    pub run_id: RunId,
    pub seq: u64,
    pub event_name: String,
    pub event_json: String,
}

/// One durable approval request and its decision side, if one was recorded.
///
/// Identifiers stay as stored strings: they are opaque to readers, and a
/// corrupted row must surface through the API instead of aborting the whole
/// history read. `decided_via` is `None` for requests that are still pending
/// and for rows decided before schema v5, both of which render as "not
/// recorded".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalHistoryEntry {
    pub call_id: String,
    pub job_id: String,
    pub run_id: String,
    pub tool: String,
    pub args_json: String,
    pub reason: String,
    pub status: String,
    pub decided_via: Option<String>,
    pub feedback: Option<String>,
    pub requested_at: String,
    pub updated_at: String,
}

/// One bounded, internally consistent read of a run and its indexed events.
///
/// `high_water_seq` and `events` are read in the same SQLite transaction so a
/// transcript projection does not report a false gap while a live run appends.
/// Payload text is materialized only after a byte-bounded prefix is selected.
/// The embedded `run.last_event_seq` remains available to detect a stale run
/// counter left by older interrupted writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEventSnapshot {
    pub run: RunIndexRecord,
    pub high_water_seq: u64,
    pub events: Vec<EventIndexRecord>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EventSnapshotMetadata {
    run_id: RunId,
    seq: u64,
    event_name_storage_class: String,
    event_json_storage_class: String,
    event_json_bytes: usize,
}

fn session_evidence_query(exact_run: bool) -> &'static str {
    if exact_run {
        "SELECT run_id,session_id,job_id,status,run_dir,trace_path,task_state_path,report_path,last_event_seq
         FROM runs WHERE session_id=?1 AND run_id=?2 LIMIT ?3"
    } else {
        "SELECT run_id,session_id,job_id,status,run_dir,trace_path,task_state_path,report_path,last_event_seq
         FROM runs INDEXED BY idx_runs_session_started WHERE session_id=?1 AND ?2 IS NULL
         ORDER BY started_at DESC,run_id DESC LIMIT ?3"
    }
}

impl StateIndex {
    pub fn new(state_dir: &Path) -> Self {
        Self::with_path(
            state_dir,
            state_dir.join("state.sqlite"),
            DEFAULT_BUSY_TIMEOUT_MS,
        )
    }

    pub fn with_path(state_dir: &Path, db_path: PathBuf, busy_timeout_ms: u64) -> Self {
        Self {
            db_path: Arc::new(db_path),
            state_dir: Arc::new(state_dir.to_path_buf()),
            busy_timeout_ms,
            lifetime_guard: None,
        }
    }

    /// Retain host resources in cloned indexes, including unabortable SQLite
    /// workers that outlive the async future waiting for them.
    pub fn with_lifetime_guard(mut self, guard: Arc<dyn std::fmt::Debug + Send + Sync>) -> Self {
        self.lifetime_guard = Some(guard);
        self
    }

    pub fn path(&self) -> &Path {
        &self.db_path
    }

    pub fn busy_timeout_ms(&self) -> u64 {
        self.busy_timeout_ms
    }

    pub fn initialize(&self) -> std::io::Result<()> {
        let _ = self.connect()?;
        Ok(())
    }

    /// Rebase artifact paths stored in the index after a state directory has
    /// been copied to a new location. Runtime indexes historically stored
    /// absolute paths, so copying the SQLite file alone would leave resume,
    /// report, and run inspection pointed at the legacy directory.
    ///
    /// Only paths below `from_state_dir` are changed. External or malformed
    /// paths are left untouched for the normal boundary validators to reject;
    /// the operation never turns an untrusted database value into a new path.
    pub fn rebase_artifact_paths(
        &self,
        from_state_dir: &Path,
        to_state_dir: &Path,
    ) -> std::io::Result<usize> {
        if !from_state_dir.is_absolute() || !to_state_dir.is_absolute() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "state index rebase roots must be absolute",
            ));
        }

        let mut connection = self.connect_existing_write_guard()?;
        let runtime_tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('runs', 'task_states', 'reports')",
                [],
                |row| row.get(0),
            )
            .map_err(io_other)?;
        if runtime_tables != 3 {
            return Ok(0);
        }
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io_other)?;
        let mut changed = 0usize;

        let run_rows = {
            let mut statement = transaction
                .prepare(
                    "SELECT run_id, run_dir, trace_path, task_state_path, report_path FROM runs",
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })
                .map_err(io_other)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(io_other)?
        };
        for (run_id, run_dir, trace_path, task_state_path, report_path) in run_rows {
            let rebased_run_dir = rebase_index_path(&run_dir, from_state_dir, to_state_dir);
            let rebased_trace_path = rebase_index_path(&trace_path, from_state_dir, to_state_dir);
            let rebased_task_state_path = task_state_path
                .as_deref()
                .and_then(|path| rebase_index_path(path, from_state_dir, to_state_dir));
            let rebased_report_path = report_path
                .as_deref()
                .and_then(|path| rebase_index_path(path, from_state_dir, to_state_dir));
            if rebased_run_dir.is_none()
                && rebased_trace_path.is_none()
                && rebased_task_state_path.is_none()
                && rebased_report_path.is_none()
            {
                continue;
            }
            transaction
                .execute(
                    "UPDATE runs SET run_dir = ?2, trace_path = ?3, task_state_path = ?4, report_path = ?5 WHERE run_id = ?1",
                    params![
                        run_id,
                        rebased_run_dir.unwrap_or(run_dir),
                        rebased_trace_path.unwrap_or(trace_path),
                        rebased_task_state_path.or(task_state_path),
                        rebased_report_path.or(report_path),
                    ],
                )
                .map_err(io_other)?;
            changed += 1;
        }

        let task_state_rows = {
            let mut statement = transaction
                .prepare("SELECT run_id, path FROM task_states")
                .map_err(io_other)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(io_other)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(io_other)?
        };
        for (run_id, path) in task_state_rows {
            let Some(rebased) = rebase_index_path(&path, from_state_dir, to_state_dir) else {
                continue;
            };
            transaction
                .execute(
                    "UPDATE task_states SET path = ?2 WHERE run_id = ?1",
                    params![run_id, rebased],
                )
                .map_err(io_other)?;
            changed += 1;
        }

        let report_rows = {
            let mut statement = transaction
                .prepare("SELECT run_id, path FROM reports")
                .map_err(io_other)?;
            let rows = statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(io_other)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(io_other)?
        };
        for (run_id, path) in report_rows {
            let Some(rebased) = rebase_index_path(&path, from_state_dir, to_state_dir) else {
                continue;
            };
            transaction
                .execute(
                    "UPDATE reports SET path = ?2 WHERE run_id = ?1",
                    params![run_id, rebased],
                )
                .map_err(io_other)?;
            changed += 1;
        }

        transaction.commit().map_err(io_other)?;
        Ok(changed)
    }

    pub fn record_run_started(
        &self,
        session_id: SessionId,
        job_id: JobId,
        run_id: RunId,
        run_dir: &Path,
        trace_path: &Path,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        upsert_session(&conn, session_id, &now)?;
        conn.execute(
            r#"
            INSERT INTO jobs(job_id, session_id, status, run_id, created_at, updated_at)
            VALUES (?1, ?2, 'running', ?3, ?4, ?4)
            ON CONFLICT(job_id) DO UPDATE SET
                session_id = excluded.session_id,
                status = excluded.status,
                run_id = excluded.run_id,
                updated_at = excluded.updated_at
            "#,
            params![
                job_id.to_string(),
                session_id.to_string(),
                run_id.to_string(),
                now
            ],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            INSERT INTO runs(
                run_id, session_id, job_id, status, run_dir, trace_path, started_at, updated_at
            )
            VALUES (?1, ?2, ?3, 'running', ?4, ?5, ?6, ?6)
            ON CONFLICT(run_id) DO UPDATE SET
                session_id = excluded.session_id,
                job_id = excluded.job_id,
                status = excluded.status,
                run_dir = excluded.run_dir,
                trace_path = excluded.trace_path,
                updated_at = excluded.updated_at
            "#,
            params![
                run_id.to_string(),
                session_id.to_string(),
                job_id.to_string(),
                run_dir.to_string_lossy().as_ref(),
                trace_path.to_string_lossy().as_ref(),
                now,
            ],
        )
        .map_err(io_other)?;
        Ok(())
    }

    /// Recreate the identity rows a run needs, without asserting it is live.
    ///
    /// Index repair learns a run's identity from its
    /// trace header, which says who owns the run but nothing about how it
    /// ended. [`Self::record_run_started`] would stamp `'running'` over a
    /// status that report import already recovered, so recovery inserts only
    /// what is missing and leaves every existing row alone.
    pub fn recover_run_identity(
        &self,
        session_id: SessionId,
        job_id: JobId,
        run_id: RunId,
        run_dir: &Path,
        trace_path: &Path,
        started_at: &str,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        upsert_session(&conn, session_id, &now)?;
        conn.execute(
            r#"
            INSERT INTO jobs(job_id, session_id, status, run_id, created_at, updated_at)
            VALUES (?1, ?2, 'interrupted', ?3, ?4, ?4)
            ON CONFLICT(job_id) DO NOTHING
            "#,
            params![
                job_id.to_string(),
                session_id.to_string(),
                run_id.to_string(),
                started_at,
            ],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            INSERT INTO runs(
                run_id, session_id, job_id, status, run_dir, trace_path, started_at, updated_at
            )
            VALUES (?1, ?2, ?3, 'interrupted', ?4, ?5, ?6, ?7)
            ON CONFLICT(run_id) DO NOTHING
            "#,
            params![
                run_id.to_string(),
                session_id.to_string(),
                job_id.to_string(),
                run_dir.to_string_lossy().as_ref(),
                trace_path.to_string_lossy().as_ref(),
                started_at,
                now,
            ],
        )
        .map_err(io_other)?;
        Ok(())
    }

    pub async fn record_task_state_async(
        &self,
        state: TaskState,
        path: PathBuf,
        modified: SystemTime,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.record_task_state(&state, &path, modified))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn record_task_state(
        &self,
        state: &TaskState,
        path: &Path,
        modified: SystemTime,
    ) -> std::io::Result<()> {
        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(io_other)?;
        let now = now_rfc3339();
        let modified_millis = system_time_millis(modified);
        upsert_session(&tx, state.session_id, &now)?;

        // Artifact repair may replay old snapshots concurrently with live reads.
        // Advance the mutable job pointer only when this snapshot is not older.
        let current_run_id = tx
            .query_row(
                "SELECT run_id FROM jobs WHERE job_id = ?1",
                params![state.job_id.to_string()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(io_other)?
            .flatten();
        let incoming_run_id = state.run_id.to_string();
        let current_modified = current_run_id
            .as_deref()
            .map(|run_id| {
                tx.query_row(
                    "SELECT modified_at FROM task_states WHERE run_id = ?1",
                    params![run_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()
                .map_err(io_other)
            })
            .transpose()?
            .flatten();
        let advances_job = match (current_run_id.as_deref(), current_modified) {
            (None, _) => true,
            (Some(current), None) => current == incoming_run_id,
            (Some(current), Some(current_modified)) if current == incoming_run_id => {
                modified_millis >= current_modified
            }
            (Some(current), Some(current_modified)) => {
                modified_millis > current_modified
                    || (modified_millis == current_modified && incoming_run_id.as_str() > current)
            }
        };

        tx.execute(
            r#"
            INSERT INTO jobs(job_id, session_id, status, run_id, message, created_at, updated_at)
            VALUES (?1, ?2, 'running', ?3, ?4, ?5, ?5)
            ON CONFLICT(job_id) DO UPDATE SET
                session_id = excluded.session_id,
                run_id = excluded.run_id,
                message = COALESCE(excluded.message, jobs.message),
                updated_at = excluded.updated_at
            WHERE ?6
            "#,
            params![
                state.job_id.to_string(),
                state.session_id.to_string(),
                state.run_id.to_string(),
                state.goal,
                now,
                advances_job,
            ],
        )
        .map_err(io_other)?;
        let run_dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.state_dir.join("runs").join(state.run_id.to_string()));
        let trace_path = run_dir.join("trace.jsonl");
        tx.execute(
            r#"
            INSERT INTO runs(
                run_id, session_id, job_id, status, run_dir, trace_path, task_state_path,
                started_at, updated_at
            )
            VALUES (?1, ?2, ?3, 'running', ?4, ?5, ?6, ?7, ?7)
            ON CONFLICT(run_id) DO UPDATE SET
                session_id = excluded.session_id,
                job_id = excluded.job_id,
                task_state_path = excluded.task_state_path,
                updated_at = excluded.updated_at
            "#,
            params![
                state.run_id.to_string(),
                state.session_id.to_string(),
                state.job_id.to_string(),
                run_dir.to_string_lossy().as_ref(),
                trace_path.to_string_lossy().as_ref(),
                path.to_string_lossy().as_ref(),
                now,
            ],
        )
        .map_err(io_other)?;
        tx.execute(
            r#"
            INSERT INTO task_states(
                run_id, session_id, job_id, path, schema_version, goal, step, summary, modified_at,
                updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(run_id) DO UPDATE SET
                session_id = excluded.session_id,
                job_id = excluded.job_id,
                path = excluded.path,
                schema_version = excluded.schema_version,
                goal = excluded.goal,
                step = excluded.step,
                summary = excluded.summary,
                modified_at = excluded.modified_at,
                updated_at = excluded.updated_at
            "#,
            params![
                state.run_id.to_string(),
                state.session_id.to_string(),
                state.job_id.to_string(),
                path.to_string_lossy().as_ref(),
                state.schema_version,
                state.goal,
                state.step,
                state.summary,
                modified_millis,
                now,
            ],
        )
        .map_err(io_other)?;
        tx.commit().map_err(io_other)?;
        Ok(())
    }

    pub async fn list_task_state_records_async(
        &self,
        session_id: Option<SessionId>,
    ) -> std::io::Result<Vec<TaskStateIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.list_task_state_records(session_id))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn list_task_state_records(
        &self,
        session_id: Option<SessionId>,
    ) -> std::io::Result<Vec<TaskStateIndexRecord>> {
        let conn = self.connect()?;
        let mut records = Vec::new();
        if let Some(session_id) = session_id {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT run_id, path
                    FROM task_states
                    WHERE session_id = ?1
                    ORDER BY modified_at DESC, path DESC
                    "#,
                )
                .map_err(io_other)?;
            let rows = stmt
                .query_map(params![session_id.to_string()], task_state_record_from_row)
                .map_err(io_other)?;
            for row in rows {
                records.push(row.map_err(io_other)?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    r#"
                    SELECT run_id, path
                    FROM task_states
                    ORDER BY modified_at DESC, path DESC
                    "#,
                )
                .map_err(io_other)?;
            let rows = stmt
                .query_map([], task_state_record_from_row)
                .map_err(io_other)?;
            for row in rows {
                records.push(row.map_err(io_other)?);
            }
        }
        Ok(records)
    }

    /// Return only snapshots whose owning job is no longer active.
    ///
    /// This query is intentionally bounded at the index layer. Callers that
    /// present a picker must not deserialize every historical artifact before
    /// applying a UI-level limit.
    pub async fn list_resumable_task_state_records_async(
        &self,
        limit: usize,
    ) -> std::io::Result<Vec<TaskStateIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.list_resumable_task_state_records(limit))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn list_resumable_task_state_records(
        &self,
        limit: usize,
    ) -> std::io::Result<Vec<TaskStateIndexRecord>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.connect()?;
        let limit = limit.min(200) as i64;
        let mut stmt = conn
            .prepare(
                r#"
                SELECT task_states.run_id, task_states.path
                FROM task_states
                INNER JOIN jobs
                    ON jobs.job_id = task_states.job_id
                   AND jobs.session_id = task_states.session_id
                INNER JOIN runs
                    ON runs.run_id = task_states.run_id
                   AND runs.job_id = task_states.job_id
                   AND runs.session_id = task_states.session_id
                WHERE jobs.status IN ('done', 'error', 'cancelled', 'interrupted')
                  AND runs.status IN ('done', 'error', 'cancelled', 'interrupted')
                  AND jobs.run_id = task_states.run_id
                ORDER BY task_states.modified_at DESC, task_states.path DESC
                LIMIT ?1
                "#,
            )
            .map_err(io_other)?;
        let rows = stmt
            .query_map(params![limit], task_state_record_from_row)
            .map_err(io_other)?;
        rows.map(|row| row.map_err(io_other)).collect()
    }

    /// Atomically reserve a terminal job for a resume attempt.
    pub async fn claim_job_for_resume_async(
        &self,
        job_id: JobId,
        expected_run_id: RunId,
    ) -> std::io::Result<Option<ResumeJobClaim>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.claim_job_for_resume(job_id, expected_run_id))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn claim_job_for_resume(
        &self,
        job_id: JobId,
        expected_run_id: RunId,
    ) -> std::io::Result<Option<ResumeJobClaim>> {
        let mut conn = self.connect()?;
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(io_other)?;
        let current = tx
            .query_row(
                r#"
                SELECT jobs.status, jobs.run_id, runs.status
                FROM jobs
                LEFT JOIN runs
                  ON runs.run_id = jobs.run_id
                 AND runs.job_id = jobs.job_id
                WHERE jobs.job_id = ?1
                "#,
                params![job_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?
                            .map(|value| parse_run_id_at(1, value))
                            .transpose()?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(io_other)?;
        let Some((previous_status, previous_run_id, run_status)) = current else {
            tx.commit().map_err(io_other)?;
            return Ok(None);
        };
        if !matches!(
            previous_status.as_str(),
            "done" | "error" | "cancelled" | "interrupted"
        ) || !run_status.is_some_and(|status| {
            matches!(
                status.as_str(),
                "done" | "error" | "cancelled" | "interrupted"
            )
        }) || previous_run_id != Some(expected_run_id)
        {
            tx.commit().map_err(io_other)?;
            return Ok(None);
        }
        let updated = tx
            .execute(
                r#"
                UPDATE jobs
                SET status = 'running', updated_at = ?2
                WHERE job_id = ?1
                  AND status = ?3
                  AND run_id = ?4
                  AND EXISTS (
                      SELECT 1
                      FROM runs
                      WHERE runs.run_id = ?4
                        AND runs.job_id = ?1
                        AND runs.status IN ('done', 'error', 'cancelled', 'interrupted')
                  )
                "#,
                params![
                    job_id.to_string(),
                    now_rfc3339(),
                    previous_status,
                    expected_run_id.to_string(),
                ],
            )
            .map_err(io_other)?;
        if updated != 1 {
            tx.commit().map_err(io_other)?;
            return Ok(None);
        }
        tx.commit().map_err(io_other)?;
        Ok(Some(ResumeJobClaim {
            job_id,
            previous_status,
            previous_run_id,
        }))
    }

    /// Release a claim only if no newer run has taken ownership of the job.
    pub async fn release_job_resume_claim_async(
        &self,
        claim: ResumeJobClaim,
    ) -> std::io::Result<bool> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.release_job_resume_claim(&claim))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn release_job_resume_claim(&self, claim: &ResumeJobClaim) -> std::io::Result<bool> {
        let conn = self.connect()?;
        let updated = conn
            .execute(
                r#"
                UPDATE jobs
                SET status = ?2, updated_at = ?3
                WHERE job_id = ?1
                  AND status = 'running'
                  AND (run_id IS ?4 OR run_id = ?4)
                "#,
                params![
                    claim.job_id.to_string(),
                    claim.previous_status,
                    now_rfc3339(),
                    claim.previous_run_id.map(|id| id.to_string()),
                ],
            )
            .map_err(io_other)?;
        Ok(updated == 1)
    }

    pub async fn list_run_records_async(
        &self,
        limit: usize,
    ) -> std::io::Result<Vec<RunIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.list_run_records(limit))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn list_run_records(&self, limit: usize) -> std::io::Result<Vec<RunIndexRecord>> {
        let conn = self.connect()?;
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = conn
            .prepare(
                r#"
                SELECT run_id, session_id, job_id, status, run_dir, trace_path,
                       task_state_path, report_path, last_event_seq
                FROM runs
                ORDER BY updated_at DESC, started_at DESC, run_id DESC
                LIMIT ?1
                "#,
            )
            .map_err(io_other)?;
        let rows = stmt
            .query_map(params![limit], run_record_from_row)
            .map_err(io_other)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(io_other)?);
        }
        Ok(records)
    }

    /// Bounded identity selection for session evidence; paths are not evidence authority.
    pub fn session_evidence_runs(
        &self,
        session_id: SessionId,
        run_id: Option<RunId>,
        limit: usize,
    ) -> std::io::Result<Vec<RunIndexRecord>> {
        let conn = self.connect_read_only()?;
        let mut statement = conn
            .prepare(session_evidence_query(run_id.is_some()))
            .map_err(io_other)?;
        statement
            .query_map(
                params![
                    session_id.to_string(),
                    run_id.map(|id| id.to_string()),
                    limit.clamp(1, 33) as i64
                ],
                run_record_from_row,
            )
            .map_err(io_other)?
            .map(|row| row.map_err(io_other))
            .collect()
    }

    pub async fn run_records_for_job_async(
        &self,
        job_id: JobId,
        limit: usize,
    ) -> std::io::Result<Vec<RunIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.run_records_for_job(job_id, limit))
            .await
            .map_err(std::io::Error::other)?
    }

    /// Runs ordered by run identifier ascending, strictly after `cursor` up to
    /// and including `high_water`, for incremental background extraction.
    /// Run identifiers are ULIDs, so identifier order is creation order and a
    /// cursor position never reorders. The window is bounded by `limit`.
    pub fn extraction_scan_runs(
        &self,
        cursor: Option<&str>,
        high_water: RunId,
        limit: usize,
    ) -> std::io::Result<Vec<RunIndexRecord>> {
        let conn = match self.connect_read_only() {
            Ok(conn) => conn,
            // A workspace without any run has no index file at all: the scan
            // is empty rather than an error.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut stmt = conn
            .prepare(
                r#"
                SELECT run_id, session_id, job_id, status, run_dir, trace_path,
                       task_state_path, report_path, last_event_seq
                FROM runs
                WHERE (?1 IS NULL OR run_id > ?1) AND run_id <= ?2
                ORDER BY run_id ASC
                LIMIT ?3
                "#,
            )
            .map_err(io_other)?;
        let rows = stmt
            .query_map(
                params![cursor, high_water.to_string(), limit.clamp(1, 512) as i64],
                run_record_from_row,
            )
            .map_err(io_other)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(io_other)?);
        }
        Ok(records)
    }

    /// The newest run identifier in the index, which is also the extraction
    /// scan's natural high-water mark and initial cursor position.
    pub fn newest_run_id(&self) -> std::io::Result<Option<RunId>> {
        let conn = match self.connect_read_only() {
            Ok(conn) => conn,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        conn.query_row(
            "SELECT run_id FROM runs ORDER BY run_id DESC LIMIT 1",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(io_other)?
        .map(|id| {
            id.parse::<RunId>().map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "run index id is corrupt")
            })
        })
        .transpose()
    }

    /// Read one neighboring run without scanning or retaining an entire session.
    /// An anchor must belong to the requested session; browsing never changes
    /// the mutable job pointer used for execution and recovery.
    pub async fn session_run_neighbor_async(
        &self,
        session_id: SessionId,
        anchor: Option<RunId>,
        older: bool,
    ) -> std::io::Result<Option<RunIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            let conn = index.connect()?;
            let anchor_time: Option<String> = match anchor {
                Some(run_id) => Some(
                    conn.query_row(
                        "SELECT started_at FROM runs WHERE session_id = ?1 AND run_id = ?2",
                        params![session_id.to_string(), run_id.to_string()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(io_other)?
                    .ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "history anchor is unavailable",
                        )
                    })?,
                ),
                None => None,
            };
            let order = if older || anchor.is_none() {
                "DESC"
            } else {
                "ASC"
            };
            let comparison = if older { "<" } else { ">" };
            let boundary = if anchor.is_some() {
                format!("AND (started_at, run_id) {comparison} (?2, ?3)")
            } else {
                "AND ?2 IS NULL AND ?3 IS NULL".to_string()
            };
            conn.query_row(
                &format!(
                    "SELECT run_id, session_id, job_id, status, run_dir, trace_path,
                            task_state_path, report_path, last_event_seq
                     FROM runs WHERE session_id = ?1
                       {boundary}
                     ORDER BY started_at {order}, run_id {order} LIMIT 1"
                ),
                params![
                    session_id.to_string(),
                    anchor_time,
                    anchor.map(|id| id.to_string())
                ],
                run_record_from_row,
            )
            .optional()
            .map_err(io_other)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub fn run_records_for_job(
        &self,
        job_id: JobId,
        limit: usize,
    ) -> std::io::Result<Vec<RunIndexRecord>> {
        const MAX_JOB_RUNS: usize = 2_000;

        let conn = self.connect()?;
        let limit = limit.clamp(1, MAX_JOB_RUNS) as i64;
        let mut statement = conn
            .prepare(
                r#"
                SELECT run_id, session_id, job_id, status, run_dir, trace_path,
                       task_state_path, report_path, last_event_seq
                FROM runs
                WHERE job_id = ?1
                ORDER BY started_at ASC, run_id ASC
                LIMIT ?2
                "#,
            )
            .map_err(io_other)?;
        let rows = statement
            .query_map(params![job_id.to_string(), limit], run_record_from_row)
            .map_err(io_other)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(io_other)?);
        }
        Ok(records)
    }

    pub async fn inspect_job_run_read_only_async(
        &self,
        job_id: JobId,
        run_id: RunId,
        run_limit: usize,
    ) -> std::io::Result<JobRunInspectionSnapshot> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.inspect_job_run_read_only(job_id, run_id, run_limit)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    /// Reserve one runtime database while an external local store commits
    /// mappings for the supplied exact job/run pairs.
    ///
    /// Eligibility is evaluated after the write reservation is acquired and
    /// preserves input order. A pair is eligible only when it is still the
    /// job's latest terminal run, the run is terminal, both identities share a
    /// session, and an indexed bounded lookup finds no other run for the job.
    pub async fn guard_job_runs_for_external_commit_async(
        &self,
        expected: Vec<(JobId, RunId)>,
    ) -> std::io::Result<(Vec<bool>, ExternalJobRunCommitGuard)> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.guard_job_runs_for_external_commit(&expected))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn guard_job_runs_for_external_commit(
        &self,
        expected: &[(JobId, RunId)],
    ) -> std::io::Result<(Vec<bool>, ExternalJobRunCommitGuard)> {
        if expected.is_empty() || expected.len() > MAX_EXTERNAL_COMMIT_JOB_RUNS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "external commit guard requires a bounded non-empty job/run set",
            ));
        }

        let connection = self.connect_existing_write_guard()?;
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .map_err(io_other)?;
        ensure_current_schema_for_read_only_inspection(&connection)?;
        ensure_runs_by_job_index(&connection)?;
        let eligibility = expected
            .iter()
            .map(|(job_id, run_id)| {
                connection
                    .query_row(
                        r#"
                        SELECT EXISTS (
                            SELECT 1
                            FROM jobs
                            JOIN runs
                              ON runs.run_id = jobs.run_id
                             AND runs.job_id = jobs.job_id
                             AND runs.session_id = jobs.session_id
                            WHERE jobs.job_id = ?1
                              AND jobs.run_id = ?2
                              AND jobs.status IN ('done', 'error', 'cancelled', 'interrupted')
                              AND runs.status IN ('done', 'error', 'cancelled', 'interrupted')
                              AND NOT EXISTS (
                                  SELECT 1
                                  FROM runs AS job_runs INDEXED BY idx_runs_job_started
                                  WHERE job_runs.job_id = jobs.job_id
                                    AND job_runs.run_id <> jobs.run_id
                                  LIMIT 1
                              )
                        )
                        "#,
                        params![job_id.to_string(), run_id.to_string()],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(io_other)
            })
            .collect::<std::io::Result<Vec<_>>>()?;

        Ok((
            eligibility,
            ExternalJobRunCommitGuard {
                connection: Some(connection),
            },
        ))
    }

    pub fn inspect_job_run_read_only(
        &self,
        job_id: JobId,
        run_id: RunId,
        run_limit: usize,
    ) -> std::io::Result<JobRunInspectionSnapshot> {
        const MAX_INSPECTION_JOB_RUNS: usize = 2_000;

        let mut connection = self.connect_read_only()?;
        let transaction = connection.transaction().map_err(io_other)?;
        ensure_current_schema_for_read_only_inspection(&transaction)?;
        ensure_runs_by_job_index(&transaction)?;
        let job_metadata = transaction
            .query_row(
                r#"
                SELECT typeof(job_id), length(CAST(job_id AS BLOB)),
                       typeof(session_id), length(CAST(session_id AS BLOB)),
                       typeof(status), length(CAST(status AS BLOB)),
                       typeof(run_id), length(CAST(run_id AS BLOB))
                FROM jobs
                WHERE job_id = ?1
                "#,
                params![job_id.to_string()],
                |row| inspection_metadata_from_row(row, 4),
            )
            .optional()
            .map_err(io_other)?;
        if let Some(metadata) = job_metadata.as_ref() {
            validate_inspection_metadata(
                metadata,
                &[
                    ("jobs.job_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false),
                    ("jobs.session_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false),
                    ("jobs.status", MAX_INSPECTION_STATUS_BYTES, false),
                    ("jobs.run_id", MAX_INSPECTION_RUNTIME_ID_BYTES, true),
                ],
            )?;
        }
        let job = if job_metadata.is_some() {
            transaction
                .query_row(
                    r#"
                    SELECT job_id, session_id, status, run_id
                    FROM jobs
                    WHERE job_id = ?1
                    "#,
                    params![job_id.to_string()],
                    inspection_job_from_row,
                )
                .optional()
                .map_err(io_other)?
        } else {
            None
        };

        let run_metadata = transaction
            .query_row(
                r#"
                SELECT typeof(run_id), length(CAST(run_id AS BLOB)),
                       typeof(session_id), length(CAST(session_id AS BLOB)),
                       typeof(job_id), length(CAST(job_id AS BLOB)),
                       typeof(status), length(CAST(status AS BLOB)),
                       typeof(run_dir), length(CAST(run_dir AS BLOB)),
                       typeof(task_state_path), length(CAST(task_state_path AS BLOB))
                FROM runs
                WHERE run_id = ?1
                "#,
                params![run_id.to_string()],
                |row| inspection_metadata_from_row(row, 6),
            )
            .optional()
            .map_err(io_other)?;
        if let Some(metadata) = run_metadata.as_ref() {
            validate_inspection_metadata(
                metadata,
                &[
                    ("runs.run_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false),
                    ("runs.session_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false),
                    ("runs.job_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false),
                    ("runs.status", MAX_INSPECTION_STATUS_BYTES, false),
                    ("runs.run_dir", MAX_INSPECTION_PATH_BYTES, false),
                    ("runs.task_state_path", MAX_INSPECTION_PATH_BYTES, true),
                ],
            )?;
        }
        let run = if run_metadata.is_some() {
            transaction
                .query_row(
                    r#"
                    SELECT run_id, session_id, job_id, status, run_dir, task_state_path
                    FROM runs
                    WHERE run_id = ?1
                    "#,
                    params![run_id.to_string()],
                    inspection_run_from_row,
                )
                .optional()
                .map_err(io_other)?
        } else {
            None
        };

        let task_state_path_metadata = transaction
            .query_row(
                r#"
                SELECT typeof(path), length(CAST(path AS BLOB))
                FROM task_states
                WHERE run_id = ?1
                "#,
                params![run_id.to_string()],
                |row| inspection_metadata_from_row(row, 1),
            )
            .optional()
            .map_err(io_other)?;
        if let Some(metadata) = task_state_path_metadata.as_ref() {
            validate_inspection_metadata(
                metadata,
                &[("task_states.path", MAX_INSPECTION_PATH_BYTES, false)],
            )?;
        }
        let task_state_path = if task_state_path_metadata.is_some() {
            transaction
                .query_row(
                    "SELECT path FROM task_states WHERE run_id = ?1",
                    params![run_id.to_string()],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map(|path| path.map(PathBuf::from))
                .map_err(io_other)?
        } else {
            None
        };

        let bounded_limit = run_limit.clamp(1, MAX_INSPECTION_JOB_RUNS);
        let query_limit = i64::try_from(bounded_limit.saturating_add(1))
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let job_run_metadata = {
            let mut statement = transaction
                .prepare(
                    r#"
                    SELECT typeof(run_id), length(CAST(run_id AS BLOB))
                    FROM runs INDEXED BY idx_runs_job_started
                    WHERE job_id = ?1
                    ORDER BY started_at ASC, run_id ASC
                    LIMIT ?2
                    "#,
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map(params![job_id.to_string(), query_limit], |row| {
                    inspection_metadata_from_row(row, 1)
                })
                .map_err(io_other)?;
            let mut records = Vec::with_capacity(bounded_limit.saturating_add(1));
            for row in rows {
                records.push(row.map_err(io_other)?);
            }
            records
        };
        for metadata in &job_run_metadata {
            validate_inspection_metadata(
                metadata,
                &[("runs.run_id", MAX_INSPECTION_RUNTIME_ID_BYTES, false)],
            )?;
        }
        let mut job_run_ids = {
            let mut statement = transaction
                .prepare(
                    r#"
                    SELECT run_id
                    FROM runs INDEXED BY idx_runs_job_started
                    WHERE job_id = ?1
                    ORDER BY started_at ASC, run_id ASC
                    LIMIT ?2
                    "#,
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map(params![job_id.to_string(), query_limit], |row| {
                    run_id_from_row(row, 0)
                })
                .map_err(io_other)?;
            let mut records = Vec::with_capacity(bounded_limit.saturating_add(1));
            for row in rows {
                records.push(row.map_err(io_other)?);
            }
            records
        };
        let job_runs_truncated = job_run_ids.len() > bounded_limit;
        job_run_ids.truncate(bounded_limit);
        transaction.commit().map_err(io_other)?;
        Ok(JobRunInspectionSnapshot {
            job,
            run,
            job_run_ids,
            job_runs_truncated,
            task_state_path,
        })
    }

    pub async fn task_state_path_async(&self, run_id: RunId) -> std::io::Result<Option<PathBuf>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.task_state_path(run_id))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn task_state_path(&self, run_id: RunId) -> std::io::Result<Option<PathBuf>> {
        let conn = self.connect()?;
        conn.query_row(
            "SELECT path FROM task_states WHERE run_id = ?1",
            params![run_id.to_string()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map(|path| path.map(PathBuf::from))
        .map_err(io_other)
    }

    pub fn job_record(&self, job_id: JobId) -> std::io::Result<Option<JobIndexRecord>> {
        let conn = self.connect()?;
        conn.query_row(
            r#"
            SELECT job_id, session_id, status, run_id, message
            FROM jobs
            WHERE job_id = ?1
            "#,
            params![job_id.to_string()],
            job_record_from_row,
        )
        .optional()
        .map_err(io_other)
    }

    pub async fn job_record_async(&self, job_id: JobId) -> std::io::Result<Option<JobIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.job_record(job_id))
            .await
            .map_err(std::io::Error::other)?
    }

    pub async fn event_records_async(
        &self,
        run_id: RunId,
    ) -> std::io::Result<Vec<EventIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.event_records(run_id))
            .await
            .map_err(std::io::Error::other)?
    }

    pub async fn run_event_snapshot_async(
        &self,
        run_id: RunId,
        after_seq: u64,
        limit: usize,
    ) -> std::io::Result<Option<RunEventSnapshot>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.run_event_snapshot(run_id, after_seq, limit))
            .await
            .map_err(std::io::Error::other)?
    }

    pub async fn mark_running_jobs_interrupted_async(&self) -> std::io::Result<usize> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.mark_running_jobs_interrupted())
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn set_job_ttl(
        &self,
        job_id: JobId,
        ttl_expires_at: Option<String>,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        conn.execute(
            r#"
            UPDATE jobs
            SET ttl_expires_at = ?2, updated_at = ?3
            WHERE job_id = ?1
            "#,
            params![job_id.to_string(), ttl_expires_at, now],
        )
        .map_err(io_other)?;
        Ok(())
    }

    pub async fn record_pending_approval_async(
        &self,
        call_id: CallId,
        job_id: JobId,
        run_id: RunId,
        name: String,
        args_json: String,
        reason: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.record_pending_approval(call_id, job_id, run_id, &name, &args_json, &reason)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub fn record_pending_approval(
        &self,
        call_id: CallId,
        job_id: JobId,
        run_id: RunId,
        name: &str,
        args_json: &str,
        reason: &str,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        conn.execute(
            r#"
            INSERT INTO pending_approvals(
                call_id, job_id, run_id, name, args_json, reason, status, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?7)
            ON CONFLICT(call_id) DO UPDATE SET
                job_id = excluded.job_id,
                run_id = excluded.run_id,
                name = excluded.name,
                args_json = excluded.args_json,
                reason = excluded.reason,
                status = 'pending',
                updated_at = excluded.updated_at
            "#,
            params![
                call_id.to_string(),
                job_id.to_string(),
                run_id.to_string(),
                name,
                args_json,
                reason,
                now,
            ],
        )
        .map_err(io_other)?;
        Ok(())
    }

    pub async fn record_pending_input_async(
        &self,
        input_id: CallId,
        job_id: JobId,
        run_id: RunId,
        prompt: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.record_pending_input(input_id, job_id, run_id, &prompt)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub fn record_pending_input(
        &self,
        input_id: CallId,
        job_id: JobId,
        run_id: RunId,
        prompt: &str,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        conn.execute(
            r#"
            INSERT INTO pending_inputs(
                input_id, job_id, run_id, prompt, status, created_at, updated_at
            )
            VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?5)
            ON CONFLICT(input_id) DO UPDATE SET
                job_id = excluded.job_id,
                run_id = excluded.run_id,
                prompt = excluded.prompt,
                status = 'pending',
                updated_at = excluded.updated_at
            "#,
            params![
                input_id.to_string(),
                job_id.to_string(),
                run_id.to_string(),
                prompt,
                now,
            ],
        )
        .map_err(io_other)?;
        Ok(())
    }

    pub async fn mark_pending_approval_status_async(
        &self,
        call_id: CallId,
        status: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.mark_pending_approval_status(call_id, &status))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn mark_pending_approval_status(
        &self,
        call_id: CallId,
        status: &str,
    ) -> std::io::Result<()> {
        self.mark_pending_status("pending_approvals", "call_id", call_id, status)
    }

    pub async fn record_approval_resolution_async(
        &self,
        call_id: CallId,
        status: String,
        decided_via: String,
        feedback: Option<String>,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.record_resolution(call_id, &status, &decided_via, feedback.as_deref())
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub async fn record_approval_decision_async(
        &self,
        call_id: CallId,
        status: String,
        decided_via: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.record_approval_decision(call_id, &status, &decided_via)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    /// Record a terminal approval decision together with the surface that
    /// made it (`decided_via`, e.g. `job_api` or `job_cancel`). Rows decided
    /// before schema v5 carry NULL, which readers must render as "not
    /// recorded" rather than guessing an actor.
    pub fn record_approval_decision(
        &self,
        call_id: CallId,
        status: &str,
        decided_via: &str,
    ) -> std::io::Result<()> {
        self.record_resolution(call_id, status, decided_via, None)
    }

    fn record_resolution(
        &self,
        call_id: CallId,
        status: &str,
        decided_via: &str,
        feedback: Option<&str>,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        conn.execute(
            r#"
            UPDATE pending_approvals
            SET status = ?2, decided_via = ?3, updated_at = ?4, feedback = ?5
            WHERE call_id = ?1
            "#,
            params![call_id.to_string(), status, decided_via, now, feedback],
        )
        .map_err(io_other)?;
        Ok(())
    }

    pub async fn approvals_for_runs_async(
        &self,
        run_ids: Vec<RunId>,
        limit: usize,
    ) -> std::io::Result<Vec<ApprovalHistoryEntry>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.approvals_for_runs(&run_ids, limit))
            .await
            .map_err(std::io::Error::other)?
    }

    /// Approval request + decision history for the given runs, newest update
    /// first, bounded to `limit` rows. `run_ids` is capped defensively; the
    /// caller (product history endpoint) already bounds the runs it asks for.
    pub fn approvals_for_runs(
        &self,
        run_ids: &[RunId],
        limit: usize,
    ) -> std::io::Result<Vec<ApprovalHistoryEntry>> {
        const MAX_RUN_IDS: usize = 256;
        if run_ids.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        if run_ids.len() > MAX_RUN_IDS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("approvals_for_runs accepts at most {MAX_RUN_IDS} run ids"),
            ));
        }
        let conn = self.connect()?;
        let placeholders = std::iter::repeat_n("?", run_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            r#"
            SELECT call_id, job_id, run_id, name, args_json, reason, status,
                   decided_via, created_at, updated_at, feedback
            FROM pending_approvals
            WHERE run_id IN ({placeholders})
            ORDER BY updated_at DESC, call_id DESC
            LIMIT ?
            "#
        );
        let mut statement = conn.prepare(&sql).map_err(io_other)?;
        let mut parameters: Vec<rusqlite::types::Value> = run_ids
            .iter()
            .map(|run_id| run_id.to_string().into())
            .collect();
        parameters.push((limit as i64).into());
        let rows = statement
            .query_map(rusqlite::params_from_iter(parameters), |row| {
                Ok(ApprovalHistoryEntry {
                    call_id: row.get(0)?,
                    job_id: row.get(1)?,
                    run_id: row.get(2)?,
                    tool: row.get(3)?,
                    args_json: row.get(4)?,
                    reason: row.get(5)?,
                    status: row.get(6)?,
                    decided_via: row.get(7)?,
                    feedback: row.get(10)?,
                    requested_at: row.get(8)?,
                    updated_at: row.get(9)?,
                })
            })
            .map_err(io_other)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row.map_err(io_other)?);
        }
        Ok(entries)
    }

    pub async fn tool_outcome_records_for_runs_async(
        &self,
        run_ids: Vec<RunId>,
        limit: usize,
    ) -> std::io::Result<Vec<EventIndexRecord>> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.tool_outcome_records_for_runs(&run_ids, limit))
            .await
            .map_err(std::io::Error::other)?
    }

    /// Terminal tool events (`tool_call_completed` / `tool_call_failed`) for
    /// the given runs, in sequence order and bounded. The authorization
    /// history endpoint correlates these with approval rows by `call_id`
    /// without scanning each run's whole event log.
    pub fn tool_outcome_records_for_runs(
        &self,
        run_ids: &[RunId],
        limit: usize,
    ) -> std::io::Result<Vec<EventIndexRecord>> {
        const MAX_RUN_IDS: usize = 256;
        if run_ids.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        if run_ids.len() > MAX_RUN_IDS {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("tool_outcome_records_for_runs accepts at most {MAX_RUN_IDS} run ids"),
            ));
        }
        let conn = self.connect()?;
        let placeholders = std::iter::repeat_n("?", run_ids.len())
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            r#"
            SELECT run_id, seq, event_name, event_json
            FROM events
            WHERE run_id IN ({placeholders})
                AND event_name IN ('tool_call_completed', 'tool_call_failed', 'tool_call_skipped')
            ORDER BY run_id ASC, seq ASC
            LIMIT ?
            "#
        );
        let mut statement = conn.prepare(&sql).map_err(io_other)?;
        let mut parameters: Vec<rusqlite::types::Value> = run_ids
            .iter()
            .map(|run_id| run_id.to_string().into())
            .collect();
        parameters.push((limit as i64).into());
        let rows = statement
            .query_map(rusqlite::params_from_iter(parameters), |row| {
                Ok(EventIndexRecord {
                    run_id: run_id_from_row(row, 0)?,
                    seq: nonnegative_u64_from_row(row, 1)?,
                    event_name: row.get(2)?,
                    event_json: row.get(3)?,
                })
            })
            .map_err(io_other)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(io_other)?);
        }
        Ok(records)
    }

    pub async fn mark_pending_input_status_async(
        &self,
        input_id: CallId,
        status: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.mark_pending_input_status(input_id, &status))
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn mark_pending_input_status(&self, input_id: CallId, status: &str) -> std::io::Result<()> {
        self.mark_pending_status("pending_inputs", "input_id", input_id, status)
    }

    pub fn pending_approval_status(&self, call_id: CallId) -> std::io::Result<Option<String>> {
        self.pending_status("pending_approvals", "call_id", call_id)
    }

    pub fn pending_input_status(&self, input_id: CallId) -> std::io::Result<Option<String>> {
        self.pending_status("pending_inputs", "input_id", input_id)
    }

    pub async fn cleanup_expired_async(&self) -> std::io::Result<CleanupResult> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || index.cleanup_expired())
            .await
            .map_err(std::io::Error::other)?
    }

    pub fn cleanup_expired(&self) -> std::io::Result<CleanupResult> {
        let mut conn = self.connect()?;
        let now = Utc::now().with_timezone(&FixedOffset::east_opt(0).expect("zero offset"));
        let expired_jobs = {
            let tx = conn.transaction().map_err(io_other)?;
            let records = select_expired_jobs(&tx, now)?;
            delete_expired_jobs(&tx, &records)?;
            tx.commit().map_err(io_other)?;
            records
        };

        for record in &expired_jobs {
            if let Some(run_dir) = record.run_dir.as_ref() {
                remove_run_dir_if_safe(&self.state_dir, run_dir)?;
            }
        }

        Ok(CleanupResult {
            job_count: expired_jobs.len(),
            run_count: expired_jobs
                .iter()
                .filter(|record| record.run_id.is_some())
                .count(),
            task_state_count: expired_jobs
                .iter()
                .filter(|record| record.run_id.is_some())
                .count(),
        })
    }

    pub fn mark_running_jobs_interrupted(&self) -> std::io::Result<usize> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        let jobs = conn
            .execute(
                r#"
                UPDATE jobs
                SET status = 'interrupted', updated_at = ?1
                WHERE status IN ('init', 'running')
                "#,
                params![now],
            )
            .map_err(io_other)?;
        conn.execute(
            r#"
            UPDATE runs
            SET status = 'interrupted', completed_at = ?1, updated_at = ?1
            WHERE status IN ('init', 'running')
            "#,
            params![now],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            UPDATE pending_approvals
            SET status = 'interrupted', updated_at = ?1
            WHERE status = 'pending'
                AND job_id IN (SELECT job_id FROM jobs WHERE status = 'interrupted')
            "#,
            params![now],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            UPDATE pending_inputs
            SET status = 'interrupted', updated_at = ?1
            WHERE status = 'pending'
                AND job_id IN (SELECT job_id FROM jobs WHERE status = 'interrupted')
            "#,
            params![now],
        )
        .map_err(io_other)?;
        Ok(jobs)
    }

    /// Every run the index currently knows.
    ///
    /// Startup backfill compares this against the run
    /// directories on disk so it only repairs what is actually missing. Reading
    /// identifiers alone keeps the comparison cheap regardless of how much
    /// history each run holds.
    pub fn indexed_run_ids(&self) -> std::io::Result<std::collections::HashSet<RunId>> {
        let conn = self.connect()?;
        let mut statement = conn.prepare("SELECT run_id FROM runs").map_err(io_other)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(io_other)?;
        let mut ids = std::collections::HashSet::new();
        for row in rows {
            let raw = row.map_err(io_other)?;
            match raw.parse::<RunId>() {
                Ok(run_id) => {
                    ids.insert(run_id);
                }
                // A row the index cannot parse is treated as absent: backfill
                // will re-derive it from disk rather than silently skip it.
                Err(_) => tracing::warn!(
                    run_id = %raw,
                    "Skipping unparsable run identifier while listing indexed runs"
                ),
            }
        }
        Ok(ids)
    }

    pub fn run_record(&self, run_id: RunId) -> std::io::Result<Option<RunIndexRecord>> {
        let conn = self.connect()?;
        conn.query_row(
            r#"
            SELECT run_id, session_id, job_id, status, run_dir, trace_path, task_state_path,
                   report_path, last_event_seq
            FROM runs
            WHERE run_id = ?1
            "#,
            params![run_id.to_string()],
            run_record_from_row,
        )
        .optional()
        .map_err(io_other)
    }

    /// Successor claims in one session whose reserved run is absent from the
    /// index, oldest claim first and bounded by `limit`.
    ///
    /// This is the local message store's counterpart to ProductStore's
    /// `recover_stale_turn_claims`: the claim is durable before the run it
    /// reserves exists, so a surface that owns both facts can tell an
    /// interrupted start (no `runs` row) from a started one and must not replay
    /// the latter. The read is one transaction, so a concurrent
    /// [`StateIndex::record_run_started`] either lands before it — the claim is
    /// not reported — or after it; a surface that then starts the same reserved
    /// run identifier upserts that row instead of creating a second run.
    pub fn stranded_successor_claims(
        &self,
        session_id: SessionId,
        limit: usize,
    ) -> std::io::Result<Vec<StrandedSuccessorClaim>> {
        let limit = limit.clamp(1, MAX_STRANDED_SUCCESSOR_CLAIMS) as i64;
        let mut connection = self.connect()?;
        let transaction = connection.transaction().map_err(io_other)?;
        let claims = {
            let mut statement = transaction
                .prepare(
                    r#"
                    SELECT message_id, content, sequence, target_run_id
                    FROM conversation_messages
                    WHERE session_id = ?1
                      AND status = 'claimed_successor'
                      AND (
                            target_run_id IS NULL
                            OR NOT EXISTS (
                                SELECT 1
                                FROM runs
                                WHERE runs.run_id = conversation_messages.target_run_id
                            )
                          )
                    ORDER BY sequence ASC
                    LIMIT ?2
                    "#,
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map(params![session_id.to_string(), limit], |row| {
                    let target_run_id: Option<String> = row.get(3)?;
                    Ok(StrandedSuccessorClaim {
                        message_id: row.get(0)?,
                        content: row.get(1)?,
                        sequence: row.get(2)?,
                        target_run_id: target_run_id
                            .map(|value| parse_run_id_at(3, value))
                            .transpose()?,
                    })
                })
                .map_err(io_other)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(io_other)?
        };
        transaction.commit().map_err(io_other)?;
        Ok(claims)
    }

    pub fn report_record(&self, run_id: RunId) -> std::io::Result<Option<ReportIndexRecord>> {
        let conn = self.connect()?;
        conn.query_row(
            r#"
            SELECT run_id, path, status, termination_reason
            FROM reports
            WHERE run_id = ?1
            "#,
            params![run_id.to_string()],
            report_record_from_row,
        )
        .optional()
        .map_err(io_other)
    }

    pub fn event_records(&self, run_id: RunId) -> std::io::Result<Vec<EventIndexRecord>> {
        let conn = self.connect()?;
        let mut stmt = conn
            .prepare(
                r#"
                SELECT run_id, seq, event_name, event_json
                FROM events
                WHERE run_id = ?1
                ORDER BY seq ASC
                "#,
            )
            .map_err(io_other)?;
        let rows = stmt
            .query_map(params![run_id.to_string()], event_record_from_row)
            .map_err(io_other)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(row.map_err(io_other)?);
        }
        Ok(records)
    }

    pub fn run_event_snapshot(
        &self,
        run_id: RunId,
        after_seq: u64,
        limit: usize,
    ) -> std::io::Result<Option<RunEventSnapshot>> {
        let mut conn = self.connect()?;
        let transaction = conn.transaction().map_err(io_other)?;
        let run = transaction
            .query_row(
                r#"
                SELECT run_id, session_id, job_id, status, run_dir, trace_path,
                       task_state_path, report_path, last_event_seq
                FROM runs
                WHERE run_id = ?1
                "#,
                params![run_id.to_string()],
                run_record_from_row,
            )
            .optional()
            .map_err(io_other)?;
        let Some(run) = run else {
            transaction.commit().map_err(io_other)?;
            return Ok(None);
        };

        let indexed_high_water_sql: Option<i64> = transaction
            .query_row(
                "SELECT MAX(seq) FROM events WHERE run_id = ?1",
                params![run_id.to_string()],
                |row| row.get(0),
            )
            .map_err(io_other)?;
        let indexed_high_water = indexed_high_water_sql
            .map(|value| {
                u64::try_from(value).map_err(|_| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "event sequence high-water mark is negative",
                    )
                })
            })
            .transpose()?
            .unwrap_or_default();
        let high_water_seq = run.last_event_seq.max(indexed_high_water);
        let bounded_limit = limit.clamp(1, MAX_SNAPSHOT_EVENTS);
        let query_limit = i64::try_from(bounded_limit + 1)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let after_seq_sql = i64::try_from(after_seq)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let high_water_sql = i64::try_from(high_water_seq)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        let metadata = {
            let mut statement = transaction
                .prepare(
                    r#"
                    SELECT run_id, seq, typeof(event_name), typeof(event_json),
                           length(CAST(event_json AS BLOB))
                    FROM events
                    WHERE run_id = ?1 AND seq > ?2 AND seq <= ?3
                    ORDER BY seq ASC
                    LIMIT ?4
                    "#,
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map(
                    params![
                        run_id.to_string(),
                        after_seq_sql,
                        high_water_sql,
                        query_limit
                    ],
                    event_snapshot_metadata_from_row,
                )
                .map_err(io_other)?;
            let mut metadata = Vec::new();
            for row in rows {
                metadata.push(row.map_err(io_other)?);
            }
            metadata
        };
        if metadata.iter().any(|record| {
            record.run_id != run_id
                || record.event_name_storage_class != "text"
                || record.event_json_storage_class != "text"
        }) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "event snapshot contains an invalid identity or column storage class",
            ));
        }

        let prefix_len = bounded_snapshot_prefix_len(&metadata, bounded_limit);
        let has_more = metadata.len() > prefix_len;
        let records = if prefix_len == 0 {
            Vec::new()
        } else {
            let payload_limit = i64::try_from(prefix_len)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
            let mut statement = transaction
                .prepare(
                    r#"
                    SELECT run_id, seq, event_name, event_json
                    FROM events
                    WHERE run_id = ?1 AND seq > ?2 AND seq <= ?3
                    ORDER BY seq ASC
                    LIMIT ?4
                    "#,
                )
                .map_err(io_other)?;
            let rows = statement
                .query_map(
                    params![
                        run_id.to_string(),
                        after_seq_sql,
                        high_water_sql,
                        payload_limit
                    ],
                    event_record_from_row,
                )
                .map_err(io_other)?;
            let mut records = Vec::with_capacity(prefix_len);
            for row in rows {
                records.push(row.map_err(io_other)?);
            }
            records
        };
        if records.len() != prefix_len
            || records.iter().zip(metadata.iter()).any(|(record, size)| {
                record.run_id != size.run_id
                    || record.seq != size.seq
                    || record.event_json.len() != size.event_json_bytes
            })
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "event snapshot payload changed during its read transaction",
            ));
        }
        transaction.commit().map_err(io_other)?;

        Ok(Some(RunEventSnapshot {
            run,
            high_water_seq,
            events: records,
            has_more,
        }))
    }

    pub fn last_event_seq(&self, run_id: RunId) -> std::io::Result<u64> {
        let conn = self.connect()?;
        let seq: Option<i64> = conn
            .query_row(
                "SELECT last_event_seq FROM runs WHERE run_id = ?1",
                params![run_id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(io_other)?;
        Ok(seq.unwrap_or_default().max(0) as u64)
    }

    pub fn append_event(
        &self,
        run_id: RunId,
        seq: u64,
        event: &StreamEvent,
        event_json: &str,
    ) -> std::io::Result<()> {
        let mut conn = self.connect()?;
        let transaction = conn.transaction().map_err(io_other)?;
        let now = now_rfc3339();
        transaction
            .execute(
                r#"
            INSERT OR IGNORE INTO events(run_id, seq, event_name, event_json, created_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            "#,
                params![
                    run_id.to_string(),
                    seq as i64,
                    event.event_name(),
                    event_json,
                    now,
                ],
            )
            .map_err(io_other)?;
        transaction
            .execute(
                "UPDATE runs SET last_event_seq = MAX(last_event_seq, ?2), updated_at = ?3 WHERE run_id = ?1",
                params![run_id.to_string(), seq as i64, now],
            )
            .map_err(io_other)?;
        transaction.commit().map_err(io_other)?;
        Ok(())
    }

    /// Advance the durable sequence high-water mark without inserting an
    /// event row. Trace history lines (Phase 2) consume the run's monotonic
    /// sequence space but never project into SSE/transcript replays, so only
    /// `runs.last_event_seq` must move forward to keep a restarted writer from
    /// reusing a written sequence number.
    pub fn advance_event_seq(&self, run_id: RunId, seq: u64) -> std::io::Result<()> {
        let conn = self.connect()?;
        conn.execute(
            "UPDATE runs SET last_event_seq = MAX(last_event_seq, ?2), updated_at = ?3 WHERE run_id = ?1",
            params![run_id.to_string(), seq as i64, now_rfc3339()],
        )
        .map_err(io_other)?;
        Ok(())
    }

    /// Close a run whose canonical artifacts could not be finalized. This
    /// updates the lookup status without manufacturing a report or event.
    pub async fn record_run_artifact_failure(&self, run_id: RunId) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut connection = index.connect()?;
            let transaction = connection.transaction().map_err(io_other)?;
            let now = now_rfc3339();
            transaction.execute(
                "UPDATE runs SET status = 'error', completed_at = ?2, updated_at = ?2 WHERE run_id = ?1",
                params![run_id.to_string(), now],
            ).map_err(io_other)?;
            transaction.execute(
                "UPDATE jobs SET status = 'error', updated_at = ?2 WHERE run_id = ?1",
                params![run_id.to_string(), now],
            ).map_err(io_other)?;
            transaction.commit().map_err(io_other)
        }).await.map_err(std::io::Error::other)?
    }

    pub async fn record_report_async(
        &self,
        run_id: RunId,
        path: PathBuf,
        status: String,
        termination_reason: String,
    ) -> std::io::Result<()> {
        let index = self.clone();
        tokio::task::spawn_blocking(move || {
            index.record_report(run_id, &path, &status, &termination_reason)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    pub fn record_report(
        &self,
        run_id: RunId,
        path: &Path,
        status: &str,
        termination_reason: &str,
    ) -> std::io::Result<()> {
        let mut connection = self.connect()?;
        let conn = connection.transaction().map_err(io_other)?;
        let now = now_rfc3339();
        let run_status = match status {
            "success" => "done",
            "incomplete" => "done",
            "cancelled" => "cancelled",
            "error" => "error",
            _ => "interrupted",
        };
        conn.execute(
            r#"
            INSERT INTO reports(run_id, path, status, termination_reason, updated_at)
            VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(run_id) DO UPDATE SET
                path = excluded.path,
                status = excluded.status,
                termination_reason = excluded.termination_reason,
                updated_at = excluded.updated_at
            "#,
            params![
                run_id.to_string(),
                path.to_string_lossy().as_ref(),
                status,
                termination_reason,
                now,
            ],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            UPDATE runs
            SET report_path = ?2, status = ?3, completed_at = ?4, updated_at = ?4
            WHERE run_id = ?1
            "#,
            params![
                run_id.to_string(),
                path.to_string_lossy().as_ref(),
                run_status,
                now
            ],
        )
        .map_err(io_other)?;
        conn.execute(
            r#"
            UPDATE jobs
            SET status = ?2, updated_at = ?3
            WHERE run_id = ?1
            "#,
            params![run_id.to_string(), run_status, now],
        )
        .map_err(io_other)?;
        conn.commit().map_err(io_other)
    }

    fn connect(&self) -> std::io::Result<Connection> {
        if let Some(parent) = self.db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(self.db_path.as_ref()).map_err(io_other)?;
        conn.busy_timeout(Duration::from_millis(self.busy_timeout_ms))
            .map_err(io_other)?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(io_other)?;
        enable_wal(&conn, Duration::from_millis(self.busy_timeout_ms))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(io_other)?;
        apply_migrations(&mut conn, self.db_path.as_ref())?;
        Ok(conn)
    }

    fn connect_read_only(&self) -> std::io::Result<Connection> {
        let metadata = match std::fs::metadata(self.db_path.as_ref()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("state index not found at {}", self.db_path.display()),
                ));
            }
            Err(error) => return Err(error),
        };
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "state index is not a regular file at {}",
                    self.db_path.display()
                ),
            ));
        }
        let connection = Connection::open_with_flags(
            self.db_path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(io_other)?;
        connection
            .busy_timeout(Duration::from_millis(self.busy_timeout_ms))
            .map_err(io_other)?;
        connection
            .pragma_update(None, "query_only", "ON")
            .map_err(io_other)?;
        Ok(connection)
    }

    fn connect_existing_write_guard(&self) -> std::io::Result<Connection> {
        let metadata = match std::fs::symlink_metadata(self.db_path.as_ref()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("state index not found at {}", self.db_path.display()),
                ));
            }
            Err(error) => return Err(error),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "state index is not a regular file at {}",
                    self.db_path.display()
                ),
            ));
        }
        let connection = Connection::open_with_flags(
            self.db_path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(io_other)?;
        connection
            .busy_timeout(Duration::from_millis(self.busy_timeout_ms))
            .map_err(io_other)?;
        Ok(connection)
    }

    fn mark_pending_status(
        &self,
        table: &str,
        id_column: &str,
        id: CallId,
        status: &str,
    ) -> std::io::Result<()> {
        let conn = self.connect()?;
        let now = now_rfc3339();
        let sql = format!("UPDATE {table} SET status = ?2, updated_at = ?3 WHERE {id_column} = ?1");
        let updated = conn
            .execute(&sql, params![id.to_string(), status, now])
            .map_err(io_other)?;
        if updated == 1 {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("pending interaction {id} was not found in {table}"),
            ))
        }
    }

    fn pending_status(
        &self,
        table: &str,
        id_column: &str,
        id: CallId,
    ) -> std::io::Result<Option<String>> {
        let conn = self.connect()?;
        let sql = format!("SELECT status FROM {table} WHERE {id_column} = ?1");
        conn.query_row(&sql, params![id.to_string()], |row| row.get(0))
            .optional()
            .map_err(io_other)
    }
}

/// Bring the state index up to [`CURRENT_SCHEMA_VERSION`].
///
/// rove's two entry points (resident desktop API, transient CLI/TUI) can reach
/// this at the same instant, so the sequence is guarded on two levels:
///
/// - a cross-process file barrier around the whole sequence, because a
///   migration is several statements and "is it applied?" is a read followed by
///   a write — SQLite's own locking cannot make that atomic;
/// - an `IMMEDIATE` transaction per migration, so a process killed mid-migration
///   leaves either nothing or the migration *and* its bookkeeping row, never DDL
///   without the row that records it.
///
/// The already-current case is checked before the barrier is taken, so the
/// common path (this runs on every connection) stays lock-free.
fn apply_migrations(conn: &mut Connection, db_path: &Path) -> std::io::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            applied_at TEXT NOT NULL
        );
        "#,
    )
    .map_err(io_other)?;
    if schema_is_current(conn)? {
        return Ok(());
    }

    let _barrier = crate::state::migration_lock::acquire_migration_lock(db_path)?;
    // Double-checked locking: a peer may have completed the whole sequence
    // while this process waited on the barrier.
    if schema_is_current(conn)? {
        return Ok(());
    }

    for (version, name, sql) in MIGRATIONS {
        apply_one_migration(conn, *version, name, sql)?;
    }
    Ok(())
}

/// Put the database into WAL mode, tolerating a peer doing the same thing.
///
/// Switching the journal mode needs an exclusive lock, and SQLite reports that
/// conflict as a bare `SQLITE_BUSY` *without* consulting the busy handler — so
/// the connection's `busy_timeout` does not cover this one statement. Several
/// processes reaching a fresh state index at the same moment would therefore
/// have one of them fail to open at all. The switch is a one-time, idempotent
/// property of the file, so retrying within the same budget the rest of the
/// connection uses is enough: whoever wins, everyone ends up in WAL.
fn enable_wal(conn: &Connection, budget: Duration) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + budget;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Ok(()) => return Ok(()),
            Err(error) if is_busy(&error) => {
                // A peer may have already completed the switch we were denied.
                if journal_mode_is_wal(conn)? {
                    return Ok(());
                }
                if std::time::Instant::now() >= deadline {
                    return Err(io_other(error));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(io_other(error)),
        }
    }
}

fn is_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn journal_mode_is_wal(conn: &Connection) -> std::io::Result<bool> {
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(io_other)?;
    Ok(mode.eq_ignore_ascii_case("wal"))
}

/// Wait on the migration barrier without applying anything.
///
/// A derived-index backfill must not read a half-migrated schema, so it takes
/// the same barrier a migrator would and releases it before doing its own work.
/// Phase 5's startup backfill is the intended caller.
pub fn wait_for_migrations(db_path: &Path) -> std::io::Result<()> {
    let _barrier = crate::state::migration_lock::acquire_migration_lock(db_path)?;
    Ok(())
}

/// True when the recorded version is already current. A version *newer* than
/// this build is an error rather than a no-op: running old code against a new
/// schema would silently misread it.
fn schema_is_current(conn: &Connection) -> std::io::Result<bool> {
    let newest: Option<i64> = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .map_err(io_other)?;
    if newest.is_some_and(|version| version > CURRENT_SCHEMA_VERSION) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state index schema is newer than this runtime",
        ));
    }
    Ok(newest == Some(CURRENT_SCHEMA_VERSION))
}

/// Apply one migration and record it in the same transaction, so DDL and its
/// bookkeeping row commit together or not at all.
fn apply_one_migration(
    conn: &mut Connection,
    version: i64,
    name: &str,
    sql: &str,
) -> std::io::Result<()> {
    let transaction = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io_other)?;
    let applied: Option<i64> = transaction
        .query_row(
            "SELECT version FROM schema_migrations WHERE version = ?1",
            params![version],
            |row| row.get(0),
        )
        .optional()
        .map_err(io_other)?;
    if applied.is_some() {
        transaction.commit().map_err(io_other)?;
        return Ok(());
    }
    let existing_feedback = version == 10 && transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_approvals') WHERE name='feedback')", [], |row| row.get::<_,bool>(0),
    ).map_err(io_other)?;
    if !existing_feedback {
        transaction.execute_batch(sql).map_err(io_other)?;
    }
    transaction
        .execute(
            "INSERT INTO schema_migrations(version, name, applied_at) VALUES (?1, ?2, ?3)",
            params![version, name, now_rfc3339()],
        )
        .map_err(io_other)?;
    transaction.commit().map_err(io_other)?;
    Ok(())
}

fn ensure_runs_by_job_index(connection: &Connection) -> std::io::Result<()> {
    let mut index_list = connection
        .prepare("PRAGMA index_list('runs')")
        .map_err(io_other)?;
    let rows = index_list
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .map_err(io_other)?;
    let index_shape = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_other)?
        .into_iter()
        .find(|(name, _, _, _)| name == RUNS_BY_JOB_INDEX);
    if index_shape
        .as_ref()
        .map(|(_, unique, origin, partial)| (*unique, origin.as_str(), *partial))
        != Some((0, "c", 0))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state index has an unsafe bounded runs-by-job lookup index",
        ));
    }

    let pragma = format!("PRAGMA index_xinfo('{RUNS_BY_JOB_INDEX}')");
    let mut statement = connection.prepare(&pragma).map_err(io_other)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(io_other)?;
    let columns = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_other)?
        .into_iter()
        .filter_map(|(name, descending, collation, key)| {
            (key == 1).then_some((name, descending, collation))
        })
        .collect::<Vec<_>>();
    if columns
        != [
            (Some("job_id".to_string()), 0, "BINARY".to_string()),
            (Some("started_at".to_string()), 0, "BINARY".to_string()),
            (Some("run_id".to_string()), 0, "BINARY".to_string()),
        ]
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state index has an invalid bounded runs-by-job lookup index shape",
        ));
    }
    Ok(())
}

fn ensure_current_schema_for_read_only_inspection(connection: &Connection) -> std::io::Result<()> {
    let mut statement = connection
        .prepare("SELECT version, name FROM schema_migrations ORDER BY version ASC")
        .map_err(io_other)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(io_other)?;
    let applied = rows.collect::<Result<Vec<_>, _>>().map_err(io_other)?;
    let is_current = applied.len() == MIGRATIONS.len()
        && applied.iter().zip(MIGRATIONS.iter()).all(
            |((actual_version, actual_name), (version, name, _))| {
                *actual_version == *version && actual_name.as_str() == *name
            },
        );
    if !is_current {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state index schema is not the exact version required for read-only inspection",
        ));
    }
    Ok(())
}

fn select_expired_jobs(
    conn: &Connection,
    now: DateTime<FixedOffset>,
) -> std::io::Result<Vec<ExpiredJobRecord>> {
    let mut stmt = conn
        .prepare(
            r#"
            SELECT jobs.job_id, jobs.run_id, runs.run_dir, jobs.ttl_expires_at
            FROM jobs
            LEFT JOIN runs ON jobs.run_id = runs.run_id
            WHERE jobs.ttl_expires_at IS NOT NULL
            ORDER BY jobs.updated_at ASC, jobs.job_id ASC
            "#,
        )
        .map_err(io_other)?;
    let rows = stmt
        .query_map([], |row| {
            let ttl_expires_at: String = row.get(3)?;
            Ok((
                job_id_from_row(row, 0)?,
                row.get::<_, Option<String>>(1)?
                    .map(|value| parse_run_id_at(1, value))
                    .transpose()?,
                row.get::<_, Option<String>>(2)?.map(PathBuf::from),
                ttl_expires_at,
            ))
        })
        .map_err(io_other)?;

    let mut expired = Vec::new();
    for row in rows {
        let (job_id, run_id, run_dir, ttl_expires_at) = row.map_err(io_other)?;
        let ttl = DateTime::parse_from_rfc3339(&ttl_expires_at)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        if ttl <= now {
            expired.push(ExpiredJobRecord {
                job_id,
                run_id,
                run_dir,
            });
        }
    }
    Ok(expired)
}

fn delete_expired_jobs(conn: &Connection, records: &[ExpiredJobRecord]) -> std::io::Result<()> {
    for record in records {
        if let Some(run_id) = record.run_id {
            conn.execute(
                "DELETE FROM pending_approvals WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
            conn.execute(
                "DELETE FROM pending_inputs WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
            conn.execute(
                "DELETE FROM events WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
            conn.execute(
                "DELETE FROM reports WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
            conn.execute(
                "DELETE FROM task_states WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
            conn.execute(
                "DELETE FROM runs WHERE run_id = ?1",
                params![run_id.to_string()],
            )
            .map_err(io_other)?;
        }
        conn.execute(
            "DELETE FROM jobs WHERE job_id = ?1",
            params![record.job_id.to_string()],
        )
        .map_err(io_other)?;
    }
    Ok(())
}

fn remove_run_dir_if_safe(state_dir: &Path, run_dir: &Path) -> std::io::Result<()> {
    let runs_root = state_dir.join("runs");
    if !run_dir.starts_with(&runs_root) {
        return Ok(());
    }
    if run_dir.exists() {
        std::fs::remove_dir_all(run_dir)?;
    }
    Ok(())
}

fn upsert_session(conn: &Connection, session_id: SessionId, now: &str) -> std::io::Result<()> {
    conn.execute(
        r#"
        INSERT INTO sessions(session_id, created_at, updated_at)
        VALUES (?1, ?2, ?2)
        ON CONFLICT(session_id) DO UPDATE SET updated_at = excluded.updated_at
        "#,
        params![session_id.to_string(), now],
    )
    .map_err(io_other)?;
    Ok(())
}

fn task_state_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskStateIndexRecord> {
    Ok(TaskStateIndexRecord {
        run_id: run_id_from_row(row, 0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
    })
}

#[derive(Debug)]
struct InspectionValueMetadata {
    storage_class: String,
    byte_len: Option<i64>,
}

fn inspection_metadata_from_row(
    row: &rusqlite::Row<'_>,
    value_count: usize,
) -> rusqlite::Result<Vec<InspectionValueMetadata>> {
    (0..value_count)
        .map(|index| {
            Ok(InspectionValueMetadata {
                storage_class: row.get(index * 2)?,
                byte_len: row.get(index * 2 + 1)?,
            })
        })
        .collect()
}

fn validate_inspection_metadata(
    metadata: &[InspectionValueMetadata],
    fields: &[(&'static str, i64, bool)],
) -> std::io::Result<()> {
    if metadata.len() != fields.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "state index inspection metadata shape is invalid",
        ));
    }
    for (value, (field, maximum, nullable)) in metadata.iter().zip(fields) {
        let valid = match (value.storage_class.as_str(), value.byte_len) {
            ("null", None) => *nullable,
            ("text", Some(length)) => length > 0 && length <= *maximum,
            _ => false,
        };
        if !valid {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("state index field {field} has an invalid type or length"),
            ));
        }
    }
    Ok(())
}

fn inspection_job_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRunInspectionJob> {
    let run_id = row
        .get::<_, Option<String>>(3)?
        .map(|value| parse_run_id_at(3, value))
        .transpose()?;
    Ok(JobRunInspectionJob {
        job_id: job_id_from_row(row, 0)?,
        session_id: session_id_from_row(row, 1)?,
        status: row.get(2)?,
        run_id,
    })
}

fn inspection_run_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRunInspectionRun> {
    Ok(JobRunInspectionRun {
        run_id: run_id_from_row(row, 0)?,
        session_id: session_id_from_row(row, 1)?,
        job_id: job_id_from_row(row, 2)?,
        status: row.get(3)?,
        run_dir: PathBuf::from(row.get::<_, String>(4)?),
        task_state_path: row.get::<_, Option<String>>(5)?.map(PathBuf::from),
    })
}

fn job_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobIndexRecord> {
    let run_id = row
        .get::<_, Option<String>>(3)?
        .map(|value| parse_run_id_at(3, value))
        .transpose()?;
    Ok(JobIndexRecord {
        job_id: job_id_from_row(row, 0)?,
        session_id: session_id_from_row(row, 1)?,
        status: row.get(2)?,
        run_id,
        message: row.get(4)?,
    })
}

fn run_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunIndexRecord> {
    Ok(RunIndexRecord {
        run_id: run_id_from_row(row, 0)?,
        session_id: session_id_from_row(row, 1)?,
        job_id: job_id_from_row(row, 2)?,
        status: row.get(3)?,
        run_dir: PathBuf::from(row.get::<_, String>(4)?),
        trace_path: PathBuf::from(row.get::<_, String>(5)?),
        task_state_path: row.get::<_, Option<String>>(6)?.map(PathBuf::from),
        report_path: row.get::<_, Option<String>>(7)?.map(PathBuf::from),
        last_event_seq: nonnegative_u64_from_row(row, 8)?,
    })
}

fn report_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ReportIndexRecord> {
    Ok(ReportIndexRecord {
        run_id: run_id_from_row(row, 0)?,
        path: PathBuf::from(row.get::<_, String>(1)?),
        status: row.get(2)?,
        termination_reason: row.get(3)?,
    })
}

fn event_record_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventIndexRecord> {
    Ok(EventIndexRecord {
        run_id: run_id_from_row(row, 0)?,
        seq: nonnegative_u64_from_row(row, 1)?,
        event_name: row.get(2)?,
        event_json: row.get(3)?,
    })
}

fn event_snapshot_metadata_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<EventSnapshotMetadata> {
    let event_json_bytes = row.get::<_, i64>(4)?;
    Ok(EventSnapshotMetadata {
        run_id: run_id_from_row(row, 0)?,
        seq: nonnegative_u64_from_row(row, 1)?,
        event_name_storage_class: row.get(2)?,
        event_json_storage_class: row.get(3)?,
        event_json_bytes: usize::try_from(event_json_bytes)
            .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(4, event_json_bytes))?,
    })
}

fn bounded_snapshot_prefix_len(metadata: &[EventSnapshotMetadata], event_limit: usize) -> usize {
    let candidate_count = metadata.len().min(event_limit);
    let mut total_bytes = 0_usize;
    metadata[..candidate_count]
        .iter()
        .position(|record| {
            if record.event_json_bytes > MAX_SNAPSHOT_EVENT_JSON_BYTES {
                return true;
            }
            match total_bytes.checked_add(record.event_json_bytes) {
                Some(next_total) if next_total <= MAX_SNAPSHOT_EVENT_JSON_TOTAL_BYTES => {
                    total_bytes = next_total;
                    false
                }
                _ => true,
            }
        })
        .unwrap_or(candidate_count)
}

fn nonnegative_u64_from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<u64> {
    let value = row.get::<_, i64>(index)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn session_id_from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<SessionId> {
    let value = row.get::<_, String>(index)?;
    ulid::Ulid::from_string(&value)
        .map(SessionId)
        .map_err(|err| from_sql_ulid_error(index, err))
}

fn job_id_from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<JobId> {
    let value = row.get::<_, String>(index)?;
    ulid::Ulid::from_string(&value)
        .map(JobId)
        .map_err(|err| from_sql_ulid_error(index, err))
}

fn run_id_from_row(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<RunId> {
    parse_run_id_at(index, row.get::<_, String>(index)?)
}

fn parse_run_id_at(index: usize, value: String) -> rusqlite::Result<RunId> {
    ulid::Ulid::from_string(&value)
        .map(RunId)
        .map_err(|err| from_sql_ulid_error(index, err))
}

fn from_sql_ulid_error(index: usize, err: ulid::DecodeError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(index, rusqlite::types::Type::Text, Box::new(err))
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn system_time_millis(value: SystemTime) -> i64 {
    value
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

fn rebase_index_path(raw: &str, from_state_dir: &Path, to_state_dir: &Path) -> Option<String> {
    if raw.is_empty() || !Path::new(raw).is_absolute() {
        return None;
    }

    let path_text = normalized_index_path_text(&normalize_unresolved_index_path(Path::new(raw)));
    let from_text = normalized_index_path_text(&normalize_unresolved_index_path(from_state_dir));
    #[cfg(windows)]
    let (path_cmp, from_cmp) = (
        path_text.to_ascii_lowercase(),
        from_text.to_ascii_lowercase(),
    );
    #[cfg(not(windows))]
    let (path_cmp, from_cmp) = (path_text.clone(), from_text.clone());

    let relative = if path_cmp == from_cmp {
        String::new()
    } else {
        let prefix = format!("{}/", from_cmp);
        let suffix = path_cmp.strip_prefix(&prefix)?;
        // ASCII case folding preserves byte offsets. Use the original text
        // for the returned suffix so non-ASCII path spelling is retained.
        path_text
            .get(from_text.len() + 1..)?
            .get(..suffix.len())?
            .to_string()
    };
    let rebased = if relative.is_empty() {
        to_state_dir.to_path_buf()
    } else {
        to_state_dir.join(relative)
    };
    Some(rebased.to_string_lossy().into_owned())
}

fn normalize_unresolved_index_path(path: &Path) -> PathBuf {
    if path.exists() {
        return path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    }
    let mut ancestor = path.to_path_buf();
    let mut missing = Vec::new();
    while !ancestor.exists() {
        if let Some(name) = ancestor.file_name() {
            missing.push(name.to_os_string());
        }
        let Some(parent) = ancestor.parent() else {
            return path.to_path_buf();
        };
        ancestor = parent.to_path_buf();
    }
    let mut normalized = ancestor.canonicalize().unwrap_or(ancestor);
    for name in missing.iter().rev() {
        normalized.push(name);
    }
    normalized
}

fn normalized_index_path_text(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        let mut text = text;
        if text
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("//?/UNC/"))
        {
            text = format!("//{}", &text[8..]);
        } else if let Some(stripped) = text.strip_prefix("//?/") {
            // Keep verbatim volume/device paths absolute. Drive-letter paths
            // can be safely compared in their ordinary spelling.
            if stripped
                .as_bytes()
                .get(1)
                .is_some_and(|value| *value == b':')
            {
                text = stripped.to_string();
            }
        }
        text
    }
    #[cfg(not(windows))]
    {
        text
    }
}

fn io_other(err: rusqlite::Error) -> std::io::Error {
    let invalid_data = matches!(
        &err,
        rusqlite::Error::FromSqlConversionFailure(..)
            | rusqlite::Error::IntegralValueOutOfRange(..)
            | rusqlite::Error::Utf8Error(..)
            | rusqlite::Error::InvalidColumnIndex(..)
            | rusqlite::Error::InvalidColumnName(..)
            | rusqlite::Error::InvalidColumnType(..)
    ) || matches!(
        &err,
        rusqlite::Error::SqliteFailure(error, _)
            if matches!(
                error.code,
                ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase | ErrorCode::TypeMismatch
            )
    );
    if invalid_data {
        std::io::Error::new(std::io::ErrorKind::InvalidData, err)
    } else {
        std::io::Error::other(err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_evidence_exact_and_missing_ids_use_a_unique_seek_instead_of_a_session_scan() {
        let (_temp, index, session, _, run_id) = indexed_run();
        let connection = index.connect_read_only().unwrap();
        for id in [run_id, RunId::new()] {
            let plan: String = connection
                .query_row(
                    &format!("EXPLAIN QUERY PLAN {}", session_evidence_query(true)),
                    params![session.to_string(), id.to_string(), 1],
                    |row| row.get(3),
                )
                .unwrap();
            assert!(plan.contains("run_id=?"), "{plan}");
            assert!(!plan.contains("SCAN"), "{plan}");
        }
        let plan: String = connection
            .query_row(
                &format!("EXPLAIN QUERY PLAN {}", session_evidence_query(false)),
                params![session.to_string(), Option::<String>::None, 33],
                |row| row.get(3),
            )
            .unwrap();
        assert!(plan.contains("idx_runs_session_started"), "{plan}");
        assert!(
            index
                .session_evidence_runs(session, Some(RunId::new()), 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            index
                .session_evidence_runs(SessionId::new(), Some(run_id), 1)
                .unwrap()
                .is_empty()
        );
        index
            .connect()
            .unwrap()
            .execute_batch("DROP INDEX idx_runs_session_started")
            .unwrap();
        assert!(index.session_evidence_runs(session, None, 1).is_err());
    }

    #[tokio::test]
    async fn session_history_index_migrates_v5_without_changing_runs() {
        let (temp, index, session, _, run_id) = indexed_run();
        let conn = index.connect().unwrap();
        conn.execute_batch(
            "DROP INDEX idx_runs_session_started; DELETE FROM schema_migrations WHERE version > 5;",
        )
        .unwrap();
        drop(conn);
        let reopened = StateIndex::new(temp.path());
        assert_eq!(
            reopened
                .session_run_neighbor_async(session, None, true)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            run_id
        );
        let conn = reopened.connect().unwrap();
        assert_eq!(
            conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| row
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            CURRENT_SCHEMA_VERSION
        );
        let plan: String = conn.query_row(
            "EXPLAIN QUERY PLAN SELECT run_id FROM runs WHERE session_id = ?1 AND (started_at, run_id) < (?2, ?3) ORDER BY started_at DESC, run_id DESC LIMIT 1",
            params![session.to_string(), "2026-11-10T00:00:00Z", run_id.to_string()],
            |row| row.get(3),
        ).unwrap();
        assert!(plan.contains("idx_runs_session_started"), "{plan}");
    }

    #[tokio::test]
    async fn session_history_neighbors_are_ordered_scoped_and_read_only() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        index.initialize().unwrap();
        let session = SessionId::new();
        let mut runs = vec![RunId::new(), RunId::new(), RunId::new()];
        runs.sort_by_key(|id| id.to_string());
        let mut jobs = Vec::new();
        for run in &runs {
            let job = JobId::new();
            index
                .record_run_started(session, job, *run, temp.path(), &temp.path().join("trace"))
                .unwrap();
            jobs.push(job);
        }
        let foreign = RunId::new();
        index
            .record_run_started(
                SessionId::new(),
                JobId::new(),
                foreign,
                temp.path(),
                &temp.path().join("trace"),
            )
            .unwrap();
        index
            .connect()
            .unwrap()
            .execute("UPDATE runs SET started_at = '2026-11-10T00:00:00Z'", [])
            .unwrap();
        assert_eq!(
            index
                .session_run_neighbor_async(session, None, true)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            runs[2]
        );
        assert_eq!(
            index
                .session_run_neighbor_async(session, Some(runs[2]), true)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            runs[1]
        );
        assert_eq!(
            index
                .session_run_neighbor_async(session, Some(runs[0]), false)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            runs[1]
        );
        assert!(
            index
                .session_run_neighbor_async(session, Some(runs[0]), true)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            index
                .session_run_neighbor_async(session, Some(runs[2]), false)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            index
                .session_run_neighbor_async(session, Some(foreign), true)
                .await
                .is_err()
        );
        assert!(
            index
                .session_run_neighbor_async(session, Some(RunId::new()), true)
                .await
                .is_err()
        );
        for (job, run) in jobs.iter().zip(&runs) {
            let record = index.job_record(*job).unwrap().unwrap();
            assert_eq!(record.run_id, Some(*run));
            assert_eq!(record.status, "running");
        }
    }

    #[cfg(unix)]
    fn create_directory_symlink(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn create_directory_symlink(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }

    fn indexed_run() -> (tempfile::TempDir, StateIndex, SessionId, JobId, RunId) {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        index.initialize().unwrap();
        let session_id = SessionId::new();
        let job_id = JobId::new();
        let run_id = RunId::new();
        index
            .record_run_started(
                session_id,
                job_id,
                run_id,
                &temp.path().join("run"),
                &temp.path().join("trace.jsonl"),
            )
            .unwrap();
        (temp, index, session_id, job_id, run_id)
    }

    fn task_state(session_id: SessionId, job_id: JobId, run_id: RunId, goal: &str) -> TaskState {
        TaskState {
            schema_version: 1,
            session_id,
            job_id,
            run_id,
            goal: goal.to_string(),
            step: 1,
            history: Vec::new(),
            summary: None,
            checkpoint: None,
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: Default::default(),
        }
    }

    #[test]
    fn historical_task_state_import_does_not_replace_the_latest_job_run() {
        let (temp, index, session_id, job_id, first_run_id) = indexed_run();
        let first_modified = UNIX_EPOCH + Duration::from_secs(1);
        index
            .record_task_state(
                &task_state(session_id, job_id, first_run_id, "first"),
                &temp.path().join("first-task-state.json"),
                first_modified,
            )
            .unwrap();

        let second_run_id = RunId::new();
        index
            .record_run_started(
                session_id,
                job_id,
                second_run_id,
                &temp.path().join("second-run"),
                &temp.path().join("second-trace.jsonl"),
            )
            .unwrap();

        index
            .record_task_state(
                &task_state(session_id, job_id, first_run_id, "first"),
                &temp.path().join("first-task-state.json"),
                first_modified,
            )
            .unwrap();
        assert_eq!(
            index.job_record(job_id).unwrap().unwrap().run_id,
            Some(second_run_id)
        );

        index
            .record_task_state(
                &task_state(session_id, job_id, second_run_id, "second"),
                &temp.path().join("second-task-state.json"),
                first_modified + Duration::from_secs(1),
            )
            .unwrap();
        index
            .record_task_state(
                &task_state(session_id, job_id, first_run_id, "first"),
                &temp.path().join("first-task-state.json"),
                first_modified,
            )
            .unwrap();

        let job = index.job_record(job_id).unwrap().unwrap();
        assert_eq!(job.run_id, Some(second_run_id));
        assert_eq!(job.message.as_deref(), Some("second"));
    }

    #[test]
    fn report_index_failure_rolls_back_all_terminal_projections() {
        let (temp, index, _, job_id, run_id) = indexed_run();
        let before = index.job_record(job_id).unwrap().unwrap().status;
        let connection = index.connect().unwrap();
        connection
            .execute_batch(
                "CREATE TRIGGER fail_job_terminal BEFORE UPDATE OF status ON jobs
             BEGIN SELECT RAISE(ABORT, 'terminal fault fixture'); END;",
            )
            .unwrap();
        assert!(
            index
                .record_report(run_id, &temp.path().join("report.json"), "success", "final")
                .is_err()
        );
        assert!(index.report_record(run_id).unwrap().is_none());
        let run = index.run_record(run_id).unwrap().unwrap();
        assert!(run.report_path.is_none());
        assert_ne!(run.status, "done");
        assert_eq!(index.job_record(job_id).unwrap().unwrap().status, before);
    }

    #[test]
    fn external_commit_guard_rechecks_the_singleton_latest_run() {
        let (temp, index, session_id, job_id, first_run_id) = indexed_run();
        index
            .record_report(
                first_run_id,
                &temp.path().join("first-report.json"),
                "success",
                "final",
            )
            .unwrap();
        let second_run_id = RunId::new();
        index
            .record_run_started(
                session_id,
                job_id,
                second_run_id,
                &temp.path().join("second-run"),
                &temp.path().join("second-trace.jsonl"),
            )
            .unwrap();
        index
            .record_report(
                second_run_id,
                &temp.path().join("second-report.json"),
                "success",
                "final",
            )
            .unwrap();

        let (eligible, _guard) = index
            .guard_job_runs_for_external_commit(&[(job_id, first_run_id)])
            .unwrap();

        assert_eq!(eligible, vec![false]);
    }

    #[test]
    fn external_commit_guard_does_not_create_missing_runtime_state() {
        let temp = tempfile::TempDir::new().unwrap();
        let database = temp.path().join("missing.sqlite");
        let index = StateIndex::with_path(temp.path(), database.clone(), 1);

        let error = index
            .guard_job_runs_for_external_commit(&[(JobId::new(), RunId::new())])
            .err()
            .expect("missing runtime state must fail closed");

        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!database.exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn external_commit_guard_rejects_a_symlinked_database_parent() {
        let temp = tempfile::TempDir::new().unwrap();
        let target_dir = temp.path().join("target");
        std::fs::create_dir_all(&target_dir).unwrap();
        let target_index = StateIndex::new(&target_dir);
        target_index.initialize().unwrap();
        let linked_dir = temp.path().join("linked");
        if !create_directory_symlink(&target_dir, &linked_dir) {
            return;
        }
        let linked_index = StateIndex::with_path(
            &linked_dir,
            linked_dir.join("state.sqlite"),
            DEFAULT_BUSY_TIMEOUT_MS,
        );

        let error = linked_index
            .guard_job_runs_for_external_commit(&[(JobId::new(), RunId::new())])
            .err()
            .expect("external commit guard must not follow a symlinked parent");

        assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
    }

    #[test]
    fn external_commit_guard_blocks_resume_until_it_is_dropped() {
        let (temp, index, _session_id, job_id, run_id) = indexed_run();
        index
            .record_report(run_id, &temp.path().join("report.json"), "success", "final")
            .unwrap();
        let (eligible, guard) = index
            .guard_job_runs_for_external_commit(&[(job_id, run_id)])
            .unwrap();
        assert_eq!(eligible, vec![true]);

        let contender = StateIndex::with_path(temp.path(), index.path().to_path_buf(), 1);
        assert!(contender.claim_job_for_resume(job_id, run_id).is_err());

        drop(guard);
        let claim = contender
            .claim_job_for_resume(job_id, run_id)
            .unwrap()
            .expect("terminal run should become resumable after guard release");
        assert!(contender.release_job_resume_claim(&claim).unwrap());
    }

    fn ok_tool_result(call_id: CallId) -> rove_core::ToolResult {
        rove_core::ToolResult {
            call_id,
            output: "ok".to_string(),
            mutations: Vec::new(),
            metadata: rove_core::ToolExecutionMetadata::default(),
            envelope: None,
        }
    }

    #[test]
    fn approval_decision_records_decided_via_and_history_reads_it_back() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let call_id = CallId::new();
        index
            .record_pending_approval(
                call_id,
                job_id,
                run_id,
                "write_file",
                r#"{"path":"a.txt"}"#,
                "destructive tool requires explicit approval",
            )
            .unwrap();

        let pending = index.approvals_for_runs(&[run_id], 10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, "pending");
        assert_eq!(pending[0].decided_via, None);

        index
            .record_approval_decision(call_id, "approved", "job_api")
            .unwrap();
        let decided = index.approvals_for_runs(&[run_id], 10).unwrap();
        assert_eq!(decided.len(), 1);
        assert_eq!(decided[0].status, "approved");
        assert_eq!(decided[0].decided_via.as_deref(), Some("job_api"));
        assert_eq!(decided[0].tool, "write_file");
    }

    #[test]
    fn approval_history_is_bounded_and_ordered_by_update() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        for offset in 0..3 {
            let call_id = CallId::new();
            index
                .record_pending_approval(call_id, job_id, run_id, "write_file", "{}", "reason")
                .unwrap();
            index
                .record_approval_decision(call_id, "rejected", "job_api")
                .unwrap();
            // Force distinct updated_at values within the same second.
            std::thread::sleep(std::time::Duration::from_millis(5));
            let _ = offset;
        }

        let bounded = index.approvals_for_runs(&[run_id], 2).unwrap();
        assert_eq!(bounded.len(), 2);
        let all = index.approvals_for_runs(&[run_id], 10).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[0].updated_at >= all[1].updated_at);
        assert!(all[1].updated_at >= all[2].updated_at);
    }

    #[test]
    fn tool_outcome_records_return_only_terminal_tool_events() {
        let (_temp, index, _session_id, _job_id, run_id) = indexed_run();
        let call_id = CallId::new();
        let started = StreamEvent::ToolCallStarted {
            hook: None,
            call_id,
            tool_use_id: None,
            name: "write_file".to_string(),
            args: serde_json::json!({}),
        };
        let completed = StreamEvent::ToolCallCompleted {
            call_id,
            result: ok_tool_result(call_id),
        };
        index.append_event(run_id, 1, &started, "{}").unwrap();
        index.append_event(run_id, 2, &completed, "{}").unwrap();

        let outcomes = index.tool_outcome_records_for_runs(&[run_id], 10).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].event_name, "tool_call_completed");
        assert_eq!(outcomes[0].seq, 2);
    }

    #[test]
    fn approval_history_rejects_oversized_run_id_batches() {
        let (_temp, index, _session_id, _job_id, _run_id) = indexed_run();
        let run_ids: Vec<RunId> = (0..257).map(|_| RunId::new()).collect();
        assert!(index.approvals_for_runs(&run_ids, 1).is_err());
        assert!(index.tool_outcome_records_for_runs(&run_ids, 1).is_err());
    }

    #[test]
    fn snapshot_returns_safe_prefix_before_oversized_event() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let event = StreamEvent::RunStarted {
            run_id,
            job_id,
            user_message: "bounded snapshot".to_string(),
            content_blocks: Vec::new(),
        };
        index.append_event(run_id, 1, &event, "{}").unwrap();
        index
            .append_event(
                run_id,
                2,
                &event,
                &"x".repeat(MAX_SNAPSHOT_EVENT_JSON_BYTES + 1),
            )
            .unwrap();
        index.append_event(run_id, 3, &event, "{}").unwrap();

        let snapshot = index.run_event_snapshot(run_id, 0, 10).unwrap().unwrap();

        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.events[0].seq, 1);
        assert_eq!(snapshot.high_water_seq, 3);
        assert!(snapshot.has_more);
    }

    #[test]
    fn snapshot_prefix_enforces_total_payload_limit() {
        let run_id = RunId::new();
        let metadata = (1..=17)
            .map(|seq| EventSnapshotMetadata {
                run_id,
                seq,
                event_name_storage_class: "text".to_string(),
                event_json_storage_class: "text".to_string(),
                event_json_bytes: MAX_SNAPSHOT_EVENT_JSON_BYTES,
            })
            .collect::<Vec<_>>();

        assert_eq!(bounded_snapshot_prefix_len(&metadata, 17), 16);
    }

    #[test]
    fn snapshot_event_count_bound_covers_chatty_runs() {
        // Regression for issue #80: a real delegated run crosses 2,000 indexed
        // events easily, and the old `MAX_SNAPSHOT_EVENTS = 2_000` clamp made
        // `run_event_snapshot` return at most 2,000 rows + `has_more` even when
        // the caller asked for more — dropping late tool-call cards from the
        // product transcript. The byte caps bound payload, not the count.
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let event = StreamEvent::RunStarted {
            run_id,
            job_id,
            user_message: "chatty".to_string(),
            content_blocks: Vec::new(),
        };
        // Keep each row tiny so the total-payload cap (16 MiB) is never the
        // reason a row is held back — only the count bound is under test.
        let small_json = r#"{"type":"run_started"}"#;
        for seq in 1..=2_500_u64 {
            index.append_event(run_id, seq, &event, small_json).unwrap();
        }

        let snapshot = index
            .run_event_snapshot(run_id, 0, usize::MAX)
            .unwrap()
            .unwrap();

        assert_eq!(snapshot.events.len(), 2_500);
        assert!(!snapshot.has_more);
        assert_eq!(snapshot.high_water_seq, 2_500);
    }

    #[test]
    fn snapshot_maps_invalid_ulid_to_invalid_data() {
        let (_temp, index, _session_id, _job_id, run_id) = indexed_run();
        let conn = Connection::open(index.path()).unwrap();
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute(
            "UPDATE runs SET session_id = 'not-a-ulid' WHERE run_id = ?1",
            params![run_id.to_string()],
        )
        .unwrap();

        let error = index.run_event_snapshot(run_id, 0, 10).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn snapshot_maps_invalid_column_type_to_invalid_data() {
        let (_temp, index, _session_id, _job_id, run_id) = indexed_run();
        let conn = Connection::open(index.path()).unwrap();
        conn.execute(
            "UPDATE runs SET last_event_seq = 'invalid' WHERE run_id = ?1",
            params![run_id.to_string()],
        )
        .unwrap();

        let error = index.run_event_snapshot(run_id, 0, 10).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_only_job_run_inspection_does_not_create_missing_state() {
        let temp = tempfile::TempDir::new().unwrap();
        let missing_state = temp.path().join("missing").join("state");
        let index = StateIndex::new(&missing_state);

        let error = index
            .inspect_job_run_read_only(JobId::new(), RunId::new(), 1)
            .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!missing_state.exists());
    }

    #[test]
    fn read_only_job_run_inspection_rejects_non_file_state_index() {
        let temp = tempfile::TempDir::new().unwrap();
        let db_directory = temp.path().join("state.sqlite");
        std::fs::create_dir(&db_directory).unwrap();
        let index = StateIndex::with_path(temp.path(), db_directory, DEFAULT_BUSY_TIMEOUT_MS);

        let error = index
            .inspect_job_run_read_only(JobId::new(), RunId::new(), 1)
            .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_only_job_run_inspection_rejects_oversized_text_before_materializing_it() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let connection = Connection::open(index.path()).unwrap();
        connection
            .execute(
                "UPDATE runs SET run_dir = CAST(zeroblob(?1) AS TEXT) WHERE run_id = ?2",
                params![MAX_INSPECTION_PATH_BYTES + 1, run_id.to_string()],
            )
            .unwrap();
        drop(connection);

        let error = index
            .inspect_job_run_read_only(job_id, run_id, 1)
            .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    /// rove's desktop API and a transient CLI invocation can reach a fresh
    /// state index at the same moment. Every one of them must succeed, and the
    /// schema bookkeeping must record each migration exactly once — a duplicate
    /// row would mean two racers both believed they were the first to apply it.
    #[test]
    fn concurrent_first_start_migrates_once_and_no_starter_fails() {
        let temp = tempfile::TempDir::new().unwrap();
        let state_dir = temp.path().to_path_buf();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));

        let starters: Vec<_> = (0..8)
            .map(|_| {
                let state_dir = state_dir.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let index = StateIndex::new(&state_dir);
                    // Release all starters at the same instant so they contend
                    // on the very first migration rather than arriving serially.
                    barrier.wait();
                    index.initialize()
                })
            })
            .collect();

        for starter in starters {
            starter
                .join()
                .expect("no starter should panic")
                .expect("every concurrent starter should reach a usable schema");
        }

        let index = StateIndex::new(&state_dir);
        let connection = Connection::open(index.path()).unwrap();
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(
            rows,
            MIGRATIONS.len() as i64,
            "each migration must be recorded exactly once across concurrent starts"
        );
        let newest: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(newest, CURRENT_SCHEMA_VERSION);
        ensure_runs_by_job_index(&connection).unwrap();
    }

    /// A process killed part-way through the sequence must not leave DDL that
    /// no bookkeeping row describes, because the next start would then try to
    /// create an object that already exists. Applying only a prefix stands in
    /// for the kill; the next start must finish the rest and succeed.
    #[test]
    fn a_migration_interrupted_after_a_prefix_resumes_on_the_next_start() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        let mut connection = Connection::open(index.path()).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );
                "#,
            )
            .unwrap();
        let (version, name, sql) = MIGRATIONS[0];
        apply_one_migration(&mut connection, version, name, sql).unwrap();
        drop(connection);

        index
            .initialize()
            .expect("an interrupted migration must be resumable");

        let connection = Connection::open(index.path()).unwrap();
        let newest: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(newest, CURRENT_SCHEMA_VERSION);
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, MIGRATIONS.len() as i64);
    }

    /// A single migration is all-or-nothing: a failure inside it must leave no
    /// bookkeeping row, so the next start retries it rather than skipping DDL
    /// that never landed.
    #[test]
    fn a_failed_migration_records_no_version_row() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        let mut connection = Connection::open(index.path()).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );
                "#,
            )
            .unwrap();

        apply_one_migration(
            &mut connection,
            99,
            "deliberately_broken",
            "SELECT abort_me();",
        )
        .expect_err("invalid migration SQL must fail");

        let recorded: Option<i64> = connection
            .query_row(
                "SELECT version FROM schema_migrations WHERE version = 99",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(
            recorded, None,
            "a failed migration must not leave a version row behind"
        );
        drop(connection);

        index
            .initialize()
            .expect("a clean index must still migrate after an unrelated failure");
    }

    /// Upgrading a real v3 database must drop the
    /// redundant high-water table while leaving the surviving one untouched.
    ///
    /// Built by replaying migrations 1..=3 — the same SQL a v3 install ran — so
    /// the fixture is the shape actually on disk, not a hand-written stand-in.
    #[test]
    fn upgrading_a_populated_v3_index_drops_event_offsets_and_keeps_the_run_high_water() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        let mut connection = Connection::open(index.path()).unwrap();
        connection
            .execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );
                "#,
            )
            .unwrap();
        for (version, name, sql) in MIGRATIONS.iter().take_while(|(version, ..)| *version <= 3) {
            apply_one_migration(&mut connection, *version, name, sql).unwrap();
        }
        // v3 had no `event_offsets` in migration 1 anymore, so recreate exactly
        // the DDL that shipped with it to prove the DROP handles a live table.
        connection
            .execute_batch(
                r#"
                CREATE TABLE IF NOT EXISTS event_offsets (
                    run_id TEXT PRIMARY KEY,
                    last_seq INTEGER NOT NULL,
                    updated_at TEXT NOT NULL,
                    FOREIGN KEY(run_id) REFERENCES runs(run_id)
                );
                "#,
            )
            .unwrap();

        let session_id = SessionId::new();
        let job_id = JobId::new();
        let run_id = RunId::new();
        let now = now_rfc3339();
        connection
            .execute(
                "INSERT INTO sessions(session_id, created_at, updated_at) VALUES (?1, ?2, ?2)",
                params![session_id.to_string(), now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO jobs(job_id, session_id, status, created_at, updated_at)
                 VALUES (?1, ?2, 'running', ?3, ?3)",
                params![job_id.to_string(), session_id.to_string(), now],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO runs(run_id, session_id, job_id, status, run_dir, trace_path,
                                  started_at, updated_at, last_event_seq)
                 VALUES (?1, ?2, ?3, 'running', ?4, ?5, ?6, ?6, 41)",
                params![
                    run_id.to_string(),
                    session_id.to_string(),
                    job_id.to_string(),
                    temp.path().join("run").to_string_lossy(),
                    temp.path().join("run/trace.jsonl").to_string_lossy(),
                    now,
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO event_offsets(run_id, last_seq, updated_at) VALUES (?1, 41, ?2)",
                params![run_id.to_string(), now],
            )
            .unwrap();
        drop(connection);

        index
            .initialize()
            .expect("a populated v3 index must upgrade in place");

        let connection = Connection::open(index.path()).unwrap();
        let newest: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(newest, CURRENT_SCHEMA_VERSION);
        let surviving: Option<String> = connection
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'event_offsets'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert_eq!(
            surviving, None,
            "the redundant high-water table must be gone after the upgrade"
        );

        // The fact the dropped table carried has to survive on the row that
        // stays, and it has to be readable through the public accessor.
        assert_eq!(
            index.last_event_seq(run_id).unwrap(),
            41,
            "the run's high-water mark must survive the migration"
        );
    }

    /// Removing the second high-water table must not weaken the guarantee that
    /// a restarted writer never reuses a sequence number.
    #[test]
    fn the_high_water_mark_only_moves_forward_after_the_double_write_is_gone() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        index.initialize().unwrap();
        let session_id = SessionId::new();
        let job_id = JobId::new();
        let run_id = RunId::new();
        index
            .record_run_started(
                session_id,
                job_id,
                run_id,
                &temp.path().join("run"),
                &temp.path().join("run/trace.jsonl"),
            )
            .unwrap();

        index.advance_event_seq(run_id, 7).unwrap();
        assert_eq!(index.last_event_seq(run_id).unwrap(), 7);

        // A stale writer replaying an older sequence must not roll it back.
        index.advance_event_seq(run_id, 3).unwrap();
        assert_eq!(
            index.last_event_seq(run_id).unwrap(),
            7,
            "an older sequence must never lower the high-water mark"
        );

        index
            .append_event(
                run_id,
                9,
                &StreamEvent::RunStarted {
                    run_id,
                    job_id,
                    user_message: "probe".to_string(),
                    content_blocks: Vec::new(),
                },
                "{}",
            )
            .unwrap();
        assert_eq!(
            index.last_event_seq(run_id).unwrap(),
            9,
            "appending an event must still advance the surviving high-water mark"
        );
    }

    /// The barrier must not be taken when there is nothing to do: this runs on
    /// every connection, so an already-current index has to stay lock-free.
    #[test]
    fn an_already_current_index_does_not_take_the_migration_barrier() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        index.initialize().unwrap();

        // Hold the barrier. If the current-schema fast path did not come first,
        // this connect would block until the timeout and then fail.
        let held = crate::state::migration_lock::acquire_migration_lock(index.path()).unwrap();
        index
            .initialize()
            .expect("an already-migrated index must not need the barrier");
        drop(held);
    }

    #[test]
    fn state_index_upgrade_installs_bounded_runs_by_job_index() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        let connection = Connection::open(index.path()).unwrap();
        connection.execute_batch(MIGRATION_001).unwrap();
        connection
            .execute(
                "INSERT INTO schema_migrations(version, name, applied_at) VALUES (1, 'runtime_state_index', ?1)",
                params![now_rfc3339()],
            )
            .unwrap();
        drop(connection);

        index.initialize().unwrap();

        let connection = Connection::open(index.path()).unwrap();
        ensure_runs_by_job_index(&connection).unwrap();
        let newest: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(newest, CURRENT_SCHEMA_VERSION);
    }

    #[test]
    fn read_only_job_run_inspection_does_not_migrate_an_old_index() {
        let temp = tempfile::TempDir::new().unwrap();
        let index = StateIndex::new(temp.path());
        let connection = Connection::open(index.path()).unwrap();
        connection.execute_batch(MIGRATION_001).unwrap();
        connection
            .execute(
                "INSERT INTO schema_migrations(version, name, applied_at) VALUES (1, 'runtime_state_index', ?1)",
                params![now_rfc3339()],
            )
            .unwrap();
        drop(connection);

        let error = index
            .inspect_job_run_read_only(JobId::new(), RunId::new(), 1)
            .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        let connection = Connection::open(index.path()).unwrap();
        let newest: i64 = connection
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(newest, 1);
        let present: Option<String> = connection
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND name = ?1",
                params![RUNS_BY_JOB_INDEX],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        assert!(present.is_none());
    }

    #[test]
    fn read_only_job_run_inspection_rejects_a_partial_lookalike_index() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let connection = Connection::open(index.path()).unwrap();
        connection
            .execute(&format!("DROP INDEX {RUNS_BY_JOB_INDEX}"), [])
            .unwrap();
        connection
            .execute(
                &format!(
                    "CREATE INDEX {RUNS_BY_JOB_INDEX} ON runs(job_id, started_at, run_id) WHERE status = 'done'"
                ),
                [],
            )
            .unwrap();
        drop(connection);

        let error = index
            .inspect_job_run_read_only(job_id, run_id, 1)
            .unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_only_job_run_inspection_preserves_main_database_and_schema() {
        let (_temp, index, _session_id, job_id, run_id) = indexed_run();
        let schema_before = sqlite_schema_snapshot(index.path());
        let metadata_before = std::fs::metadata(index.path()).unwrap();
        let files_before = sibling_file_names(index.path());

        index.inspect_job_run_read_only(job_id, run_id, 1).unwrap();

        let metadata_after = std::fs::metadata(index.path()).unwrap();
        let files_after = sibling_file_names(index.path());
        assert_eq!(metadata_before.len(), metadata_after.len());
        assert_eq!(
            metadata_before.modified().unwrap(),
            metadata_after.modified().unwrap()
        );
        assert_eq!(schema_before, sqlite_schema_snapshot(index.path()));
        let allowed_shm = format!(
            "{}-shm",
            index.path().file_name().unwrap().to_string_lossy()
        );
        assert!(
            files_after
                .difference(&files_before)
                .all(|name| name == &allowed_shm),
            "a read-only WAL reader may coordinate through -shm only"
        );
    }

    #[test]
    fn read_only_job_run_inspection_reports_a_truncated_prefix() {
        let (temp, index, session_id, job_id, first_run_id) = indexed_run();
        let second_run_id = RunId::new();
        index
            .record_run_started(
                session_id,
                job_id,
                second_run_id,
                &temp.path().join("second-run"),
                &temp.path().join("second-trace.jsonl"),
            )
            .unwrap();

        let snapshot = index
            .inspect_job_run_read_only(job_id, second_run_id, 1)
            .unwrap();

        assert_eq!(snapshot.job.unwrap().run_id, Some(second_run_id));
        assert_eq!(snapshot.run.unwrap().run_id, second_run_id);
        assert_eq!(snapshot.job_run_ids, vec![first_run_id]);
        assert!(snapshot.job_runs_truncated);
    }

    #[test]
    fn sqlite_corruption_maps_to_invalid_data() {
        let error = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            None,
        );

        assert_eq!(io_other(error).kind(), std::io::ErrorKind::InvalidData);
    }

    #[cfg(windows)]
    #[test]
    fn normalized_index_paths_preserve_unc_roots() {
        assert_eq!(
            normalized_index_path_text(Path::new(r"\\?\UNC\server\share\state.sqlite")),
            "//server/share/state.sqlite"
        );
        assert_eq!(
            normalized_index_path_text(Path::new(r"\\?\C:\workspace\state.sqlite")),
            "C:/workspace/state.sqlite"
        );
    }

    fn sqlite_schema_snapshot(path: &Path) -> Vec<(String, String, String)> {
        let connection =
            Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mut statement = connection
            .prepare("SELECT type, name, COALESCE(sql, '') FROM sqlite_master ORDER BY type, name")
            .unwrap();
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn sibling_file_names(path: &Path) -> std::collections::BTreeSet<String> {
        std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}
