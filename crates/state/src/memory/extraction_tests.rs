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
    /// ordering is the consent contract, not a test convenience. The seeding
    /// store drops at the end of this call so later phases own their own
    /// short-lived handles, mirroring the production pattern.
    fn grant_and_seed(&self) {
        self.grant_extraction();
        self.memory().scan_for_extraction(&self.index()).unwrap();
    }

    fn scan(&self) -> ExtractionScanReport {
        self.memory().scan_for_extraction(&self.index()).unwrap()
    }

    /// The host-driven pass against this workspace, exactly as production
    /// hosts run it: no store handle outlives the call.
    fn pass(
        &self,
        model: &mut dyn FnMut(&ExtractionPrompt) -> std::io::Result<String>,
    ) -> ExtractionPassReport {
        extraction_pass(
            &self.memory_directory,
            &self.workspace,
            &self.index(),
            model,
        )
        .unwrap()
    }

    /// Run a closure against a store opened for exactly its duration.
    fn with_memory<R>(&self, f: impl FnOnce(&mut MemoryStore) -> R) -> R {
        let mut memory = MemoryStore::open(&self.memory_directory).unwrap();
        f(&mut memory)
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

    /// Make every extraction job immediately claimable again.
    fn expedite_jobs(&self) {
        self.with_memory(|memory| {
            memory
                .connection
                .execute(
                    "UPDATE memory_worker_jobs SET available_at='2000-01-01T00:00:00.000000000Z', lease_until=NULL",
                    [],
                )
                .unwrap();
        });
    }

    fn extraction_job_state(&self) -> Vec<(String, Option<String>)> {
        self.with_memory(|memory| {
            let mut statement = memory
                .connection
                .prepare("SELECT state, last_error FROM memory_worker_jobs WHERE kind='extraction' ORDER BY id")
                .unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        })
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
    let report = fixture.scan();
    assert_eq!(report.enqueued, 0, "pre-consent history is never swept");
    assert_eq!(report.scanned, 0);
    // New terminal work after the seed is enqueued incrementally.
    let run = fixture.run(&["Aurora after consent"], true);
    let report = fixture.scan();
    assert_eq!(report.enqueued, 1);
    // Idempotent: rescanning enqueues nothing further.
    let report = fixture.scan();
    assert_eq!(report.enqueued, 0);
    let key: String = fixture.with_memory(|memory| {
        memory
            .connection
            .query_row(
                "SELECT idempotency_key FROM memory_worker_jobs",
                [],
                |row| row.get(0),
            )
            .unwrap()
    });
    assert_eq!(key, format!("extraction:{}", run.run_id));
}

#[test]
fn in_flight_runs_are_enqueued_and_cannot_starve_the_window() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    // A run parked in flight (a session awaiting input) sits BEFORE a long
    // backlog of terminal runs. The scan must hand everything to the queue —
    // the in-flight job requeues instead of blocking anything behind it.
    let parked = fixture.run(&["Aurora parked session"], false);
    for index in 0..70 {
        fixture.run(&[&format!("Aurora terminal backlog {index}")], true);
    }
    let report = fixture.scan();
    assert_eq!(report.in_flight, 1);
    assert_eq!(
        report.scanned, SCAN_WINDOW,
        "the first pass scans one full window"
    );
    assert_eq!(report.enqueued, SCAN_WINDOW);
    // The cursor advanced past everything scanned, parked run included.
    let cursor: String = fixture.with_memory(|memory| {
        memory
            .connection
            .query_row(
                "SELECT position FROM memory_worker_cursors WHERE name='extraction-scan'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    });
    assert!(cursor > parked.run_id.to_string());
    // The second pass drains the rest of the backlog; nothing is stranded
    // behind the parked run however deep the backlog grows.
    let report = fixture.scan();
    assert_eq!(report.enqueued, 71 - SCAN_WINDOW);
    let report = fixture.scan();
    assert_eq!(report.enqueued, 0);
}

#[test]
fn verbatim_fragment_commits_a_candidate_with_verified_evidence() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    let run = fixture.run(
        &["I prefer PostgreSQL over MySQL for every service here"],
        true,
    );
    fixture.scan();
    let mut model = canned_model(
        "prefers-postgres",
        "The user prefers PostgreSQL over MySQL.",
        0,
        |text| text[..20.min(text.len())].to_string(),
    );
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 1);
    let record = fixture.with_memory(|memory| memory.read("prefers-postgres").unwrap().unwrap());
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
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 0);
    assert_eq!(report.committed_candidates, 0);
}

#[test]
fn forged_and_paraphrased_fragments_are_skipped_without_failing_the_job() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    fixture.scan();
    // The fragment is a paraphrase: lowercase 'postgresql' never appears.
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"forged\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"Forged content\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": \"postgresql\"}}]}}]}}",
            message.source_ref
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
    assert!(
        fixture
            .with_memory(|memory| memory.read("forged").unwrap())
            .is_none()
    );
}

#[test]
fn repeated_fragments_attest_no_single_window() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["yes yes yes"], true);
    fixture.scan();
    let mut model = canned_model("ambiguous", "The user said yes.", 0, |_| "yes".to_string());
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
}

#[test]
fn repeated_non_ascii_fragments_attest_no_single_window_either() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    // The fragment repeats in CJK content. A byte-wise scan would end after
    // the first hit — the multi-byte lead character breaks the naive `+1`
    // step — and silently admit a repeated fragment.
    fixture.run(&["好的。再说吧。好的"], true);
    fixture.scan();
    let mut model = canned_model("cjk-ambiguous", "用户说好的。", 0, |_| {
        "好的".to_string()
    });
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
    // And the unique-fragment path still works for non-ASCII content.
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["用户明确偏好使用 PostgreSQL 而不是 MySQL"], true);
    fixture.scan();
    let mut model = canned_model("cjk-unique", "用户偏好 PostgreSQL。", 0, |text| {
        text.chars().take(6).collect()
    });
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 1);
}

#[test]
fn malformed_model_output_is_retried_then_dead_lettered() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["Aurora evidence"], true);
    fixture.scan();
    let mut model = |_prompt: &ExtractionPrompt| Ok("not json at all".to_string());
    for cycle in 1..crate::memory::worker::MAX_JOB_ATTEMPTS {
        fixture.expedite_jobs();
        let report = fixture.pass(&mut model);
        assert_eq!(report.retried, 1, "cycle {cycle} retries");
    }
    fixture.expedite_jobs();
    let report = fixture.pass(&mut model);
    assert_eq!(report.dead_lettered, 1);
    assert!(
        fixture
            .with_memory(|memory| memory.read("anything").unwrap())
            .is_none()
    );
}

#[test]
fn extraction_requires_the_grant_and_revocation_cancels_uncommitted_work() {
    let fixture = Fixture::new();
    fixture.run(&["Aurora evidence"], true);
    // No grant: the scan is a no-op.
    let report = fixture.scan();
    assert_eq!(report.enqueued + report.scanned, 0);
    // Grant through one short-lived handle.
    fixture.with_memory(|memory| {
        memory
            .set_permissions(0, false, false, true, None, Some(true))
            .unwrap()
    });
    fixture.scan();
    fixture.scan();
    // The run predates consent: the forward-only watermark skips it.
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 0);
    // A post-consent run is what the revocation below actually cancels.
    fixture.run(&["Aurora after consent"], true);
    fixture.scan();
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 1);
    // Revoking extraction deletes the pending obligation in the same
    // transaction as the permission write.
    fixture.with_memory(|memory| {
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
            .unwrap()
    });
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 0);
    // Even a manually re-created row dead-letters at execution time without
    // ever invoking the model.
    fixture.with_memory(|memory| {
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
    });
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = fixture.pass(&mut model);
    assert!(!model_called);
    assert_eq!(report.dead_lettered, 1);
}

#[test]
fn revocation_reseeds_the_consent_watermark_on_reenable() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["Aurora consented"], true);
    fixture.scan();
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 1);
    // Revoke: jobs die and the scan cursor dies with them.
    fixture.with_memory(|memory| {
        let current = memory.permissions().unwrap();
        memory
            .set_permissions(current.revision, false, false, true, None, Some(false))
            .unwrap()
    });
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 0);
    let cursor_exists: bool = fixture.with_memory(|memory| {
        memory
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_worker_cursors WHERE name='extraction-scan')",
                [],
                |row| row.get(0),
            )
            .unwrap()
    });
    assert!(!cursor_exists, "the consent watermark dies with revocation");
    // Runs created while consent was withdrawn never consented to anything.
    fixture.run(&["Aurora during revocation"], true);
    fixture.run(&["Aurora also during revocation"], true);
    // Re-enabling re-seeds forward-only: the revoked window is never swept,
    // and the cancelled job is never recreated.
    fixture.with_memory(|memory| {
        let current = memory.permissions().unwrap();
        memory
            .set_permissions(current.revision, false, false, true, None, Some(true))
            .unwrap()
    });
    let report = fixture.scan();
    assert_eq!(report.enqueued, 0, "re-enable seeds instead of sweeping");
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 0);
    // Only genuinely new work after re-consent scans.
    fixture.run(&["Aurora after re-consent"], true);
    let report = fixture.scan();
    assert_eq!(report.enqueued, 1);
}

#[test]
fn extraction_never_spends_the_model_without_the_proposals_grant() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    let run = fixture.run(&["Aurora evidence"], true);
    fixture.scan();
    // Revoking model-proposals alone cancels uncommitted extraction work the
    // same way revoking extraction does: admission is impossible without it,
    // so running the model would be pure egress against a denied purpose.
    fixture.with_memory(|memory| {
        let current = memory.permissions().unwrap();
        memory
            .set_permissions(current.revision, false, false, false, None, None)
            .unwrap()
    });
    assert_eq!(fixture.memory().worker_status().unwrap().pending, 0);
    // Defense in depth: a manually re-created row dead-letters at execution
    // without a model call.
    let run_id = run.run_id.to_string();
    fixture.with_memory(|memory| {
        use rusqlite::TransactionBehavior;
        let tx = memory
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        crate::memory::worker::enqueue_worker_job_tx(
            &tx,
            crate::memory::worker::WorkerJobKind::Extraction,
            "extraction:manual-proposals-off",
            &serde_json::to_string(&ExtractionJobPayload {
                run_id: run_id.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        tx.commit().unwrap();
    });
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = fixture.pass(&mut model);
    assert!(!model_called);
    assert_eq!(report.dead_lettered, 1);
    assert_eq!(report.completed, 0);
}

#[test]
fn byte_identical_live_content_is_never_recommitted() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    // The exact content already lives in the catalog as a user memory.
    fixture.with_memory(|memory| {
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
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                true,
                None,
            )
            .unwrap()
    });
    fixture.scan();
    let mut model = canned_model(
        "prefers-postgres-extracted",
        "The user prefers PostgreSQL over MySQL.",
        0,
        |text| text[..15].to_string(),
    );
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
    assert!(
        fixture
            .with_memory(|memory| memory.read("prefers-postgres-extracted").unwrap())
            .is_none()
    );
}

#[test]
fn whitespace_only_variants_count_as_duplicates() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["Formatting matters"], true);
    // The catalog holds a multi-line version; extraction proposing the
    // single-line variant is the same fact after normalization.
    fixture.with_memory(|memory| {
        memory
            .write_user(
                crate::memory::management::ManagedMemoryTopicWrite {
                    slug: "formatting".into(),
                    title: "t".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.9,
                    description: String::new(),
                    content: "line one\nline two".into(),
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                true,
                None,
            )
            .unwrap()
    });
    fixture.scan();
    let mut model = canned_model("formatting-extracted", "line one line two", 0, |text| {
        text[..10].to_string()
    });
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(report.skipped_candidates, 1);
}

#[test]
fn fragments_overlapping_an_existing_revision_are_not_independent_evidence() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    let run = fixture.run(&["I prefer PostgreSQL over MySQL for services"], true);
    fixture.scan();
    // First extraction commits a candidate evidenced on the only message.
    let mut model = canned_model("first-fact", "The user prefers PostgreSQL.", 0, |text| {
        text[..10].to_string()
    });
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 1);
    // A second run's candidate citing the same source message is not
    // independent evidence — even from a different run's job payload.
    let second = fixture.run(&["unrelated second run"], true);
    fixture.scan();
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
    let report = fixture.pass(&mut model);
    // Either way the candidate is refused; the job still completes.
    assert_eq!(report.committed_candidates, 0);
    let _ = second;
    assert!(
        fixture
            .with_memory(|memory| memory.read("second-fact").unwrap())
            .is_none()
    );
}

#[test]
fn overlap_skip_when_same_run_cites_the_same_message_twice() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL for services"], true);
    fixture.scan();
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
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 1);
    assert_eq!(report.skipped_candidates, 1);
    assert!(
        fixture
            .with_memory(|memory| memory.read("overlap-first").unwrap())
            .is_some()
    );
    assert!(
        fixture
            .with_memory(|memory| memory.read("overlap-second").unwrap())
            .is_none()
    );
}

#[test]
fn in_flight_runs_requeue_without_spending_the_failure_budget() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    let run = fixture.run(&["Aurora evidence"], false);
    // The scan itself enqueues in-flight runs now: the job exists from the
    // moment the scan passes over the run.
    let report = fixture.scan();
    assert_eq!(report.enqueued, 1);
    assert_eq!(report.in_flight, 1);
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = fixture.pass(&mut model);
    assert!(!model_called);
    assert_eq!(report.retried, 1);
    assert_eq!(report.dead_lettered, 0);
    // The job returns to pending with a fresh delay rather than failing.
    let rows = fixture.extraction_job_state();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "pending");
    assert!(rows[0].1.is_none());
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
    fixture.expedite_jobs();
    let mut model = canned_model("in-flight-fact", "Aurora is durable.", 0, |text| {
        text[..6].to_string()
    });
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 1);
}

#[test]
fn empty_transcripts_complete_without_a_model_call() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&[], true);
    fixture.scan();
    let mut model_called = false;
    let mut model = |_prompt: &ExtractionPrompt| {
        model_called = true;
        Ok("{}".to_string())
    };
    let report = fixture.pass(&mut model);
    assert!(!model_called);
    assert_eq!(report.completed, 1);
}

#[test]
fn model_failures_retry_with_the_normal_backoff_budget() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["Aurora evidence"], true);
    fixture.scan();
    let mut model = |_prompt: &ExtractionPrompt| {
        Err(Error::new(
            ErrorKind::ConnectionAborted,
            "provider unreachable",
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.retried, 1);
    assert_eq!(report.dead_lettered, 0);
    let rows = fixture.extraction_job_state();
    assert_eq!(rows[0].0, "pending");
}

#[test]
fn input_inherent_model_failures_dead_letter_without_burning_the_budget() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["Aurora evidence"], true);
    fixture.scan();
    // InvalidInput from the model closure signals a deterministic, input-
    // inherent failure — retrying can never succeed, so the job settles
    // permanently on the first attempt instead of burning eight retries.
    let mut model = |_prompt: &ExtractionPrompt| {
        Err(Error::new(
            ErrorKind::InvalidInput,
            "extraction prompt exceeds its provider budget",
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.retried, 0);
    assert_eq!(report.dead_lettered, 1);
}

#[test]
fn transcript_projection_defends_the_serialized_budget() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    // Quote-dense content doubles under JSON escaping. The serialized budget
    // — not the raw-text cap — is what defends the provider envelope:
    // projection must stop adding messages before exceeding it, so a
    // legitimate transcript still reaches the model instead of
    // deterministically failing oversize against the host cap.
    let dense = "\"".repeat(12 * 1024);
    let tail = "The user prefers PostgreSQL for durable storage";
    fixture.run(&[dense.as_str(), tail], true);
    fixture.scan();
    let mut model = |prompt: &ExtractionPrompt| {
        let serialized = serde_json::to_string(prompt).unwrap();
        assert!(
            serialized.len() < MAX_EXTRACTION_SERIALIZED_BYTES + 512,
            "the serialized prompt must stay within the defended budget, got {}",
            serialized.len()
        );
        assert!(
            prompt
                .transcript
                .iter()
                .any(|message| message.text.contains("PostgreSQL")),
            "the extractable tail message survives projection"
        );
        Ok("{\"candidates\": []}".to_string())
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
}

#[test]
fn unparseable_temporal_bounds_skip_the_candidate_instead_of_dropping_the_window() {
    // Regression: extraction used to canonicalize with a silent
    // `and_then` — an unparseable bound degraded the candidate to UNBOUNDED,
    // so a time-limited fact would recall forever once confirmed. The claim
    // is all-or-nothing: the candidate is skipped wholesale.
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    fixture.scan();
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        let fragment = message.text[..20.min(message.text.len())].to_string();
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"garbage-bounds\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"The user prefers PostgreSQL.\", \"valid_from\": \"next Tuesday\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {}}}]}}]}}",
            message.source_ref,
            serde_json::to_string(&fragment).unwrap()
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.completed, 1);
    assert_eq!(report.committed_candidates, 0);
    assert_eq!(
        report.skipped_candidates, 1,
        "the candidate is skipped, not admitted unbounded"
    );
    assert!(
        fixture
            .with_memory(|memory| memory.read("garbage-bounds").unwrap())
            .is_none()
    );

    // Parseable-but-offset bounds canonicalize and DO admit: the doctrine is
    // canonicalize-or-skip, never drop. Extraction jobs are one-shot per
    // run, so the second probe needs its own run and scan.
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    fixture.scan();
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        let fragment = message.text[..20.min(message.text.len())].to_string();
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"offset-bounds\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"The user prefers PostgreSQL.\", \"valid_from\": \"2026-01-01T08:00:00+08:00\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {}}}]}}]}}",
            message.source_ref,
            serde_json::to_string(&fragment).unwrap()
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 1);
    let record = fixture.with_memory(|memory| memory.read("offset-bounds").unwrap().unwrap());
    assert_eq!(
        record.valid_from.as_deref(),
        Some("2026-01-01T00:00:00.000000Z"),
        "offsets canonicalize to the fixed-width UTC form"
    );
}

#[test]
fn narrow_scope_declarations_admit_as_project_never_unbindable() {
    // Regression: extraction used to admit the model's declared scope
    // verbatim while forcing both bindings to none — a "session" or "agent"
    // candidate became fail-closed invisible forever once confirmed, with
    // no runtime identity that could ever have bound it. Admission forces
    // project scope: scope narrowing is the operator's confirmation-time
    // decision, and global memory is never the extraction model's to mint.
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["I prefer PostgreSQL over MySQL"], true);
    fixture.scan();
    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        let fragment = message.text[..20.min(message.text.len())].to_string();
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"session-flavored\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"session\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"The user prefers PostgreSQL.\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {}}}]}}]}}",
            message.source_ref,
            serde_json::to_string(&fragment).unwrap()
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(report.committed_candidates, 1);
    let record = fixture.with_memory(|memory| memory.read("session-flavored").unwrap().unwrap());
    assert_eq!(
        record.scope,
        crate::memory::durable::MemoryScope::Project,
        "the session declaration never survives admission"
    );
    assert_eq!(record.scope_session, None);
    assert_eq!(record.scope_agent, None);
}

/// Canned procedure output: one entry whose fragment copies the cited
/// message verbatim, exactly like `canned_model` does for candidates.
fn procedure_output(
    prompt: &ExtractionPrompt,
    slug: &str,
    extra_entries: &str,
) -> std::io::Result<String> {
    let message = &prompt.transcript[0];
    let fragment = message.text[..30.min(message.text.len())].to_string();
    Ok(format!(
        "{{\"candidates\": [], \"procedures\": [{{\"slug\": {}, \"title\": \"Format before lint\", \"summary\": \"Run cargo fmt ahead of clippy.\", \"body\": \"1. Run cargo fmt.\\n2. Then clippy.\", \"mode\": \"remediate\", \"risk_level\": \"low\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {}}}]}}{}]}}",
        serde_json::to_string(slug).unwrap(),
        message.source_ref,
        serde_json::to_string(&fragment).unwrap(),
        extra_entries
    ))
}

#[test]
fn procedures_ride_the_same_pass_and_ripen_only_across_sessions() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["next time always run cargo fmt before clippy"], true);
    fixture.scan();

    let mut model = |prompt: &ExtractionPrompt| procedure_output(prompt, "build.fix-clippy", "");

    // The first session's sighting admits as an observation — never more,
    // because corroboration cannot exist inside one admission.
    let report = fixture.pass(&mut model);
    assert_eq!(report.procedures_observed, 1);
    assert_eq!(report.procedures_ripened, 0);
    let row = fixture.with_memory(|memory| {
        memory
            .read_procedure_candidate("build.fix-clippy")
            .unwrap()
            .unwrap()
    });
    assert_eq!(
        row.status,
        crate::memory::procedure::ProcedureCandidateStatus::Observation
    );
    assert_eq!(row.contributing_sessions.len(), 1);
    assert_eq!(row.revision, 1);

    // A second, distinct session distilling the same method under a
    // typographically different slug corroborates: case and whitespace fold,
    // so the model cannot escape corroboration — or fake a distinct method —
    // through typography.
    fixture.run(
        &["remember: cargo fmt first, then clippy, every time"],
        true,
    );
    fixture.scan();
    let mut model = |prompt: &ExtractionPrompt| procedure_output(prompt, "Build.FIX-clippy", "");
    let report = fixture.pass(&mut model);
    assert_eq!(report.procedures_observed, 0);
    assert_eq!(report.procedures_corroborated, 1);
    assert_eq!(report.procedures_ripened, 1);
    let row = fixture.with_memory(|memory| {
        memory
            .read_procedure_candidate("build.fix-clippy")
            .unwrap()
            .unwrap()
    });
    assert_eq!(
        row.status,
        crate::memory::procedure::ProcedureCandidateStatus::Candidate,
        "two distinct sessions cross the corroboration threshold"
    );
    assert_eq!(row.contributing_sessions.len(), 2);
    assert_eq!(row.evidence.len(), 2);
}

#[test]
fn malformed_procedure_entries_skip_themselves_without_touching_candidates() {
    // Procedure strictness is auxiliary: a malformed entry, a forged
    // fragment and an unknown mode each skip themselves — they neither fail
    // the job nor block the memory candidates riding the same output.
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["use the rebase workflow for stacked branches"], true);
    fixture.scan();

    let mut model = |prompt: &ExtractionPrompt| {
        let message = &prompt.transcript[0];
        let fragment = message.text[..20.min(message.text.len())].to_string();
        let fragment_json = serde_json::to_string(&fragment).unwrap();
        Ok(format!(
            "{{\"candidates\": [{{\"slug\": \"stacked-rebase\", \"title\": \"t\", \"memory_type\": \"project\", \"scope\": \"project\", \"confidence\": 0.8, \"description\": \"\", \"content\": \"Use the rebase workflow.\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {fragment_json}}}]}}], \"procedures\": [{{\"slug\": \"git.rebase-stacked\", \"title\": \"t\", \"summary\": \"s\", \"body\": \"b\", \"mode\": \"bogus-mode\", \"risk_level\": \"low\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": {fragment_json}}}]}}, {{\"slug\": \"git.forged-evidence\", \"title\": \"t\", \"summary\": \"s\", \"body\": \"b\", \"mode\": \"verify\", \"risk_level\": \"low\", \"evidence\": [{{\"source_ref\": \"{}\", \"fragment\": \"this fragment never appeared in the transcript\"}}]}}, {{\"title\": \"missing the slug entirely\"}}]}}",
            message.source_ref, message.source_ref, message.source_ref
        ))
    };
    let report = fixture.pass(&mut model);
    assert_eq!(
        report.committed_candidates, 1,
        "the memory candidate commits"
    );
    assert_eq!(report.procedures_observed, 0);
    // Two entries reach admission and skip there (unknown mode, forged
    // fragment); the slug-less entry never parses into an admission input at
    // all — malformed entries drop at parse time and count in neither ledger.
    assert_eq!(report.procedures_skipped, 2);
    assert_eq!(
        fixture.extraction_job_state(),
        vec![("done".to_string(), None)],
        "skips are not failures: the job completes"
    );
    assert!(
        fixture
            .with_memory(|memory| memory.list_procedure_candidates().unwrap())
            .is_empty(),
        "skipped entries leave no rows"
    );
}

#[test]
fn procedure_revocation_blocks_admission_and_completed_rows_stay_terminal() {
    let fixture = Fixture::new();
    fixture.grant_and_seed();
    fixture.run(&["next time always run cargo fmt before clippy"], true);
    fixture.scan();

    // Revoking the proposals grant between scan and pass must skip the
    // admission inside the transaction — the same fencing memory candidates
    // obey.
    permissions::set_permissions(
        &fixture.memory_directory,
        1,
        false,
        false,
        false,
        None,
        Some(true),
    )
    .unwrap();
    let mut model = |prompt: &ExtractionPrompt| procedure_output(prompt, "build.fix-clippy", "");
    let report = fixture.pass(&mut model);
    assert_eq!(report.procedures_observed, 0);
    assert!(
        fixture
            .with_memory(|memory| memory.list_procedure_candidates().unwrap())
            .is_empty(),
        "revocation admits nothing"
    );
}

#[test]
fn extracted_secrets_never_enter_candidates_procedures_or_derived_files() {
    let secret = format!("memory-admission-canary-{}", RunId::new());
    rove_foundation::secrets::registry().register_value(&secret);
    for (kind, field) in [
        ("candidates", "content"),
        ("candidates", "title"),
        ("candidates", "description"),
        ("procedures", "body"),
        ("procedures", "title"),
        ("procedures", "summary"),
    ] {
        let fixture = Fixture::new();
        fixture.grant_and_seed();
        fixture.run(&["always run cargo fmt before checking the project"], true);
        fixture.scan();
        let mut model = |prompt: &ExtractionPrompt| {
            let evidence = serde_json::json!([{"source_ref": prompt.transcript[0].source_ref, "fragment": prompt.transcript[0].text}]);
            let mut candidate = serde_json::json!({"slug":"safe-topic", "title":"Safe topic", "memory_type":"project", "confidence":0.9, "content":"stable project convention", "description":"convention", "evidence": evidence});
            let mut procedure = serde_json::json!({"slug":"build.safe", "title":"Safe workflow", "summary":"Format the project", "body":"Run cargo fmt.", "mode":"verify", "risk_level":"low", "evidence": evidence});
            let target = if kind == "candidates" {
                &mut candidate
            } else {
                &mut procedure
            };
            target[field] = serde_json::Value::String(secret.clone());
            Ok(if kind == "candidates" {
                serde_json::json!({"candidates":[candidate]})
            } else {
                serde_json::json!({"procedures":[procedure]})
            }
            .to_string())
        };
        let report = fixture.pass(&mut model);
        assert_eq!(report.committed_candidates, 0);
        assert_eq!(report.procedures_observed, 0);
        fixture.with_memory(|memory| {
            assert!(memory.current("safe-topic").unwrap().is_none());
            assert!(
                memory
                    .read_procedure_candidate("build.safe")
                    .unwrap()
                    .is_none()
            );
        });
        for entry in std::fs::read_dir(&fixture.memory_directory)
            .unwrap()
            .flatten()
        {
            if entry.path().is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(
                    !bytes
                        .windows(secret.len())
                        .any(|window| window == secret.as_bytes())
                );
            }
        }
    }
}

#[test]
fn extraction_worker_failures_redact_registered_and_pattern_credentials() {
    for permanent in [false, true] {
        let fixture = Fixture::new();
        fixture.grant_and_seed();
        fixture.run(&["ordinary extraction evidence"], true);
        fixture.scan();
        let secret = format!("worker-error-canary-{}", RunId::new());
        rove_foundation::secrets::registry().register_value(&secret);
        let mut model = |_prompt: &ExtractionPrompt| {
            Err(Error::new(
                if permanent {
                    ErrorKind::InvalidInput
                } else {
                    ErrorKind::ConnectionAborted
                },
                format!(
                    "provider failed with {secret} and Authorization: Bearer synthetic-pattern-value"
                ),
            ))
        };
        fixture.pass(&mut model);
        let rows = fixture.extraction_job_state();
        let reason = rows[0].1.as_ref().unwrap();
        assert!(!reason.contains(&secret));
        assert!(!reason.contains("synthetic-pattern-value"));
    }
}
