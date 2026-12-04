//! Operator commands for durable workspace checkpoints and completed-run forks.

use super::args::CheckpointCommand;
use rove_app_bootstrap::{AppConfig, AppConfigOverrides};
use rove_foundation::root::Workspace;
use rove_foundation::types::RunId;
use rove_state::state::store::StateStore;
use rove_state::task_state::TaskState;
use std::path::PathBuf;

pub async fn revert(
    cwd: Option<String>,
    run: String,
    fingerprint: Option<String>,
) -> anyhow::Result<()> {
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let store = store(cwd)?;
        let run: RunId = run.parse().map_err(anyhow::Error::msg)?;
        Ok(match fingerprint {
            Some(expected) => store.revert(run, &expected)?,
            None => store.preview(run)?,
        })
    })
    .await??;
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

pub async fn manage(cwd: Option<String>, command: CheckpointCommand) -> anyhow::Result<()> {
    let output = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let store = store(cwd)?;
        match command {
            CheckpointCommand::List => Ok(serde_json::to_string_pretty(&store.list()?)?),
            CheckpointCommand::Discard {
                run_id,
                acknowledge_incomplete,
            } => {
                store.discard(
                    run_id.parse().map_err(anyhow::Error::msg)?,
                    acknowledge_incomplete,
                )?;
                Ok("Checkpoint discarded; workspace files and run history preserved".to_string())
            }
        }
    })
    .await??;
    println!("{output}");
    Ok(())
}

fn store(
    cwd: Option<String>,
) -> anyhow::Result<rove_state::state::workspace_checkpoints::WorkspaceCheckpointStore> {
    let cwd = cwd
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_dir)?;
    let workspace = Workspace::detect(&cwd)?;
    let config = AppConfig::load(&workspace.root, AppConfigOverrides::default())?;
    rove_app_bootstrap::workspace_checkpoint_store(&config, &workspace)?
        .ok_or_else(|| anyhow::anyhow!("workspace checkpoints require external user state"))
}

pub async fn fork_source(
    store: &StateStore,
    workspace: &Workspace,
    run: RunId,
) -> anyhow::Result<TaskState> {
    let index = store.index.clone();
    let record = tokio::task::spawn_blocking(move || index.run_record(run))
        .await??
        .ok_or_else(|| anyhow::anyhow!("fork source run does not exist"))?;
    let (state, _) = rove_state::state::fork::load_final_fork_source_state(
        store,
        record.session_id,
        record.job_id,
        run,
        None,
    )
    .await?;
    let report = store.load_report(run).await?;
    anyhow::ensure!(
        report.workspace_root.canonicalize()? == workspace.root.canonicalize()?,
        "fork source belongs to a different workspace"
    );
    project_fork_state(state)
}

fn project_fork_state(mut state: TaskState) -> anyhow::Result<TaskState> {
    let deliberately_empty = state.history_is_deliberately_empty();
    let mut session = state
        .checkpoint
        .as_ref()
        .and_then(|checkpoint| checkpoint.session.clone())
        .unwrap_or_else(|| {
            rove_foundation::session::Session::from_legacy_history(
                state.session_id,
                state
                    .checkpoint
                    .as_ref()
                    .map(|checkpoint| checkpoint.preserved_tail.as_slice())
                    .unwrap_or(&state.history),
            )
        });
    session.close_unresolved_tool_calls()?;
    state.history = session.messages_for_compatibility_artifact()?;
    state.step = 0;
    state.plan = None;
    state.step_ledger = Default::default();
    if let Some(checkpoint) = state.checkpoint.as_mut() {
        checkpoint.last_step = 0;
        checkpoint.plan = None;
        checkpoint.step_ledger = Default::default();
        checkpoint.last_event_seq = None;
        checkpoint.message_deliveries.clear();
        checkpoint.preserved_tail = state.history.clone();
        checkpoint.session = if deliberately_empty && state.history.is_empty() {
            None
        } else {
            Some(session)
        };
        checkpoint.history_pruned |= deliberately_empty;
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_foundation::types::{JobId, SessionId};
    use rove_models::Message;

    fn state() -> TaskState {
        TaskState {
            schema_version: 1,
            session_id: SessionId::new(),
            job_id: JobId::new(),
            run_id: RunId::new(),
            goal: "original".into(),
            step: 8,
            history: vec![
                Message::user("old prompt"),
                Message::assistant("old answer"),
            ],
            summary: None,
            checkpoint: None,
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: Default::default(),
        }
    }

    #[test]
    fn compacted_fork_retains_deliberately_empty_history() {
        let mut source = state();
        source.continue_from_summary("saved summary".into());
        assert!(source.history_is_deliberately_empty());
        let projected = project_fork_state(source).unwrap();
        assert!(projected.history_is_deliberately_empty());
        assert!(projected.replayable_history("openai").unwrap().is_empty());
        assert_eq!(
            projected.checkpoint.unwrap().summary.as_deref(),
            Some("saved summary")
        );
    }

    #[test]
    fn fork_uses_checkpoint_tail_and_clears_completed_execution() {
        let mut source = state();
        source.continue_from_summary("summary".into());
        source.history = vec![Message::user("stale compatibility history")];
        source.checkpoint.as_mut().unwrap().preserved_tail =
            vec![Message::user("authoritative tail")];
        let projected = project_fork_state(source).unwrap();
        assert_eq!(projected.step, 0);
        assert_eq!(projected.history[0].content, "authoritative tail");
        assert_eq!(
            projected.replayable_history("openai").unwrap()[0].content,
            "authoritative tail"
        );
        assert!(projected.plan.is_none());
        assert!(projected.step_ledger.is_empty());
        assert!(projected.checkpoint.unwrap().last_event_seq.is_none());
    }
}
