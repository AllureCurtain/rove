//! Source-linked admission, revision and erasure boundary regressions.

use super::*;
use crate::memory::admission::{MemorySourceKind, MemoryStatus};
use crate::memory::durable::{MemoryScope, MemoryType};
use crate::memory::permissions;
use crate::state::store::{RunHandle, StateStore};
use rove_foundation::types::{CallId, JobId};
use rove_models::Message;

struct Fixture {
    _temp: tempfile::TempDir,
    source: SessionEvidenceSource,
    run: RunHandle,
}

fn topic(slug: &str, content: &str) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: slug.into(),
        title: "Database convention".into(),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.8,
        description: String::new(),
        content: content.into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
        scope_session: None,
        scope_agent: None,
    }
}

fn invocation() -> String {
    format!("tool_call:{}", CallId::new())
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let run = StateStore::new(&workspace.state_dir)
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let directory = workspace.state_dir.join("memory");
        store::migrate_memory(&directory, true).unwrap();
        let source = SessionEvidenceSource::new(workspace, directory, run.session_id, run.run_id);
        let fixture = Self {
            _temp: temp,
            source,
            run,
        };
        fixture.grant(true, true);
        fixture
    }

    fn grant(&self, retrieval: bool, proposals: bool) {
        let revision = permissions::read_permissions(&self.source.memory_directory)
            .unwrap()
            .unwrap()
            .revision;
        permissions::set_permissions(
            &self.source.memory_directory,
            revision,
            true,
            true,
            proposals,
            Some(retrieval),
            None,
        )
        .unwrap();
    }

    fn fragment(&self, text: &str) -> MemoryEvidenceInput {
        self.run
            .trace_writer
            .append_history(&HistoryItem::Message(Message::user(text)))
            .unwrap();
        let query = text.chars().take(48).collect::<String>();
        let hit = self
            .source
            .search(&query, 1)
            .unwrap()
            .results
            .pop()
            .unwrap();
        MemoryEvidenceInput {
            source_ref: hit.source_ref,
            offset: 0,
            length: text.len(),
            text_sha256: format!("{:x}", Sha256::digest(text.as_bytes())),
        }
    }

    fn open(&self) -> MemoryStore {
        MemoryStore::open(&self.source.memory_directory).unwrap()
    }

    fn propose(&self, slug: &str, inputs: &[MemoryEvidenceInput]) -> std::io::Result<MemoryRecord> {
        self.source
            .propose_memory(topic(slug, "Prefer Aurora database"), invocation(), inputs)
    }
}

#[test]
fn linked_candidates_preserve_revision_provenance_without_copying_quotes_or_confirming() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment("Source message about Aurora database");
    let record = fixture.propose("database", &[fragment]).unwrap();
    assert_eq!(record.status, MemoryStatus::Candidate);
    assert_eq!(record.source_kind, MemorySourceKind::ModelInference);
    assert_eq!(record.evidence_links.len(), 1);
    let link = serde_json::to_value(&record.evidence_links[0]).unwrap();
    assert_eq!(link["session_id"], fixture.run.session_id.to_string());
    assert_eq!(link["role"], "user");
    assert_eq!(
        link["text_sha256"],
        format!(
            "{:x}",
            Sha256::digest(b"Source message about Aurora database")
        )
    );
    assert!(!record.document().contains("Source message"));
    assert!(record.document().contains("evidence_links: [{"));
    let mut store = fixture.open();
    assert!(
        store
            .search(
                "Aurora",
                crate::memory::durable::RecallOptions::default(),
                false
            )
            .unwrap()
            .is_empty()
    );
    let confirmed = store
        .write_user(
            topic("database", &record.content),
            false,
            Some(&record.updated_at),
        )
        .unwrap();
    assert_eq!(confirmed.evidence_links, record.evidence_links);
    assert_eq!(confirmed.status, MemoryStatus::Confirmed);
    assert_eq!(store.history("database", 20).unwrap().len(), 2);
    let edited = store
        .write_user(
            topic("database", "Choose another database"),
            false,
            Some(&confirmed.updated_at),
        )
        .unwrap();
    assert!(edited.evidence_links.is_empty());
    drop(store);
    let store = fixture.open();
    assert!(
        store
            .read("database")
            .unwrap()
            .unwrap()
            .evidence_links
            .is_empty()
    );
    assert_eq!(
        store.history("database", 20).unwrap()[2].evidence_links,
        record.evidence_links
    );
}

#[test]
fn evidence_uses_exact_redacted_utf8_bytes_and_assistant_role_stays_untrusted() {
    let fixture = Fixture::new();
    fixture
        .run
        .trace_writer
        .append_history(&HistoryItem::Message(Message::assistant(
            "中文 token=synthetic-value 安全",
        )))
        .unwrap();
    let hit = fixture
        .source
        .search("中文", 1)
        .unwrap()
        .results
        .pop()
        .unwrap();
    assert!(!hit.text.contains("synthetic-value"));
    let fragment = MemoryEvidenceInput {
        source_ref: hit.source_ref,
        offset: 0,
        length: hit.text.len(),
        text_sha256: hit.text_sha256,
    };
    let record = fixture
        .propose("redacted", std::slice::from_ref(&fragment))
        .unwrap();
    let link = serde_json::to_value(&record.evidence_links[0]).unwrap();
    assert_eq!(
        link["text_sha256"],
        format!("{:x}", Sha256::digest(hit.text.as_bytes()))
    );
    assert_eq!(link["role"], "assistant");
    assert_eq!(record.source_kind, MemorySourceKind::ModelInference);
    for (offset, length) in [(1, 3), (0, 1), (65_536, 1), (0, hit.text.len() + 1)] {
        assert!(
            fixture
                .propose(
                    "invalid",
                    &[MemoryEvidenceInput {
                        offset,
                        length,
                        ..fragment.clone()
                    }]
                )
                .is_err()
        );
    }
}

#[test]
fn either_revoked_purpose_rejects_old_links_without_changing_memory() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment("Aurora evidence");
    let epoch = fixture.open().status().unwrap().epoch;
    for (retrieval, proposals) in [(false, true), (true, false), (false, false)] {
        fixture.grant(retrieval, proposals);
        let before = fixture.open().status().unwrap();
        assert_eq!(
            fixture
                .propose("forbidden", std::slice::from_ref(&fragment))
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
        let after = fixture.open().status().unwrap();
        assert_eq!(after.topics, 0);
        assert_eq!(after.epoch, before.epoch);
    }
    assert!(fixture.open().status().unwrap().epoch > epoch);
}

#[test]
fn fragments_cannot_forge_or_borrow_other_sessions_and_changed_or_removed_sources() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment("Aurora evidence");
    let other = StateStore::new(&fixture.source.workspace.state_dir)
        .start_run(SessionId::new(), JobId::new(), RunId::new())
        .unwrap();
    other
        .trace_writer
        .append_history(&HistoryItem::Message(Message::user("Private parent")))
        .unwrap();
    fixture
        .run
        .trace_writer
        .append_resume_link(other.run_id, 1)
        .unwrap();
    let source = SessionEvidenceSource::new(
        fixture.source.workspace.clone(),
        fixture.source.memory_directory.clone(),
        other.session_id,
        other.run_id,
    );
    let foreign = MemoryEvidenceInput {
        source_ref: source.search("Private", 1).unwrap().results[0]
            .source_ref
            .clone(),
        offset: 0,
        length: 7,
        text_sha256: format!("{:x}", Sha256::digest(b"Private")),
    };
    assert!(fixture.propose("foreign", &[foreign]).is_err());
    let mut changed = fragment.clone();
    changed.source_ref.pop();
    changed
        .source_ref
        .push(if fragment.source_ref.ends_with('0') {
            '1'
        } else {
            '0'
        });
    assert!(fixture.propose("changed", &[changed]).is_err());
    let path = fixture
        .source
        .workspace
        .state_dir
        .join(format!("runs/{}/trace.jsonl", fixture.run.run_id));
    let bytes = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, bytes.replace("Aurora evidence", "Altered evidence")).unwrap();
    assert!(
        fixture
            .propose("stale", std::slice::from_ref(&fragment))
            .is_err()
    );
    std::fs::remove_file(&path).unwrap();
    assert!(fixture.propose("removed", &[fragment]).is_err());
    assert_eq!(fixture.open().status().unwrap().topics, 0);
}

#[test]
fn evidence_validation_is_bounded_and_one_invalid_fragment_aborts_the_whole_proposal() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment(&"x".repeat(5_000));
    let valid = MemoryEvidenceInput {
        length: 4_096,
        text_sha256: format!("{:x}", Sha256::digest("x".repeat(4_096).as_bytes())),
        ..fragment.clone()
    };
    let mut path = valid.clone();
    path.source_ref = "../../trace.jsonl".into();
    for inputs in [
        vec![],
        vec![valid.clone(); 9],
        vec![valid.clone(); 5],
        vec![valid.clone(); 2],
        vec![MemoryEvidenceInput {
            length: 0,
            ..fragment.clone()
        }],
        vec![MemoryEvidenceInput {
            length: 4_097,
            ..fragment.clone()
        }],
        vec![MemoryEvidenceInput {
            offset: usize::MAX,
            length: 1,
            ..fragment.clone()
        }],
        vec![valid.clone(), path],
    ] {
        assert!(fixture.propose("invalid", &inputs).is_err());
        assert_eq!(fixture.open().status().unwrap().topics, 0);
    }
    let mut inputs = Vec::new();
    for index in 0..8 {
        inputs.push(MemoryEvidenceInput {
            offset: index,
            length: 2_048,
            text_sha256: format!("{:x}", Sha256::digest("x".repeat(2_048).as_bytes())),
            ..fragment.clone()
        });
    }
    assert_eq!(
        fixture
            .propose("max-budget", &inputs)
            .unwrap()
            .evidence_links
            .len(),
        8
    );
}

#[test]
fn completed_invocations_are_idempotent_but_cannot_change_or_drop_links() {
    let fixture = Fixture::new();
    let first = fixture.fragment("Aurora first evidence");
    let second = fixture.fragment("Aurora second evidence");
    let call = invocation();
    let saved = fixture
        .source
        .propose_memory(
            topic("database", "Aurora convention"),
            call.clone(),
            &[first.clone(), second.clone()],
        )
        .unwrap();
    let latest = fixture
        .propose("database", std::slice::from_ref(&second))
        .unwrap();
    let epoch = fixture.open().status().unwrap().epoch;
    let replay = fixture
        .source
        .propose_memory(
            topic("database", "Aurora convention"),
            call.clone(),
            &[second.clone(), first.clone()],
        )
        .unwrap();
    assert_eq!(replay, saved);
    assert_eq!(fixture.open().read("database").unwrap().unwrap(), latest);
    assert_eq!(fixture.open().status().unwrap().epoch, epoch);
    assert!(
        fixture
            .source
            .propose_memory(
                topic("database", "Aurora convention"),
                call.clone(),
                &[second]
            )
            .is_err()
    );
    assert!(
        fixture
            .open()
            .propose(topic("database", "Aurora convention"), call)
            .is_err()
    );
    let unlinked = fixture
        .open()
        .propose(topic("database", "Unlinked new proposal"), invocation())
        .unwrap();
    assert!(unlinked.evidence_links.is_empty());
}

#[test]
fn deleting_a_topic_excludes_sources_from_all_revisions_even_with_a_new_body_slug_or_window() {
    let fixture = Fixture::new();
    let first = fixture.fragment("Aurora first evidence");
    let second = fixture.fragment("Aurora second evidence");
    fixture
        .propose("database", std::slice::from_ref(&first))
        .unwrap();
    fixture
        .propose("database", std::slice::from_ref(&second))
        .unwrap();
    fixture
        .open()
        .propose(topic("database", "Unlinked latest body"), invocation())
        .unwrap();
    fixture.open().delete("database").unwrap();
    for fragment in [
        first.clone(),
        MemoryEvidenceInput {
            offset: 1,
            length: 3,
            text_sha256: format!("{:x}", Sha256::digest(b"uro")),
            ..first.clone()
        },
        second,
    ] {
        assert_eq!(
            fixture
                .propose("different-slug", &[fragment])
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
    }
    let store = fixture.open();
    assert!(store.history("database", 20).unwrap().is_empty());
    drop(store);
    let connection =
        rusqlite::Connection::open(fixture.source.memory_directory.join("memory.sqlite")).unwrap();
    let count: usize = connection
        .query_row(
            "SELECT count(*) FROM memory_evidence_exclusions",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 2);
    let payloads: String = connection
        .query_row(
            "SELECT group_concat(payload) FROM memory_versions",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!payloads.contains(&first.source_ref));
    assert!(!payloads.contains("evidence_links"));
    drop(connection);
    // Independent trace evidence still exists, and unrelated sources stay usable.
    assert!(fixture.source.read(&first.source_ref, 0, 8).is_ok());
    let unrelated = fixture.fragment("Independent new evidence");
    assert!(
        fixture
            .source
            .propose_memory(
                topic("unrelated", "A different independent fact"),
                invocation(),
                &[unrelated]
            )
            .is_ok()
    );
}

#[test]
fn proposal_and_delete_failures_roll_back_provenance_exclusions_index_and_epoch() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment("Aurora transactional evidence");
    let path = fixture.source.memory_directory.join("memory.sqlite");
    let trigger = |sql: &str| {
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(sql)
            .unwrap()
    };
    trigger(
        "CREATE TRIGGER reject_versions BEFORE INSERT ON memory_versions BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    );
    let epoch = fixture.open().status().unwrap().epoch;
    assert!(
        fixture
            .propose("database", std::slice::from_ref(&fragment))
            .is_err()
    );
    assert_eq!(fixture.open().status().unwrap().epoch, epoch);
    assert_eq!(fixture.open().status().unwrap().topics, 0);
    assert_eq!(fixture.open().status().unwrap().pending_views, 0);
    trigger("DROP TRIGGER reject_versions;");
    fixture
        .propose("database", std::slice::from_ref(&fragment))
        .unwrap();
    trigger(
        "CREATE TRIGGER reject_delete BEFORE INSERT ON memory_versions WHEN json_extract(NEW.payload,'$.status')='tombstone' BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
    );
    let epoch = fixture.open().status().unwrap().epoch;
    assert!(fixture.open().delete("database").is_err());
    assert_eq!(fixture.open().status().unwrap().epoch, epoch);
    assert_eq!(
        fixture
            .open()
            .read("database")
            .unwrap()
            .unwrap()
            .evidence_links
            .len(),
        1
    );
    assert!(fixture.propose("sibling", &[fragment]).is_ok());
}

#[test]
fn blocked_linked_writes_recheck_revocation_after_acquiring_the_cross_process_barrier() {
    let fixture = Fixture::new();
    let fragment = fixture.fragment("Aurora queued evidence");
    let source = fixture.source.clone();
    let mut locked = fixture.open();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        source.propose_memory(
            topic("blocked", "Aurora convention"),
            invocation(),
            &[fragment],
        )
    });
    started_rx.recv().unwrap();
    let revision = locked.permissions().unwrap().revision;
    locked
        .set_permissions(revision, true, true, true, Some(false), None)
        .unwrap();
    drop(locked);
    assert_eq!(
        writer.join().unwrap().unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(fixture.open().status().unwrap().topics, 0);
}

#[test]
fn changed_redaction_requires_a_fresh_window_hash_even_when_the_trace_record_is_unchanged() {
    let fixture = Fixture::new();
    let canary = format!("synthetic-redaction-drift-{}", ulid::Ulid::new());
    let text = format!("{canary} {}", "padding ".repeat(20));
    let original = fixture.fragment(&text);
    let fragment = MemoryEvidenceInput {
        length: 32,
        text_sha256: format!("{:x}", Sha256::digest(&text.as_bytes()[..32])),
        ..original
    };
    assert!(secrets::registry().register_value(&canary));
    assert_eq!(
        fixture
            .propose("stale-redaction", std::slice::from_ref(&fragment))
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    let fresh = fixture.source.read(&fragment.source_ref, 0, 32).unwrap();
    assert_ne!(fresh.text_sha256, fragment.text_sha256);
    assert!(
        fixture
            .propose(
                "fresh-redaction",
                &[MemoryEvidenceInput {
                    text_sha256: fresh.text_sha256,
                    ..fragment
                }]
            )
            .is_ok()
    );
}
