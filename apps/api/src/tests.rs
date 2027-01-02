use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

fn assistant_tool_round(ids: &[&str]) -> Message {
    Message::assistant_with_tool_calls(
        "tool round",
        ids.iter()
            .map(|id| rove_foundation::types::ToolCallRef {
                id: (*id).to_string(),
                name: format!("tool_{id}"),
                args: serde_json::json!({ "id": id }),
            })
            .collect(),
    )
}

fn completed(output: Option<&str>) -> StreamEvent {
    StreamEvent::RunCompleted {
        reason: TerminationReason::Final,
        output: output.map(str::to_string),
    }
}

#[test]
fn the_successor_start_budget_backs_off_exponentially_and_stays_bounded() {
    // The initial failed start is attempt 1, so the re-drains it can still
    // schedule are attempts 2..=FOLLOWUP_START_MAX_ATTEMPTS.
    assert_eq!(followup_redrive_backoff(1), Duration::from_millis(1_000));
    assert_eq!(followup_redrive_backoff(2), Duration::from_millis(2_000));
    // The last attempt that can schedule a re-drain already sits on the cap,
    // so a larger budget could not turn into a longer wait.
    assert_eq!(
        followup_redrive_backoff(FOLLOWUP_START_MAX_ATTEMPTS - 1),
        FOLLOWUP_REDRIVE_MAX_BACKOFF
    );
    assert_eq!(followup_redrive_backoff(32), FOLLOWUP_REDRIVE_MAX_BACKOFF);
    // 1s + 2s + 4s + 8s + 15s — the ~30s window a transient failure has to
    // clear before the successor escalates to needs_attention.
    assert_eq!(
        (1..FOLLOWUP_START_MAX_ATTEMPTS)
            .map(followup_redrive_backoff)
            .sum::<Duration>(),
        Duration::from_millis(30_000)
    );
}

#[test]
fn a_terminal_without_a_credential_must_match_exactly() {
    assert!(terminal_events_match(
        &completed(Some("the same answer")),
        &completed(Some("the same answer"))
    ));
    // No credential is involved, so redaction is the identity and any
    // divergence is a real one: this is the ordinary durability check.
    assert!(!terminal_events_match(
        &completed(Some("the same answer")),
        &completed(Some("a different answer"))
    ));
    assert!(!terminal_events_match(
        &completed(Some("an answer")),
        &completed(None)
    ));
    assert!(terminal_events_match(&completed(None), &completed(None)));
    // A reason change is a mismatch even when the text is identical.
    assert!(!terminal_events_match(
        &completed(Some("an answer")),
        &StreamEvent::RunCompleted {
            reason: TerminationReason::Error,
            output: Some("an answer".to_string()),
        }
    ));
}

#[test]
fn a_durable_terminal_must_be_the_redaction_of_the_live_one() {
    let canary = "durable-terminal-credential-canary-1f7c4b";
    assert!(rove_foundation::secrets::registry().register_value(canary));
    let live = completed(Some(&format!("keep-terminal-tail {canary}")));
    // The durable row is what the index stored: the same text, redacted.
    let durable = completed(Some(&format!(
        "keep-terminal-tail {}",
        rove_foundation::secrets::KNOWN_SECRET_MARKER
    )));
    assert!(
        terminal_events_match(&durable, &live),
        "the redacted durable copy is the persisted form of the live terminal"
    );
    // A difference the authority does not explain is still a mismatch, so
    // the fallback cannot absorb unrelated divergence.
    let unrelated = completed(Some(&format!(
        "a different tail {}",
        rove_foundation::secrets::KNOWN_SECRET_MARKER
    )));
    assert!(!terminal_events_match(&unrelated, &live));
    // And a live value with no credential in it cannot be explained by a
    // durable copy that has a marker.
    assert!(!terminal_events_match(
        &durable,
        &completed(Some("keep-terminal-tail"))
    ));
}

/// Whether the durability gate can meet a terminal the *declared-field* pass
/// rewrote rather than the value pass.
///
/// The gate requires [`KNOWN_SECRET_MARKER`] before it will treat the durable
/// row as a redacted copy. If a terminal could persist carrying only
/// [`DECLARED_SECRET_FIELD_MARKER`], that run would be judged lost. It cannot:
/// `RunCompleted.output` is a *string* in the trace envelope, and the
/// declared-field pass replaces only the value of a declared key at document
/// level (`"secret": <value>`) — it never descends into a string body. The
/// value pass is the only pass that rewrites string content, and its marker is
/// the one the gate looks for.
///
/// Written through the real trace writer and read back, rather than asserted
/// from the source, so this fails if a later pass starts reaching inside
/// output strings.
///
/// What the last two assertions pin is the gate's *deciding* conjunct: the
/// durable output must be exactly what redacting the live output produces.
/// They deliberately do not claim to pin the `contains(KNOWN_SECRET_MARKER)`
/// conjunct — see [`terminal_events_match`], where that conjunct is documented
/// as subsumed by this one for as long as the value pass writes the marker.
#[test]
fn a_terminal_output_cannot_persist_with_only_the_declared_field_marker() {
    use rove_state::state::trace::{TraceLine, TraceWriter};

    // Armed, so the convention field list participates at all.
    let canary = "declared-terminal-arming-canary-6a2e";
    assert!(rove_foundation::secrets::registry().register_value(canary));
    // A terminal answer that is itself JSON and names convention secret
    // fields, with one registered credential inside it.
    let live_output = format!(
        "{{\"answer\":\"keep-terminal-tail\",\"secret\":\"ordinary value\",\"api_key\":\"{canary}\"}}"
    );

    let temp = tempfile::TempDir::new().unwrap();
    let writer = TraceWriter::new(temp.path()).unwrap();
    writer.append(&completed(Some(&live_output))).unwrap();
    let line = std::fs::read_to_string(writer.path()).unwrap();
    let durable: TraceLine = serde_json::from_str(line.trim_end()).unwrap();
    let durable_event = match durable.event {
        rove_foundation::events::TraceEntry::Ui(event) => event,
        other => panic!("the terminal line round-trips as a UI event: {other:?}"),
    };
    let StreamEvent::RunCompleted {
        output: Some(durable_output),
        ..
    } = durable_event
    else {
        panic!("the terminal line round-trips as a terminal event");
    };

    assert!(
        !durable_output.contains(rove_foundation::secrets::DECLARED_SECRET_FIELD_MARKER),
        "the declared-field pass reached inside the output string: {durable_output}"
    );
    assert!(
        durable_output.contains(rove_foundation::secrets::KNOWN_SECRET_MARKER),
        "{durable_output}"
    );
    // The gate accepts the pair instead of judging the run lost, and it does
    // so because redacting the live output reproduces the durable one byte
    // for byte — the deciding rule, asserted directly rather than inferred
    // from the acceptance.
    assert_eq!(
        rove_foundation::secrets::registry().redact_text(&live_output),
        durable_output
    );
    assert!(terminal_events_match(
        &completed(Some(&durable_output)),
        &completed(Some(&live_output))
    ));

    // The rule is equality, not "contains a marker": a durable row that
    // differs by one byte the authority does not account for is refused even
    // though it still carries the marker.
    let tampered = durable_output.replace("keep-terminal-tail", "keep-terminal-tai1");
    assert_ne!(tampered, durable_output);
    assert!(tampered.contains(rove_foundation::secrets::KNOWN_SECRET_MARKER));
    assert!(
        !terminal_events_match(&completed(Some(&tampered)), &completed(Some(&live_output))),
        "a durable row the authority does not reproduce must be a mismatch"
    );
}

/// The residual this comparison cannot decide, pinned so it stays visible.
///
/// Redaction maps every registered credential to one marker and the durable
/// row keeps nothing else about it, so two terminals whose outputs differ
/// only in *which* credential they carry are indistinguishable here and are
/// accepted as the same terminal. Deciding that case would require
/// persisting a credential-derived fingerprint, which is a durable artifact
/// derived from secret material — the thing this registry exists to avoid.
/// The ambiguity is registered in design §14.3; this test fails loudly if
/// someone later narrows it, and documents the behavior if they do not.
#[test]
fn two_terminal_credentials_are_indistinguishable_once_redacted() {
    let first = "first-terminal-credential-canary-2b8d";
    let second = "second-terminal-credential-canary-5c31";
    let registry = rove_foundation::secrets::registry();
    assert!(registry.register_value(first));
    assert!(registry.register_value(second));
    let live = completed(Some(second));
    let durable_from_first = completed(Some(&registry.redact_text(first)));
    // Both durable copies are the same marker string: nothing distinguishes
    // the first credential from the second once it has been redacted.
    assert_eq!(registry.redact_text(first), registry.redact_text(second));
    assert!(
        terminal_events_match(&durable_from_first, &live),
        "documented residual: credential identity does not survive redaction"
    );
}

#[test]
fn product_follow_up_closes_only_missing_parallel_tool_results() {
    let assistant = assistant_tool_round(&["call-a", "call-b", "call-c"]);
    let result_b = Message::tool("durable result b", Some("call-b".to_string()));
    let result_a = Message::tool("durable result a", Some("call-a".to_string()));
    let next = Message::user("next turn");

    let closed = close_product_follow_up_tool_rounds(vec![
        assistant.clone(),
        result_b.clone(),
        result_a.clone(),
        next.clone(),
    ])
    .unwrap();

    assert_eq!(
        closed,
        vec![
            assistant,
            result_b,
            result_a,
            Message::tool(UNKNOWN_PRODUCT_TOOL_RESULT, Some("call-c".to_string())),
            next,
        ]
    );
}

#[test]
fn product_follow_up_closes_an_all_missing_tool_round_at_the_tail() {
    let assistant = assistant_tool_round(&["call-a", "call-b"]);

    let closed = close_product_follow_up_tool_rounds(vec![assistant.clone()]).unwrap();

    assert_eq!(
        closed,
        vec![
            assistant,
            Message::tool(UNKNOWN_PRODUCT_TOOL_RESULT, Some("call-a".to_string())),
            Message::tool(UNKNOWN_PRODUCT_TOOL_RESULT, Some("call-b".to_string())),
        ]
    );
}

#[test]
fn product_follow_up_preserves_a_complete_tool_round() {
    let messages = vec![
        assistant_tool_round(&["call-a", "call-b"]),
        Message::tool("durable result b", Some("call-b".to_string())),
        Message::tool("durable result a", Some("call-a".to_string())),
        Message::assistant("round complete"),
    ];

    assert_eq!(
        close_product_follow_up_tool_rounds(messages.clone()).unwrap(),
        messages
    );
}

#[test]
fn product_follow_up_drops_orphan_results_from_a_truncated_tail() {
    let next = Message::user("continue after checkpoint");

    let closed = close_product_follow_up_tool_rounds(vec![
        Message::tool("orphan result", Some("truncated-call".to_string())),
        next.clone(),
    ])
    .unwrap();

    assert_eq!(closed, vec![next]);
}

#[test]
fn product_follow_up_preserves_compatibility_tool_results_without_native_ids() {
    let messages = vec![
        Message::assistant("compatibility tool call"),
        Message::tool("durable compatibility result", None),
        Message::assistant("round complete"),
    ];

    assert_eq!(
        close_product_follow_up_tool_rounds(messages.clone()).unwrap(),
        messages
    );
}

#[test]
fn product_follow_up_rejects_duplicate_assistant_tool_call_ids() {
    let error = close_product_follow_up_tool_rounds(vec![assistant_tool_round(&[
        "duplicate",
        "duplicate",
    ])])
    .unwrap_err();

    assert_eq!(
        error.code,
        ProductErrorCode::ProductSessionRuntimeStateCorrupt.as_str()
    );
}

#[test]
fn product_follow_up_rejects_empty_native_tool_call_ids() {
    let assistant_error =
        close_product_follow_up_tool_rounds(vec![assistant_tool_round(&["  "])]).unwrap_err();
    assert_eq!(
        assistant_error.code,
        ProductErrorCode::ProductSessionRuntimeStateCorrupt.as_str()
    );

    let result_error = close_product_follow_up_tool_rounds(vec![Message::tool(
        "invalid native result",
        Some(String::new()),
    )])
    .unwrap_err();
    assert_eq!(
        result_error.code,
        ProductErrorCode::ProductSessionRuntimeStateCorrupt.as_str()
    );
}

/// `GET /jobs/{job_id}/state` is a typed response, so the salvage marker has
/// to be readable from it without parsing the opaque event payload: a client
/// must be able to tell a stop that kept partial text from a complete
/// answer, from a stop that produced nothing, and from a failed turn.
///
/// The marker is omitted, never sent as `false`, so every response for an
/// unmarked message keeps the bytes it had before the field existed.
#[test]
fn job_state_marks_only_a_salvaged_partial_answer() {
    let aborted = job_state_with(vec![llm_message("cut short", true)]);
    let aborted = serde_json::to_value(&aborted).unwrap();
    assert_eq!(
        aborted["answer_aborted"],
        serde_json::json!(true),
        "a salvaged partial is marked: {aborted}"
    );

    for (case, events) in [
        ("a complete answer", vec![llm_message("all of it", false)]),
        ("a stop that produced nothing", Vec::new()),
        (
            "a failed turn",
            vec![StreamEvent::RunCompleted {
                reason: rove_foundation::types::TerminationReason::Error,
                output: None,
            }],
        ),
    ] {
        let value = serde_json::to_value(job_state_with(events.clone())).unwrap();
        assert!(
            value.get("answer_aborted").is_none(),
            "{case} must not carry the marker: {value}"
        );
        let serialized = serde_json::to_string(&job_state_with(events)).unwrap();
        assert!(
            !serialized.contains("answer_aborted"),
            "{case} must keep its previous bytes: {serialized}"
        );
        let decoded: JobStateResponse = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            serde_json::to_string(&decoded).unwrap(),
            serialized,
            "{case} round-trips byte-for-byte"
        );
    }
}

fn llm_message(full: &str, aborted: bool) -> StreamEvent {
    StreamEvent::LlmMessage {
        full: full.to_string(),
        usage: rove_models::Usage::default(),
        tool_calls: Vec::new(),
        assistant_turn: None,
        aborted,
    }
}

/// `job_state_from_events` is the production constructor the route uses, so
/// this test fails if the route stops deriving the marker — including if the
/// field were wired as a constant.
fn job_state_with(events: Vec<StreamEvent>) -> JobStateResponse {
    let events = events
        .into_iter()
        .enumerate()
        .map(|(index, event)| JobStreamEvent {
            seq: index as u64 + 1,
            event,
        })
        .collect::<Vec<_>>();
    job_state_from_events(
        JobId::new(),
        RunId::new(),
        None,
        RunStatus::Cancelled,
        events,
        PendingResponses::default(),
    )
}

/// `llm_message` is how an aborted turn reaches a live client, so the
/// salvage marker has to survive the SSE frame itself — not just the
/// in-process event. The event name must stay `llm_message`, because that
/// is what a client written before this field dispatches on. The OpenAPI
/// projection of this event is an opaque object
/// (`#[schema(value_type = Object)]`), so the additive field changes no
/// documented schema; the typed `JobStateResponse` and transcript segment
/// fields are where the marker is part of the documented contract.
#[tokio::test]
async fn sse_frame_carries_the_aborted_marker_on_llm_message() {
    let frame = sse_event(JobStreamEvent {
        seq: 7,
        event: StreamEvent::LlmMessage {
            full: "cut short".to_string(),
            usage: rove_models::Usage::default(),
            tool_calls: Vec::new(),
            assistant_turn: None,
            aborted: true,
        },
    })
    .expect("an llm_message frame must serialize");
    // Rendered through the same `Sse` response the route returns, so the
    // assertions below are about the bytes a client actually reads.
    let stream = futures::stream::iter(vec![frame]).map(Ok::<Event, std::convert::Infallible>);
    let response = axum::response::IntoResponse::into_response(Sse::new(stream));
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();

    assert!(
        text.contains("event: llm_message"),
        "the frame name must not change: {text}"
    );
    assert!(
        text.contains(r#""type":"llm_message""#),
        "the payload keeps its variant tag: {text}"
    );
    assert!(
        text.contains(r#""aborted":true"#),
        "the salvage marker must reach the wire: {text}"
    );
    assert!(
        text.contains(r#""v":"#),
        "the frame keeps its protocol version first: {text}"
    );
}

async fn publish_terminal_event_after_barrier(
    record: &JobRecord,
    event: StreamEvent,
    finalized: &AtomicBool,
) {
    finalized.store(true, Ordering::SeqCst);
    append_job_event(record, event).await;
}

#[tokio::test]
async fn terminal_event_updates_live_status_after_finalization_barrier() {
    let temp = tempfile::tempdir().unwrap();
    let (tx, _) = broadcast::channel(EVENT_BUFFER);
    let (completion, _) = watch::channel(false);
    let workspace = Workspace::detect(std::env::current_dir().unwrap().as_path()).unwrap();
    let mut config = AppConfig::default();
    config.rebase_to_workspace(&workspace.root);
    let record = JobRecord {
        ownership: Arc::new(
            host_ownership::ApiOwnership::acquire(&temp.path().join("product.sqlite")).unwrap(),
        ),
        session_id: SessionId::new(),
        job_id: JobId::new(),
        run_id: RunId::new(),
        workspace,
        config,
        message: "test".to_string(),
        start_in_plan_mode: false,
        content_blocks: Vec::new(),
        resumed_from_run_id: None,
        resume_state: None,
        product_session_id: None,
        product_store: None,
        attachment_storage: None,
        product_model_config: None,
        run_model_snapshot: None,
        followup_control_id: None,
        status: Mutex::new(RunStatus::Running),
        events: Mutex::new(Vec::new()),
        pending_approvals: Mutex::new(HashMap::new()),
        pending_plan_approvals: Mutex::new(HashMap::new()),
        pending_inputs: Mutex::new(HashMap::new()),
        tx,
        handle: Mutex::new(None),
        control: Mutex::new(None),
        control_event_trace: Mutex::new(None),
        control_event_trace_lock: Mutex::new(()),
        control_lifecycle_lock: Mutex::new(()),
        pending_product_events: Mutex::new(Vec::new()),
        completion,
        cancel_token: CancellationToken::new(),
        subagents: rove_tools::delegate::SubagentRegistry::default(),
    };
    let finalized = AtomicBool::new(false);

    publish_terminal_event_after_barrier(
        &record,
        StreamEvent::RunCompleted {
            reason: TerminationReason::StepLimit,
            output: None,
        },
        &finalized,
    )
    .await;

    assert!(finalized.load(Ordering::SeqCst));
    assert_eq!(*record.status.lock().await, RunStatus::Done);
    let events = record.events.lock().await;
    assert!(matches!(
        events.last().map(|event| &event.event),
        Some(StreamEvent::RunCompleted { .. })
    ));
}

#[tokio::test]
async fn completion_guard_notifies_when_a_supervisor_panics() {
    let (completion, mut receiver) = watch::channel(false);
    let handle = tokio::spawn(async move {
        let _guard = JobCompletionGuard::new(completion);
        panic!("supervisor panic fixture");
    });

    assert!(handle.await.is_err());
    receiver.changed().await.unwrap();
    assert!(*receiver.borrow());
}

#[tokio::test]
async fn completion_waiter_waits_for_registration_gap_to_close() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (_state, record, _) = test_job_record(&temp_dir).await;
    assert!(record.handle.lock().await.is_none());

    let waiting_record = Arc::clone(&record);
    let waiter = tokio::spawn(async move {
        wait_for_job_completion(&waiting_record).await;
    });
    tokio::task::yield_now().await;
    assert!(
        !waiter.is_finished(),
        "a live record must not look complete merely because its supervisor is registering"
    );

    record.completion.send_replace(true);
    tokio::time::timeout(Duration::from_secs(1), waiter)
        .await
        .expect("completion waiter should observe the durable completion signal")
        .unwrap();
}

#[tokio::test]
async fn live_job_event_stream_includes_terminal_then_closes() {
    let (sender, receiver) = broadcast::channel(EVENT_BUFFER);
    let mut stream = live_job_event_stream(receiver, 0);
    sender
        .send(JobStreamEvent {
            seq: 1,
            event: StreamEvent::ModelStatus {
                status: "running".to_string(),
                message: "working".to_string(),
            },
        })
        .unwrap();
    sender
        .send(JobStreamEvent {
            seq: 2,
            event: StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("done".to_string()),
            },
        })
        .unwrap();

    assert_eq!(stream.next().await.unwrap().seq, 1);
    assert_eq!(stream.next().await.unwrap().seq, 2);
    assert!(stream.next().await.is_none());
    assert_eq!(sender.receiver_count(), 0);
}

#[tokio::test]
async fn persisted_terminal_waits_for_the_live_finalization_barrier() {
    let (sender, receiver) = broadcast::channel(EVENT_BUFFER);
    let terminal = JobStreamEvent {
        seq: 1,
        event: StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            output: Some("persisted first".to_string()),
        },
    };
    let mut stream =
        replay_and_live_job_event_stream(vec![terminal.clone()], RunStatus::Running, receiver, 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), stream.next())
            .await
            .is_err(),
        "persisted terminal must remain behind the live finalization barrier"
    );
    sender.send(terminal.clone()).unwrap();

    let emitted = stream.next().await.expect("terminal event");
    assert_eq!(emitted.seq, terminal.seq);
    assert!(matches!(
        emitted.event,
        StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        }
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .expect("terminal replay must close promptly")
            .is_none()
    );
    assert_eq!(sender.receiver_count(), 0);
}

#[tokio::test]
async fn already_replayed_live_terminal_still_closes_the_stream() {
    let (sender, receiver) = broadcast::channel(EVENT_BUFFER);
    let mut stream = replay_and_live_job_event_stream(Vec::new(), RunStatus::Running, receiver, 1);
    sender
        .send(JobStreamEvent {
            seq: 1,
            event: StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("already replayed".to_string()),
            },
        })
        .unwrap();

    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .expect("an already replayed terminal must still close live delivery")
            .is_none()
    );
    assert_eq!(sender.receiver_count(), 0);
}

async fn test_job_record(temp_dir: &tempfile::TempDir) -> (ApiState, Arc<JobRecord>, StateIndex) {
    let mut workspace = Workspace::detect(temp_dir.path()).unwrap();
    let mut config = AppConfig::default();
    config.rebase_to_workspace(&workspace.root);
    workspace.state_dir = config.state_dir();
    workspace.ensure_state_dir().unwrap();
    let state = ApiState::new(workspace.clone(), config.clone()).unwrap();
    let (tx, _) = broadcast::channel(EVENT_BUFFER);
    let (completion, _) = watch::channel(false);
    let record = Arc::new(JobRecord {
        ownership: state.inner._ownership.clone(),
        session_id: SessionId::new(),
        job_id: JobId::new(),
        run_id: RunId::new(),
        workspace,
        config,
        message: "test interaction".to_string(),
        start_in_plan_mode: false,
        content_blocks: Vec::new(),
        resumed_from_run_id: None,
        resume_state: None,
        product_session_id: None,
        product_store: None,
        attachment_storage: None,
        product_model_config: None,
        run_model_snapshot: None,
        followup_control_id: None,
        status: Mutex::new(RunStatus::Running),
        events: Mutex::new(Vec::new()),
        pending_approvals: Mutex::new(HashMap::new()),
        pending_plan_approvals: Mutex::new(HashMap::new()),
        pending_inputs: Mutex::new(HashMap::new()),
        tx,
        handle: Mutex::new(None),
        control: Mutex::new(None),
        control_event_trace: Mutex::new(None),
        control_event_trace_lock: Mutex::new(()),
        control_lifecycle_lock: Mutex::new(()),
        pending_product_events: Mutex::new(Vec::new()),
        completion,
        cancel_token: CancellationToken::new(),
        subagents: rove_tools::delegate::SubagentRegistry::default(),
    });
    let state_store = state_store_for_record(&record);
    let run_dir = state_store.run_store.run_dir(&record.run_id);
    state_store
        .index
        .record_run_started(
            record.session_id,
            record.job_id,
            record.run_id,
            &run_dir,
            &run_dir.join("trace.jsonl"),
        )
        .unwrap();
    state
        .inner
        .jobs
        .write()
        .await
        .insert(record.job_id, Arc::clone(&record));
    (state, record, state_store.index)
}

#[tokio::test]
async fn artifact_failure_closes_live_and_replayed_streams_without_success() {
    use axum::response::IntoResponse;

    for blocked in ["task_state.json", "report.json", "recovered_trace"] {
        let temp = tempfile::tempdir().unwrap();
        let (state, record, _) = test_job_record(&temp).await;
        let store = state_store_for_record(&record);
        let run = store
            .start_run(record.session_id, record.job_id, record.run_id)
            .unwrap();
        if blocked == "recovered_trace" {
            let trace = &run.trace_writer;
            let original = trace.path().with_extension("before");
            std::fs::rename(trace.path(), &original).unwrap();
            std::fs::create_dir(trace.path()).unwrap();
            assert!(
                trace
                    .append_history(&rove_core::history::HistoryItem::Message(
                        rove_models::Message::assistant("lost history"),
                    ))
                    .is_err()
            );
            std::fs::remove_dir(trace.path()).unwrap();
            std::fs::rename(original, trace.path()).unwrap();
        } else {
            std::fs::create_dir(run.run_dir.join(blocked)).unwrap();
        }
        let engine = build_engine(EngineOptions {
            model: Box::new(FakeModelClient::new("ready".to_owned())),
            workspace: &record.workspace,
            config: &record.config,
            max_steps: 1,
            agent_selector: None,
            approval_policy: ApprovalPolicy::Auto,
            input_provider: None,
            approval_provider: None,
            plan_approval_provider: None,
            environment: None,
            run_model_snapshot: None,
        })
        .await
        .unwrap();
        let live = job_events(
            State(state.clone()),
            Path(record.job_id),
            Query(JobEventsQuery { after: None }),
            HeaderMap::new(),
        )
        .await
        .unwrap()
        .into_response();
        let reader =
            tokio::spawn(async move { axum::body::to_bytes(live.into_body(), usize::MAX).await });
        start_job_supervisor(
            state.clone(),
            JobLaunch {
                record: Arc::clone(&record),
                engine,
                run,
                product_turn: None,
                startup_events: Vec::new(),
            },
        )
        .await;
        wait_for_job_completion(&record).await;
        let body = tokio::time::timeout(Duration::from_secs(5), reader)
            .await
            .unwrap()
            .unwrap();
        assert!(
            body.is_err(),
            "failed persistence must interrupt the SSE transport: {blocked}"
        );
        assert_eq!(job_state_response(&record).await.status, RunStatus::Error);
        let (replay, status) = persisted_or_live_events(&state, &record, 0).await.unwrap();
        assert_eq!(status, RunStatus::Error);
        assert!(
            !replay
                .iter()
                .any(|stored| matches!(stored.event, StreamEvent::RunCompleted { .. }))
        );
        let persisted = persisted_job_state_response(&state, record.job_id)
            .await
            .unwrap();
        assert_eq!(persisted.status, RunStatus::Error);
        assert!(
            !persisted
                .events
                .iter()
                .any(|stored| matches!(stored.event, StreamEvent::RunCompleted { .. }))
        );
        let terminal_count = store
            .index
            .event_records(record.run_id)
            .unwrap()
            .iter()
            .filter(|stored| stored.event_name == "run_completed")
            .count();
        assert_eq!(
            terminal_count, 1,
            "the engine's terminal fact must remain unique"
        );
    }
}

#[tokio::test]
async fn repair_cannot_publish_success_from_missing_or_damaged_trace() {
    for damage in ["missing", "corrupt_record", "missing_record"] {
        let temp = tempfile::tempdir().unwrap();
        let (state, record, _) = test_job_record(&temp).await;
        let store = state_store_for_record(&record);
        let run = store
            .start_run(record.session_id, record.job_id, record.run_id)
            .unwrap();
        let trace_path = run.trace_writer.path().to_owned();
        let engine = build_engine(EngineOptions {
            model: Box::new(FakeModelClient::new("ready".to_owned())),
            workspace: &record.workspace,
            config: &record.config,
            max_steps: 1,
            agent_selector: None,
            approval_policy: ApprovalPolicy::Auto,
            input_provider: None,
            approval_provider: None,
            plan_approval_provider: None,
            environment: None,
            run_model_snapshot: None,
        })
        .await
        .unwrap();
        start_job_supervisor(
            state.clone(),
            JobLaunch {
                record: Arc::clone(&record),
                engine,
                run,
                product_turn: None,
                startup_events: Vec::new(),
            },
        )
        .await;
        wait_for_job_completion(&record).await;
        assert_eq!(job_state_response(&record).await.status, RunStatus::Done);
        let original = std::fs::read_to_string(&trace_path).unwrap();
        if damage == "missing" {
            std::fs::remove_file(&trace_path).unwrap();
        } else {
            let mut lines: Vec<_> = original.lines().map(str::to_owned).collect();
            let at = lines
                .iter()
                .position(|line| line.contains("\"type\":\"llm_chunk\""))
                .unwrap();
            if damage == "missing_record" {
                lines.remove(at);
            } else {
                lines[at] = "{broken".to_owned();
            }
            std::fs::write(&trace_path, lines.join("\n") + "\n").unwrap();
        }
        for path in [
            store.index.path().to_owned(),
            store.index.path().with_extension("sqlite-wal"),
            store.index.path().with_extension("sqlite-shm"),
        ] {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("{error}"),
            }
        }
        store.repair_index().await.unwrap();
        let historical = persisted_job_state_response(&state, record.job_id)
            .await
            .unwrap();
        assert_eq!(historical.status, RunStatus::Error, "{damage}");
        assert!(
            !historical
                .events
                .iter()
                .any(|event| matches!(event.event, StreamEvent::RunCompleted { .. })),
            "{damage}"
        );
        let runs = list_runs(State(state.clone()), Query(RunsQuery { limit: Some(50) }))
            .await
            .unwrap();
        assert_eq!(runs.0.runs[0].status, RunStatus::Error, "{damage}");
        std::fs::write(&trace_path, &original).unwrap();
        store.repair_index().await.unwrap();
        let restored = persisted_job_state_response(&state, record.job_id)
            .await
            .unwrap();
        assert_eq!(
            restored.status,
            RunStatus::Done,
            "complete evidence must remain repairable"
        );
    }
}

#[tokio::test]
async fn replay_snapshot_keeps_terminal_status_and_event_consistent() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _) = test_job_record(&temp_dir).await;
    append_job_event(
        &record,
        StreamEvent::ModelStatus {
            status: "running".to_string(),
            message: "working".to_string(),
        },
    )
    .await;
    let terminal = append_job_event(
        &record,
        StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            output: Some("done".to_string()),
        },
    )
    .await;

    let (events, status) = persisted_or_live_events(&state, &record, 0).await.unwrap();
    assert_eq!(status, RunStatus::Done);
    assert!(matches!(
        events.last().map(|event| &event.event),
        Some(StreamEvent::RunCompleted { .. })
    ));

    let (events_after_terminal, status) = persisted_or_live_events(&state, &record, terminal.seq)
        .await
        .unwrap();
    assert!(events_after_terminal.is_empty());
    assert_eq!(status, RunStatus::Done);
}

#[tokio::test]
async fn shutdown_drain_waits_for_a_superseded_same_job_supervisor() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, first, _) = test_job_record(&temp_dir).await;
    let (tx, _) = broadcast::channel(EVENT_BUFFER);
    let (completion, _) = watch::channel(false);
    let second = Arc::new(JobRecord {
        ownership: state.inner._ownership.clone(),
        session_id: first.session_id,
        job_id: first.job_id,
        run_id: RunId::new(),
        workspace: first.workspace.clone(),
        config: first.config.clone(),
        message: "same job continuation".to_string(),
        start_in_plan_mode: false,
        content_blocks: Vec::new(),
        resumed_from_run_id: Some(first.run_id),
        resume_state: None,
        product_session_id: None,
        product_store: None,
        attachment_storage: None,
        product_model_config: None,
        run_model_snapshot: None,
        followup_control_id: None,
        status: Mutex::new(RunStatus::Running),
        events: Mutex::new(Vec::new()),
        pending_approvals: Mutex::new(HashMap::new()),
        pending_plan_approvals: Mutex::new(HashMap::new()),
        pending_inputs: Mutex::new(HashMap::new()),
        tx,
        handle: Mutex::new(None),
        control: Mutex::new(None),
        control_event_trace: Mutex::new(None),
        control_event_trace_lock: Mutex::new(()),
        control_lifecycle_lock: Mutex::new(()),
        pending_product_events: Mutex::new(Vec::new()),
        completion,
        cancel_token: state.inner.shutdown_token.child_token(),
        subagents: rove_tools::delegate::SubagentRegistry::default(),
    });

    let (release_first, first_released) = oneshot::channel::<()>();
    let first_completion = first.completion.clone();
    let first_handle = state.inner.supervisors.spawn(async move {
        let _guard = JobCompletionGuard::new(first_completion);
        let _ = first_released.await;
    });
    *first.handle.lock().await = Some(first_handle);

    let (release_second, second_released) = oneshot::channel::<()>();
    let second_completion = second.completion.clone();
    let second_handle = state.inner.supervisors.spawn(async move {
        let _guard = JobCompletionGuard::new(second_completion);
        let _ = second_released.await;
    });
    *second.handle.lock().await = Some(second_handle);
    state
        .inner
        .jobs
        .write()
        .await
        .insert(second.job_id, Arc::clone(&second));

    assert_eq!(
        live_job(&state, first.job_id).await.unwrap().run_id,
        second.run_id
    );
    let drain_state = state.clone();
    let drain = tokio::spawn(async move {
        drain_job_supervisors(&drain_state).await;
    });
    tokio::task::yield_now().await;
    assert!(!drain.is_finished());

    release_second.send(()).unwrap();
    wait_for_job_completion(&second).await;
    tokio::task::yield_now().await;
    assert!(
        !drain.is_finished(),
        "the superseded supervisor must remain part of graceful drain"
    );

    release_first.send(()).unwrap();
    drain.await.unwrap();

    assert!(*first.completion.borrow());
    assert!(*second.completion.borrow());
    assert!(state.inner.job_starts.is_closed());
    assert!(state.inner.job_starts.is_empty());
    assert!(state.inner.supervisors.is_closed());
    assert!(state.inner.supervisors.is_empty());
    let first_handle = first.handle.lock().await.take().unwrap();
    first_handle.await.unwrap();
    assert!(second.handle.lock().await.is_none());
}

/// Drive the shutdown drain to completion under a bounded deadline, or
/// report the tracker state that was still holding it.
///
/// `drain_job_supervisors` waits for the tracked job starts and then for the
/// supervisors they hand jobs to, and a supervisor runs the whole job to a
/// durable terminal state. A budget that only covers startup therefore
/// measures the runner's load instead of the contract under test: the same
/// drain has taken longer than five seconds on a shared CI runner. The
/// deadline is generous, but it is still an assertion — exhausting it fails
/// with what was still outstanding, so a drain that never completes cannot
/// pass.
async fn drain_job_supervisors_within(state: &ApiState, budget: Duration) -> Result<(), String> {
    let drain = drain_job_supervisors(state);
    tokio::pin!(drain);
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        tokio::select! {
            _ = &mut drain => return Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(format!(
                        "job_starts pending={} closed={}, supervisors pending={} closed={}",
                        state.inner.job_starts.len(),
                        state.inner.job_starts.is_closed(),
                        state.inner.supervisors.len(),
                        state.inner.supervisors.is_closed(),
                    ));
                }
            }
        }
    }
}

#[tokio::test]
async fn dropped_job_start_waiter_does_not_cancel_a_blocked_product_claim() {
    let server = tempfile::TempDir::new().unwrap();
    let workspace_root = server.path().join("product-workspace");
    std::fs::create_dir_all(&workspace_root).unwrap();
    let workspace = Workspace::detect(server.path()).unwrap();
    let mut config = AppConfig::default();
    config.state.state_dir = PathBuf::from("api-state");
    config.state.sqlite_busy_timeout_ms = 5_000;
    let user_paths = UserConfigPaths::from_root(server.path().join("user-config"));
    let mut user_document = rove_app_bootstrap::UserConfigDocument::default();
    user_document.provider.profiles.insert(
        "test-fake".to_string(),
        config.provider.profiles["default"].clone(),
    );
    user_document.model.default_profile = Some("test-fake".to_string());
    user_document.model.default_model = Some("fake".to_string());
    rove_app_bootstrap::UserConfigWriter::new(user_paths.clone())
        .update(None, &user_document)
        .unwrap();
    config.source_summary.user_config_path = user_paths.config_file;
    let state = ApiState::new(workspace, config).unwrap();
    let store = state.product_store().unwrap();
    let product_workspace = store
        .create_workspace(CreateProductWorkspaceRequest {
            root: workspace_root,
            kind: ProductWorkspaceKind::Folder,
            display_name: Some("Tracked start".to_string()),
            pinned: false,
        })
        .await
        .unwrap();
    let product_session = store
        .create_session(CreateProductSessionRequest {
            workspace_id: product_workspace.id.clone(),
            title: Some("Disconnect during claim".to_string()),
        })
        .await
        .unwrap();
    let test_profile_id = ProductProviderProfileId::from_catalog_id("test-fake").unwrap();
    store
        .upsert_provider_catalog_identity(
            &test_profile_id,
            "Test Fake",
            ProductProviderType::Fake,
            &user_document.revision(),
        )
        .await
        .unwrap();
    store
        .update_session_model_config(
            &product_session.id,
            UpdateProductSessionModelConfigRequest {
                max_model_turns: None,
                profile_id: Some(test_profile_id),
                model: "fake".to_string(),
                reasoning: ProductReasoningPreference::Default,
                max_steps: DEFAULT_PRODUCT_MAX_STEPS,
                expected_revision: None,
            },
        )
        .await
        .unwrap();

    let blocker = rusqlite::Connection::open(state.product_store_path()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let response = start_tracked_job(
        state.clone(),
        CreateJobRequest {
            message: "finish after the response waiter disconnects".to_string(),
            model: None,
            max_steps: None,
            agent: None,
            approval: None,
            resume: None,
            workspace: None,
            provider: None,
            product_session_id: Some(product_session.id.clone()),
            start_in_plan_mode: false,
        },
    );
    assert_eq!(state.inner.job_starts.len(), 1);
    tokio::time::sleep(Duration::from_millis(25)).await;
    drop(response);
    assert_eq!(
        state.inner.job_starts.len(),
        1,
        "dropping the HTTP response waiter must not cancel the owned start task"
    );

    blocker.execute_batch("ROLLBACK").unwrap();
    drop(blocker);
    // The drain covers the rest of the blocked claim *and* the whole job the
    // freed start hands to a supervisor — provider stream, artifact
    // finalization — so the budget has to cover real work on a shared
    // runner, not only task startup unwinding. Sixty seconds is twelve times
    // the budget that flaked, and it is still an assertion: the helper fails
    // when it is exhausted, and the durable assertions below still require
    // the job to have actually run.
    const DRAIN_BUDGET: Duration = Duration::from_secs(60);
    assert_eq!(
        drain_job_supervisors_within(&state, DRAIN_BUDGET).await,
        Ok(()),
        "the tracked job start and its supervisor must drain after the database unlock",
    );

    let sessions = store
        .list_all_sessions(&product_workspace.id)
        .await
        .unwrap();
    let session = sessions
        .into_iter()
        .find(|session| session.id == product_session.id)
        .expect("product session");
    assert_eq!(session.status, ProductSessionStatus::Idle);
    assert!(session.runtime_binding.is_some());
    assert_eq!(
        store
            .list_run_bindings(&product_session.id)
            .await
            .unwrap()
            .len(),
        1
    );
    let claim = store.claim_session_turn(&product_session.id).await.unwrap();
    store
        .finish_session_turn(&claim.claim_id, claim.previous_status)
        .await
        .unwrap();
}

#[tokio::test]
async fn shutdown_drains_job_starts_before_supervisors() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(temp_dir.path()).unwrap();
    let state = ApiState::new(workspace, AppConfig::default()).unwrap();
    let supervisors = state.inner.supervisors.clone();
    let (start_entered_tx, start_entered_rx) = oneshot::channel();
    let (release_start_tx, release_start_rx) = oneshot::channel();
    let (supervisor_entered_tx, supervisor_entered_rx) = oneshot::channel();
    let (release_supervisor_tx, release_supervisor_rx) = oneshot::channel();
    drop(state.inner.job_starts.spawn(async move {
        let _ = start_entered_tx.send(());
        let _ = release_start_rx.await;
        drop(supervisors.spawn(async move {
            let _ = supervisor_entered_tx.send(());
            let _ = release_supervisor_rx.await;
        }));
    }));
    start_entered_rx.await.unwrap();

    let drain_state = state.clone();
    let drain = tokio::spawn(async move {
        drain_job_supervisors(&drain_state).await;
    });
    tokio::task::yield_now().await;
    assert!(state.inner.job_starts.is_closed());
    assert!(!state.inner.supervisors.is_closed());
    assert!(!drain.is_finished());

    release_start_tx.send(()).unwrap();
    supervisor_entered_rx.await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), async {
        while !state.inner.supervisors.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("supervisor tracker should close after all job starts drain");
    assert!(!drain.is_finished());

    release_supervisor_tx.send(()).unwrap();
    drain.await.unwrap();
    assert!(state.inner.job_starts.is_empty());
    assert!(state.inner.supervisors.is_empty());
}

#[tokio::test]
async fn submit_input_conflicts_when_responder_was_dropped() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, index) = test_job_record(&temp_dir).await;
    let input_id = CallId::new();
    let request = UserInputRequest {
        prompt: "Which branch?".to_string(),
        options: None,
    };
    index
        .record_pending_input(input_id, record.job_id, record.run_id, &request.prompt)
        .unwrap();
    let (tx, rx) = oneshot::channel();
    drop(rx);
    record
        .pending_inputs
        .lock()
        .await
        .insert(input_id, PendingInput { request, tx });

    let error = submit_input(
        State(state),
        Path((record.job_id, input_id)),
        Ok(Json(SubmitInputRequest {
            answer: "main".to_string(),
        })),
    )
    .await
    .unwrap_err();

    assert_eq!(error.status, StatusCode::CONFLICT);
    assert_eq!(
        index.pending_input_status(input_id).unwrap().as_deref(),
        Some("cancelled")
    );
}

#[tokio::test]
async fn submit_approval_conflicts_when_responder_was_dropped() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, index) = test_job_record(&temp_dir).await;
    let call_id = CallId::new();
    let request = ToolApprovalRequest {
        session_id: None,
        rule_grant: None,
        call_id,
        name: "write_file".to_string(),
        args: serde_json::json!({"path": "result.txt"}),
        reason: "writes a file".to_string(),
    };
    index
        .record_pending_approval(
            call_id,
            record.job_id,
            record.run_id,
            &request.name,
            &request.args.to_string(),
            &request.reason,
        )
        .unwrap();
    let (tx, rx) = oneshot::channel();
    drop(rx);
    record
        .pending_approvals
        .lock()
        .await
        .insert(call_id, PendingApproval { request, tx });

    let error = submit_approval(
        State(state),
        Path((record.job_id, call_id)),
        Ok(Json(SubmitApprovalRequest {
            feedback: None,
            rule: None,
            decision: ApprovalDecision::Approve,
        })),
    )
    .await
    .unwrap_err();

    assert_eq!(error.status, StatusCode::CONFLICT);
    assert_eq!(
        index.pending_approval_status(call_id).unwrap().as_deref(),
        Some("cancelled")
    );
}

#[tokio::test]
async fn scoped_approval_does_not_persist_when_cancelled_during_sqlite_decision() {
    use rove_app_bootstrap::approval_rules::{ApprovalRuleStore, RuleApprovalProvider};
    use rove_foundation::approval_rules::{ApprovalRuleChoice, ApprovalRuleScope};
    let temp = tempfile::tempdir().unwrap();
    let operator = tempfile::tempdir().unwrap();
    let (state, record, index) = test_job_record(&temp).await;
    let mut config = record.config.clone();
    config.user_state_roots = Some(rove_app_bootstrap::UserStateRoots::from_root(
        operator.path().to_path_buf(),
    ));
    let store = ApprovalRuleStore::for_config(&config).unwrap().unwrap();
    let provider = RuleApprovalProvider {
        store: store.clone(),
        inner: Arc::new(ApiApprovalProvider {
            record: record.clone(),
            index: index.clone(),
        }),
    };
    let call_id = CallId::new();
    let pending = provider
        .begin_approval(ToolApprovalRequest {
            session_id: Some(record.session_id),
            rule_grant: None,
            call_id,
            name: "write_file".into(),
            args: serde_json::json!({"path":"result.txt"}),
            reason: "test".into(),
        })
        .await
        .unwrap();
    let connection = rusqlite::Connection::open(index.path()).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let job_id = record.job_id;
    let task = tokio::spawn(async move {
        submit_approval(
            State(state),
            Path((job_id, call_id)),
            Ok(Json(SubmitApprovalRequest {
                feedback: None,
                decision: ApprovalDecision::Approve,
                rule: Some(ApprovalRuleChoice {
                    scope: ApprovalRuleScope::Project,
                    command_prefix: None,
                }),
            })),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while record.pending_approvals.lock().await.contains_key(&call_id) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!task.is_finished(), "decision must be blocked by SQLite");
    assert!(
        store.list().unwrap().is_empty(),
        "staged rule must not persist"
    );
    record.cancel_token.cancel();
    drop(pending);
    drop(connection);
    assert_eq!(
        task.await.unwrap().unwrap_err().status,
        StatusCode::CONFLICT
    );
    assert!(store.list().unwrap().is_empty());
    assert_eq!(
        index.pending_approval_status(call_id).unwrap().as_deref(),
        Some("cancelled")
    );
}

#[tokio::test]
async fn submit_plan_approval_approves_with_offered_mode() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "fix docs".to_string(),
                    steps: vec![rove_foundation::types::PlanStep {
                        id: "1".to_string(),
                        title: "inspect".to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::legacy_actions(),
            },
            tx,
        },
    );

    let response = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("auto".to_string()),
            feedback: None,
            step_comments: None,
        })),
    )
    .await
    .expect("plan approval accepted");

    assert!(matches!(
        rx.await,
        Ok(PlanApprovalDecision::Approve(ApprovalPolicy::Auto, None))
    ));
    assert!(response.pending_plan_approvals.is_empty());
}

#[tokio::test]
async fn submit_plan_approval_rejects_unoffered_mode_and_keeps_gate() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, _rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "fix docs".to_string(),
                    steps: Vec::new(),
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask],
                actions: rove_foundation::types::PlanApprovalAction::legacy_actions(),
            },
            tx,
        },
    );

    // "auto" was never offered — a caller cannot approve the plan into a
    // policy the gate did not advertise.
    let error = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("auto".to_string()),
            feedback: None,
            step_comments: None,
        })),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status, StatusCode::NOT_FOUND);
    // The gate survives a malformed answer so the caller can retry.
    assert_eq!(record.pending_plan_approvals.lock().await.len(), 1);
}

#[tokio::test]
async fn submit_plan_approval_reject_releases_gate() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "fix docs".to_string(),
                    steps: Vec::new(),
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::legacy_actions(),
            },
            tx,
        },
    );

    let _ = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("reject".to_string()),
            feedback: None,
            step_comments: None,
        })),
    )
    .await
    .expect("reject accepted");

    assert!(matches!(rx.await, Ok(PlanApprovalDecision::Reject(None))));
}

#[tokio::test]
async fn submit_plan_approval_reject_carries_feedback_and_step_comments() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "fix docs".to_string(),
                    steps: vec![rove_foundation::types::PlanStep {
                        id: "1".to_string(),
                        title: "inspect".to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::legacy_actions(),
            },
            tx,
        },
    );

    let _ = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("reject".to_string()),
            feedback: Some("plan misses the rollback step".to_string()),
            step_comments: Some(vec![rove_foundation::types::PlanStepComment {
                step_id: "1".to_string(),
                comment: "also read the migration".to_string(),
            }]),
        })),
    )
    .await
    .expect("reject with feedback accepted");

    let decision = rx.await.expect("decision delivered");
    let feedback = match decision {
        PlanApprovalDecision::Reject(Some(feedback)) => feedback,
        other => panic!("expected a feedback-carrying reject, got {other:?}"),
    };
    assert_eq!(
        feedback.feedback.as_deref(),
        Some("plan misses the rollback step")
    );
    assert_eq!(feedback.step_comments.len(), 1);
    assert_eq!(feedback.step_comments[0].step_id, "1");
    assert_eq!(feedback.step_comments[0].comment, "also read the migration");
}

#[tokio::test]
async fn submit_plan_approval_approve_preserves_feedback_and_step_comments() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, rx) = oneshot::channel();
    let credential = format!("plan-review-credential-{}", ulid::Ulid::new());
    assert!(rove_foundation::secrets::registry().register_value(&credential));
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "ship plan".to_string(),
                    steps: vec![rove_foundation::types::PlanStep {
                        id: "1".to_string(),
                        title: "edit".to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::shared_plan_actions(),
            },
            tx,
        },
    );

    let _ = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: Some(rove_foundation::types::PlanApprovalAction::Approve),
            mode: Some("ask".to_string()),
            feedback: Some(format!("  keep {credential} private  ")),
            step_comments: Some(vec![rove_foundation::types::PlanStepComment {
                step_id: "1".to_string(),
                comment: format!("preserve {credential} in review text"),
            }]),
        })),
    )
    .await
    .expect("approve with feedback accepted");

    let decision = rx.await.expect("decision delivered");
    let (policy, feedback) = match decision {
        PlanApprovalDecision::Approve(policy, Some(feedback)) => (policy, feedback),
        other => panic!("expected approve with feedback, got {other:?}"),
    };
    assert_eq!(policy, ApprovalPolicy::Ask);
    let marker = rove_foundation::secrets::KNOWN_SECRET_MARKER;
    assert_eq!(
        feedback.feedback.as_deref(),
        Some(format!("keep {marker} private").as_str())
    );
    assert_eq!(feedback.step_comments.len(), 1);
    assert_eq!(feedback.step_comments[0].step_id, "1");
    assert_eq!(
        feedback.step_comments[0].comment,
        format!("preserve {marker} in review text")
    );
    assert!(!format!("{feedback:?}").contains(&credential));
}

#[tokio::test]
async fn submit_plan_approval_rejects_unbounded_feedback_without_closing_the_gate() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, _rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "ship plan".to_string(),
                    steps: vec![rove_foundation::types::PlanStep {
                        id: "1".to_string(),
                        title: "edit".to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask],
                actions: rove_foundation::types::PlanApprovalAction::shared_plan_actions(),
            },
            tx,
        },
    );

    let error = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: Some(rove_foundation::types::PlanApprovalAction::Revise),
            mode: None,
            feedback: Some("x".repeat(4097)),
            step_comments: None,
        })),
    )
    .await
    .unwrap_err();

    assert_eq!(error.status, StatusCode::BAD_REQUEST);
    assert_eq!(record.pending_plan_approvals.lock().await.len(), 1);
}

#[tokio::test]
async fn submit_plan_approval_shared_plan_actions_revise_end_discussion_and_reject_gate() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _index) = test_job_record(&temp_dir).await;
    let approval_id = CallId::new();
    let (tx, rx) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: rove_foundation::types::TaskPlan {
                    goal: "shared plan".to_string(),
                    steps: vec![rove_foundation::types::PlanStep {
                        id: "step-a".to_string(),
                        title: "check".to_string(),
                        done: false,
                    }],
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::shared_plan_actions(),
            },
            tx,
        },
    );

    let projected = pending_plan_approvals_response(&record).await;
    assert_eq!(projected.len(), 1);
    assert_eq!(
        projected[0].actions,
        rove_foundation::types::PlanApprovalAction::shared_plan_actions()
    );

    // Legacy "reject" is refused on a 3-action shared gate and keeps the gate pending.
    let err = submit_plan_approval(
        State(state.clone()),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("reject".to_string()),
            feedback: None,
            step_comments: None,
        })),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status, StatusCode::NOT_FOUND);
    assert_eq!(err.code, "unknown_plan_approval_mode");
    assert_eq!(record.pending_plan_approvals.lock().await.len(), 1);

    // "revise" succeeds and preserves feedback + step comments.
    let _ = submit_plan_approval(
        State(state.clone()),
        Path((record.job_id, approval_id)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: Some(rove_foundation::types::PlanApprovalAction::Revise),
            mode: None,
            feedback: Some("split step-a".to_string()),
            step_comments: Some(vec![rove_foundation::types::PlanStepComment {
                step_id: "step-a".to_string(),
                comment: "clarify test scope".to_string(),
            }]),
        })),
    )
    .await
    .expect("revise accepted");
    let decision = rx.await.expect("revise decision delivered");
    assert!(matches!(
        decision,
        PlanApprovalDecision::Revise(Some(ref fb))
            if fb.feedback.as_deref() == Some("split step-a")
                && fb.step_comments.len() == 1
                && fb.step_comments[0].step_id == "step-a"
    ));

    // "end_discussion" via legacy mode string also works and preserves feedback.
    let approval_id_2 = CallId::new();
    let (tx2, rx2) = oneshot::channel();
    record.pending_plan_approvals.lock().await.insert(
        approval_id_2,
        PendingPlanApproval {
            request: PlanApprovalRequest {
                approval_id: approval_id_2,
                plan: rove_foundation::types::TaskPlan {
                    goal: "shared plan".to_string(),
                    steps: Vec::new(),
                    current_step: 0,
                },
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: rove_foundation::types::PlanApprovalAction::shared_plan_actions(),
            },
            tx: tx2,
        },
    );
    let _ = submit_plan_approval(
        State(state),
        Path((record.job_id, approval_id_2)),
        Ok(Json(SubmitPlanApprovalRequest {
            action: None,
            mode: Some("end_discussion".to_string()),
            feedback: Some("not ready yet".to_string()),
            step_comments: None,
        })),
    )
    .await
    .expect("end_discussion accepted");
    let decision2 = rx2.await.expect("end_discussion decision delivered");
    assert!(matches!(
        decision2,
        PlanApprovalDecision::EndDiscussion(Some(ref fb))
            if fb.feedback.as_deref() == Some("not ready yet") && fb.step_comments.is_empty()
    ));
}

#[tokio::test]
async fn job_providers_and_assemble_job_engine_mount_both_providers_for_product_sessions() {
    let server = tempfile::TempDir::new().unwrap();
    let workspace_root = server.path().join("product-workspace");
    std::fs::create_dir_all(&workspace_root).unwrap();
    let workspace = Workspace::detect(server.path()).unwrap();
    let mut config = AppConfig {
        data_root_override: Some(server.path().join("data")),
        ..AppConfig::default()
    };
    config.rebase_to_workspace(&workspace.root);
    let state = ApiState::new(workspace, config).unwrap();
    let store = state.product_store().unwrap();
    let product_workspace = store
        .create_workspace(CreateProductWorkspaceRequest {
            root: workspace_root.clone(),
            kind: ProductWorkspaceKind::Folder,
            display_name: Some("Plan providers".to_string()),
            pinned: false,
        })
        .await
        .unwrap();
    let product_session = store
        .create_session(CreateProductSessionRequest {
            workspace_id: product_workspace.id.clone(),
            title: Some("Provider check".to_string()),
        })
        .await
        .unwrap();

    let req = CreateJobRequest {
        message: "/plan inspect".to_string(),
        model: Some("fake".to_string()),
        max_steps: None,
        agent: None,
        approval: None,
        resume: None,
        workspace: None,
        provider: None,
        product_session_id: Some(product_session.id.clone()),
        start_in_plan_mode: true,
    };

    let (rebased_workspace, rebased_config) =
        rebased_workspace_config(&state, Workspace::open_folder(&workspace_root).unwrap()).unwrap();
    let (tx, _) = broadcast::channel(EVENT_BUFFER);
    let (completion, _) = watch::channel(false);
    let product_record = Arc::new(JobRecord {
        ownership: state.inner._ownership.clone(),
        session_id: SessionId::new(),
        job_id: JobId::new(),
        run_id: RunId::new(),
        workspace: rebased_workspace,
        config: rebased_config,
        message: req.message.clone(),
        start_in_plan_mode: req.start_in_plan_mode,
        content_blocks: Vec::new(),
        resumed_from_run_id: None,
        resume_state: None,
        product_session_id: Some(product_session.id.clone()),
        product_store: Some(store),
        attachment_storage: None,
        product_model_config: None,
        run_model_snapshot: None,
        followup_control_id: None,
        status: Mutex::new(RunStatus::Running),
        events: Mutex::new(Vec::new()),
        pending_approvals: Mutex::new(HashMap::new()),
        pending_plan_approvals: Mutex::new(HashMap::new()),
        pending_inputs: Mutex::new(HashMap::new()),
        tx: tx.clone(),
        handle: Mutex::new(None),
        control: Mutex::new(None),
        control_event_trace: Mutex::new(None),
        control_event_trace_lock: Mutex::new(()),
        control_lifecycle_lock: Mutex::new(()),
        pending_product_events: Mutex::new(Vec::new()),
        completion: completion.clone(),
        cancel_token: CancellationToken::new(),
        subagents: rove_tools::delegate::SubagentRegistry::default(),
    });
    let state_store = state_store_for_record(&product_record);

    for policy in [
        ApprovalPolicy::Ask,
        ApprovalPolicy::Auto,
        ApprovalPolicy::Never,
    ] {
        let providers = job_providers_for_record(&product_record, &state_store.index, policy);
        assert!(
            providers.approval_provider.is_some(),
            "product session must mount ApiApprovalProvider under {policy:?}"
        );
        assert!(
            providers.plan_approval_provider.is_some(),
            "product session must mount ApiPlanApprovalProvider under {policy:?}"
        );
        assemble_job_engine(
            &state,
            &product_record.message,
            &req,
            Arc::clone(&product_record),
            policy,
        )
        .await
        .expect("assemble_job_engine succeeds for product session");
    }

    // Generic jobs without a product session only mount approval_provider under Ask
    // and never mount plan_approval_provider.
    let generic_dir = tempfile::TempDir::new().unwrap();
    let (_state2, generic_record, generic_index) = test_job_record(&generic_dir).await;
    for policy in [ApprovalPolicy::Auto, ApprovalPolicy::Never] {
        let providers = job_providers_for_record(&generic_record, &generic_index, policy);
        assert!(providers.approval_provider.is_none());
        assert!(providers.plan_approval_provider.is_none());
    }
    let providers = job_providers_for_record(&generic_record, &generic_index, ApprovalPolicy::Ask);
    assert!(providers.approval_provider.is_some());
    assert!(providers.plan_approval_provider.is_none());
}

#[test]
fn create_job_and_submit_plan_approval_requests_stay_backward_compatible() {
    let legacy_job: CreateJobRequest = serde_json::from_str(r#"{"message":"hi"}"#).unwrap();
    assert!(!legacy_job.start_in_plan_mode);

    let plan_job: CreateJobRequest =
        serde_json::from_str(r#"{"message":"hi","start_in_plan_mode":true}"#).unwrap();
    assert!(plan_job.start_in_plan_mode);

    let legacy_approve: SubmitPlanApprovalRequest =
        serde_json::from_str(r#"{"mode":"auto"}"#).unwrap();
    assert_eq!(legacy_approve.action, None);
    assert_eq!(legacy_approve.mode.as_deref(), Some("auto"));

    let revise: SubmitPlanApprovalRequest =
        serde_json::from_str(r#"{"action":"revise","feedback":"tighten scope"}"#).unwrap();
    assert_eq!(
        revise.action,
        Some(rove_foundation::types::PlanApprovalAction::Revise)
    );
    assert_eq!(revise.mode, None);
    assert_eq!(revise.feedback.as_deref(), Some("tighten scope"));
}

#[tokio::test]
async fn api_input_registration_cancellation_marks_late_sqlite_insert_cancelled() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, index) = test_job_record(&temp_dir).await;
    let connection = rusqlite::Connection::open(index.path()).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let provider = ApiInputProvider {
        record: Arc::clone(&record),
        index: index.clone(),
    };
    let input_id = CallId::new();
    let handle = tokio::spawn(async move {
        provider
            .begin_input(
                input_id,
                UserInputRequest {
                    prompt: "blocked registration".to_string(),
                    options: None,
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !handle.is_finished(),
        "registration should be waiting on SQLite"
    );

    record.cancel_token.cancel();
    handle.abort();
    drop(connection);

    for _ in 0..100 {
        if index.pending_input_status(input_id).unwrap().as_deref() == Some("cancelled") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        index.pending_input_status(input_id).unwrap().as_deref(),
        Some("cancelled")
    );
    assert!(record.pending_inputs.lock().await.is_empty());
    drop(state);
}

#[tokio::test]
async fn api_approval_registration_cancellation_marks_late_sqlite_insert_cancelled() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, index) = test_job_record(&temp_dir).await;
    let connection = rusqlite::Connection::open(index.path()).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();

    let provider = ApiApprovalProvider {
        record: Arc::clone(&record),
        index: index.clone(),
    };
    let call_id = CallId::new();
    let handle = tokio::spawn(async move {
        provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id,
                name: "write_file".to_string(),
                args: serde_json::json!({"path": "blocked.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !handle.is_finished(),
        "registration should be waiting on SQLite"
    );

    record.cancel_token.cancel();
    handle.abort();
    drop(connection);

    for _ in 0..100 {
        if index.pending_approval_status(call_id).unwrap().as_deref() == Some("cancelled") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        index.pending_approval_status(call_id).unwrap().as_deref(),
        Some("cancelled")
    );
    assert!(record.pending_approvals.lock().await.is_empty());
    drop(state);
}

#[tokio::test]
async fn api_interaction_registration_fails_closed_when_initial_sqlite_insert_fails() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, index) = test_job_record(&temp_dir).await;
    let short_timeout_index =
        StateIndex::with_path(&record.workspace.state_dir, index.path().to_path_buf(), 20);

    let connection = rusqlite::Connection::open(index.path()).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let call_id = CallId::new();
    let approval = ApiApprovalProvider {
        record: Arc::clone(&record),
        index: short_timeout_index.clone(),
    }
    .begin_approval(ToolApprovalRequest {
        session_id: None,
        rule_grant: None,
        call_id,
        name: "write_file".to_string(),
        args: serde_json::json!({"path": "blocked.txt"}),
        reason: "writes a file".to_string(),
    })
    .await;
    assert!(matches!(
        approval,
        Err(ToolError::ExecutionFailed { ref reason }) if reason.contains("persist pending approval")
    ));
    assert!(record.pending_approvals.lock().await.is_empty());
    drop(connection);
    assert_eq!(index.pending_approval_status(call_id).unwrap(), None);

    let connection = rusqlite::Connection::open(index.path()).unwrap();
    connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let input_id = CallId::new();
    let input = ApiInputProvider {
        record: Arc::clone(&record),
        index: short_timeout_index,
    }
    .begin_input(
        input_id,
        UserInputRequest {
            prompt: "blocked input".to_string(),
            options: None,
        },
    )
    .await;
    assert!(matches!(
        input,
        Err(ToolError::ExecutionFailed { ref reason }) if reason.contains("persist pending input")
    ));
    assert!(record.pending_inputs.lock().await.is_empty());
    drop(connection);
    assert_eq!(index.pending_input_status(input_id).unwrap(), None);
    drop(state);
}

#[test]
fn api_state_registers_the_bearer_token_as_a_credential() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(temp_dir.path()).unwrap();
    // A token that matches no pattern the export backstop knows, so only
    // the assembly-time registration can make the runtime aware of it.
    let token = "api-bearer-credential-canary-4d17b2";
    let mut config = AppConfig::default();
    config.api.token_auth = Some(token.to_string());

    let _state = ApiState::new(workspace, config).unwrap();

    let secrets = rove_foundation::secrets::registry();
    assert!(secrets.is_known_value(token));
    assert_eq!(
        secrets.redact_text(&format!("Authorization: Bearer {token}")),
        format!(
            "Authorization: Bearer {}",
            rove_foundation::secrets::KNOWN_SECRET_MARKER
        )
    );
}

#[tokio::test]
async fn the_error_envelope_never_carries_a_known_credential() {
    // Every `ApiError` leaves through this one conversion, including the
    // typed rejections that echo back the value a caller sent.
    let canary = "api-error-envelope-canary-9e30c5";
    assert!(rove_foundation::secrets::registry().register_value(canary));
    let response = axum::response::IntoResponse::into_response(ApiError::bad_request(format!(
        "provider rejected credential {canary}"
    )));
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(body.to_vec()).unwrap();

    assert!(!text.contains(canary), "{text}");
    assert!(
        text.contains(rove_foundation::secrets::KNOWN_SECRET_MARKER),
        "{text}"
    );
    // The envelope keeps its shape, so a client's error handling is
    // unaffected by the redaction.
    let decoded: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(decoded["code"], "bad_request");
    assert_eq!(
        decoded["error"],
        format!(
            "provider rejected credential {}",
            rove_foundation::secrets::KNOWN_SECRET_MARKER
        )
    );
}

#[tokio::test]
async fn an_error_message_the_runtime_knows_nothing_about_is_left_alone() {
    let response = axum::response::IntoResponse::into_response(ApiError::bad_request(
        "plain bounded rejection",
    ));
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let decoded: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Redaction must not become a mangler: text the runtime has no
    // authority over crosses the boundary unchanged.
    assert_eq!(decoded["error"], "plain bounded rejection");
}

#[tokio::test]
async fn stopping_an_unknown_subagent_is_a_404() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _) = test_job_record(&temp_dir).await;

    let error = stop_subagent(
        axum::extract::State(state.clone()),
        axum::extract::Path((record.job_id, CallId::new())),
    )
    .await
    .expect_err("a call id with no live subagent must miss");

    assert_eq!(error.status(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(error.code(), "subagent_not_found");
}

#[tokio::test]
async fn stopping_a_live_subagent_cancels_only_that_child() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let (state, record, _) = test_job_record(&temp_dir).await;
    // Stand in for the token a `SubRunSpawner` registers while its child
    // kernel is in flight: this is the same map `assemble_job_engine` injects
    // into the job's Engine.
    let parent_call_id = CallId::new();
    let child_token = CancellationToken::new();
    record
        .subagents
        .register(parent_call_id, child_token.clone());

    let response = stop_subagent(
        axum::extract::State(state.clone()),
        axum::extract::Path((record.job_id, parent_call_id)),
    )
    .await
    .expect("a live subagent must stop through the route");

    assert!(child_token.is_cancelled());
    assert!(
        !record.cancel_token.is_cancelled(),
        "a child-scoped stop must not cancel the whole job"
    );
    assert_eq!(response.0.job_id, record.job_id);

    // The spent registration is still the same dead entry a second stop hits:
    // a repeated request is a miss, not a second success.
    let error = stop_subagent(
        axum::extract::State(state),
        axum::extract::Path((record.job_id, parent_call_id)),
    )
    .await
    .expect_err("a repeated stop on the dead token is a miss");
    assert_eq!(error.status(), axum::http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn knowledge_recovery_is_independent_for_each_workspace() {
    let temp = tempfile::TempDir::new().unwrap();
    let host = Workspace::detect(temp.path()).unwrap();
    let mut config = AppConfig {
        data_root_override: Some(temp.path().join("data")),
        ..AppConfig::default()
    };
    config.rebase_to_workspace(&host.root);
    let state = ApiState::new(host, config).unwrap();
    let store = state.product_store().unwrap();
    let mut roots = Vec::new();
    for name in ["healthy", "unhealthy"] {
        let root = temp.path().join(name);
        std::fs::create_dir_all(&root).unwrap();
        roots.push(
            store
                .create_workspace(CreateProductWorkspaceRequest {
                    root,
                    kind: ProductWorkspaceKind::Folder,
                    display_name: Some(name.to_string()),
                    pinned: false,
                })
                .await
                .unwrap(),
        );
    }
    let healthy = roots.remove(0);
    let unhealthy = roots.remove(0);
    let unhealthy_store = state
        .product_state_store_for_product_workspace(&unhealthy)
        .unwrap();
    let unhealthy_path = unhealthy_store.index.path().to_path_buf();
    std::fs::create_dir_all(unhealthy_path.parent().unwrap()).unwrap();
    std::fs::write(&unhealthy_path, b"not a sqlite database").unwrap();

    product::knowledge::ensure_knowledge_recovered(&state, &healthy)
        .await
        .unwrap();
    assert!(
        product::knowledge::ensure_knowledge_recovered(&state, &unhealthy)
            .await
            .is_err()
    );
    product::knowledge::ensure_knowledge_recovered(&state, &healthy)
        .await
        .unwrap();
    state.shutdown().await;
}

#[tokio::test]
async fn update_product_preferences_accepts_config_toml_profile_and_rejects_unknown() {
    let server = tempfile::TempDir::new().unwrap();
    let workspace = Workspace::detect(server.path()).unwrap();
    let mut config = AppConfig {
        data_root_override: Some(server.path().join("data")),
        ..AppConfig::default()
    };
    config.rebase_to_workspace(&workspace.root);
    let user_paths = UserConfigPaths::from_root(server.path().join("user-config"));
    let mut user_document = rove_app_bootstrap::UserConfigDocument::default();
    user_document.provider.profiles.insert(
        "config-only-fake".to_string(),
        config.provider.profiles["default"].clone(),
    );
    rove_app_bootstrap::UserConfigWriter::new(user_paths.clone())
        .update(None, &user_document)
        .unwrap();
    config.source_summary.user_config_path = user_paths.config_file;

    let state = ApiState::new(workspace, config).unwrap();
    let catalog_profile_id = ProductProviderProfileId::from_catalog_id("config-only-fake").unwrap();

    let updated = product::routes::update_product_preferences(
        axum::extract::State(state.clone()),
        Ok(axum::Json(UpdateProductPreferencesRequest {
            schema_version: 1,
            expected_revision: None,
            theme: ProductThemePreference::System,
            default_approval_policy: None,
            active_workspace_id: None,
            active_session_id: None,
            provider_selection: Some(ProductProviderSelection {
                profile_id: Some(catalog_profile_id.clone()),
                model: "fake".to_string(),
                approval: ProductApprovalPreference::Ask,
                max_steps: DEFAULT_PRODUCT_MAX_STEPS,
            }),
        })),
    )
    .await
    .expect("config.toml-only provider profile must be selectable in preferences");
    assert_eq!(
        updated
            .0
            .provider_selection
            .as_ref()
            .and_then(|selection| selection.profile_id.as_ref()),
        Some(&catalog_profile_id)
    );

    let missing_id = ProductProviderProfileId::from_catalog_id("nonexistent-profile").unwrap();
    let missing_error = product::routes::update_product_preferences(
        axum::extract::State(state.clone()),
        Ok(axum::Json(UpdateProductPreferencesRequest {
            schema_version: 1,
            expected_revision: Some(updated.0.revision),
            theme: ProductThemePreference::System,
            default_approval_policy: None,
            active_workspace_id: None,
            active_session_id: None,
            provider_selection: Some(ProductProviderSelection {
                profile_id: Some(missing_id),
                model: "fake".to_string(),
                approval: ProductApprovalPreference::Ask,
                max_steps: DEFAULT_PRODUCT_MAX_STEPS,
            }),
        })),
    )
    .await
    .expect_err("unknown provider profile must still fail closed");
    assert_eq!(missing_error.status(), axum::http::StatusCode::NOT_FOUND);
    state.shutdown().await;
}

#[tokio::test]
async fn product_session_execution_config_falls_back_to_config_default_profile() {
    let server = tempfile::TempDir::new().unwrap();
    let workspace_root = server.path().join("project");
    std::fs::create_dir_all(&workspace_root).unwrap();
    let host = Workspace::detect(server.path()).unwrap();
    let trust_repo = Arc::new(rove_app_bootstrap::ProjectTrustRepository::new(
        server.path().join("operator-trust.sqlite"),
    ));

    let user_paths = UserConfigPaths::from_root(server.path().join("user-config"));
    let mut user_document = rove_app_bootstrap::UserConfigDocument::default();
    user_document.provider.profiles.insert(
        "config-ollama".to_string(),
        rove_app_bootstrap::ProviderProfileConfig {
            label: Some("Config Ollama".to_string()),
            provider_type: "ollama".to_string(),
            base_url: "http://127.0.0.1:11434".to_string(),
            model: "llama3.2".to_string(),
            auth: rove_app_bootstrap::ProviderAuthConfig::default(),
            headers: BTreeMap::new(),
            options: rove_app_bootstrap::ProviderOptions::default(),
            protocol_options: serde_json::json!({}),
        },
    );
    user_document.model.default_profile = Some("config-ollama".to_string());
    user_document.model.default_model = Some("llama3.2".to_string());
    rove_app_bootstrap::UserConfigWriter::new(user_paths.clone())
        .update(None, &user_document)
        .unwrap();

    let mut config = AppConfig {
        data_root_override: Some(server.path().join("data")),
        ..AppConfig::default()
    };
    config.rebase_to_workspace(&host.root);
    config.source_summary.user_config_path = user_paths.config_file.clone();
    config.source_summary.project_activation =
        rove_app_bootstrap::ProjectActivationState::Restricted;
    config.source_summary.project_activation_source = None;
    // Clear built-in fake fallback profiles so only the UserConfig default_profile can satisfy execution.
    config.provider.profiles.clear();
    config.provider.active = None;

    let state =
        ApiState::with_project_trust_repository(host, config, Arc::clone(&trust_repo)).unwrap();
    let store = state.product_store().unwrap();
    let product_workspace = store
        .create_workspace(CreateProductWorkspaceRequest {
            root: workspace_root.clone(),
            kind: ProductWorkspaceKind::Folder,
            display_name: Some("Default Profile Fallback".to_string()),
            pinned: false,
        })
        .await
        .unwrap();
    let session = store
        .create_session(CreateProductSessionRequest {
            workspace_id: product_workspace.id.clone(),
            title: Some("No SQLite preference".to_string()),
        })
        .await
        .unwrap();
    let model_config = store.get_session_model_config(&session.id).await.unwrap();
    assert!(model_config.profile_id.is_none());

    // Non-fake default_profile still requires explicit provider_credentials trust.
    let trust_err = product_session_execution_config(
        &state,
        &product_workspace,
        &store,
        &model_config,
        None,
        false,
    )
    .await
    .expect_err("non-fake default_profile must still enforce provider_credentials trust");
    assert_eq!(trust_err.code(), "project_trust_required");

    // Grant provider_credentials trust and verify fallback resolves config-ollama.
    let catalog = state.provider_catalog().await.unwrap();
    let selector = product::trust::product_provider_capability_selector(
        &store,
        &catalog,
        &product_workspace.id,
        &workspace_root,
    )
    .await
    .unwrap();
    let digests = rove_app_bootstrap::capability_digest_map(&workspace_root, None, Some(&selector));
    trust_repo
        .decide(
            &workspace_root,
            rove_foundation::root::WorkspaceKind::Folder,
            rove_app_bootstrap::ProjectTrustDecision::Grant,
            digests,
        )
        .unwrap();

    let (_, resolved_config, snapshot) = product_session_execution_config(
        &state,
        &product_workspace,
        &store,
        &model_config,
        None,
        false,
    )
    .await
    .expect("default_profile fallback should resolve once trusted");
    assert_eq!(snapshot.profile_id, "config-ollama");
    assert_eq!(snapshot.model, "llama3.2");
    assert_eq!(resolved_config.provider.model, "llama3.2");
    assert_eq!(
        resolved_config.provider.active.as_deref(),
        Some("config-ollama")
    );
    state.shutdown().await;
    drop(store);
    drop(state);

    // Removing default_profile must fail closed cleanly with product_provider_profile_unavailable.
    let server2 = tempfile::TempDir::new().unwrap();
    let mut no_default_doc = user_document;
    no_default_doc.model.default_profile = None;
    let unconfigured_paths = UserConfigPaths::from_root(server2.path().join("user-config-empty"));
    rove_app_bootstrap::UserConfigWriter::new(unconfigured_paths.clone())
        .update(None, &no_default_doc)
        .unwrap();
    let host2 = Workspace::detect(server2.path()).unwrap();
    let mut config2 = AppConfig {
        data_root_override: Some(server2.path().join("data-empty")),
        ..AppConfig::default()
    };
    config2.rebase_to_workspace(&host2.root);
    config2.source_summary.user_config_path = unconfigured_paths.config_file;
    config2.provider.profiles.clear();
    config2.provider.active = None;
    let state2 = ApiState::with_project_trust_repository(host2, config2, trust_repo).unwrap();
    let store2 = state2.product_store().unwrap();
    let pw2 = store2
        .create_workspace(CreateProductWorkspaceRequest {
            root: workspace_root,
            kind: ProductWorkspaceKind::Folder,
            display_name: Some("No Default".to_string()),
            pinned: false,
        })
        .await
        .unwrap();
    let s2 = store2
        .create_session(CreateProductSessionRequest {
            workspace_id: pw2.id.clone(),
            title: Some("No default profile".to_string()),
        })
        .await
        .unwrap();
    let mc2 = store2.get_session_model_config(&s2.id).await.unwrap();
    let err2 = product_session_execution_config(&state2, &pw2, &store2, &mc2, None, false)
        .await
        .expect_err("missing default_profile and missing fake profile must fail closed");
    assert_eq!(err2.code(), "product_provider_profile_unavailable");
    state2.shutdown().await;
}

#[tokio::test]
async fn abandoned_followup_turn_reconciles_unstarted_knowledge_job() {
    let server = tempfile::TempDir::new().unwrap();
    let workspace_root = server.path().join("kb-workspace");
    std::fs::create_dir_all(&workspace_root).unwrap();
    let host = Workspace::detect(server.path()).unwrap();
    let mut config = AppConfig {
        data_root_override: Some(server.path().join("data")),
        ..AppConfig::default()
    };
    config.rebase_to_workspace(&host.root);
    let state = ApiState::new(host, config).unwrap();
    let product_store = state.product_store().unwrap();
    let product_workspace = product_store
        .create_workspace(CreateProductWorkspaceRequest {
            root: workspace_root,
            kind: ProductWorkspaceKind::Folder,
            display_name: Some("KB Failure Closure".to_string()),
            pinned: false,
        })
        .await
        .unwrap();
    let session = product_store
        .create_session(CreateProductSessionRequest {
            workspace_id: product_workspace.id.clone(),
            title: Some("KB Job Session".to_string()),
        })
        .await
        .unwrap();

    let (_, kb_store) =
        product::knowledge::workspace_knowledge_store(&state, &product_workspace.id)
            .await
            .unwrap();
    kb_store
        .upsert_source_group(product_workspace.id.as_str(), "default", "Default")
        .await
        .unwrap();
    kb_store
        .import_source(rove_state::knowledge_store::WikiManagedSourceImport {
            source: rove_state::knowledge_store::WikiSourceDescription {
                workspace_id: product_workspace.id.to_string(),
                group_name: "default".to_string(),
                display_name: "Notes".to_string(),
                path: "imports/notes.txt".to_string(),
                format: rove_state::knowledge::WikiSourceFormat::PlainText,
                media_kind: rove_state::knowledge::WikiSourceMediaKind::Document,
            },
            bytes: b"Knowledge item awaiting processing".to_vec(),
        })
        .await
        .unwrap();
    let created = kb_store
        .create_processing_job(rove_state::knowledge_store::WikiProcessingJobRequest::new(
            product_workspace.id.to_string(),
        ))
        .await
        .unwrap();
    let _attempt = kb_store
        .start_processing_job(&created.job.job_id, session.id.to_string(), None)
        .await
        .unwrap();
    let running = kb_store
        .get_processing_job(&created.job.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        running.job.status,
        rove_state::knowledge::WikiJobStatus::Running
    );

    let (message, replayed) = product_store
        .create_message(
            &session.id,
            CreateProductMessageRequest {
                content: "process knowledge".to_string(),
                idempotency_key: Some("kb-closure-test-1".to_string()),
                attachments: Vec::new(),
                workbench: Some(ProductTurnWorkbenchRequest {
                    skill_refs: Vec::new(),
                    action: Some(ProductTurnWorkbenchAction::KnowledgeProcess {
                        job_id: created.job.job_id.clone(),
                    }),
                }),
            },
        )
        .await
        .unwrap();
    assert!(!replayed);
    let claim = product_store
        .claim_next_followup_turn(&session.id)
        .await
        .unwrap()
        .expect("followup turn claim");
    assert_eq!(claim.control.id, message.id);

    abandon_failed_followup_start(
        &state,
        &session.id,
        &product_store,
        &claim.turn.claim_id,
        &claim.control.id,
        "workspace validation",
    )
    .await;

    let reconciled = kb_store
        .get_processing_job(&created.job.job_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reconciled.job.status,
        rove_state::knowledge::WikiJobStatus::Interrupted
    );
    assert!(
        reconciled
            .attempts
            .iter()
            .all(|attempt| attempt.status == rove_state::knowledge::WikiJobStatus::Interrupted)
    );
    let updated_session = product_store
        .get_session_context(&session.id)
        .await
        .unwrap()
        .session;
    assert_eq!(updated_session.status, ProductSessionStatus::NeedsAttention);
    state.shutdown().await;
}
