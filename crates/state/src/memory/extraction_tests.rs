//! Background extraction regression tests: forward-only scanning, verbatim
//! evidence admission, grant fencing, dedup defenses and crash-safe replay.

use std::io::{Error, ErrorKind};

use super::*;
use crate::memory::permissions;
use crate::memory::store::{MemoryStore, migrate_memory};
use crate::state::store::{RunHandle, StateStore};
use rove_core::history::HistoryItem;
use rove_foundation::types::{JobId, SessionId};
use rove_models::Message;

struct Fixture {
    _temp: tempfile::TempDir,
    workspace: Workspace,
    store: StateStore,
    memory_directory: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let store = StateStore::new(&workspace.state_dir);
        let memory_directory = workspace.state_dir.join("memory");
        migrate_memory(&memory_directory, true).unwrap();
        Self {
            _temp: temp,
            workspace,
            store,
            memory_directory,
        }
    }

    /// Grant exactly the two purposes extraction needs, nothing else.
    fn grant_extraction(&self) {
        permissions::set_permissions(
            &self.memory_directory,
            0,
            false,
            false,
            true,
            None,
            Some(true),
        )
        .unwrap();
    }

    fn index(&self) -> StateIndex {
        StateIndex::new(&self.workspace.state_dir)
    }

    fn memory(&self) -> MemoryStore {
        MemoryStore::open(&self.memory_directory).unwrap()
    }

    /// Grant extraction and seed the forward-only consent watermark. Runs
    /// must be created AFTER this call or the scan never sees them — that
    /// ordering is the consent contract, not a test convenience.
    fn grant_and_seed(&self) -> MemoryStore {
        self.grant_extraction();
        let mut memory = self.memory();
        memory.scan_for_extraction(&self.index()).unwrap();
        memory
    }

    /// One run with the given user/assistant messages, optionally terminated.
    fn run(&self, messages: &[&str], terminal: bool) -> RunHandle {
        let run = self
            .store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        for text in messages {
            run.trace_writer
                .append_history(&HistoryItem::Message(Message::user(*text)))
                .unwrap();
        }
        if terminal {
            self.store
                .index
                .record_report(
                    run.run_id,
                    &run.run_dir.join("report.json"),
                    "success",
                    "final",
                )
                .unwrap();
        }
        run
    }
}

/// A canned model: inspect the prompt, answer with one candidate whose
/// fragment copies `fragment_of_message` bytes verbatim from that message.
fn canned_model(
    slug: &'static str,
    content: &'static str,
    message_index: usize,
    fragment_of_message: impl Fn(&str) -> String + 'static,
) -> impl FnMut(&ExtractionPrompt) -> std::io::Result<String> {
    move |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[message_index];
        let fragment = fragment_of_message(&message.text);
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"{slug}\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"{content}\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {}}}]}}]}}",
            message.source_ref,
            serde_json::to_string(&fragment).unwrap()
        ))
    }
}

#[test]
fn scan_is_forward_only_and_never_sweeps_history_retrospectively() {
    let fixture = Fixture::new();
    // Two terminal runs exist before extraction is ever enabled.
    fixture.run(&["Aurora before consent"], true);
    fixture.run(&["Aurora also before consent"], true);
    fixture.grant_extraction();
    let mut memory = fixture.memory();
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(report.enqueued, 0, "pre-consent history is never swept");
    assert_eq!(report.scanned, 0);
    // New terminal work after the seed is enqueued incrementally.
    let run = fixture.run(&["Aurora after consent"], true);
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(report.enqueued, 1);
    // Idempotent: rescanning enqueues nothing further.
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(report.enqueued, 0);
    let key: String = memory
        .connection
        .query_row(
            "SELECT idempotency_key FROM memory_worker_jobs",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(key, format!("extraction:{}", run.run_id));
}

#[test]
fn scan_cursor_halts_at_in_flight_runs_and_catches_up_after_termination() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    // Older terminal run, then an in-flight blocker, then a newer terminal run.
    let old = fixture.run(&["Aurora old terminal"], true);
    let blocker = fixture.run(&["Aurora still running"], false);
    // Force identifier order: blocker must sort between old and new.
    assert!(old.run_id.to_string() < blocker.run_id.to_string());
    let new = fixture.run(&["Aurora new terminal"], true);
    assert!(blocker.run_id.to_string() < new.run_id.to_string());
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(
        report.enqueued, 2,
        "both terminal runs enqueue despite the blocker"
    );
    assert_eq!(report.in_flight, 1);
    let cursor: String = memory
        .connection
        .query_row(
            "SELECT position FROM memory_worker_cursors WHERE name='extraction-scan'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        cursor,
        old.run_id.to_string(),
        "the cursor halts at the blocker"
    );
    // Once the blocker terminates, the cursor catches up through the gap in
    // one pass, with dedup making the already-enqueued rows free.
    fixture
        .store
        .index
        .record_report(
            blocker.run_id,
            &blocker.run_dir.join("report.json"),
            "success",
            "final",
        )
        .unwrap();
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(
        report.enqueued, 1,
        "only the blocker itself is newly enqueued"
    );
    let cursor: String = memory
        .connection
        .query_row(
            "SELECT position FROM memory_worker_cursors WHERE name='extraction-scan'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, new.run_id.to_string());
}

#[test]
fn verbatim_fragment_commits_a_candidate_with_verified_evidence() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    let run = fixture.run(
        &["I prefer PostgreSQL over MySQL for every service here"],
        true,
    );
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model = canned_model(
        "prefers-postgres",
        "The user prefers PostgreSQL over MySQL.",
        0,
        |text| text[..20.min(text.len())].to_string(),
    );
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 1);
    let record = memory.read("prefers-postgres").unwrap().unwrap();
    assert_eq!(
        record.status,
        crate::memory::admission::MemoryStatus::Candidate
    );
    assert_eq!(record.source, "extraction");
    assert_eq!(
        record.source_ref.as_deref(),
        Some(format!("extraction:{}:prefers-postgres", run.run_id).as_str())
    );
    assert_eq!(record.evidence_links.len(), 1);
    // The job is done; a second pass is a no-op.
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.completed, 0);
    assert_eq!(report.committed_candidates, 0);
}

#[test]
fn forged_and_paraphrased_fragments_are_skipped_without_failing_the_job() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    // The fragment is a paraphrase: lowercase 'postgresql' never appears.
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"forged\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"Forged content\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": \"postgresql\"}}]}}]}}",
            message.source_ref
        ))
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
    assert!(memory.read("forged").unwrap().is_none());
}

#[test]
fn repeated_fragments_attest_no_single_window() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["yes yes yes"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model = canned_model("ambiguous", "The user said yes.", 0, |_| "yes".to_string());
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
}

#[test]
fn malformed_model_output_is_retried_then_dead_lettered() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["Aurora evidence"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model = |_prompt: &ExtractionPrompt| Ok("not json at all".to_string());
    for cycle in 1..crate::memory::worker::MAX_JOB_ATTEMPTS {
        memory
            .connection
            .execute(
                "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
                [],
            )
            .unwrap();
        let report = memory
            .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
            .unwrap();
        assert_eq!(report.retried, 1, "cycle {cycle} retries");
    }
    memory
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
            [],
        )
        .unwrap();
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.dead_lettered, 1);
    assert!(memory.read("anything").unwrap().is_none());
}

#[test]
fn extraction_requires_the_grant_and_revocation_cancels_uncommitted_work() {
    let fixture = Fixture::new();
    fixture.run(&["Aurora evidence"], true);
    // No grant: the scan is a no-op.
    let mut memory = fixture.memory();
    let report = memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(report.enqueued + report.scanned, 0);
    // Grant through the same handle: a second store would block on the
    // cross-process barrier this one holds for its lifetime.
    memory
        .set_permissions(0, false, false, true, None, Some(true))
        .unwrap();
    memory.scan_for_extraction(&fixture.index()).unwrap();
    memory.scan_for_extraction(&fixture.index()).unwrap();
    // The run predates consent: the forward-only watermark skips it.
    assert_eq!(memory.worker_status().unwrap().pending, 0);
    // A post-consent run is what the revocation below actually cancels.
    fixture.run(&["Aurora after consent"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    assert_eq!(memory.worker_status().unwrap().pending, 1);
    // Revoking extraction deletes the pending obligation in the same
    // transaction as the permission write.
    let current = memory.permissions().unwrap();
    memory
        .set_permissions(
            current.revision,
            false,
            false,
            true,
            Some(false),
            Some(false),
        )
        .unwrap();
    assert_eq!(memory.worker_status().unwrap().pending, 0);
    // Even a manually re-created row dead-letters at execution time without
    // ever invoking the model.
    {
        use rusqlite::TransactionBehavior;
        let tx = memory
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        crate::memory::worker::enqueue_worker_job_tx(
            &tx,
            crate::memory::worker::WorkerJobKind::Extraction,
            "extraction:manual",
            &serde_json::to_string(&ExtractionJobPayload {
                run_id: RunId::new().to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert!(!model_called);
    assert_eq!(report.dead_lettered, 1);
}

#[test]
fn byte_identical_live_content_is_never_recommitted() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    // The exact content already lives in the catalog as a user memory.
    memory
        .write_user(
            crate::memory::management::ManagedMemoryTopicWrite {
                slug: "prefers-postgres".into(),
                title: "t".into(),
                memory_type: MemoryType::Project,
                scope: MemoryScope::Project,
                confidence: 0.9,
                description: String::new(),
                content: "The user prefers PostgreSQL over MySQL.".into(),
            },
            true,
            None,
        )
        .unwrap();
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model = canned_model(
        "prefers-postgres-extracted",
        "The user prefers PostgreSQL over MySQL.",
        0,
        |text| text[..15].to_string(),
    );
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
    assert!(memory.read("prefers-postgres-extracted").unwrap().is_none());
}

#[test]
fn fragments_overlapping_an_existing_revision_are_not_independent_evidence() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    let run = fixture.run(&["I prefer PostgreSQL over MySQL for services"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    // First extraction commits a candidate evidenced on the only message.
    let mut model = canned_model("first-fact", "The user prefers PostgreSQL.", 0, |text| {
        text[..10].to_string()
    });
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.committed_candidates, 1);
    // A second run's candidate citing the same source message is not
    // independent evidence — even from a different run's job payload.
    let second = fixture.run(&["unrelated second run"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    // Hand-craft a response citing the FIRST run's message: the verification
    // is against the projected transcript, so this candidate must skip on the
    // citation-mismatch path rather than overlap. Instead test overlap with a
    // same-run fragment whose window the first candidate already used — the
    // overlap check matches on source_ref regardless of offsets.
    let mut model = move |prompt: &ExtractionPrompt| {
        let message = prompt
            .transcript
            .iter()
            .find(|message| message.text.contains("PostgreSQL"))
            .cloned()
            .or_else(|| {
                // The second job's transcript lacks the first message; cite it
                // anyway to prove the citation check fires first.
                Some(ExtractionTranscriptMessage {
                    source_ref: format!("ev1:{}:1:{}", run.run_id, "0".repeat(64)),
                    role: "user".into(),
                    text: String::new(),
                })
            })
            .unwrap();
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"second-fact\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"Different content about databases\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": \"PostgreSQL\"}}]}}]}}",
            message.source_ref
        ))
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    // Either way the candidate is refused; the job still completes.
    assert_eq!(report.committed_candidates, 0);
    let _ = second;
    assert!(memory.read("second-fact").unwrap().is_none());
}

#[test]
fn overlap_skip_when_same_run_cites_the_same_message_twice() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL for services"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    // Two candidates in one response, both citing the same message: the first
    // commits, the second must skip on the overlap defense.
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        Ok(format!(
            "{{\"candidates\": [
                {{\"slug\": \"overlap-first\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"First distinct fact\", \"evidence\": [{{\"source_ref\": \"{0}\", \"fragment\": \"PostgreSQL\"}}]}},
                {{\"slug\": \"overlap-second\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"Second distinct fact\", \"evidence\": [{{\"source_ref\": \"{0}\", \"fragment\": \"MySQL\"}}]}}
            ]}}",
            message.source_ref
        ))
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.committed_candidates, 1);
    assert_eq!(report.skipped_candidates, 1);
    assert!(memory.read("overlap-first").unwrap().is_some());
    assert!(memory.read("overlap-second").unwrap().is_none());
}

#[test]
fn in_flight_runs_requeue_without_spending_the_failure_budget() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    let run = fixture.run(&["Aurora evidence"], false);
    // Enqueue directly: the scan never enqueues in-flight runs itself, but a
    // scanned-then-restarted or manually seeded job must behave correctly.
    let mut memory = fixture.memory();
    memory.scan_for_extraction(&fixture.index()).unwrap();
    {
        use rusqlite::TransactionBehavior;
        let tx = memory
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        crate::memory::worker::enqueue_worker_job_tx(
            &tx,
            crate::memory::worker::WorkerJobKind::Extraction,
            &format!("extraction:{}", run.run_id),
            &serde_json::to_string(&ExtractionJobPayload {
                run_id: run.run_id.to_string(),
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert!(!model_called);
    assert_eq!(report.retried, 1);
    assert_eq!(report.dead_lettered, 0);
    // The job returns to pending with a fresh delay rather than failing.
    let (state, error): (String, Option<String>) = memory
        .connection
        .query_row(
            "SELECT state, last_error FROM memory_worker_jobs WHERE kind='extraction'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "pending");
    assert!(error.is_none());
    // Once the run terminates, the same job extracts normally.
    fixture
        .store
        .index
        .record_report(
            run.run_id,
            &run.run_dir.join("report.json"),
            "success",
            "final",
        )
        .unwrap();
    memory
        .connection
        .execute(
            "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
            [],
        )
        .unwrap();
    let mut model = canned_model("in-flight-fact", "Aurora is durable.", 0, |text| {
        text[..6].to_string()
    });
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 1);
}

#[test]
fn empty_transcripts_complete_without_a_model_call() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&[], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert!(!model_called);
    assert_eq!(report.completed, 1);
}

#[test]
fn model_failures_retry_with_the_normal_backoff_budget() {
    let fixture = Fixture::new();
    let mut memory = fixture.grant_and_seed();
    fixture.run(&["Aurora evidence"], true);
    memory.scan_for_extraction(&fixture.index()).unwrap();
    let mut model = |_prompt: &ExtractionPrompt| {
        Err(Error::new(
            ErrorKind::ConnectionAborted,
            "provider unreachable",
        ))
    };
    let report = memory
        .extraction_pass(&fixture.workspace, &fixture.index(), &mut model)
        .unwrap();
    assert_eq!(report.retried, 1);
    assert_eq!(report.dead_lettered, 0);
    let state: String = memory
        .connection
        .query_row(
            "SELECT state FROM memory_worker_jobs WHERE kind='extraction'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "pending");
}
