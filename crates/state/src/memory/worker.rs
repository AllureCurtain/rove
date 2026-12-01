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
/// Bound on session files scanned per erasure job. ULID filenames sort in
/// creation order, so the scan covers the newest files first — the most
/// likely carriers of a recently deleted memory. The cap bounds one job's
/// scan cost; it is NOT per-pass paging (the erasure job is one-shot per
/// deletion, so files beyond the cap are never scanned), and it is therefore
/// sized to cover any realistic notes fleet rather than a page.
const MAX_SCAN_FILES: usize = 4096;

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

/// Redact matching spans from one prose file, atomically. The rewrite goes
/// through a same-directory temporary file and rename so a crash never leaves
/// a half-written note. Runtime note writers append without locking, so a
/// concurrent flush can theoretically race the rewrite; the compare-and-retry
/// loop preserves appended content in the common case, and the residual loss
/// window — a flush landing inside the rewrite of a file being erased — is
/// documented: notes rewritten by erasure are re-derived state, not evidence.
fn scan_redact_file(
    path: &std::path::Path,
    memory_id: &str,
    hashes: &std::collections::HashSet<String>,
) -> std::io::Result<()> {
    use std::io::Write;
    for _ in 0..3 {
        let original = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let spans = super::erasure::find_redaction_spans(&original, hashes);
        if spans.is_empty() {
            return Ok(());
        }
        let redacted = super::erasure::apply_redactions(&original, &spans);
        // The scratch name carries the job identity: concurrent erasure jobs
        // sweeping the same notes file never share one scratch path, so a
        // rename never publishes another job's partial write.
        let temporary = path.with_extension(format!("md.rove-erasure-{memory_id}"));
        {
            let mut file = std::fs::File::create(&temporary)?;
            file.write_all(redacted.as_bytes())?;
            file.sync_all()?;
        }
        // The rename replaces the inode, so the replacement would silently
        // widen a restrictively-permissioned note to the umask default —
        // exact content of an erased memory must never become MORE readable
        // than the file that held it. Best-effort: a permission copy that
        // fails still redacts, because erasure beats metadata fidelity.
        if let Ok(metadata) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&temporary, metadata.permissions());
        }
        std::fs::rename(&temporary, path)?;
        // Detect a concurrent replace: if the file no longer matches what was
        // written, rescan the newer content rather than leaving it unredacted.
        let reread = std::fs::read_to_string(path).unwrap_or_default();
        if reread == redacted {
            return Ok(());
        }
    }
    let _ = std::fs::remove_file(path.with_extension(format!("md.rove-erasure-{memory_id}")));
    Err(Error::new(
        ErrorKind::WouldBlock,
        "session note kept changing during erasure redaction",
    ))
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

    /// Whether any erasure job is outstanding — pending at any backoff
    /// horizon or running. The API memory worker probes this before paying
    /// for fleet-wide scan-corpus resolution: with no erasure work anywhere,
    /// the user-level drain needs no corpus and costs one store open instead
    /// of a resolution per workspace. Completion correctness never depends
    /// on the probe (the scan itself refuses vacuous completion when the
    /// host asserts copies can exist), so the probe is free to err toward
    /// false, which an error degrades to.
    pub fn erasure_jobs_outstanding(&self) -> std::io::Result<bool> {
        let count: i64 = self
            .connection
            .query_row(
                "SELECT count(*) FROM memory_worker_jobs WHERE kind=?1 AND state IN ('pending','running')",
                [WorkerJobKind::ErasureCleanup.as_str()],
                |row| row.get(0),
            )
            .map_err(store::database_error)?;
        Ok(count > 0)
    }

    /// One bounded worker pass: drain due derived-view obligations inline, then
    /// claim and execute due deterministic worker jobs one at a time. Never
    /// leaves a job half-completed: a crash mid-action replays the idempotent
    /// action. Extraction jobs are not claimed here: executing them needs a
    /// model, which only the host-driven extraction pass can provide.
    pub fn worker_pass(&mut self) -> std::io::Result<WorkerPassReport> {
        self.worker_pass_scanning(&[])
    }

    /// One bounded pass whose prose-derivation scan covers additional session
    /// directories beyond the store's own. A workspace store passes none —
    /// copies of its memories live in its own session notes — but the
    /// user-level store needs the union: a global fact quotes into every
    /// workspace's session notes, so the host supplies the workspace session
    /// directories it knows about, and erasure of a global memory scans them
    /// all. Missing directories contribute nothing (there is nothing to
    /// scan); directories that exist but cannot be enumerated are coverage
    /// gaps that fail the job rather than completing an erasure that never
    /// ran — silently finalizing would leave verbatim copies in place
    /// forever.
    pub fn worker_pass_scanning(
        &mut self,
        extra_scan_dirs: &[std::path::PathBuf],
    ) -> std::io::Result<WorkerPassReport> {
        self.worker_pass_scanning_complete(extra_scan_dirs, false)
    }

    /// `worker_pass_scanning` with an explicit corpus-completeness contract.
    /// `require_nonempty_corpus` is the host's assertion that copies CAN
    /// exist outside the store's own sessions directory — true for the
    /// user-level store whenever any workspace exists, false for a lone
    /// workspace store whose own notes are the whole corpus. When the
    /// assertion holds but the scan corpus comes back empty, completing the
    /// job would finalize an erasure that scanned nothing anywhere copies
    /// can live, so the job fails instead. Hosts that scan only a partial
    /// fleet by design (the TUI launch drain knows one workspace) pass
    /// false: their completion is documented as partial, and the API host's
    /// fleet-wide pass is the authoritative completer.
    pub fn worker_pass_scanning_complete(
        &mut self,
        extra_scan_dirs: &[std::path::PathBuf],
        require_nonempty_corpus: bool,
    ) -> std::io::Result<WorkerPassReport> {
        let mut report = WorkerPassReport::default();
        if let Ok(drained) = self.materialize_pending() {
            report.drained_views = drained;
        }
        for _ in 0..WORKER_PASS_JOB_LIMIT {
            let now = Utc::now();
            let Some(job) = self.claim_next_job(now, WorkerJobKind::ErasureCleanup)? else {
                break;
            };
            match self.execute_job(&job, extra_scan_dirs, require_nonempty_corpus) {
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

    /// Claim one due extraction job for the host-driven extraction pass.
    pub(crate) fn claim_extraction_job(&mut self) -> std::io::Result<Option<ClaimedJob>> {
        self.claim_next_job(Utc::now(), WorkerJobKind::Extraction)
    }

    fn claim_next_job(
        &mut self,
        now: DateTime<Utc>,
        kind: WorkerJobKind,
    ) -> std::io::Result<Option<ClaimedJob>> {
        // Fixed-width formatting is load-bearing: the lexicographic comparison
        // against stored timestamps is only a chronological comparison when
        // both sides share one width and terminator.
        let now_string = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let lease_until = deadline(now, LEASE_DURATION);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let candidate: Option<(i64, String, String, u32)> = tx
            .query_row(
                "SELECT id,kind,payload,attempts FROM memory_worker_jobs
                 WHERE kind=?2 AND ((state='pending' AND available_at<=?1)
                    OR (state='running' AND lease_until IS NOT NULL AND lease_until<?1))
                 ORDER BY id LIMIT 1",
                params![now_string, kind.as_str()],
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

    fn execute_job(
        &mut self,
        job: &ClaimedJob,
        extra_scan_dirs: &[std::path::PathBuf],
        require_nonempty_corpus: bool,
    ) -> std::io::Result<()> {
        match job.kind {
            WorkerJobKind::ErasureCleanup => {
                self.execute_erasure_cleanup(&job.payload, extra_scan_dirs, require_nonempty_corpus)
            }
            // Unreachable through worker_pass, which only claims erasure jobs;
            // extraction is executed exclusively by the host-driven pass.
            WorkerJobKind::Extraction => Err(Error::new(
                ErrorKind::InvalidInput,
                "memory extraction requires the host-driven extraction pass",
            )),
        }
    }

    /// Remove the derived Markdown occupant for a tombstoned identity. The
    /// database transaction already erased content; this job clears the file
    /// view so no partial content survives a publication failure. Idempotent:
    /// a missing file is the desired end state.
    fn execute_erasure_cleanup(
        &mut self,
        payload: &str,
        extra_scan_dirs: &[std::path::PathBuf],
        require_nonempty_corpus: bool,
    ) -> std::io::Result<()> {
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
        management::erase_derived_topic_file(self.directory(), &payload.slug)?;
        self.scan_prose_derivations(&payload.memory_id, extra_scan_dirs, require_nonempty_corpus)
    }

    /// Scan prose derivations — session notes and summaries — for verbatim
    /// copies of the deleted content and redact matching spans in place.
    /// Content-overlap is the only attribution these channels have: nothing
    /// records which memory a note sentence came from, but a span that
    /// byte-matches a distinctive fragment of the deleted content IS the
    /// copy, whatever wrote it. Runs after the file erase so a replayed job
    /// that already cleared the view still converges the scan; replay safety
    /// comes from redaction idempotence (the marker never matches). The
    /// shingle rows are permanent erasure state, exactly like the exclusion
    /// hashes: prompt-assembly projection of compaction summaries needs them
    /// for as long as a summary quoting the deleted memory can be injected,
    /// which is potentially forever. Scan completion therefore no longer
    /// consumes them — the reversal of the original completion-consumption
    /// doctrine is recorded in docs/decisions.md.
    fn scan_prose_derivations(
        &mut self,
        memory_id: &str,
        extra_scan_dirs: &[std::path::PathBuf],
        require_nonempty_corpus: bool,
    ) -> std::io::Result<()> {
        // The scan reads the RAW staged rows — never the coverage-sheltered
        // active set the projection uses. The scan is a one-shot derivation
        // cleanup: copies it redacts are records of the past, and a span
        // byte-identical to live attested content in a pre-existing note is
        // still a copy the deletion means to erase (the live fact remains
        // fully readable in the surviving memory itself). Sheltering the
        // scan would recreate the mutable-coverage hole in its worst form:
        // dynamic coverage can reactivate a prompt projection turn by turn,
        // but it can never re-run a completed one-shot scan, so a cover
        // edited away after the scan would leak the file copies forever.
        let hashes: std::collections::HashSet<String> = {
            let mut statement = self
                .connection
                .prepare("SELECT hash FROM memory_erasure_shingles WHERE memory_id=?1")
                .map_err(store::database_error)?;
            statement
                .query_map([memory_id], |row| row.get::<_, String>(0))
                .map_err(store::database_error)?
                .collect::<Result<std::collections::HashSet<_>, _>>()
                .map_err(store::database_error)?
        };
        if hashes.is_empty() {
            return Ok(());
        }
        // The corpus is the union of the store's own session notes and any
        // additional directories the host supplies. The union matters for
        // the user-level store: it has no session notes of its own because
        // sessions belong to workspaces, so without the extras an erasure
        // there would scan nothing at all. Missing directories contribute
        // nothing (there is simply nothing to scan); a directory that
        // exists but cannot be enumerated is a coverage gap, never a skip —
        // completing the job on zero or partial coverage would finalize an
        // erasure that never ran, leaving verbatim copies permanently in
        // place. Coverage gaps fail the job
        // after the healthy files are scanned: retry covers the transient
        // cases, and a permanently broken corpus dead-letters loudly
        // instead of completing silently.
        let mut scan_dirs = vec![self.directory().join("sessions")];
        scan_dirs.extend(extra_scan_dirs.iter().cloned());
        let mut seen_dirs = std::collections::HashSet::new();
        scan_dirs.retain(|dir| seen_dirs.insert(dir.clone()));
        let mut coverage_gap = false;
        let mut paths: Vec<std::path::PathBuf> = Vec::new();
        for scan_dir in &scan_dirs {
            match std::fs::read_dir(scan_dir) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry) => paths.push(entry.path()),
                            Err(error) => {
                                coverage_gap = true;
                                tracing::warn!(
                                    path = %scan_dir.display(),
                                    error = %error,
                                    "memory erasure could not enumerate a session note"
                                );
                            }
                        }
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    coverage_gap = true;
                    tracing::warn!(
                        path = %scan_dir.display(),
                        error = %error,
                        "memory erasure could not enumerate a session directory"
                    );
                }
            }
        }
        if paths.is_empty() {
            if coverage_gap {
                return Err(Error::other(
                    "memory erasure scanned nothing because its session directories could not be enumerated",
                ));
            }
            if require_nonempty_corpus {
                // The host asserts copies can exist beyond the store's own
                // sessions directory, yet nothing anywhere scanned:
                // completing now finalizes an erasure that never ran.
                return Err(Error::other(
                    "memory erasure scanned nothing while copies may exist outside the scanned corpus",
                ));
            }
            // Permanent shingles: completion consumes nothing — the rows are
            // erasure state like the exclusion hashes, replay safety comes
            // from redaction idempotence, and the compaction-summary
            // projection needs them for as long as a quoting summary lives.
            return Ok(());
        }
        // ULID filenames sort in creation order; scanning newest-first makes
        // the file cap cover the most likely carriers of a recent deletion.
        paths.sort_by_key(|path| {
            std::cmp::Reverse(path.file_name().map(|name| name.to_os_string()))
        });
        let mut scanned = 0usize;
        for path in paths {
            if scanned >= MAX_SCAN_FILES {
                // The cap is coverage-bounding, not per-pass paging: files
                // beyond it are never scanned because the erasure job is
                // one-shot per deletion. The bound exists so one erasure job
                // cannot scan an unbounded notes fleet in a single worker
                // pass; 4,096 newest files covers any realistic fleet, and
                // the operator's primitive for the residue is deleting the
                // affected session file. The surviving shingles still
                // redact verbatim copies of this memory at prompt-assembly
                // projection even in unscanned files' content that reaches a
                // compaction summary — the projection is the second line.
                break;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    // The note vanished between enumeration and scan — a
                    // concurrent cleanup, never a coverage gap.
                    continue;
                }
                Err(error) => {
                    coverage_gap = true;
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "memory erasure could not inspect a session note"
                    );
                    continue;
                }
            };
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                continue;
            }
            if metadata.len() > super::erasure::MAX_SCAN_FILE_BYTES {
                // An externally grown file beyond the scan budget is a
                // documented exclusion, not a coverage gap: partial redaction
                // is worse than none, and the operator's erasure primitive
                // for it is deleting the run's session file.
                tracing::warn!(
                    path = %path.display(),
                    "memory erasure skipped an oversized session note"
                );
                continue;
            }
            scanned += 1;
            // One file's failure must never abort the scan of its healthy
            // siblings — failing the whole pass here used to dead-letter
            // erasure entirely and leave copies everywhere. The distinction
            // is permanence: invalid UTF-8 is binary content that can never
            // be scanned as text — a documented exclusion like the oversized
            // file, never worth a retry — while IO errors and rewrite
            // contention are coverage gaps: the copy may be scannable next
            // pass, so the job fails after the scan and retries, dead-
            // lettering loudly if the gap never heals. Shingles are permanent
            // erasure state: a retried scan finds them intact and converges byte-identically.
            if let Err(error) = scan_redact_file(&path, memory_id, &hashes) {
                if error.kind() == ErrorKind::InvalidData {
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "memory erasure skipped a session note that is not text"
                    );
                } else {
                    coverage_gap = true;
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "memory erasure could not scan a session note"
                    );
                }
            }
        }

        if coverage_gap {
            return Err(Error::other(
                "memory erasure finished with unscanned session files; the job retries so the copies they may hold are not finalized in place",
            ));
        }
        Ok(())
    }

    pub(crate) fn complete_job(&mut self, id: i64, attempts: u32) -> std::io::Result<bool> {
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

    /// Failure that retrying cannot fix: corrupt payloads, missing runs,
    /// withdrawn consent. Dead-letters immediately rather than spending the
    /// backoff budget on work that can never succeed.
    pub(crate) fn fail_job_permanent(
        &mut self,
        id: i64,
        attempts: u32,
        error: &Error,
    ) -> std::io::Result<()> {
        let mut reason = error.to_string();
        while reason.len() > 512 {
            reason.pop();
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        tx.execute(
            "UPDATE memory_worker_jobs SET state='dead',lease_until=NULL,last_error=?3 WHERE id=?1 AND attempts=?2 AND state='running'",
            params![id, attempts, reason],
        )
        .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        Ok(())
    }

    /// Return a claimed job to pending with a fixed short delay without an
    /// error. Used when the work is not ready yet — a run still in flight —
    /// so the failure backoff budget stays reserved for real failures. A job
    /// whose run never terminates dead-letters once it outlives its caller's
    /// patience bound instead of pinning the queue forever.
    pub(crate) fn requeue_job_not_ready(
        &mut self,
        id: i64,
        attempts: u32,
        delay: Duration,
    ) -> std::io::Result<()> {
        let retry_at = deadline(Utc::now(), delay);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        tx.execute(
            "UPDATE memory_worker_jobs SET state='pending',available_at=?3,lease_until=NULL WHERE id=?1 AND attempts=?2 AND state='running'",
            params![id, attempts, retry_at],
        )
        .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        Ok(())
    }

    /// When the job was first enqueued, RFC 3339. Dead-letter patience bounds
    /// compare against this so a not-ready loop cannot run forever.
    pub(crate) fn job_created_at(&mut self, id: i64) -> std::io::Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT created_at FROM memory_worker_jobs WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(store::database_error)
    }

    /// Operator-driven redrive of dead-lettered jobs after the obstruction
    /// that killed them is cleared. The attempt counter is never reset:
    /// completion and failure fence on its exact value, so a reset would let
    /// a worker stalled since before the redrive complete over a re-claimed
    /// job when the counters collide. A redriven job is therefore a second
    /// chance, not a fresh retry budget — it already spent its allowance, so
    /// the next failure settles it again (permanent failures settle
    /// immediately, exactly as before the redrive).
    pub fn redrive_dead_jobs(&mut self) -> std::io::Result<usize> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let changed = tx
            .execute(
                "UPDATE memory_worker_jobs SET state='pending',available_at=?1,lease_until=NULL WHERE state='dead'",
                [now_string()],
            )
            .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        Ok(changed)
    }

    pub(crate) fn fail_job(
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

pub(crate) struct ClaimedJob {
    pub(crate) id: i64,
    #[allow(dead_code)]
    pub(crate) kind: WorkerJobKind,
    pub(crate) payload: String,
    /// The attempt counter after claiming; fences completion and failure.
    pub(crate) attempts: u32,
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
