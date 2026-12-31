use super::*;
use crate::memory::permissions;
use crate::state::store::{RunHandle, StateStore};
use rove_foundation::types::JobId;
use rove_models::Message;

struct Fixture {
    _temp: tempfile::TempDir,
    workspace: Workspace,
    store: StateStore,
    current: RunHandle,
    source: SessionEvidenceSource,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::open_folder(temp.path()).unwrap();
        let store = StateStore::new(&workspace.state_dir);
        let current = store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let directory = workspace.state_dir.join("memory");
        store::migrate_memory(&directory, true).unwrap();
        let source = SessionEvidenceSource::new(
            workspace.clone(),
            directory,
            current.session_id,
            current.run_id,
        );
        Self {
            _temp: temp,
            workspace,
            store,
            current,
            source,
        }
    }

    fn grant(&self, enabled: bool) {
        let directory = &self.source.memory_directory;
        let current = permissions::read_permissions(directory).unwrap().unwrap();
        permissions::set_permissions(
            directory,
            current.revision,
            false,
            false,
            false,
            Some(enabled),
            None,
        )
        .unwrap();
    }

    fn message(run: &RunHandle, text: &str) {
        run.trace_writer
            .append_history(&HistoryItem::Message(Message::user(text)))
            .unwrap();
    }
}

#[test]
fn independent_default_deny_purpose_is_rechecked_for_search_and_old_references() {
    let fixture = Fixture::new();
    Fixture::message(&fixture.current, "Aurora evidence");
    assert_eq!(
        fixture.source.search("Aurora", 8).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    permissions::set_permissions(
        &fixture.source.memory_directory,
        0,
        true,
        true,
        true,
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        fixture.source.search("Aurora", 8).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    fixture.grant(true);
    let hit = fixture
        .source
        .search("aurora", 8)
        .unwrap()
        .results
        .pop()
        .unwrap();
    assert_eq!(
        fixture.source.read(&hit.source_ref, 0, 128).unwrap().text,
        "Aurora evidence"
    );
    fixture.grant(false);
    assert_eq!(
        fixture
            .source
            .read(&hit.source_ref, 0, 128)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    assert!(fixture.source.search("Aurora", 8).is_err());
}

#[test]
fn current_session_runs_are_visible_but_other_sessions_and_fork_parents_are_not() {
    let fixture = Fixture::new();
    let same = fixture
        .store
        .start_run(fixture.current.session_id, JobId::new(), RunId::new())
        .unwrap();
    let other = fixture
        .store
        .start_run(SessionId::new(), JobId::new(), RunId::new())
        .unwrap();
    Fixture::message(&fixture.current, "Aurora current");
    Fixture::message(&same, "Aurora earlier");
    Fixture::message(&other, "Aurora private parent");
    fixture
        .current
        .trace_writer
        .append_resume_link(other.run_id, 1)
        .unwrap();
    fixture.grant(true);
    let result = fixture.source.search("Aurora", 20).unwrap();
    assert_eq!(result.results.len(), 2);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("private parent")
    );
    let other_source = SessionEvidenceSource::new(
        fixture.workspace.clone(),
        fixture.source.memory_directory.clone(),
        other.session_id,
        other.run_id,
    );
    let reference = &other_source.search("Aurora", 1).unwrap().results[0].source_ref;
    assert!(fixture.source.read(reference, 0, 128).is_err());
    let foreign_binding = SessionEvidenceSource::new(
        fixture.workspace.clone(),
        fixture.source.memory_directory.clone(),
        other.session_id,
        fixture.current.run_id,
    );
    assert!(foreign_binding.search("Aurora", 1).is_err());
}

#[test]
fn redaction_precedes_matching_and_only_conversation_text_is_projected() {
    let fixture = Fixture::new();
    Fixture::message(
        &fixture.current,
        "Aurora token=fixture-sensitive-value safe",
    );
    fixture
        .current
        .trace_writer
        .append_history(&HistoryItem::Message(Message::assistant("Aurora response")))
        .unwrap();
    fixture
        .current
        .trace_writer
        .append_history(&HistoryItem::Message(Message::system("Aurora system-only")))
        .unwrap();
    fixture
        .current
        .trace_writer
        .append_history(&HistoryItem::Message(Message::tool(
            "Aurora tool-only",
            Some("x".into()),
        )))
        .unwrap();
    fixture
        .current
        .trace_writer
        .append_history(&HistoryItem::Compacted(rove_core::history::CompactedItem {
            compacted_through_seq: None,
            summary: "Aurora summary-only".into(),
            covered_messages: 1,
        }))
        .unwrap();
    fixture
        .current
        .trace_writer
        .append(&rove_foundation::events::StreamEvent::ThinkingDelta {
            delta: "Aurora thinking-only".into(),
        })
        .unwrap();
    fixture.grant(true);
    let search = fixture.source.search("Aurora", 20).unwrap();
    assert_eq!(search.results.len(), 2);
    let result = serde_json::to_string(&search).unwrap();
    assert!(!result.contains("fixture-sensitive-value"));
    assert!(result.contains("REDACTED"));
    assert!(!result.contains("only"));
    assert!(
        fixture
            .source
            .search("fixture-sensitive-value", 20)
            .unwrap()
            .results
            .is_empty()
    );
    // Values registered after a trace was written still cannot be read back.
    secrets::registry().register_value("Aurora response");
    assert!(
        fixture
            .source
            .search("response", 20)
            .unwrap()
            .results
            .is_empty()
    );
}

#[test]
fn source_hashes_survive_append_but_refuse_rewritten_or_deleted_content() {
    let fixture = Fixture::new();
    Fixture::message(&fixture.current, "Aurora original");
    fixture.grant(true);
    let reference = fixture.source.search("original", 8).unwrap().results[0]
        .source_ref
        .clone();
    Fixture::message(&fixture.current, "later message");
    assert_eq!(
        fixture.source.read(&reference, 0, 128).unwrap().text,
        "Aurora original"
    );
    let path = fixture.current.trace_writer.path();
    let content = std::fs::read_to_string(path)
        .unwrap()
        .replace("Aurora original", "Aurora modified");
    std::fs::write(path, content).unwrap();
    assert!(fixture.source.read(&reference, 0, 128).is_err());
    std::fs::remove_file(path).unwrap();
    assert!(fixture.source.read(&reference, 0, 128).is_err());
}

#[test]
fn long_credentials_are_removed_entirely_and_redaction_expansion_is_explicitly_partial() {
    let fixture = Fixture::new();
    Fixture::message(
        &fixture.current,
        &format!("Aurora token={}SYNTHETIC_TAIL safe", "A".repeat(600)),
    );
    fixture.grant(true);
    assert!(
        fixture
            .source
            .search("SYNTHETIC_TAIL", 1)
            .unwrap()
            .results
            .is_empty()
    );
    let reference = &fixture.source.search("Aurora", 1).unwrap().results[0].source_ref;
    let read = fixture.source.read(reference, 0, 1_024).unwrap();
    assert!(!read.text.contains("SYNTHETIC_TAIL"));
    assert!(!read.text.contains("AAAA"));
    Fixture::message(
        &fixture.current,
        &format!("Expansion {}", "token=a ".repeat(7_000)),
    );
    let result = fixture.source.search("Expansion", 1).unwrap();
    assert!(result.partial);
    assert!(result.results.is_empty());
}

#[test]
fn progressive_reads_enforce_utf8_windows_and_argument_limits() {
    let fixture = Fixture::new();
    Fixture::message(
        &fixture.current,
        &format!("{}AuRoRa 中文", "前文".repeat(1_000)),
    );
    fixture.grant(true);
    let result = fixture.source.search("aurora 中文", 1).unwrap();
    let hit = &result.results[0];
    assert!(hit.text.contains("AuRoRa"));
    assert!(hit.offset > 0);
    let head = fixture.source.read(&hit.source_ref, 0, 5).unwrap();
    assert_eq!(head.end, 3);
    assert_eq!(head.text, "前");
    let next = fixture.source.read(&hit.source_ref, head.end, 6).unwrap();
    assert_eq!(next.text, "文前");
    assert!(fixture.source.read(&hit.source_ref, 1, 10).is_err());
    assert!(
        fixture
            .source
            .read(&hit.source_ref, 0, MAX_READ_BYTES + 1)
            .is_err()
    );
    for query in [
        "".into(),
        "\n".into(),
        "x".repeat(MAX_QUERY_BYTES + 1),
        vec!["x"; 65].join(" "),
    ] {
        assert!(fixture.source.search(&query, 1).is_err());
    }
    assert!(fixture.source.search("Aurora", 0).is_err());
    assert!(fixture.source.search("Aurora", 21).is_err());
    assert!(fixture.source.read("../../trace.jsonl", 0, 10).is_err());
}

#[test]
fn indexed_paths_never_choose_evidence_and_a_forged_header_is_rejected() {
    let fixture = Fixture::new();
    Fixture::message(&fixture.current, "Aurora real canonical");
    fixture.grant(true);
    let conn = rusqlite::Connection::open(fixture.store.index.path()).unwrap();
    conn.execute(
        "UPDATE runs SET run_dir='/outside',trace_path='/outside/trace.jsonl'",
        [],
    )
    .unwrap();
    assert_eq!(
        fixture.source.search("canonical", 1).unwrap().results.len(),
        1
    );
    let path = fixture.current.trace_writer.path();
    let content = std::fs::read_to_string(path).unwrap().replace(
        &fixture.current.session_id.to_string(),
        &SessionId::new().to_string(),
    );
    std::fs::write(path, content).unwrap();
    assert!(fixture.source.search("canonical", 1).is_err());
}

#[test]
fn torn_oversized_and_out_of_window_records_are_explicitly_partial() {
    use std::io::Write;
    let fixture = Fixture::new();
    Fixture::message(&fixture.current, &"x".repeat(MAX_RUN_BYTES * 2));
    Fixture::message(&fixture.current, "Aurora visible");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(fixture.current.trace_writer.path())
        .unwrap();
    file.write_all(b"{torn").unwrap();
    fixture.grant(true);
    let result = fixture.source.search("Aurora", 8).unwrap();
    assert!(result.partial);
    assert_eq!(result.results.len(), 1);
    assert!(result.scanned_bytes <= MAX_RUN_BYTES + MAX_HEADER_BYTES as usize);
}

#[test]
fn run_scan_and_result_counts_are_bounded() {
    let fixture = Fixture::new();
    for _ in 0..MAX_RUNS + 2 {
        let run = fixture
            .store
            .start_run(fixture.current.session_id, JobId::new(), RunId::new())
            .unwrap();
        Fixture::message(&run, "Aurora");
    }
    fixture.grant(true);
    let result = fixture.source.search("Aurora", 20).unwrap();
    assert!(result.partial);
    assert_eq!(result.results.len(), 20);
    assert!(result.scanned_runs <= MAX_RUNS);
    assert!(result.scanned_bytes <= MAX_RUNS * (MAX_RUN_BYTES + MAX_HEADER_BYTES as usize));
}

#[test]
fn legacy_storage_never_implicitly_authorizes_new_session_tools() {
    let mut fixture = Fixture::new();
    fixture.source.memory_directory = fixture.workspace.root.join("legacy-missing");
    assert_eq!(
        fixture.source.search("Aurora", 1).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert!(!fixture.source.memory_directory.exists());
}

#[cfg(unix)]
#[test]
fn symlinked_trace_and_run_directories_are_refused() {
    let fixture = Fixture::new();
    Fixture::message(&fixture.current, "Aurora");
    fixture.grant(true);
    let temp = tempfile::TempDir::new().unwrap();
    let copy = temp.path().join("trace.jsonl");
    let path = fixture.current.trace_writer.path();
    std::fs::copy(path, &copy).unwrap();
    std::fs::remove_file(path).unwrap();
    std::os::unix::fs::symlink(&copy, path).unwrap();
    assert!(fixture.source.search("Aurora", 1).is_err());
    std::fs::remove_file(path).unwrap();
    std::fs::copy(&copy, path).unwrap();
    let moved = temp.path().join("run");
    std::fs::rename(&fixture.current.run_dir, &moved).unwrap();
    std::os::unix::fs::symlink(moved, &fixture.current.run_dir).unwrap();
    assert!(fixture.source.search("Aurora", 1).is_err());
}

#[cfg(unix)]
#[test]
fn a_named_pipe_cannot_pin_a_scan_or_hold_the_memory_revocation_barrier() {
    use std::sync::mpsc;
    use std::time::Duration;

    let fixture = Fixture::new();
    Fixture::message(&fixture.current, "Aurora valid current");
    let other = fixture
        .store
        .start_run(fixture.current.session_id, JobId::new(), RunId::new())
        .unwrap();
    let path = other.trace_writer.path();
    std::fs::remove_file(path).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
    fixture.grant(true);
    let source = fixture.source.clone();
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let _ = sender.send(source.search("Aurora", 1));
    });
    let result = receiver.recv_timeout(Duration::from_secs(2));
    if result.is_err() {
        // Unstick a regressed blocking open so this negative test fails cleanly.
        let _unblock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        worker.join().unwrap();
        panic!("a non-regular evidence source blocked the scanner");
    }
    worker.join().unwrap();
    let result = result.unwrap().unwrap();
    assert!(result.partial);
    assert_eq!(result.results.len(), 1);
    fixture.grant(false);
    assert!(fixture.source.search("Aurora", 1).is_err());
}
