use std::path::Path;

use crate::cli::render::{
    CliRunRenderContext, CliRunRenderMode, CliRunRenderOptions, render_run_events,
};
use crate::cli::runtime::CliRuntime;
use crate::cli::sessions;
use crate::cli::ui::{
    ReplStatusView, ReplWelcomeView, format_repl_help, format_repl_status, format_repl_welcome,
};
use crate::terminal::action::TerminalAction;
use rove_engine::context::{COMPACTION_REQUEST_UNBOUNDED_CODE, ManualCompactionOutcome};
use rove_foundation::types::TerminationReason;
use rove_foundation::types::{JobId, RunId, SessionId};
use rove_state::state::resume::resolve_resume_state;
use rove_state::task_state::TaskState;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashCommand {
    Help,
    Status,
    Exit,
    Clear,
    Sessions,
    Compact,
    ResumeLatest,
    ResumeRun(String),
    Unknown(String),
}

impl SlashCommand {
    pub fn parse(input: &str) -> Self {
        let trimmed = input.trim();
        let mut parts = trimmed.split_whitespace();
        let command = parts.next().unwrap_or_default();
        match command {
            "/help" => Self::Help,
            "/status" => Self::Status,
            "/exit" | "/quit" => Self::Exit,
            "/clear" => Self::Clear,
            "/sessions" => Self::Sessions,
            "/compact" => Self::Compact,
            "/resume" => match parts.next() {
                Some("latest") => Self::ResumeLatest,
                Some(run_id) if !run_id.is_empty() => Self::ResumeRun(run_id.to_string()),
                _ => Self::Unknown("/resume".to_string()),
            },
            other => Self::Unknown(other.to_string()),
        }
    }
}

impl SlashCommand {
    pub fn to_action(&self) -> TerminalAction {
        match self {
            Self::Help => TerminalAction::Help,
            Self::Status => TerminalAction::ShowStatus,
            Self::Exit => TerminalAction::Exit,
            Self::Clear => TerminalAction::Clear,
            Self::Sessions => TerminalAction::ShowSessions,
            Self::Compact => TerminalAction::Compact,
            Self::ResumeLatest => TerminalAction::ResumeLatest,
            Self::ResumeRun(run_id) => TerminalAction::ResumeRun(run_id.clone()),
            Self::Unknown(command) => TerminalAction::Unknown(command.clone()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReplState {
    session_id: SessionId,
    active_resume_state: Option<TaskState>,
    resume_execution: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplRunIdentity {
    pub session_id: SessionId,
    pub job_id: JobId,
    pub run_id: RunId,
}

impl ReplState {
    pub fn new(session_id: SessionId) -> Self {
        Self {
            session_id,
            active_resume_state: None,
            resume_execution: false,
        }
    }

    pub fn with_active_resume_state(mut self, active_resume_state: Option<TaskState>) -> Self {
        self.active_resume_state = active_resume_state;
        self
    }

    pub fn active_resume_state(&self) -> Option<&TaskState> {
        self.active_resume_state.as_ref()
    }

    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub fn set_active_resume_state(&mut self, active_resume_state: Option<TaskState>) {
        if let Some(state) = active_resume_state.as_ref() {
            self.session_id = state.session_id;
        }
        self.active_resume_state = active_resume_state;
    }

    pub fn next_run_identity(&self) -> ReplRunIdentity {
        ReplRunIdentity {
            session_id: self.session_id,
            job_id: self
                .active_resume_state
                .as_ref()
                .map(|state| state.job_id)
                .unwrap_or_default(),
            run_id: RunId::new(),
        }
    }
}

pub async fn run(runtime: CliRuntime, initial_prompt: Option<String>) -> anyhow::Result<()> {
    let mut state = ReplState::new(SessionId::new());
    let initial_selection = runtime.default_selection()?;
    let session_label = repl_session_label(state.active_resume_state());
    eprintln!(
        "{}",
        format_repl_welcome(ReplWelcomeView {
            cwd: &runtime.workspace.root,
            model_id: &initial_selection.model,
            session_label: &session_label,
            width: repl_welcome_width(),
        })
    );

    let history_path = runtime.workspace.state_dir.join("repl_history");
    let mut editor = DefaultEditor::new()?;
    load_history(&mut editor, &history_path);

    if let Some(initial_prompt) = initial_prompt {
        let input = initial_prompt.trim();
        if !input.is_empty() {
            if let Err(err) = editor.add_history_entry(input) {
                eprintln!("warning: failed to record REPL history: {err}");
            }
            run_prompt(input.to_string(), &runtime, &mut state).await?;
            save_history(&mut editor, &history_path);
        }
    }

    loop {
        match editor.readline("rove> ") {
            Ok(line) => {
                let input = line.trim();
                if input.is_empty() {
                    continue;
                }
                let is_plan_slash = input.split_whitespace().next() == Some("/plan");
                if input.starts_with('/') && !is_plan_slash {
                    if handle_slash_command(input, &runtime, &mut state, &mut editor, &history_path)
                        .await?
                    {
                        save_history(&mut editor, &history_path);
                        return Ok(());
                    }
                    save_history(&mut editor, &history_path);
                    continue;
                }
                if let Err(err) = editor.add_history_entry(input) {
                    eprintln!("warning: failed to record REPL history: {err}");
                }
                run_prompt(input.to_string(), &runtime, &mut state).await?;
                save_history(&mut editor, &history_path);
            }
            Err(ReadlineError::Interrupted) => {
                eprintln!("^C");
                continue;
            }
            Err(ReadlineError::Eof) => {
                save_history(&mut editor, &history_path);
                return Ok(());
            }
            Err(err) => return Err(err.into()),
        }
    }
}

fn repl_session_label(active_resume_state: Option<&TaskState>) -> String {
    match active_resume_state {
        Some(state) => format!(
            "resumed {}",
            crate::cli::ui::short_id(state.run_id.to_string())
        ),
        None => "new".to_string(),
    }
}

fn repl_welcome_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|width| *width > 0)
        .unwrap_or(80)
}

async fn run_prompt(
    message: String,
    runtime: &CliRuntime,
    state: &mut ReplState,
) -> anyhow::Result<()> {
    let identity = state.next_run_identity();
    let mut resume_state = state.active_resume_state().cloned();
    if !state.resume_execution
        && let Some(saved) = resume_state.as_mut()
    {
        saved.reset_execution_for_follow_up();
    }
    let assembly = runtime
        .assemble_run(&message, None, resume_state.as_ref(), false)
        .await?;
    let predecessor = resume_state
        .as_ref()
        .filter(|_| state.resume_execution)
        .map(|state| state.run_id);
    let run_handle = runtime.state_store.start_run_with_resume_link(
        identity.session_id,
        identity.job_id,
        identity.run_id,
        predecessor,
    )?;
    tracing::info!(%run_handle.run_id, "Starting REPL run");

    let req = run_handle.request(message.clone(), Vec::new(), resume_state.clone());
    let trace_writer = run_handle.trace_writer.clone();
    let run_cancel = CancellationToken::new();
    let signal_task = spawn_repl_run_signal_listener(run_cancel.clone());
    let stream = if std::mem::take(&mut state.resume_execution) {
        assembly
            .engine
            .resume_with_cancel(req, Some(trace_writer), run_cancel)
    } else {
        assembly
            .engine
            .run_with_cancel(req, Some(trace_writer), run_cancel)
    };
    let runtime_identity = Some(stream.runtime_identity().clone());
    let agent_profile = stream.agent_profile().cloned();
    let termination = render_run_events(
        stream,
        CliRunRenderContext {
            message,
            run: run_handle,
            resume_state,
            state_store: &runtime.state_store,
            workspace: &runtime.workspace,
            model_id: assembly.engine.model_id(),
            runtime_identity,
            agent_profile,
        },
        CliRunRenderOptions {
            mode: CliRunRenderMode::ReplCompact,
            ..CliRunRenderOptions::default()
        },
    )
    .await;
    signal_task.abort();

    if !matches!(termination, TerminationReason::Cancelled)
        && let Ok(latest) = runtime.state_store.load_task_state(identity.run_id).await
    {
        state.set_active_resume_state(Some(latest));
    }
    Ok(())
}

async fn handle_slash_command(
    input: &str,
    runtime: &CliRuntime,
    state: &mut ReplState,
    editor: &mut DefaultEditor,
    history_path: &Path,
) -> anyhow::Result<bool> {
    match SlashCommand::parse(input) {
        SlashCommand::Help => {
            eprint!("{}", format_repl_help());
        }
        SlashCommand::Status => {
            let model_id = runtime
                .default_selection()
                .map(|selection| selection.model)
                .unwrap_or_else(|_| "unconfigured".to_string());
            eprintln!(
                "{}",
                format_repl_status(ReplStatusView {
                    workspace: &runtime.workspace,
                    config: &runtime.config,
                    model_id: &model_id,
                    session_id: state.session_id(),
                    active_resume_state: state.active_resume_state(),
                })
            );
        }
        SlashCommand::Exit => return Ok(true),
        SlashCommand::Clear => clear_screen(),
        SlashCommand::Sessions => {
            let states = runtime.state_store.list_task_states().await?;
            print!("{}", sessions::format_task_states(&states));
        }
        SlashCommand::Compact => compact_active_state(runtime, state).await,
        SlashCommand::ResumeLatest => {
            match resolve_resume_state(&runtime.state_store, Some("latest")).await {
                Ok(Some(resume_state)) => {
                    eprintln!("resumed latest run {}", resume_state.run_id);
                    state.resume_execution = runtime
                        .state_store
                        .load_report(resume_state.run_id)
                        .await
                        .map_or(true, |report| {
                            report.termination_reason != TerminationReason::Final
                        });
                    state.set_active_resume_state(Some(resume_state));
                }
                Ok(None) => eprintln!("no task state found to resume"),
                Err(err) => eprintln!("resume failed: {err}"),
            }
        }
        SlashCommand::ResumeRun(run_id) => {
            match resolve_resume_state(&runtime.state_store, Some(&run_id)).await {
                Ok(Some(resume_state)) => {
                    eprintln!("resumed run {}", resume_state.run_id);
                    state.resume_execution = runtime
                        .state_store
                        .load_report(resume_state.run_id)
                        .await
                        .map_or(true, |report| {
                            report.termination_reason != TerminationReason::Final
                        });
                    state.set_active_resume_state(Some(resume_state));
                }
                Ok(None) => eprintln!("no task state found to resume"),
                Err(err) => eprintln!("resume failed: {err}"),
            }
        }
        SlashCommand::Unknown(command) => {
            eprintln!("unknown command `{command}`; type /help for commands");
        }
    }
    save_history(editor, history_path);
    Ok(false)
}

/// Compact the REPL's active resume snapshot in place.
///
/// Only in-memory state is touched. Nothing is persisted here: the compacted
/// snapshot becomes the resume state the *next* prompt starts from, and that
/// prompt's own run writes it to disk through the normal checkpoint path. That
/// keeps `/compact` cheap and abandonable — quitting without another prompt
/// leaves the stored session exactly as it was.
async fn compact_active_state(runtime: &CliRuntime, state: &mut ReplState) {
    let Some(mut resume_state) = state.active_resume_state().cloned() else {
        eprintln!("nothing to compact: no active session history yet");
        return;
    };

    // Empty prompt: assembling a run needs a message, but no run is started and
    // the summary is generated from history rather than from this string.
    let assembly = match runtime
        .assemble_run("", None, Some(&resume_state), false)
        .await
    {
        Ok(assembly) => assembly,
        Err(err) => {
            eprintln!("compaction failed: {err}");
            return;
        }
    };

    let cancel = CancellationToken::new();
    match assembly
        .engine
        .compact_resume_state(&mut resume_state, cancel)
        .await
    {
        Ok(outcome) if outcome.triggered => {
            eprintln!("{}", manual_compaction_report(&outcome));
            state.set_active_resume_state(Some(resume_state));
        }
        Ok(outcome) => eprintln!("{}", manual_compaction_report(&outcome)),
        Err(err) => eprintln!("compaction failed: {err}"),
    }
}

/// What a manual compaction attempt reports, in the operator's terms.
///
/// A tripped breaker no longer refuses a manual request: an explicit `/compact`
/// is the one bounded probe of it. So "not triggered" means there was nothing to
/// fold in, and a tripped breaker is context for that answer rather than the
/// reason for it — reporting "refused" would describe a request that in fact ran
/// the probe.
///
/// The one exception is a request the runtime declined to send at all: a dropped
/// segment too large to bound is not "nothing to compact", and saying so would
/// tell the operator their history is fine when the material is the problem. That
/// answer names itself, so it is not folded into the empty-history wording.
fn manual_compaction_report(outcome: &ManualCompactionOutcome) -> String {
    if !outcome.triggered {
        if outcome.failure_code == Some(COMPACTION_REQUEST_UNBOUNDED_CODE) {
            return String::from(
                "nothing compacted: the dropped history is too large to send as a bounded \
                 summary request, so no probe was made — retry once the window has moved on",
            );
        }
        let mut report = String::from("nothing to compact: history is already empty");
        if outcome.breaker_open {
            report.push_str(&format!(
                " (the summary model has failed {} time(s) in a row; the next compaction probes it once)",
                outcome.state.consecutive_failures
            ));
        }
        return report;
    }

    let mode = if outcome.state.degraded {
        "deterministic fallback"
    } else {
        "model-generated"
    };
    let mut report = format!(
        "compacted {} message(s) into a {mode} summary",
        outcome.state.source_message_count
    );
    if let Some(code) = outcome.failure_code {
        report.push_str(&format!(
            "\nnote: summary model call failed ({code}), used fallback"
        ));
    }
    report
}

fn clear_screen() {
    print!("\x1b[2J\x1b[H");
    let _ = std::io::Write::flush(&mut std::io::stdout());
}

fn load_history(editor: &mut DefaultEditor, history_path: &Path) {
    if !history_path.exists() {
        if let Some(parent) = history_path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            eprintln!("warning: failed to create REPL history directory: {err}");
        }
        if let Err(err) = std::fs::write(history_path, "") {
            eprintln!("warning: failed to create REPL history: {err}");
        }
    }
    if let Err(err) = editor.load_history(history_path) {
        eprintln!("warning: failed to load REPL history: {err}");
    }
}

fn save_history(editor: &mut DefaultEditor, history_path: &Path) {
    if let Err(err) = editor.save_history(history_path) {
        eprintln!("warning: failed to save REPL history: {err}");
    }
}

fn spawn_repl_run_signal_listener(cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};

            match signal(SignalKind::terminate()) {
                Ok(mut terminate) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => cancel.cancel(),
                        _ = terminate.recv() => std::process::exit(143),
                    }
                }
                Err(err) => {
                    tracing::warn!("failed to install SIGTERM handler: {err}");
                    let _ = tokio::signal::ctrl_c().await;
                    cancel.cancel();
                }
            }
        }
        #[cfg(not(unix))]
        {
            if let Err(err) = tokio::signal::ctrl_c().await {
                tracing::warn!("failed to listen for Ctrl+C: {err}");
            }
            cancel.cancel();
        }
    })
}

#[cfg(test)]
mod tests {
    use crate::terminal::action::TerminalAction;
    use rove_foundation::types::{
        JobId, PromptCompactionMode, PromptCompactionState, RunId, SessionId,
    };
    use rove_state::task_state::TaskState;

    use super::{ManualCompactionOutcome, ReplState, SlashCommand, manual_compaction_report};

    #[test]
    fn slash_command_parser_recognizes_first_pass_commands() {
        assert_eq!(SlashCommand::parse("/help"), SlashCommand::Help);
        assert_eq!(SlashCommand::parse("/status"), SlashCommand::Status);
        assert_eq!(SlashCommand::parse("/exit"), SlashCommand::Exit);
        assert_eq!(SlashCommand::parse("/quit"), SlashCommand::Exit);
        assert_eq!(SlashCommand::parse("/clear"), SlashCommand::Clear);
        assert_eq!(SlashCommand::parse("/sessions"), SlashCommand::Sessions);
        assert_eq!(SlashCommand::parse("/compact"), SlashCommand::Compact);
        assert_eq!(
            SlashCommand::parse("/resume latest"),
            SlashCommand::ResumeLatest
        );
        assert_eq!(
            SlashCommand::parse("/resume 01ARYZ6S41YYYYYYYYYYYYYYYY"),
            SlashCommand::ResumeRun("01ARYZ6S41YYYYYYYYYYYYYYYY".to_string())
        );
        assert_eq!(
            SlashCommand::parse("/model gpt"),
            SlashCommand::Unknown("/model".to_string())
        );
    }

    #[test]
    fn slash_commands_convert_to_terminal_actions() {
        assert_eq!(
            SlashCommand::parse("/help").to_action(),
            TerminalAction::Help
        );
        assert_eq!(
            SlashCommand::parse("/status").to_action(),
            TerminalAction::ShowStatus
        );
        assert_eq!(
            SlashCommand::parse("/clear").to_action(),
            TerminalAction::Clear
        );
        assert_eq!(
            SlashCommand::parse("/sessions").to_action(),
            TerminalAction::ShowSessions
        );
        assert_eq!(
            SlashCommand::parse("/compact").to_action(),
            TerminalAction::Compact
        );
        assert_eq!(
            SlashCommand::parse("/resume latest").to_action(),
            TerminalAction::ResumeLatest
        );
        assert_eq!(
            SlashCommand::parse("/resume 01ARYZ6S41").to_action(),
            TerminalAction::ResumeRun("01ARYZ6S41".to_string())
        );
        assert_eq!(
            SlashCommand::parse("/exit").to_action(),
            TerminalAction::Exit
        );
        assert_eq!(
            SlashCommand::parse("/model gpt").to_action(),
            TerminalAction::Unknown("/model".to_string())
        );
    }

    /// A manual request is the probe, so a tripped breaker can never be the
    /// reason an attempt produced nothing: only empty history is. Reporting
    /// "refused" here would describe a request that in fact ran the model.
    #[test]
    fn a_manual_compaction_that_produced_nothing_is_not_reported_as_refused() {
        let outcome = ManualCompactionOutcome::unchanged(
            PromptCompactionState {
                consecutive_failures: 3,
                circuit_open: true,
                ..Default::default()
            },
            true,
            Some("previous summary".to_string()),
        );

        let report = manual_compaction_report(&outcome);

        assert!(report.starts_with("nothing to compact"), "{report}");
        assert!(
            !report.contains("refused"),
            "a manual request probes the breaker instead of being refused: {report}"
        );
        assert!(report.contains("3 time(s) in a row"), "{report}");
    }

    /// A request the runtime would not send is not empty history.
    ///
    /// Both answers are `triggered: false`, so folding them together would print
    /// "nothing to compact: history is already empty" for a session whose dropped
    /// segment is the problem — the operator would read a refusal as an all-clear.
    #[test]
    fn a_manual_compaction_that_could_not_be_sent_is_not_reported_as_empty_history() {
        let outcome = ManualCompactionOutcome::unbounded_request(
            PromptCompactionState {
                source_message_count: 7,
                ..Default::default()
            },
            false,
            Some("previous summary".to_string()),
        );

        let report = manual_compaction_report(&outcome);

        assert!(!report.contains("already empty"), "{report}");
        assert!(report.contains("too large"), "{report}");
        assert!(report.contains("no probe was made"), "{report}");
    }

    #[test]
    fn a_triggered_manual_compaction_reports_its_mode_and_failure_note() {
        let generated = ManualCompactionOutcome {
            triggered: true,
            breaker_open: false,
            state: PromptCompactionState {
                mode: PromptCompactionMode::ModelGenerated,
                source_message_count: 4,
                ..Default::default()
            },
            summary: Some("summary".to_string()),
            usage: Default::default(),
            failure_code: None,
        };
        assert_eq!(
            manual_compaction_report(&generated),
            "compacted 4 message(s) into a model-generated summary"
        );

        let degraded = ManualCompactionOutcome {
            triggered: true,
            breaker_open: true,
            state: PromptCompactionState {
                mode: PromptCompactionMode::Degraded,
                degraded: true,
                consecutive_failures: 3,
                source_message_count: 4,
                ..Default::default()
            },
            summary: Some("fallback".to_string()),
            usage: Default::default(),
            failure_code: Some("provider_unreachable"),
        };
        let report = manual_compaction_report(&degraded);
        assert!(report.contains("deterministic fallback"), "{report}");
        assert!(report.contains("provider_unreachable"), "{report}");
    }

    #[test]
    fn repl_state_uses_previous_task_identity_for_follow_up() {
        let session_id = SessionId::new();
        let first = ReplState::new(session_id);
        let first_identity = first.next_run_identity();
        let completed = task_state(session_id, first_identity.job_id, first_identity.run_id);
        let resumed = first.with_active_resume_state(Some(completed.clone()));
        let next_identity = resumed.next_run_identity();

        assert_eq!(next_identity.session_id, session_id);
        assert_eq!(next_identity.job_id, completed.job_id);
        assert_ne!(next_identity.run_id, completed.run_id);
    }

    fn task_state(session_id: SessionId, job_id: JobId, run_id: RunId) -> TaskState {
        TaskState {
            schema_version: 1,
            session_id,
            job_id,
            run_id,
            goal: "hello".to_string(),
            step: 1,
            history: Vec::new(),
            summary: None,
            checkpoint: None,
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: Default::default(),
        }
    }
}
