//! One-shot execution through the shared Engine and event driver.

use tokio_util::sync::CancellationToken;

use crate::cli::render::{
    CliRunRenderContext, CliRunRenderMode, CliRunRenderOptions, render_run_events,
};
use rove_engine::engine::Engine;
use rove_foundation::types::TerminationReason;
use rove_state::state::store::RunHandle;
use rove_state::state::store::StateStore;
use rove_state::task_state::TaskState;

/// Run a one-shot command: send user message, stream output, exit.
///
/// Collects stats from the event stream and writes a report.json at the end.
pub async fn run_oneshot(
    engine: &Engine,
    message: String,
    run: RunHandle,
    resume_state: Option<TaskState>,
    state_store: &StateStore,
) -> TerminationReason {
    run_oneshot_with_cancel(
        engine,
        message,
        run,
        resume_state,
        state_store,
        CancellationToken::new(),
    )
    .await
}

pub async fn run_oneshot_with_cancel(
    engine: &Engine,
    message: String,
    run: RunHandle,
    resume_state: Option<TaskState>,
    state_store: &StateStore,
    cancel: CancellationToken,
) -> TerminationReason {
    run_oneshot_with_output(
        engine,
        message,
        run,
        resume_state,
        state_store,
        cancel,
        false,
    )
    .await
}

pub async fn run_oneshot_with_output(
    engine: &Engine,
    message: String,
    run: RunHandle,
    resume_state: Option<TaskState>,
    state_store: &StateStore,
    cancel: CancellationToken,
    json: bool,
) -> TerminationReason {
    let req = run.request(message.clone(), Vec::new(), resume_state.clone());
    let trace_writer = run.trace_writer.clone();
    let stream = if run.resumed_from_run_id.is_some() {
        engine.resume_with_cancel(req, Some(trace_writer), cancel)
    } else {
        engine.run_with_cancel(req, Some(trace_writer), cancel)
    };
    let runtime_identity = Some(stream.runtime_identity().clone());
    let agent_profile = stream.agent_profile().cloned();
    render_run_events(
        stream,
        CliRunRenderContext {
            message,
            run,
            resume_state,
            state_store,
            workspace: engine.workspace(),
            model_id: engine.model_id(),
            runtime_identity,
            agent_profile,
        },
        CliRunRenderOptions {
            mode: if json {
                CliRunRenderMode::Json
            } else {
                CliRunRenderMode::OneShot
            },
            print_done_line: !json,
            print_trailing_newline: !json,
        },
    )
    .await
}
