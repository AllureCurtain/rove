//! Verified completed-run boundaries shared by CLI and product forks.

use super::index::{RunIndexRecord, StateIndex};
use super::store::StateStore;
use crate::task_state::TaskState;
use rove_foundation::events::StreamEvent;
use rove_foundation::types::{JobId, RunId, SessionId, TerminationReason};

fn invalid(message: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.into())
}

async fn load_runtime_run_record(
    index: &StateIndex,
    run_id: RunId,
) -> std::io::Result<Option<RunIndexRecord>> {
    let index = index.clone();
    tokio::task::spawn_blocking(move || index.run_record(run_id))
        .await
        .map_err(std::io::Error::other)?
}

pub async fn load_final_fork_source_state(
    state_store: &StateStore,
    runtime_session_id: SessionId,
    runtime_job_id: JobId,
    runtime_run_id: RunId,
    expected_terminal_event_seq: Option<u64>,
) -> std::io::Result<(TaskState, u64)> {
    let job = state_store
        .index
        .job_record_async(runtime_job_id)
        .await?
        .ok_or_else(|| invalid("the fork source runtime job is missing"))?;
    if job.session_id != runtime_session_id {
        return Err(invalid(
            "the fork source runtime job identity does not match its product binding",
        ));
    }
    let run = load_runtime_run_record(&state_store.index, runtime_run_id)
        .await?
        .ok_or_else(|| invalid("the fork source runtime run is missing"))?;
    if run.session_id != runtime_session_id
        || run.job_id != runtime_job_id
        || run.run_id != runtime_run_id
        || run.status != "done"
        || run.task_state_path.is_none()
        || run.report_path.is_none()
        || run.last_event_seq == 0
    {
        return Err(invalid(
            "the fork source runtime run is not a complete durable terminal boundary",
        ));
    }
    if expected_terminal_event_seq.is_some_and(|expected| expected != run.last_event_seq) {
        return Err(invalid(
            "the fork source terminal event sequence no longer matches its stored boundary",
        ));
    }
    let task_state = state_store
        .load_task_state(runtime_run_id)
        .await
        .map_err(|_| invalid("the fork source task state is unavailable or corrupt"))?;
    if task_state.session_id != runtime_session_id
        || task_state.job_id != runtime_job_id
        || task_state.run_id != runtime_run_id
        || task_state
            .checkpoint
            .as_ref()
            .and_then(|checkpoint| checkpoint.last_event_seq)
            != Some(run.last_event_seq)
    {
        return Err(invalid(
            "the fork source task-state identity or terminal checkpoint is invalid",
        ));
    }
    let report = state_store
        .load_report(runtime_run_id)
        .await
        .map_err(|_| invalid("the fork source report is unavailable or corrupt"))?;
    if report.session_id != runtime_session_id
        || report.job_id != runtime_job_id
        || report.run_id != runtime_run_id
        || report.status != "success"
        || report.termination_reason != TerminationReason::Final
    {
        return Err(invalid(
            "the fork source report does not prove a final completed run",
        ));
    }
    let snapshot = state_store
        .index
        .run_event_snapshot_async(runtime_run_id, run.last_event_seq.saturating_sub(1), 1)
        .await?
        .ok_or_else(|| invalid("the fork source canonical event is missing"))?;
    if snapshot.high_water_seq != run.last_event_seq
        || snapshot.has_more
        || snapshot.events.len() != 1
        || snapshot.events[0].seq != run.last_event_seq
    {
        return Err(invalid(
            "the fork source canonical terminal event range is incomplete",
        ));
    }
    let terminal = serde_json::from_str::<StreamEvent>(&snapshot.events[0].event_json)
        .map_err(|_| invalid("the fork source terminal event is corrupt"))?;
    if !matches!(
        terminal,
        StreamEvent::RunCompleted {
            reason: TerminationReason::Final,
            ..
        }
    ) {
        return Err(invalid(
            "the fork source does not end with a final canonical completion event",
        ));
    }
    let trace_run = run.clone();
    let canonical_terminal = tokio::task::spawn_blocking(move || {
        crate::state::trace_reader::read_complete_trace_terminal(&trace_run)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    if !canonical_terminal
        .as_ref()
        .is_some_and(|stored| terminal_events_match(stored, &terminal))
    {
        return Err(invalid(
            "the fork source canonical trace is missing, incomplete or inconsistent",
        ));
    }
    Ok((task_state, run.last_event_seq))
}

/// Compare the terminal event the supervisor saw with the one it reads back.
///
/// The durable copies are stored redacted — the trace line, the index row, and
/// the report all pass through the secret authority — so the comparison is made
/// in that same representation. A run whose final output happened to carry a
/// credential the runtime knows is still a run whose terminal fact was
/// persisted; without this, the durability check would report the redaction
/// itself as a lost terminal and move a genuinely successful session to
/// `needs_attention`.
///
/// # What this comparison can and cannot decide
///
/// The unredacted comparison is the primary path: identical values match, and
/// any divergence that redaction does not explain is a mismatch, so this is a
/// real equality check whenever no credential is involved.
///
/// Once a credential *is* involved the durable copy has forgotten which one it
/// held: redaction maps every registered credential to the same marker, and the
/// index row retains nothing else about it. Two terminals whose outputs differ
/// only in which registered credential they contain are therefore
/// indistinguishable here and are accepted as the same terminal. Deciding that
/// case would mean persisting a credential-derived fingerprint alongside the
/// run — a durable artifact derived from secret material, which is exactly what
/// this registry exists to avoid — so the ambiguity is registered as a residual
/// in design §14.3 rather than papered over. The check answers "was the terminal
/// fact persisted", which it does; it does not prove byte identity of an output
/// the durable copy deliberately no longer holds.
pub fn terminal_events_match(left: &StreamEvent, right: &StreamEvent) -> bool {
    let (
        StreamEvent::RunCompleted {
            reason: left_reason,
            output: left_output,
        },
        StreamEvent::RunCompleted {
            reason: right_reason,
            output: right_output,
        },
    ) = (left, right)
    else {
        return false;
    };
    if left_reason != right_reason {
        return false;
    }
    match (left_output, right_output) {
        (None, None) => true,
        (Some(durable), Some(live)) => {
            // Unredacted equality first: this is exact, and it is the whole
            // check whenever neither side carries a known credential.
            if durable == live {
                return true;
            }
            // Fall back only when the durable side really is a redacted copy,
            // and then require the live value's redaction to reproduce the
            // durable value *exactly*. A difference the authority does not
            // account for is still a mismatch, which is what keeps this from
            // becoming "two redactions that happen to agree".
            //
            // The marker conjunct is subsumed by the equality conjunct today:
            // [`SecretRegistry::redact_text`] writes only `KNOWN_SECRET_MARKER`,
            // so a durable value that differs from the live one and is
            // reproduced by that call necessarily contains the marker. It is
            // kept as an explicit precondition of the fallback — it is what the
            // gate is asking — and it starts deciding the moment `redact_text`
            // could change a value without writing that marker, for instance if
            // it grew the pattern backstop. The test in this module pins the
            // equality conjunct, which is the one that decides today.
            durable.contains(rove_foundation::secrets::KNOWN_SECRET_MARKER)
                && rove_foundation::secrets::registry().redact_text(live) == *durable
        }
        _ => false,
    }
}
