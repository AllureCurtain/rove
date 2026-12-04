//! Durable worker queue regression tests: atomic enqueue, idempotent erasure,
//! crash-window redrive, lease fencing, backoff and dead letters.

use super::*;
use crate::memory::durable::{MemoryScope, MemoryType};
use crate::memory::management::ManagedMemoryTopicWrite;
use crate::memory::store::{MemoryStore, migrate_memory};

fn topic(slug: &str, content: &str) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: slug.into(),
        title: slug.replace('-', " "),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.8,
        description: "worker tests".into(),
        content: content.into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
        scope_session: None,
        scope_agent: None,
    }
}

fn initialized() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    migrate_memory(&directory, true).unwrap();
    crate::memory::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    (temp, directory)
}

fn job_rows(store: &MemoryStore) -> Vec<(String, String, u32)> {
    let mut statement = store
        .connection
        .prepare("SELECT idempotency_key, state, attempts FROM memory_worker_jobs ORDER BY id")
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

#[test]
fn deletion_enqueues_erasure_in_the_same_transaction_and_worker_erases_the_file() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("private", "Removable evidence"), true, None)
        .unwrap();
    assert!(directory.join("topics/private.md").exists());
    assert!(store.worker_status().unwrap().pending == 0);
    store.delete("private").unwrap();
    // The obligation is durable before any worker runs.
    assert_eq!(
        job_rows(&store),
        vec![(
            "erasure:".to_string() + &store.current("private").unwrap().unwrap().id,
            "pending".to_string(),
            0
        )]
    );
    // Inline materialization rewrote the file as a tombstone; cleanup removes it.
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 1);
    assert!(!directory.join("topics/private.md").exists());
    assert_eq!(store.worker_status().unwrap().pending, 0);
    // Replaying the pass is stable: nothing due, nothing recreated.
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 0);
    assert!(!directory.join("topics/private.md").exists());
}

#[test]
fn erasure_is_idempotent_across_a_crash_window_between_action_and_completion() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("private", "Removable evidence"), true, None)
        .unwrap();
    // Obstruct inline erasure so the worker obligation is what converges:
    // a foreign directory at the derived path is exactly what the durable
    // queue exists for. The operator then clears it before the pass runs.
    std::fs::remove_file(directory.join("topics/private.md")).unwrap();
    std::fs::create_dir(directory.join("topics/private.md")).unwrap();
    store.delete("private").unwrap();
    assert!(directory.join("topics/private.md").is_dir());
    std::fs::remove_dir(directory.join("topics/private.md")).unwrap();
    let report = store.worker_pass().unwrap();
    assert!(report.completed >= 1);
    assert!(!directory.join("topics/private.md").exists());
    assert_eq!(store.worker_status().unwrap().pending, 0);
    // Replaying the pass is stable: nothing due, nothing recreated.
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 0);
    assert!(!directory.join("topics/private.md").exists());
}

#[test]
fn expired_lease_is_reclaimed_but_a_live_lease_is_not() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("private", "Removable evidence"), true, None)
        .unwrap();
    store.delete("private").unwrap();
    // A peer claims the job with a live lease: the pass must not touch it.
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET state='running', attempts=1, lease_until='2999-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 0);
    assert_eq!(job_rows(&store)[0].1, "running");
    // The peer dies; once the lease expires the job is redriven exactly once.
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET lease_until='2000-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 1);
    let rows = job_rows(&store);
    assert_eq!(rows[0].1, "done");
    assert_eq!(rows[0].2, 2, "the re-claim increments the fencing counter");
}

#[test]
fn completion_requires_the_claimed_attempt_fence() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("private", "Removable evidence"), true, None)
        .unwrap();
    store.delete("private").unwrap();
    // Simulate: worker A claims (attempts 1), stalls past its lease; worker B
    // re-claims (attempts 2) and completes. A's late completion must be fenced.
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET state='running', attempts=2, lease_until='2999-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    assert!(
        !store.complete_job(1, 1).unwrap(),
        "stale attempt is fenced out"
    );
    assert!(
        !store
            .fail_job(1, 1, Utc::now(), &Error::other("late"))
            .unwrap()
    );
    assert!(store.complete_job(1, 2).unwrap());
}

#[test]
fn repeated_failure_is_retried_with_backoff_then_dead_lettered() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("private", "Removable evidence"), true, None)
        .unwrap();
    store.delete("private").unwrap();
    // A foreign directory occupies the derived path: erasure refuses recursion.
    // (Inline erasure already removed the file; the directory is what blocks
    // every subsequent attempt.)
    std::fs::create_dir(directory.join("topics/private.md")).unwrap();
    for cycle in 1..MAX_JOB_ATTEMPTS {
        // Each retry waits out its backoff; force availability for the test.
        store
            .connection
            .execute(
                "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
                [],
            )
            .unwrap();
        let report = store.worker_pass().unwrap();
        assert_eq!(report.retried, 1, "cycle {cycle} retries");
        assert_eq!(store.worker_status().unwrap().dead, 0);
    }
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
            [],
        )
        .unwrap();
    let report = store.worker_pass().unwrap();
    assert_eq!(report.dead_lettered, 1);
    assert_eq!(store.worker_status().unwrap().dead, 1);
    // Dead jobs are never retried, and the foreign directory survives.
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed + report.retried, 0);
    assert!(directory.join("topics/private.md").is_dir());
    let error: String = store
        .connection
        .query_row("SELECT last_error FROM memory_worker_jobs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(error.contains("foreign directory"));
}

#[test]
fn erasure_refuses_a_non_tombstone_target() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let record = store
        .write_user(topic("alive", "Confirmed evidence"), true, None)
        .unwrap();
    // Foreign or premature job: the target is live, not deleted.
    {
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        enqueue_worker_job_tx(
            &tx,
            WorkerJobKind::ErasureCleanup,
            "erasure:foreign",
            &serde_json::to_string(&ErasureCleanupPayload {
                memory_id: record.id.clone(),
                slug: record.slug.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let report = store.worker_pass().unwrap();
    assert_eq!(report.retried, 1);
    assert_eq!(report.completed, 0);
    // The live topic's derived file is never touched by a bogus erasure.
    let document = std::fs::read_to_string(directory.join("topics/alive.md")).unwrap();
    assert!(document.contains("Confirmed evidence"));
}

#[test]
fn erasure_of_a_missing_record_fails_closed() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    {
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        enqueue_worker_job_tx(
            &tx,
            WorkerJobKind::ErasureCleanup,
            "erasure:ghost",
            &serde_json::to_string(&ErasureCleanupPayload {
                memory_id: ulid::Ulid::new().to_string(),
                slug: "ghost".into(),
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let report = store.worker_pass().unwrap();
    assert_eq!(report.retried, 1);
    assert_eq!(report.completed, 0);
}

#[test]
fn worker_pass_never_claims_extraction_jobs() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    {
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        enqueue_worker_job_tx(&tx, WorkerJobKind::Extraction, "extraction:foreign", "{}").unwrap();
        tx.commit().unwrap();
    }
    // Extraction needs a model, which the deterministic worker pass cannot
    // provide: the job stays pending for the host-driven extraction pass.
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed + report.retried + report.dead_lettered, 0);
    assert_eq!(store.worker_status().unwrap().pending, 1);
    assert_eq!(store.worker_status().unwrap().dead, 0);
}

#[test]
fn migration_to_v5_preserves_grants_and_backfills_tombstone_erasure() {
    let (_temp, directory) = initialized();
    let grants_before;
    let epoch_before;
    {
        let mut store = MemoryStore::open(&directory).unwrap();
        store
            .write_user(topic("private", "Removable evidence"), true, None)
            .unwrap();
        store.delete("private").unwrap();
        store.worker_pass().unwrap();
        grants_before = store.permissions().unwrap();
        epoch_before = store.status().unwrap().epoch;
        // Roll the schema back to v4 as a fixture for the upgrade path.
        store
            .connection
            .execute_batch(
                "DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=4;",
            )
            .unwrap();
    }
    // Explicit apply performs the v4 -> v5 upgrade.
    let report = migrate_memory(&directory, true).unwrap();
    assert!(report.already_enabled);
    assert!(!report.schema_upgrade_required);
    let mut store = MemoryStore::open(&directory).unwrap();
    let grants_after = store.permissions().unwrap();
    assert_eq!(grants_before, grants_after);
    assert!(
        !grants_after.background_extraction,
        "new purposes default off in upgrades"
    );
    assert_eq!(store.status().unwrap().epoch, epoch_before);
    // The pre-existing tombstone owed erasure even though it was already done.
    let report = store.worker_pass().unwrap();
    assert!(report.completed <= 1);
    assert_eq!(store.worker_status().unwrap().pending, 0);
}

#[test]
fn worker_pass_drains_pending_views_before_jobs() {
    let (_temp, directory) = initialized();
    // Block view materialization so a view job stays durable.
    std::fs::create_dir_all(directory.join("topics")).unwrap();
    std::fs::create_dir(directory.join("topics/blocked.md")).unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("blocked", "Blocked view evidence"), true, None)
        .unwrap();
    assert!(store.status().unwrap().pending_views >= 1);
    std::fs::remove_dir(directory.join("topics/blocked.md")).unwrap();
    let report = store.worker_pass().unwrap();
    assert!(report.drained_views >= 1);
    assert_eq!(store.status().unwrap().pending_views, 0);
}

#[test]
fn worker_erasure_scan_redacts_verbatim_prose_and_preserves_unrelated_content() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    store
        .write_user(topic("private", content), true, None)
        .unwrap();
    // A session note quotes the memory verbatim inside unrelated prose.
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let note = format!(
        "# Session notes\n\n- decided: {content}\n- unrelated operational note stays intact\n"
    );
    std::fs::write(sessions.join("01JYZ000000000000000000000AA.md"), &note).unwrap();
    store.delete("private").unwrap();
    // Shingles are staged in the tombstone transaction; they are permanent
    // erasure state — the scan never consumes them.
    let staged: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(staged > 0);
    let report = store.worker_pass().unwrap();
    assert!(report.completed >= 1);
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap();
    assert!(
        redacted.contains(crate::memory::erasure::REDACTION_MARKER),
        "the verbatim span is redacted: {redacted}"
    );
    assert!(
        !redacted.contains("scales horizontally"),
        "the copied tail is covered: {redacted}"
    );
    assert!(
        redacted.contains("unrelated operational note stays intact"),
        "unrelated prose survives: {redacted}"
    );
    // Completion leaves the shingles in place — they are permanent erasure
    // state feeding the prompt-assembly projection — and the count is stable:
    // replaying the scan neither grows nor shrinks the set, and the marker
    // does not match itself, so redaction is idempotent.
    let remaining: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining, staged, "shingles persist verbatim");
    let before = redacted.clone();
    store.worker_pass().unwrap();
    assert_eq!(
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap(),
        before,
        "re-scanning is byte-stable"
    );
}

#[test]
fn worker_erasure_scan_leaves_non_echoing_prose_and_short_files_untouched() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            topic("private", "Use the Aurora database for every service in this workspace because it scales horizontally across regions"),
            true,
            None,
        )
        .unwrap();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    // A paraphrase shares vocabulary but no 64-byte window: it must survive.
    let paraphrase = "# Notes\n\nthe database should be Aurora, it scales well\n";
    std::fs::write(sessions.join("01JYZ000000000000000000000AB.md"), paraphrase).unwrap();
    store.delete("private").unwrap();
    store.worker_pass().unwrap();
    assert_eq!(
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AB.md")).unwrap(),
        paraphrase,
        "paraphrases are out of scope by design"
    );
}

#[test]
fn one_unreadable_note_never_aborts_erasure_of_the_healthy_ones() {
    // Regression: a non-UTF-8 note used to fail the whole erasure job, which
    // retried to dead-letter and left the verbatim copy in every healthy
    // file unredacted forever.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    store
        .write_user(topic("private", content), true, None)
        .unwrap();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("01JYZ000000000000000000000AA.md"),
        format!("# notes\n\n- {content}\n"),
    )
    .unwrap();
    // Invalid UTF-8 in a .md file: read_to_string errors, and the error must
    // not propagate past this one file.
    std::fs::write(
        sessions.join("01JYZ000000000000000000000ZZ.md"),
        [0xff, 0xfe, 0x41, 0x42],
    )
    .unwrap();
    store.delete("private").unwrap();
    let report = store.worker_pass().unwrap();
    assert!(
        report.completed >= 1,
        "the job completes despite the unreadable note: {report:?}"
    );
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap();
    assert!(
        redacted.contains(crate::memory::erasure::REDACTION_MARKER),
        "the healthy file is still redacted: {redacted}"
    );
    let remaining: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        remaining > 0,
        "the scan completes instead of dead-lettering on binary content — and permanent shingles persist"
    );
    // The binary file itself is untouched — it cannot be scanned as text.
    assert_eq!(
        std::fs::read(sessions.join("01JYZ000000000000000000000ZZ.md")).unwrap(),
        vec![0xff, 0xfe, 0x41, 0x42]
    );
}

#[test]
fn a_full_verbatim_copy_loses_its_tail_words_too() {
    // Regression: generation windows only started at stride multiples, so
    // the content's trailing bytes were covered by no hash and a complete
    // copy kept its tail words verbatim. The end-aligned window must close
    // the tail. The fixture is shaped deterministically: 100 bytes of
    // filler end with a space at byte 99, so pre-fix coverage stops exactly
    // at byte 96 (the last stride window end) and the tail after byte 100
    // survives — the exact gap the blind review reproduced.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let mut content = String::new();
    while content.len() < 100 {
        content.push_str("aaaa ");
    }
    assert_eq!(content.len() % 5, 0);
    assert!(content.len() >= 100);
    content.push_str("tailword uniquezz");
    store
        .write_user(topic("private", &content), true, None)
        .unwrap();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("01JYZ000000000000000000000AA.md"),
        format!("# notes\n\n{content}\n"),
    )
    .unwrap();
    store.delete("private").unwrap();
    store.worker_pass().unwrap();
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap();
    assert!(
        !redacted.contains("uniquezz"),
        "the copy tail must not survive verbatim: {redacted}"
    );
    assert!(
        redacted.contains(crate::memory::erasure::REDACTION_MARKER),
        "the copy is redacted: {redacted}"
    );
}

#[test]
fn unenumerable_scan_directories_fail_the_job_instead_of_completing_empty() {
    // Regression: directory enumeration errors were skipped with a warning,
    // so a sessions directory the scan could not read completed the job on
    // zero coverage — the verbatim copies it held survived permanently with
    // the shingles consumed. Coverage gaps must fail the job after the
    // healthy scan: retry heals transient errors, and a permanent gap
    // dead-letters loudly with last_error instead of finalizing an erasure
    // that never ran. The fixture makes the store's own sessions path a
    // regular file — ENOTDIR is portable across platforms and CI users,
    // unlike chmod-based permission tricks.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    store
        .write_user(topic("private", content), true, None)
        .unwrap();
    // The copy itself lives in a healthy extra scan dir; the store's own
    // sessions path is the broken one.
    let healthy = directory.join("healthy-sessions");
    std::fs::create_dir_all(&healthy).unwrap();
    let copy_path = healthy.join("01JYZ000000000000000000000AA.md");
    std::fs::write(&copy_path, format!("# notes\n\n- {content}\n")).unwrap();
    let broken = directory.join("sessions");
    std::fs::write(&broken, "not a directory").unwrap();
    store.delete("private").unwrap();
    let report = store
        .worker_pass_scanning(std::slice::from_ref(&healthy))
        .unwrap();
    assert_eq!(
        report.completed, 0,
        "the job must not complete on a broken corpus: {report:?}"
    );
    assert_eq!(report.retried, 1, "the coverage gap retries: {report:?}");
    // The failure is recorded with its reason so the operator sees WHY the
    // erasure stalled, and the shingles survive for the next attempt.
    let last_error: String = store
        .connection
        .query_row(
            "SELECT last_error FROM memory_worker_jobs WHERE state='pending'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        last_error.contains("unscanned session files") || last_error.contains("scanned nothing"),
        "the failure reason names the coverage gap: {last_error}"
    );
    let shingles: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(shingles > 0, "a gap never drops the permanent shingles");
    // Copy intact in the healthy dir because the scan bailed before
    // scanning it? No — the scan runs BEFORE the completion decision, so
    // the healthy copy IS redacted even though the job fails: failing early
    // is the behavior this test forbids.
    let scanned = std::fs::read_to_string(&copy_path).unwrap();
    assert!(
        scanned.contains(crate::memory::erasure::REDACTION_MARKER),
        "healthy files are redacted before the coverage failure is reported: {scanned}"
    );
    // Heal the directory and force the retry due: the job then completes,
    // the copy redacts, and the permanent shingles stay in place.
    std::fs::remove_file(&broken).unwrap();
    std::fs::create_dir_all(&broken).unwrap();
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='1970-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    let healed = store
        .worker_pass_scanning(std::slice::from_ref(&healthy))
        .unwrap();
    assert_eq!(
        healed.completed, 1,
        "the healed corpus completes: {healed:?}"
    );
    let remaining: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        remaining > 0,
        "completion leaves the permanent shingles in place"
    );
}

#[test]
fn partial_corpus_never_completes_before_a_fleet_scan() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    store
        .write_user(topic("private", content), true, None)
        .unwrap();
    store.delete("private").unwrap();
    let report = store
        .worker_pass_scanning_coverage(&[], ErasureCoverage::Partial)
        .unwrap();
    assert_eq!(report.completed, 0, "no vacuous completion: {report:?}");
    assert_eq!(report.remaining, 1);
    assert_eq!(report.retried, 0);
    let shingles: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        shingles > 0,
        "the shingles survive for the corpus-carrying pass"
    );
    // Redrive the same pass with a healthy corpus: the job completes.
    let healthy = directory.join("healthy-sessions");
    std::fs::create_dir_all(&healthy).unwrap();
    std::fs::write(
        healthy.join("01JYZ000000000000000000000AA.md"),
        format!("# notes\n\n- {content}\n"),
    )
    .unwrap();
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='1970-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    let partial = store
        .worker_pass_scanning_coverage(std::slice::from_ref(&healthy), ErasureCoverage::Partial)
        .unwrap();
    assert_eq!(partial.completed, 0);
    assert_eq!(partial.remaining, 1);
    let attempts: u32 = store
        .connection
        .query_row("SELECT attempts FROM memory_worker_jobs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(
        attempts, 0,
        "partial hosts must not exhaust the finalizer's attempts"
    );
    // Another workspace was unavailable to the partial host.
    let other = directory.join("other-sessions");
    std::fs::create_dir_all(&other).unwrap();
    let other_note = other.join("01JYZ000000000000000000000AB.md");
    std::fs::write(&other_note, content).unwrap();
    store
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='1970-01-01T00:00:00.000000000Z'",
            [],
        )
        .unwrap();
    let completed = store
        .worker_pass_scanning_coverage(&[healthy.clone(), other], ErasureCoverage::Complete)
        .unwrap();
    assert_eq!(completed.completed, 1);
    assert!(
        !std::fs::read_to_string(other_note)
            .unwrap()
            .contains(content)
    );
    let redacted =
        std::fs::read_to_string(healthy.join("01JYZ000000000000000000000AA.md")).unwrap();
    assert!(redacted.contains(crate::memory::erasure::REDACTION_MARKER));
}

#[test]
fn repeated_coverage_gaps_dead_letter_with_the_scan_gap_recorded() {
    // A permanently unenumerable corpus must settle loudly: dead-lettered
    // with the coverage-gap reason in last_error, never completed — the
    // operator-facing signal that erasure did NOT happen is the whole point
    // of failing the job.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "Use the Aurora database for every service in this workspace because it scales horizontally across regions";
    store
        .write_user(topic("private", content), true, None)
        .unwrap();
    std::fs::write(directory.join("sessions"), "not a directory").unwrap();
    store.delete("private").unwrap();
    for cycle in 1..MAX_JOB_ATTEMPTS {
        let report = store.worker_pass().unwrap();
        assert_eq!(report.completed, 0);
        assert_eq!(report.dead_lettered, 0, "cycle {cycle} still retries");
        assert_eq!(report.retried, 1);
        store
            .connection
            .execute(
                "UPDATE memory_worker_jobs SET available_at='1970-01-01T00:00:00.000000000Z'",
                [],
            )
            .unwrap();
    }
    let final_pass = store.worker_pass().unwrap();
    assert_eq!(final_pass.dead_lettered, 1);
    let (state, last_error): (String, String) = store
        .connection
        .query_row(
            "SELECT state,last_error FROM memory_worker_jobs",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "dead");
    assert!(
        last_error.contains("scanned nothing"),
        "the dead letter records the coverage gap: {last_error}"
    );
}

#[test]
fn cjk_fragment_copies_redact_through_the_boundary_margin() {
    // Regression: generation windows only match fully inside a copied
    // fragment, so up to SHINGLE_STRIDE-1 normalized bytes at each fragment
    // edge matched nothing — and with every CJK glyph a snap boundary,
    // nothing recovered them. The boundary-script margin must cover the
    // fragment end to end. 50 source characters, a contiguous 32-character
    // fragment embedded in a note: pre-fix, 11 of the 32 characters
    // survived verbatim.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content: String =
        "数据库连接池上限必须保持为三十二个连接因为生产环境的并发模型需要双人复核每一个变更才能合并发布上线".to_string();
    assert!(content.chars().count() >= 8 + 32);
    store
        .write_user(topic("private", &content), true, None)
        .unwrap();
    let fragment: String = content.chars().skip(8).take(32).collect();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("01JYZ000000000000000000000AA.md"),
        format!("要点摘录 {fragment} 归档"),
    )
    .unwrap();
    store.delete("private").unwrap();
    let report = store.worker_pass().unwrap();
    assert_eq!(report.completed, 1);
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap();
    for piece in fragment.chars().collect::<Vec<_>>().chunks(8) {
        let piece: String = piece.iter().collect();
        assert!(
            !redacted.contains(&piece),
            "no fragment piece survives verbatim — {piece:?} in {redacted}"
        );
    }
    assert!(redacted.contains(crate::memory::erasure::REDACTION_MARKER));
}

#[test]
fn spaceless_script_prose_is_not_wholesale_redacted_for_one_copy() {
    // Regression: word snapping treated an entire CJK note as one word, so
    // a single embedded verbatim copy redacted the whole file. Spaceless
    // scripts snap per character instead.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    // 64+ bytes of CJK so the copy contains generation windows.
    let content: String = "数据库连接池上限应该保持为三十二个连接而不是默认值".repeat(3);
    assert!(content.len() >= 64);
    store
        .write_user(topic("private", &content), true, None)
        .unwrap();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let unrelated = "会议记录：下周评审发布流程与灰度策略。";
    let note = format!("{unrelated}{content}");
    std::fs::write(sessions.join("01JYZ000000000000000000000AA.md"), &note).unwrap();
    store.delete("private").unwrap();
    store.worker_pass().unwrap();
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000AA.md")).unwrap();
    assert!(
        redacted.contains(crate::memory::erasure::REDACTION_MARKER),
        "the verbatim copy is redacted: {redacted}"
    );
    assert!(
        redacted.contains("会议记录"),
        "unrelated CJK prose must survive: {redacted}"
    );
}

#[test]
fn the_shingle_cap_covers_the_newest_revision_not_the_oldest() {
    // Regression: deletion shingled revisions in primary-key (oldest-first)
    // order, so the cap of 2048 was consumed by superseded revisions and the
    // newest — most quoted — content went uncovered. Two 64 KiB revisions
    // saturate the cap; the second revision's distinctive head must still be
    // shingled.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    // Varied filler: periodic content has few distinct windows because
    // stride windows repeat, which would never saturate the cap.
    let filler = |salt: usize| -> String {
        let mut content = String::new();
        let mut index = salt;
        while content.len() < 65_000 {
            content.push_str(&format!("w{index:08x} "));
            index = index.wrapping_mul(1103515245).wrapping_add(12345) & 0x7fffffff;
        }
        content.truncate(65_000);
        content
    };
    let first = store
        .write_user(topic("saturated", &filler(1)), true, None)
        .unwrap();
    store
        .write_user(
            topic("saturated", &filler(2)),
            false,
            Some(&first.updated_at),
        )
        .unwrap();
    store.delete("saturated").unwrap();
    let staged: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        staged >= super::super::erasure::MAX_SHINGLES_PER_MEMORY as i64,
        "the cap saturates: {staged}"
    );
    // The newest revision's windows survive the cap; the oldest's do not.
    let newest_hashes: std::collections::HashSet<String> =
        super::super::erasure::shingle_hashes(&filler(2))
            .into_iter()
            .collect();
    let oldest_hashes: std::collections::HashSet<String> =
        super::super::erasure::shingle_hashes(&filler(1))
            .into_iter()
            .collect();
    let probe = |hashes: &std::collections::HashSet<String>| -> i64 {
        let mut count = 0;
        for hash in hashes {
            let present: i64 = store
                .connection
                .query_row(
                    "SELECT count(*) FROM memory_erasure_shingles WHERE hash=?1",
                    [hash],
                    |row| row.get(0),
                )
                .unwrap();
            count += present;
        }
        count
    };
    // Correct post-fix geometry: the newest revision fits ENTIRELY under
    // the cap (its window count is below 2048), so it must be covered
    // completely, and the oldest revision only gets what spills over.
    // Pre-fix ordering inverted this exactly: the oldest filled the cap
    // first and the newest survived only as spillover.
    let newest_covered = probe(&newest_hashes);
    let oldest_covered = probe(&oldest_hashes);
    assert!(
        newest_covered as usize >= newest_hashes.len().saturating_sub(1),
        "the newest revision is covered completely: {newest_covered} of {}",
        newest_hashes.len()
    );
    assert!(
        oldest_covered * 4 < newest_covered,
        "the oldest revision gets spillover only: {oldest_covered} vs {newest_covered}"
    );
}

#[test]
fn user_store_erasure_scans_the_workspace_session_dirs_the_host_supplies() {
    // Regression: the prose scan covered only the store's own sessions
    // directory. The user-level store has no sessions of its own — sessions
    // belong to workspaces — so deleting a global memory redacted nothing
    // anywhere, silently voiding the documented erasure guarantee. The host
    // supplies workspace session directories as extra corpus.
    let (temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "global fact: the fleet gateway uses aurorasaurus replication ".repeat(3);
    store
        .write_user(topic("global-fact", &content), true, None)
        .unwrap();

    // The user store's own sessions directory stays empty; the copies live
    // in two workspace session directories the host knows about.
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let workspace_a = temp.path().join("workspace-a-memory").join("sessions");
    let workspace_b = temp.path().join("workspace-b-memory").join("sessions");
    std::fs::create_dir_all(&workspace_a).unwrap();
    std::fs::create_dir_all(&workspace_b).unwrap();
    std::fs::write(
        workspace_a.join("01JYZ000000000000000000000AA.md"),
        format!("# notes\n\n{content}\n"),
    )
    .unwrap();
    std::fs::write(
        workspace_b.join("01JYZ000000000000000000000BB.md"),
        format!("# notes\n\n{content}\n"),
    )
    .unwrap();
    // One workspace directory is missing entirely; it must neither fail the
    // job nor shield the others.
    let workspace_missing = temp.path().join("workspace-gone-memory").join("sessions");

    store.delete("global-fact").unwrap();
    let report = store
        .worker_pass_scanning(&[
            workspace_a.clone(),
            workspace_missing.clone(),
            workspace_b.clone(),
        ])
        .unwrap();
    assert_eq!(report.completed, 1);
    for path in [
        workspace_a.join("01JYZ000000000000000000000AA.md"),
        workspace_b.join("01JYZ000000000000000000000BB.md"),
    ] {
        let redacted = std::fs::read_to_string(&path).unwrap();
        assert!(
            !redacted.contains("aurorasaurus"),
            "the copy must not survive in any scanned workspace: {redacted}"
        );
        assert!(redacted.contains(crate::memory::erasure::REDACTION_MARKER));
    }
}

#[test]
fn the_scan_redacts_copies_even_while_a_live_memory_shelters_them() {
    // The scan reads the raw staged rows, never the coverage-sheltered
    // active set: it is a one-shot derivation cleanup, and sheltering it
    // would leak the file copies forever once the covering memory is edited
    // away — dynamic coverage can reactivate a projection turn by turn, but
    // nothing re-runs a completed scan. The live fact itself stays readable
    // in its own memory; what redacts is the pre-existing COPY.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let shared = "use the aurora database for every service in this workspace because it scales horizontally across regions";
    let victim_text = format!("{shared}, and replication lag must stay under one second");
    let survivor_text = format!("{shared}, with automated failover across availability zones");
    store
        .write_user(topic("victim", &victim_text), true, None)
        .unwrap();
    store
        .write_user(topic("survivor", &survivor_text), true, None)
        .unwrap();
    let sessions = directory.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(
        sessions.join("01JYZ000000000000000000000BB.md"),
        format!("# notes\n\nWe decided: {victim_text}.\n"),
    )
    .unwrap();
    store.delete("victim").unwrap();
    // The projection shelters the survivor's own text — the scan must not.
    let projected = crate::memory::invalidation::load_erasure_shingles_for_test(&store);
    assert!(
        crate::memory::erasure::find_redaction_spans(&survivor_text, &projected).is_empty(),
        "the projection shelters the live attestation"
    );
    store.worker_pass().unwrap();
    let redacted =
        std::fs::read_to_string(sessions.join("01JYZ000000000000000000000BB.md")).unwrap();
    assert!(
        redacted.contains(crate::memory::erasure::REDACTION_MARKER),
        "the scan redacts the copy despite the shelter: {redacted}"
    );
    assert!(
        !redacted.contains("scales horizontally"),
        "the copied span is gone from the note: {redacted}"
    );
}
