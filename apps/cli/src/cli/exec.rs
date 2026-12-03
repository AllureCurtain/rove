//! One-shot command assembly and process exit status.

use tokio_util::sync::CancellationToken;

use crate::cli::oneshot::run_oneshot_with_cancel;
use rove_engine::engine::Engine;
use rove_foundation::types::TerminationReason;
use rove_state::state::store::{RunHandle, StateStore};
use rove_state::task_state::TaskState;

/// Stable process statuses for automation. Cancellation follows the signal.
pub fn exit_code(reason: &TerminationReason, signal_code: i32) -> i32 {
    match reason {
        TerminationReason::Final => 0,
        TerminationReason::Error => 1,
        TerminationReason::StepLimit | TerminationReason::TokenLimit => 3,
        TerminationReason::TimeLimit => 124,
        TerminationReason::Cancelled => signal_code,
    }
}

/// Run a non-interactive exec prompt: stream output, write artifacts, and exit.
pub async fn run_exec_with_cancel(
    engine: &Engine,
    message: String,
    run: RunHandle,
    resume_state: Option<TaskState>,
    state_store: &StateStore,
    cancel: CancellationToken,
) -> TerminationReason {
    run_oneshot_with_cancel(engine, message, run, resume_state, state_store, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automation_only_reports_final_as_success() {
        assert_eq!(exit_code(&TerminationReason::Final, 130), 0);
        assert_eq!(exit_code(&TerminationReason::Error, 130), 1);
        assert_eq!(exit_code(&TerminationReason::StepLimit, 130), 3);
        assert_eq!(exit_code(&TerminationReason::TokenLimit, 130), 3);
        assert_eq!(exit_code(&TerminationReason::TimeLimit, 130), 124);
        assert_eq!(exit_code(&TerminationReason::Cancelled, 143), 143);
    }
}
