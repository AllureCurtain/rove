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
                "DROP TABLE memory_erasure_shingles; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=4;",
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
    // Shingles are staged in the tombstone transaction; the scan consumes them.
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
    // The scan consumes the shingles; a second pass has nothing to do and the
    // marker does not match itself, so redaction is idempotent.
    let remaining: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);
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
