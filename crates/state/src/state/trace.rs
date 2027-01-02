//! Canonical append-only lifecycle traces and run directories.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::index::StateIndex;
use crate::types::RunId;
use rove_core::CallId;
use rove_foundation::events::{StreamEvent, TraceEntry};

/// Self-describing envelope for one `trace.jsonl` line.
///
/// Every line carries its own timestamp and monotonic sequence
/// number, so the file proves its own ordering without consulting SQLite.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceLine {
    /// RFC3339 UTC timestamp of when the line was written.
    pub ts: String,
    /// Monotonic per-run sequence assigned by the writer's in-memory counter.
    pub seq: u64,
    pub event: TraceEntry,
}

/// Sequence reserved for a trace's identity header.
///
/// Event sequences start at 1 because `after=0` means "everything", so 0 is the
/// one slot no event can occupy — which makes it the right home for a line that
/// describes the file instead of belonging to its stream.
pub const RUN_META_SEQ: u64 = 0;

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

/// Manages trace file writing for a run.
///
/// Each run gets a `trace.jsonl` file with one [`TraceLine`] envelope per
/// line. Sequence numbers are allocated from an in-memory counter seeded once
/// from the state index, so the append path no longer queries SQLite per
/// event. The file remains authoritative; the index is a derived cache that
/// keeps SSE continuation working unchanged.
#[derive(Clone)]
pub struct TraceWriter {
    path: PathBuf,
    run_id: Option<RunId>,
    index: Option<StateIndex>,
    next_seq: Arc<AtomicU64>,
    failed: Arc<AtomicBool>,
    acknowledged_dispatch: Arc<Mutex<Option<CallId>>>,
    history_projector: Arc<Mutex<super::history_projection::HistoryProjector>>,
}

/// Acknowledges a trace event only after append, flush and index persistence.
/// Pull-based dispatch streams must remain suspended until this succeeds.
#[derive(Clone, Copy)]
pub struct TraceFence<'a>(&'a TraceWriter);

impl TraceFence<'_> {
    pub fn append(self, event: &StreamEvent) -> std::io::Result<()> {
        if self.0.has_failed() {
            return Err(std::io::Error::other("run trace previously failed"));
        }
        self.0.append(event)?;
        if let Some(call_id) = dispatch_call_id(event) {
            *self
                .0
                .acknowledged_dispatch
                .lock()
                .expect("trace acknowledgement lock") = Some(call_id);
        }
        Ok(())
    }

    pub fn append_with_history(
        self,
        raw_event: &StreamEvent,
        persisted_event: &StreamEvent,
        project_history: bool,
    ) -> std::io::Result<()> {
        self.append(persisted_event)?;
        if project_history {
            let mut projector = self
                .0
                .history_projector
                .lock()
                .expect("history projector lock");
            let items = projector.project(raw_event);
            for item in items {
                let seq = self.0.append_history_with_seq(&item)?;
                projector.recorded(&item, seq);
            }
        }
        Ok(())
    }

    /// Verify that the supervisor durably recorded this dispatch before it
    /// resumed the engine stream. Each dispatch acknowledgement is single-use.
    pub fn verify_dispatch(self, call_id: CallId) -> std::io::Result<()> {
        let acknowledged = self
            .0
            .acknowledged_dispatch
            .lock()
            .expect("trace acknowledgement lock")
            .take();
        if !self.0.has_failed() && acknowledged == Some(call_id) {
            return Ok(());
        }
        self.0.record_result(Err(std::io::Error::other(
            "tool dispatch was not acknowledged by the run trace",
        )))
    }
}

/// Dispatch events can be nested inside delegated run envelopes.
pub fn dispatch_call_id(event: &StreamEvent) -> Option<CallId> {
    match event {
        StreamEvent::ToolCallStarted { call_id, .. } => Some(*call_id),
        StreamEvent::SubagentEvent { event, .. } => dispatch_call_id(event),
        _ => None,
    }
}

impl TraceWriter {
    pub fn fence(&self) -> TraceFence<'_> {
        TraceFence(self)
    }

    /// Create a new trace writer for the given run directory.
    pub fn new(run_dir: &Path) -> std::io::Result<Self> {
        fs::create_dir_all(run_dir)?;
        let path = run_dir.join("trace.jsonl");
        Ok(Self {
            path,
            run_id: None,
            index: None,
            next_seq: Arc::new(AtomicU64::new(1)),
            failed: Arc::new(AtomicBool::new(false)),
            acknowledged_dispatch: Arc::new(Mutex::new(None)),
            history_projector: Arc::new(Mutex::new(
                super::history_projection::HistoryProjector::new(),
            )),
        })
    }

    /// Open a self-describing file trace for an Engine without a StateStore.
    pub fn open_run(
        run_dir: &Path,
        session_id: crate::types::SessionId,
        job_id: crate::types::JobId,
        run_id: RunId,
    ) -> std::io::Result<Self> {
        let mut writer = Self::new(run_dir)?;
        let last_seq = super::initial_history::read_trace_high_water_seq(writer.path())?;
        if !writer.path().try_exists()? || writer.path().metadata()?.len() == 0 {
            writer.append_run_meta(session_id, job_id, run_id)?;
        }
        writer.next_seq = Arc::new(AtomicU64::new(last_seq.saturating_add(1)));
        Ok(writer)
    }

    pub fn for_run(run_dir: &Path, run_id: RunId, index: StateIndex) -> std::io::Result<Self> {
        let mut writer = Self::new(run_dir)?;
        writer.run_id = Some(run_id);
        writer.index = Some(index.clone());
        // Seed the in-memory counter from the durable high-water mark exactly
        // once; subsequent appends never query the database again.
        let last = index.last_event_seq(run_id)?;
        writer.next_seq = Arc::new(AtomicU64::new(last.saturating_add(1)));
        Ok(writer)
    }

    /// Append an event to the trace file with the next in-memory sequence.
    pub fn append(&self, event: &StreamEvent) -> std::io::Result<()> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        self.append_with_seq(seq, event)
    }

    /// Append an event with an interface-assigned sequence number.
    ///
    /// The in-memory counter is kept ahead of any explicitly provided seq so
    /// later counter-based appends cannot collide with it.
    pub fn append_with_seq(&self, seq: u64, event: &StreamEvent) -> std::io::Result<()> {
        self.next_seq
            .fetch_max(seq.saturating_add(1), Ordering::SeqCst);
        let line = TraceLine {
            ts: now_rfc3339(),
            seq,
            event: TraceEntry::Ui(event.clone()),
        };
        self.append_line(&line)?;
        if let (Some(index), Some(run_id)) = (&self.index, self.run_id) {
            // The index stores the bare event JSON so existing SSE/transcript
            // projections keep their wire format unchanged. It gets the same
            // authority-first redaction as the file: the index is what SSE
            // replays and the transcript projection read, so a credential that
            // only the trace file scrubbed would still reach a client.
            let bare = self.record_result(redact_event_json(event))?;
            self.record_result(index.append_event(run_id, seq, event, &bare))?;
        }
        Ok(())
    }

    /// Append an explicit model-visible history item. History lines share the
    /// run's monotonic sequence space so
    /// file ordering stays provable, but they are not projected into the
    /// event index: they never travel on SSE/transcript replays. The index
    /// high-water mark is still advanced so a writer restart cannot reuse a
    /// sequence number already written to the trace file.
    pub fn append_history(&self, item: &rove_core::history::HistoryItem) -> std::io::Result<()> {
        self.append_history_with_seq(item).map(|_| ())
    }

    pub fn append_history_with_seq(
        &self,
        item: &rove_core::history::HistoryItem,
    ) -> std::io::Result<u64> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let line = TraceLine {
            ts: now_rfc3339(),
            seq,
            event: TraceEntry::History(item.clone()),
        };
        self.append_line(&line)?;
        if let (Some(index), Some(run_id)) = (&self.index, self.run_id) {
            self.record_result(index.advance_event_seq(run_id, seq))?;
        }
        Ok(seq)
    }

    /// Open a resumed run's trace with the run it continues.
    ///
    /// rove owns a directory per run, so a resumed run gets its own trace file
    /// rather than appending to its predecessor's. This marker is what keeps
    /// the chain replayable from the files alone. It takes a sequence number
    /// like any other line, so the hand-off is itself ordered.
    pub fn has_opening_resume_link(&self) -> std::io::Result<bool> {
        let mut reader = BufReader::new(fs::File::open(&self.path)?);
        let mut first_line = String::new();
        reader.read_line(&mut first_line)?;
        Ok(matches!(
            serde_json::from_str::<TraceLine>(&first_line),
            Ok(TraceLine {
                seq: RUN_META_SEQ,
                event: TraceEntry::Meta(rove_foundation::events::RunMeta::RunIdentity {
                    resume_link: Some(_),
                    ..
                }),
                ..
            })
        ))
    }

    pub fn append_resume_link(&self, from_run: RunId, through_seq: u64) -> std::io::Result<()> {
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let line = TraceLine {
            ts: now_rfc3339(),
            seq,
            event: TraceEntry::Link(rove_foundation::events::TraceLink::ResumedFrom {
                from_run,
                through_seq,
            }),
        };
        self.append_line(&line)?;
        if let (Some(index), Some(run_id)) = (&self.index, self.run_id) {
            self.record_result(index.advance_event_seq(run_id, seq))?;
        }
        Ok(())
    }

    /// Write the run's identity as the trace's opening line.
    ///
    /// Without this, a run that died before its first
    /// `task_state.json` left a trace whose owning session was unknowable, so
    /// rebuilding a deleted index could not insert its `runs` row and the whole
    /// repair failed on a foreign key. Callers invoke this once, at run start.
    ///
    /// The line takes [`RUN_META_SEQ`] rather than drawing from the counter:
    /// the header is not an event, and `after=`/`Last-Event-ID` resumption is a
    /// wire contract keyed on the first event being seq 1. Spending a sequence
    /// number here would shift every event by one and silently replay
    /// `run_started` to a client that had already seen it.
    pub fn append_run_meta(
        &self,
        session_id: crate::types::SessionId,
        job_id: crate::types::JobId,
        run_id: RunId,
    ) -> std::io::Result<()> {
        self.append_opening_meta(session_id, job_id, run_id, None)
    }

    pub(super) fn append_opening_meta(
        &self,
        session_id: crate::types::SessionId,
        job_id: crate::types::JobId,
        run_id: RunId,
        resume_link: Option<rove_foundation::events::TraceLink>,
    ) -> std::io::Result<()> {
        let started_at = now_rfc3339();
        let line = TraceLine {
            ts: started_at.clone(),
            seq: RUN_META_SEQ,
            event: TraceEntry::Meta(rove_foundation::events::RunMeta::RunIdentity {
                session_id,
                job_id,
                run_id,
                started_at,
                resume_link,
            }),
        };
        self.append_line(&line)?;
        Ok(())
    }

    fn append_line(&self, line: &TraceLine) -> std::io::Result<String> {
        self.record_result(self.append_line_inner(line))
    }

    fn record_result<T>(&self, result: std::io::Result<T>) -> std::io::Result<T> {
        result.inspect_err(|_| {
            self.failed.store(true, Ordering::SeqCst);
        })
    }

    /// Whether any append failed, including writes through a clone. Later
    /// successful appends cannot restore a missing lifecycle or history line.
    pub fn has_failed(&self) -> bool {
        self.failed.load(Ordering::SeqCst)
    }

    fn append_line_inner(&self, line: &TraceLine) -> std::io::Result<String> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let json = serde_json::to_string(line).map_err(std::io::Error::other)?;
        // Authority-first: values the process has been told are credentials are
        // removed before the line is written, so `trace.jsonl` — the audit
        // surface a support request reads — never carries one. The evidence
        // export's pattern pass remains the backstop for values the runtime was
        // never told about, and still runs on read in the export and the trace
        // search.
        let json = rove_foundation::secrets::registry().redact_json_text(&json);
        writeln!(file, "{}", json)?;
        file.flush()?;
        file.sync_data()?;
        #[cfg(unix)]
        if line.seq == RUN_META_SEQ
            && let Some(parent) = self.path.parent()
        {
            std::fs::File::open(parent)?.sync_all()?;
        }
        Ok(json)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Serialize one canonical event for the durable index with the same
/// authority-first redaction the trace file gets.
///
/// Shared with the index repair path so a legacy or foreign trace cannot be
/// re-indexed into an unredacted row: repair is a failure path, and a
/// disclosure there would be no less a disclosure.
pub(crate) fn redact_event_json(event: &StreamEvent) -> std::io::Result<String> {
    let bare = serde_json::to_string(event).map_err(std::io::Error::other)?;
    Ok(rove_foundation::secrets::registry().redact_json_text(&bare))
}

/// Manages the run directory structure under `.rove/runs/<run_id>/`.
pub struct RunStore {
    base_dir: PathBuf,
    index: Option<StateIndex>,
}

impl RunStore {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            base_dir: state_dir.join("runs"),
            index: None,
        }
    }

    pub fn with_index(state_dir: &Path, index: StateIndex) -> Self {
        Self {
            base_dir: state_dir.join("runs"),
            index: Some(index),
        }
    }

    /// Get the directory path for a specific run.
    pub fn run_dir(&self, run_id: &RunId) -> PathBuf {
        self.base_dir.join(run_id.to_string())
    }

    /// Create a trace writer for a new run.
    pub fn create_trace(&self, run_id: &RunId) -> std::io::Result<TraceWriter> {
        let run_dir = self.run_dir(run_id);
        if let Some(index) = &self.index {
            TraceWriter::for_run(&run_dir, *run_id, index.clone())
        } else {
            TraceWriter::new(&run_dir)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RunId;
    use rove_foundation::secrets::{KNOWN_SECRET_MARKER, registry};

    fn model_status(message: &str) -> StreamEvent {
        StreamEvent::ModelStatus {
            status: "working".to_string(),
            message: message.to_string(),
        }
    }

    #[test]
    fn append_failure_survives_recovery_and_is_shared_with_clones() {
        use crate::types::{JobId, SessionId};
        use rove_core::history::HistoryItem;

        for kind in ["event", "history", "resume", "meta"] {
            let dir = tempfile::tempdir().unwrap();
            let writer = TraceWriter::new(dir.path()).unwrap();
            let clone = writer.clone();
            fs::create_dir(writer.path()).unwrap();
            let result = match kind {
                "event" => clone.append(&model_status("failed")),
                "history" => clone.append_history(&HistoryItem::Message(
                    rove_models::Message::assistant("failed"),
                )),
                "resume" => clone.append_resume_link(RunId::new(), 1),
                _ => clone.append_run_meta(SessionId::new(), JobId::new(), RunId::new()),
            };
            assert!(result.is_err(), "{kind}");
            assert!(writer.has_failed(), "{kind}");
            fs::remove_dir(writer.path()).unwrap();
            clone.append(&model_status("recovered")).unwrap();
            assert!(writer.has_failed(), "recovery must not hide lost {kind}");
        }
    }

    #[test]
    fn index_failure_is_retained_even_when_the_file_append_succeeds() {
        use crate::types::{JobId, SessionId};
        use rove_core::history::HistoryItem;

        for kind in ["event", "history", "resume"] {
            let dir = tempfile::tempdir().unwrap();
            let store = super::super::store::StateStore::new(dir.path());
            let run = store
                .start_run(SessionId::new(), JobId::new(), RunId::new())
                .unwrap();
            let connection = rusqlite::Connection::open(store.index.path()).unwrap();
            connection
                .execute_batch(
                    "CREATE TRIGGER fail_trace_index BEFORE UPDATE ON runs
                 BEGIN SELECT RAISE(ABORT, 'fixture refusal'); END;",
                )
                .unwrap();
            let writer = run.trace_writer.clone();
            let result = match kind {
                "event" => writer.append(&model_status("file only")),
                "history" => writer.append_history(&HistoryItem::Message(
                    rove_models::Message::assistant("file only"),
                )),
                _ => writer.append_resume_link(RunId::new(), 1),
            };
            assert!(result.is_err(), "{kind}");
            assert_eq!(
                fs::read_to_string(writer.path()).unwrap().lines().count(),
                2
            );
            connection
                .execute_batch("DROP TRIGGER fail_trace_index;")
                .unwrap();
            writer.append(&model_status("recovered")).unwrap();
            assert!(run.trace_writer.has_failed(), "{kind}");
        }
    }

    #[test]
    fn a_known_credential_never_reaches_the_trace_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let run_id = RunId::new();
        let writer = RunStore::new(dir.path()).create_trace(&run_id).unwrap();

        // Matches no pattern the backstop knows: only the registry can remove it.
        let canary = "trace-known-credential-canary-6d2a";
        assert!(registry().register_value(canary));
        writer
            .append(&model_status(&format!("carrying {canary} onward")))
            .unwrap();

        let written = std::fs::read_to_string(writer.path()).unwrap();
        assert!(!written.contains(canary), "{written}");
        assert!(written.contains(KNOWN_SECRET_MARKER), "{written}");
        assert!(written.contains("onward"));
    }

    #[test]
    fn an_unregistered_lookalike_is_left_to_the_backstop() {
        let dir = tempfile::TempDir::new().unwrap();
        let run_id = RunId::new();
        let writer = RunStore::new(dir.path()).create_trace(&run_id).unwrap();

        // The trace writer applies the *authority* pass only. A key-shaped
        // string the runtime was never told about is the export's and the trace
        // search's business, and reaching into it here would mangle text the
        // runtime has no knowledge about.
        let lookalike = "sk-not-a-registered-credential";
        writer.append(&model_status(lookalike)).unwrap();

        let written = std::fs::read_to_string(writer.path()).unwrap();
        assert!(written.contains(lookalike), "{written}");
    }

    #[test]
    fn the_indexed_event_json_is_redacted_like_the_trace_line() {
        let canary = "index-known-credential-canary-4f81";
        assert!(registry().register_value(canary));
        let event = model_status(&format!("indexed {canary}"));

        let bare = redact_event_json(&event).unwrap();
        assert!(!bare.contains(canary), "{bare}");
        assert!(bare.contains(KNOWN_SECRET_MARKER), "{bare}");
        // The redacted JSON is still a canonical event, so SSE replay and the
        // transcript projection keep decoding it.
        let decoded: StreamEvent = serde_json::from_str(&bare).unwrap();
        assert!(matches!(decoded, StreamEvent::ModelStatus { .. }));
    }

    #[test]
    fn a_declared_secret_field_is_redacted_in_a_trace_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let run_id = RunId::new();
        let writer = RunStore::new(dir.path()).create_trace(&run_id).unwrap();

        // `password` is a naming-convention declaration, so its value goes even
        // though "innocent-value" looks like nothing at all. The declaration is
        // matched structurally, which is why the credential sits in a real
        // object field rather than inside a string.
        writer
            .append(&StreamEvent::ToolCallStarted {
                hook: None,
                call_id: rove_core::CallId::new(),
                tool_use_id: None,
                name: "shell".to_string(),
                args: serde_json::json!({ "password": "innocent-value" }),
            })
            .unwrap();

        let written = std::fs::read_to_string(writer.path()).unwrap();
        assert!(!written.contains("innocent-value"), "{written}");
        assert!(
            written.contains(rove_foundation::secrets::DECLARED_SECRET_FIELD_MARKER),
            "{written}"
        );
        // The line is still a well-formed trace envelope.
        let line: TraceLine = serde_json::from_str(written.trim()).unwrap();
        assert_eq!(line.seq, 1);
    }

    /// The durable consequence of a credential that contains `"`: the line has
    /// to stay parseable, or the reader that replays the trace drops the event
    /// and resume loses it.
    #[test]
    fn a_quote_bearing_credential_leaves_a_readable_trace_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let run_id = RunId::new();
        let writer = RunStore::new(dir.path()).create_trace(&run_id).unwrap();

        let canary = "quote\"canary";
        assert!(registry().register_value(canary));
        writer
            .append(&model_status(&format!("carrying {canary} onward")))
            .unwrap();

        let written = std::fs::read_to_string(writer.path()).unwrap();
        assert!(!written.contains("quote\\\"canary"), "{written}");
        assert!(written.contains(KNOWN_SECRET_MARKER), "{written}");
        let line: TraceLine = serde_json::from_str(written.trim())
            .unwrap_or_else(|error| panic!("{error}: {written}"));
        assert_eq!(line.seq, 1);
    }

    #[test]
    fn fence_append_with_history_projects_ui_and_history_and_respects_flag() {
        use crate::types::{JobId, PromptCompactionState, SessionId};
        use rove_core::history::HistoryItem;

        let dir = tempfile::TempDir::new().unwrap();
        let writer = TraceWriter::new(dir.path()).unwrap();

        let started = StreamEvent::RunStarted {
            run_id: RunId::new(),
            job_id: JobId::new(),
            user_message: "first message".to_string(),
            content_blocks: Vec::new(),
        };
        let assistant = StreamEvent::LlmMessage {
            full: "reply one".to_string(),
            usage: rove_models::Usage::default(),
            tool_calls: Vec::new(),
            assistant_turn: None,
            aborted: false,
        };
        let steer_accepted = StreamEvent::SteerAccepted {
            id: "s1".to_string(),
            content: "second message".to_string(),
        };
        let steer_applied = StreamEvent::SteerApplied {
            id: "s1".to_string(),
            content_blocks: Vec::new(),
        };
        let compacted = StreamEvent::PromptCompacted {
            summary: Some("summarized first turn".to_string()),
            state: PromptCompactionState {
                retained_history_messages: Some(1),
                source_message_count: 2,
                ..PromptCompactionState::default()
            },
            usage: None,
        };

        for event in [
            &started,
            &assistant,
            &steer_accepted,
            &steer_applied,
            &compacted,
        ] {
            writer
                .fence()
                .append_with_history(event, event, true)
                .unwrap();
        }

        let lines: Vec<TraceLine> = fs::read_to_string(writer.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();

        let ui_count = lines
            .iter()
            .filter(|line| matches!(line.event, TraceEntry::Ui(_)))
            .count();
        assert_eq!(ui_count, 5);

        let history_records: Vec<(u64, HistoryItem)> = lines
            .iter()
            .filter_map(|line| match &line.event {
                TraceEntry::History(item) => Some((line.seq, item.clone())),
                _ => None,
            })
            .collect();
        // RunStarted (1), LlmMessage (1), SteerApplied (1), PromptCompacted (1)
        assert_eq!(history_records.len(), 4);
        assert!(matches!(history_records[0].1, HistoryItem::Message(_)));
        assert!(matches!(history_records[1].1, HistoryItem::Message(_)));
        assert!(matches!(history_records[2].1, HistoryItem::Message(_)));
        let expected_cutoff = history_records[1].0;
        match &history_records[3].1 {
            HistoryItem::Compacted(item) => {
                assert_eq!(item.compacted_through_seq, Some(expected_cutoff));
                assert_eq!(item.summary, "summarized first turn");
                assert_eq!(item.covered_messages, 2);
            }
            other => panic!("expected compacted item, got {other:?}"),
        }

        // When project_history is false, only TraceEntry::Ui is written.
        let disabled_dir = tempfile::TempDir::new().unwrap();
        let disabled_writer = TraceWriter::new(disabled_dir.path()).unwrap();
        let _ = SessionId::new();
        disabled_writer
            .fence()
            .append_with_history(&started, &started, false)
            .unwrap();
        disabled_writer
            .fence()
            .append_with_history(&compacted, &compacted, false)
            .unwrap();
        let disabled_lines: Vec<TraceLine> = fs::read_to_string(disabled_writer.path())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(disabled_lines.len(), 2);
        assert!(
            disabled_lines
                .iter()
                .all(|line| matches!(line.event, TraceEntry::Ui(_)))
        );
    }
}
