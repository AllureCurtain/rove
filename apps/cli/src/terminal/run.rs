use std::future::Future;

use futures::{Stream, StreamExt};

use crate::terminal::view::{RunViewState, RunViewUpdate};
use rove_agents::AgentRuntimeProfile;
use rove_foundation::events::StreamEvent;
use rove_foundation::root::Workspace;
use rove_foundation::runtime_identity::RuntimeIdentity;
use rove_foundation::types::TerminationReason;
use rove_state::state::artifacts::RunArtifactRecorder;
use rove_state::state::store::{RunHandle, StateStore};
use rove_state::task_state::TaskState;

pub struct RunEventContext<'a> {
    pub message: String,
    pub run: RunHandle,
    pub resume_state: Option<TaskState>,
    pub state_store: &'a StateStore,
    pub workspace: &'a Workspace,
    pub model_id: &'a str,
    pub runtime_identity: Option<RuntimeIdentity>,
    pub agent_profile: Option<AgentRuntimeProfile>,
}

#[derive(Debug)]
pub struct RunEventOutcome {
    pub reason: TerminationReason,
    pub view_state: RunViewState,
    pub artifacts_persisted: bool,
}

pub async fn drive_run_events<S, F, Fut>(
    stream: S,
    context: RunEventContext<'_>,
    mut on_update: F,
) -> RunEventOutcome
where
    S: Stream<Item = StreamEvent>,
    F: FnMut(RunViewUpdate) -> Fut,
    Fut: Future<Output = ()>,
{
    futures::pin_mut!(stream);
    let RunEventContext {
        message,
        run,
        resume_state,
        state_store,
        workspace,
        model_id,
        runtime_identity,
        agent_profile,
    } = context;
    let RunHandle {
        session_id,
        job_id,
        run_id,
        run_dir,
        trace_writer,
        ..
    } = run;
    let mut recorder = RunArtifactRecorder::new(
        session_id,
        job_id,
        run_id,
        message,
        resume_state.as_ref(),
        runtime_identity,
    );
    recorder.set_agent_profile(agent_profile);
    let mut reason = TerminationReason::Error;
    let mut view_state = RunViewState::default();
    let mut completion_update = None;

    while let Some(event) = stream.next().await {
        recorder.record_event(&event, state_store).await;
        let update = view_state.apply_event(&event);
        if let RunViewUpdate::RunCompleted {
            reason: completion, ..
        } = &update
        {
            reason = completion.clone();
            completion_update = Some(update);
        } else {
            on_update(update).await;
        }
    }

    let artifacts_persisted = !trace_writer.has_failed()
        && recorder
            .finalize(state_store, workspace, model_id, &run_dir)
            .await
            .is_ok();
    if !artifacts_persisted {
        reason = TerminationReason::Error;
        let update = RunViewUpdate::RunCompleted {
            reason: TerminationReason::Error,
            output: Some("Run artifacts could not be persisted".to_owned()),
        };
        view_state.apply_update(update.clone());
        completion_update = Some(update);
    }
    if let Some(update) = completion_update {
        on_update(update).await;
    }

    RunEventOutcome {
        reason,
        view_state,
        artifacts_persisted,
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_stream::stream;
    use futures::stream;

    use crate::terminal::view::RunViewUpdate;
    use rove_foundation::events::StreamEvent;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{JobId, RunId, SessionId, TerminationReason};
    use rove_state::state::store::StateStore;

    use super::{RunEventContext, drive_run_events};

    #[tokio::test]
    async fn driver_withholds_success_after_a_recovered_trace_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let state_store = StateStore::new(&workspace.state_dir);
        let run = state_store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let trace = run.trace_writer.clone();
        let report_path = run.run_dir.join("report.json");
        let events = stream! {
            yield StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("ready".to_owned()),
            };
            let original = trace.path().with_extension("before");
            std::fs::rename(trace.path(), &original).unwrap();
            std::fs::create_dir(trace.path()).unwrap();
            assert!(trace.append_history(&rove_core::history::HistoryItem::Message(
                rove_models::Message::assistant("lost history"),
            )).is_err());
            std::fs::remove_dir(trace.path()).unwrap();
            std::fs::rename(original, trace.path()).unwrap();
            trace.append(&StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("ready".to_owned()),
            }).unwrap();
        };
        let mut published = None;
        let outcome = drive_run_events(
            events,
            RunEventContext {
                message: "hello".to_owned(),
                run,
                resume_state: None,
                state_store: &state_store,
                workspace: &workspace,
                model_id: "fake",
                runtime_identity: None,
                agent_profile: None,
            },
            |update| {
                if let RunViewUpdate::RunCompleted { reason, .. } = update {
                    published = Some(reason);
                }
                ready(())
            },
        )
        .await;
        assert!(!outcome.artifacts_persisted);
        assert_eq!(outcome.reason, TerminationReason::Error);
        assert_eq!(published, Some(TerminationReason::Error));
        assert!(
            !report_path.exists(),
            "incomplete trace must not get a final report"
        );
    }

    #[tokio::test]
    async fn driver_reports_failure_when_terminal_artifacts_cannot_be_persisted() {
        for blocked in ["task_state.json", "report.json"] {
            let tmp = tempfile::TempDir::new().unwrap();
            let workspace = Workspace::detect(tmp.path()).unwrap();
            let state_store = StateStore::new(&workspace.state_dir);
            let run = state_store
                .start_run(SessionId::new(), JobId::new(), RunId::new())
                .unwrap();
            std::fs::create_dir(run.run_dir.join(blocked)).unwrap();
            let events = stream::iter(vec![StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("model finished".to_owned()),
            }]);
            let mut published = None;
            let outcome = drive_run_events(
                events,
                RunEventContext {
                    message: "hello".to_owned(),
                    run,
                    resume_state: None,
                    state_store: &state_store,
                    workspace: &workspace,
                    model_id: "fake",
                    runtime_identity: None,
                    agent_profile: None,
                },
                |update| {
                    if let RunViewUpdate::RunCompleted { reason, .. } = update {
                        published = Some(reason);
                    }
                    ready(())
                },
            )
            .await;
            assert!(!outcome.artifacts_persisted, "{blocked}");
            assert_eq!(outcome.reason, TerminationReason::Error);
            assert_eq!(published, Some(TerminationReason::Error));
        }
    }

    #[tokio::test]
    async fn driver_projects_events_and_finalizes_shared_artifacts() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let state_store = StateStore::new(&workspace.state_dir);
        let run = state_store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let run_id = run.run_id;
        let job_id = run.job_id;
        let run_dir = run.run_dir.clone();
        let events = stream::iter(vec![
            StreamEvent::RunStarted {
                run_id,
                job_id,
                user_message: "hello".to_string(),
                content_blocks: Vec::new(),
            },
            StreamEvent::LlmChunk {
                delta: "ready".to_string(),
            },
            StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("ready".to_string()),
            },
        ]);
        let mut updates = 0;

        let outcome = drive_run_events(
            events,
            RunEventContext {
                message: "hello".to_string(),
                run,
                resume_state: None,
                state_store: &state_store,
                workspace: &workspace,
                model_id: "fake",
                runtime_identity: None,
                agent_profile: None,
            },
            |_| {
                updates += 1;
                ready(())
            },
        )
        .await;

        assert_eq!(updates, 3);
        assert_eq!(outcome.reason, TerminationReason::Final);
        assert_eq!(outcome.view_state.assistant_text, "ready");
        assert!(run_dir.join("report.json").exists());
    }

    #[tokio::test]
    async fn driver_drains_the_engine_after_completion_before_publishing_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let state_store = StateStore::new(&workspace.state_dir);
        let run = state_store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        let run_id = run.run_id;
        let job_id = run.job_id;
        let report_path = run.run_dir.join("report.json");
        let drained = Arc::new(AtomicBool::new(false));
        let drained_by_stream = Arc::clone(&drained);
        let events = stream! {
            yield StreamEvent::RunStarted {
                run_id,
                job_id,
                user_message: "hello".to_string(),
                content_blocks: Vec::new(),
            };
            yield StreamEvent::RunCompleted {
                reason: TerminationReason::Final,
                output: Some("ready".to_string()),
            };
            drained_by_stream.store(true, Ordering::SeqCst);
        };
        let mut completion_observed = false;

        let outcome = drive_run_events(
            events,
            RunEventContext {
                message: "hello".to_string(),
                run,
                resume_state: None,
                state_store: &state_store,
                workspace: &workspace,
                model_id: "fake",
                runtime_identity: None,
                agent_profile: None,
            },
            |update| {
                if matches!(update, RunViewUpdate::RunCompleted { .. }) {
                    assert!(drained.load(Ordering::SeqCst));
                    assert!(report_path.exists());
                    completion_observed = true;
                }
                ready(())
            },
        )
        .await;

        assert_eq!(outcome.reason, TerminationReason::Final);
        assert!(completion_observed);
    }
}
