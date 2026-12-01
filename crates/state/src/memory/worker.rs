//! Durable memory worker queue: leased jobs, retry backoff and dead letters.
//!
//! Memory commits enqueue asynchronous obligations in the same transaction as
//! the change itself, so a crash between commit and processing cannot lose the
//! obligation. Every job action is idempotent: completion is fenced by the
//! attempt counter, an expired lease is re-claimed, and replaying an action is
//! safe. Worker jobs never expose memory content to a model; extraction-time
//! grant validation belongs to the extraction stage and is not repeated here.
//!
//! Lease fencing: claiming atomically increments `attempts`; completion and
//! failure updates match on that exact attempt count. A worker whose lease
//! expired and whose job was re-claimed cannot complete or fail it.
//!
//! Timestamps are UTC RFC 3339 strings. Same-offset RFC 3339 timestamps order
//! lexicographically in chronological order (the `+` terminator and the
//! fractional-second padding both compare correctly), which is what the
//! claimable scan relies on.

use std::io::{Error, ErrorKind};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::admission::MemoryStatus;
use super::management;
use super::store::{self, MemoryStore};

/// One pass processes at most this many worker jobs after draining views.
pub const WORKER_PASS_JOB_LIMIT: usize = 32;
/// Attempts after which a job is dead-lettered instead of retried.
pub const MAX_JOB_ATTEMPTS: u32 = 8;
/// How long a claimed job stays owned before a crash is assumed.
pub const LEASE_DURATION: Duration = Duration::from_secs(120);
const BASE_BACKOFF_SECONDS: u64 = 5;
const MAX_BACKOFF_SECONDS: u64 = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerJobKind {
    ErasureCleanup,
    Extraction,
}

impl WorkerJobKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ErasureCleanup => "erasure_cleanup",
            Self::Extraction => "extraction",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "erasure_cleanup" => Some(Self::ErasureCleanup),
            "extraction" => Some(Self::Extraction),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErasureCleanupPayload {
    pub memory_id: String,
    pub slug: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorkerPassReport {
    pub drained_views: usize,
    pub completed: usize,
    pub retried: usize,
    pub dead_lettered: usize,
    pub remaining: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerQueueStatus {
    pub pending: usize,
    pub running: usize,
    pub dead: usize,
}

/// Fixed-width UTC RFC 3339. Lexicographic order must equal chronological
/// order for the claimable scan; chrono's default formatting drops the
/// fractional part for whole seconds, which would sort a same-second fraction
/// before the whole second.
pub(crate) fn now_string() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn deadline(from: DateTime<Utc>, duration: Duration) -> String {
    (from + chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::seconds(0)))
        .to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn backoff(attempts: u32) -> Duration {
    let shift = attempts.saturating_sub(1).min(7);
    Duration::from_secs((BASE_BACKOFF_SECONDS << shift).min(MAX_BACKOFF_SECONDS))
}

/// Insert a worker job inside an existing memory transaction. Duplicate keys
/// are ignored: the obligation is already durable.
pub(crate) fn enqueue_worker_job_tx(
    tx: &rusqlite::Transaction<'_>,
    kind: WorkerJobKind,
    idempotency_key: &str,
    payload: &str,
) -> std::io::Result<()> {
    if idempotency_key.len() > 160 || payload.len() > 2048 {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "memory worker job exceeds its supported budget",
        ));
    }
    let now = now_string();
    tx.execute(
        "INSERT OR IGNORE INTO memory_worker_jobs(kind,idempotency_key,payload,created_at,available_at) VALUES(?1,?2,?3,?4,?4)",
        params![kind.as_str(), idempotency_key, payload, now],
    )
    .map_err(store::database_error)?;
    Ok(())
}

impl MemoryStore {
    pub fn worker_status(&self) -> std::io::Result<WorkerQueueStatus> {
        let count = |state: &str| {
            self.connection
                .query_row(
                    "SELECT count(*) FROM memory_worker_jobs WHERE state=?1",
                    [state],
                    |row| row.get(0),
                )
                .map_err(store::database_error)
        };
        Ok(WorkerQueueStatus {
            pending: count("pending")?,
            running: count("running")?,
            dead: count("dead")?,
        })
    }

    /// One bounded worker pass: drain due derived-view obligations inline, then
    /// claim and execute due worker jobs one at a time. Never leaves a job
    /// half-completed: a crash mid-action replays the idempotent action.
    pub fn worker_pass(&mut self) -> std::io::Result<WorkerPassReport> {
        let mut report = WorkerPassReport::default();
        if let Ok(drained) = self.materialize_pending() {
            report.drained_views = drained;
        }
        for _ in 0..WORKER_PASS_JOB_LIMIT {
            let now = Utc::now();
            let Some(job) = self.claim_next_job(now)? else {
                break;
            };
            match self.execute_job(&job) {
                Ok(()) => {
                    if self.complete_job(job.id, job.attempts)? {
                        report.completed += 1;
                    }
                }
                Err(error) => {
                    if self.fail_job(job.id, job.attempts, now, &error)? {
                        if job.attempts >= MAX_JOB_ATTEMPTS {
                            report.dead_lettered += 1;
                        } else {
                            report.retried += 1;
                        }
                    }
                }
            }
        }
        report.remaining = self.worker_status()?.pending;
        Ok(report)
    }

    fn claim_next_job(&mut self, now: DateTime<Utc>) -> std::io::Result<Option<ClaimedJob>> {
        let now_string = now.to_rfc3339();
        let lease_until = deadline(now, LEASE_DURATION);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let candidate: Option<(i64, String, String, u32)> = tx
            .query_row(
                "SELECT id,kind,payload,attempts FROM memory_worker_jobs
                 WHERE (state='pending' AND available_at<=?1)
                    OR (state='running' AND lease_until IS NOT NULL AND lease_until<?1)
                 ORDER BY id LIMIT 1",
                [now_string],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(store::database_error)?;
        let Some((id, kind, payload, attempts)) = candidate else {
            return Ok(None);
        };
        if attempts >= i64::MAX as u32 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory worker job attempt counter exhausted",
            ));
        }
        let claimed = tx
            .execute(
                "UPDATE memory_worker_jobs SET state='running',attempts=attempts+1,lease_until=?2
                 WHERE id=?1 AND attempts=?3",
                params![id, lease_until, attempts],
            )
            .map_err(store::database_error)?;
        if claimed != 1 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory worker job claim raced",
            ));
        }
        tx.commit().map_err(store::database_error)?;
        let Some(kind) = WorkerJobKind::parse(&kind) else {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory worker job kind is unknown",
            ));
        };
        Ok(Some(ClaimedJob {
            id,
            kind,
            payload,
            attempts: attempts + 1,
        }))
    }

    fn execute_job(&mut self, job: &ClaimedJob) -> std::io::Result<()> {
        match job.kind {
            WorkerJobKind::ErasureCleanup => self.execute_erasure_cleanup(&job.payload),
            // Extraction jobs are enqueued by the extraction stage; no producer
            // exists at this stage, so any such row is foreign or premature.
            WorkerJobKind::Extraction => Err(Error::new(
                ErrorKind::InvalidInput,
                "memory extraction is not available in this build",
            )),
        }
    }

    /// Remove the derived Markdown occupant for a tombstoned identity. The
    /// database transaction already erased content; this job clears the file
    /// view so no partial content survives a publication failure. Idempotent:
    /// a missing file is the desired end state.
    fn execute_erasure_cleanup(&mut self, payload: &str) -> std::io::Result<()> {
        let payload: ErasureCleanupPayload = serde_json::from_str(payload).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "memory erasure job payload is corrupt",
            )
        })?;
        if !management::is_valid_memory_topic_slug(&payload.slug)
            || payload.memory_id.parse::<ulid::Ulid>().is_err()
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory erasure job identity is invalid",
            ));
        }
        // The tombstone is permanent — writes refuse resurrection — but verify
        // before touching the file view so a corrupt or foreign store fails
        // closed instead of deleting a live topic's file.
        let record = self
            .current(&payload.slug)?
            .filter(|record| record.id == payload.memory_id);
        match record {
            Some(record) if record.status == MemoryStatus::Tombstone => {}
            Some(_) => {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "memory erasure target is not a tombstone",
                ));
            }
            None => {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    "memory erasure target record is missing",
                ));
            }
        }
        erase_derived_topic_file(self.directory(), &payload.slug)
    }

    fn complete_job(&mut self, id: i64, attempts: u32) -> std::io::Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let changed = tx
            .execute(
                "UPDATE memory_worker_jobs SET state='done',lease_until=NULL WHERE id=?1 AND attempts=?2 AND state='running'",
                params![id, attempts],
            )
            .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        Ok(changed == 1)
    }

    fn fail_job(
        &mut self,
        id: i64,
        attempts: u32,
        now: DateTime<Utc>,
        error: &Error,
    ) -> std::io::Result<bool> {
        let dead = attempts >= MAX_JOB_ATTEMPTS;
        let retry_at = deadline(now, backoff(attempts));
        let mut reason = error.to_string();
        // ASCII-only barrier error strings today; keep truncation defensive
        // against multibyte input without exceeding the column budget.
        while reason.len() > 512 {
            reason.pop();
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let changed = if dead {
            tx.execute(
                "UPDATE memory_worker_jobs SET state='dead',lease_until=NULL,last_error=?3 WHERE id=?1 AND attempts=?2 AND state='running'",
                params![id, attempts, reason],
            )
        } else {
            tx.execute(
                "UPDATE memory_worker_jobs SET state='pending',available_at=?4,lease_until=NULL,last_error=?3 WHERE id=?1 AND attempts=?2 AND state='running'",
                params![id, attempts, reason, retry_at],
            )
        }
        .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        Ok(changed == 1)
    }
}

struct ClaimedJob {
    id: i64,
    kind: WorkerJobKind,
    payload: String,
    /// The attempt counter after claiming; fences completion and failure.
    attempts: u32,
}

/// Remove whatever occupies the derived topic path without following links or
/// recursing into foreign directories. A foreign directory is dead-lettered
/// for operator intervention rather than recursively deleted.
fn erase_derived_topic_file(directory: &std::path::Path, slug: &str) -> std::io::Result<()> {
    let topics = directory.join("topics");
    let path = topics.join(format!("{slug}.md"));
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "memory erasure target is a foreign directory",
        ));
    }
    std::fs::remove_file(&path)?;
    Ok(())
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
