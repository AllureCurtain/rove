use std::collections::HashSet;
use std::collections::VecDeque;
use std::error::Error;
use std::io;
#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::{FutureExt, Stream, StreamExt};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use tokio::sync::mpsc;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use crate::cli::runtime::CliRuntime;
use crate::terminal::action::TerminalAction;
use crate::terminal::view::RunViewUpdate;
use crate::tui::action::TuiAction;
use crate::tui::effect::TuiEffect;
use crate::tui::keymap::map_key_event_with_overlay_mode;
use crate::tui::providers::{TuiInteractionKind, TuiInteractionReceiver, TuiInteractionRequest};
use crate::tui::reducer::reduce;
use crate::tui::render::{render, sync_viewport};
use crate::tui::run::{TuiRunContext, drive_tui_run_events};
use crate::tui::state::{
    InteractionKeyMode, InteractionModalKind, InteractionModalView, MAX_VISIBLE_MESSAGES,
    ProviderOnboardingFailure, ProviderOnboardingState, ProviderStatus, ResumeCandidate,
    RunLifecycle, SILICONFLOW_BASE_URL, SILICONFLOW_MODEL, SILICONFLOW_PROFILE_ID,
    SessionPickerError, SessionPickerState, TuiOverlay, TuiState,
};
use crate::tui::terminal::TerminalSession;
use rove_app_bootstrap::{
    OnboardingCredential, ProviderOnboardingError, ProviderOnboardingRequest,
    ProviderOnboardingService, ProviderProbeFailureKind, ProviderProfileId,
};
use rove_engine::conversation::{
    MessageDomainService, MessagePageQuery, SendMessageCommand, SessionDeliveryState,
};
use rove_engine::engine::RunControlHandle;
use rove_foundation::events::StreamEvent;
use rove_foundation::types::{
    ApprovalDecision, ApprovalPolicy, CallId, JobId, PlanApprovalAction, PlanApprovalDecision,
    PlanApprovalFeedback, RunId, SessionId, TerminationReason, ToolApprovalResolution,
};
use rove_state::state::index::{ResumeJobClaim, StrandedSuccessorClaim};
use rove_state::state::resume::resolve_resume_state;
use rove_state::task_state::TaskState;

const RUN_UPDATE_CAPACITY: usize = 32;
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const MAX_ARMING_DRAIN_EVENTS: usize = 1024;

/// Claimed successors one drain pass reads before it starts anything.
///
/// The pass acts on the oldest claim; the bound keeps one read from growing
/// with a long session's accumulated completed claims.
const STRANDED_SUCCESSOR_SCAN_LIMIT: usize = 64;

#[derive(Debug)]
pub struct TuiApp {
    pub state: TuiState,
    session_id: SessionId,
    active_resume_state: Option<TaskState>,
    resume_execution: bool,
    resume_claim: Option<ResumeJobClaim>,
    pressed_keys: PressedKeys,
    pending_run_id: Option<RunId>,
    pending_startup_events: Vec<StreamEvent>,
    pending_model_changes: VecDeque<(SessionId, rove_app_bootstrap::ModelSelection)>,
}

impl TuiApp {
    pub fn new(active_resume_state: Option<TaskState>) -> Self {
        let session_id = active_resume_state
            .as_ref()
            .map(|state| state.session_id)
            .unwrap_or_default();
        let state = TuiState {
            active_resume: active_resume_state
                .as_ref()
                .map(ResumeCandidate::from_task_state),
            ..TuiState::default()
        };
        Self {
            state,
            session_id,
            resume_execution: active_resume_state.is_some(),
            active_resume_state,
            resume_claim: None,
            pressed_keys: PressedKeys::default(),
            pending_run_id: None,
            pending_startup_events: Vec::new(),
            pending_model_changes: VecDeque::new(),
        }
    }

    fn next_run_identity(&self) -> (SessionId, JobId, RunId) {
        (
            self.active_resume_state
                .as_ref()
                .map(|state| state.session_id)
                .unwrap_or(self.session_id),
            self.active_resume_state
                .as_ref()
                .map(|state| state.job_id)
                .unwrap_or_default(),
            RunId::new(),
        )
    }

    fn set_active_resume_state(&mut self, active_resume_state: TaskState) {
        self.session_id = active_resume_state.session_id;
        self.state.session_id = self.session_id.to_string();
        self.state.active_resume = Some(ResumeCandidate::from_task_state(&active_resume_state));
        self.active_resume_state = Some(active_resume_state);
    }

    fn clear_active_resume_state(&mut self) {
        self.state.active_resume = None;
        self.active_resume_state = None;
        self.state.session_id = self.session_id.to_string();
    }
}

impl Default for TuiApp {
    fn default() -> Self {
        Self::new(None)
    }
}

#[derive(Debug)]
struct ActiveRunResult {
    run_id: RunId,
    reason: TerminationReason,
    exit_requested: bool,
}

#[derive(Debug)]
struct ActiveUiResult {
    exit_requested: bool,
}

#[derive(Default)]
struct InteractionController {
    waiting_request: Option<TuiInteractionRequest>,
    waiting_view: Option<InteractionModalView>,
    active_request: Option<TuiInteractionRequest>,
    active_armed: bool,
    modal_drawn: bool,
}

impl InteractionController {
    fn offer_request(&mut self, request: TuiInteractionRequest, state: &mut TuiState) {
        if request.responder_is_closed()
            || state.run_lifecycle != RunLifecycle::Running
            || self.active_request.is_some()
            || self.waiting_request.is_some()
        {
            return;
        }

        if let Some(view) = self.waiting_view.take() {
            if request_matches_view(&request, &view) {
                self.activate(request, view, state);
            } else {
                self.waiting_view = Some(view);
            }
        } else {
            self.waiting_request = Some(request);
        }
    }

    fn offer_view(&mut self, view: InteractionModalView, state: &mut TuiState) {
        if state.run_lifecycle != RunLifecycle::Running || self.active_request.is_some() {
            return;
        }

        if let Some(request) = self.waiting_request.take() {
            if request_matches_view(&request, &view) {
                self.activate(request, view, state);
            } else {
                self.waiting_request = Some(request);
            }
        } else if self.waiting_view.is_none() {
            self.waiting_view = Some(view);
        }
    }

    fn activate(
        &mut self,
        request: TuiInteractionRequest,
        mut view: InteractionModalView,
        state: &mut TuiState,
    ) {
        if let (
            TuiInteractionRequest::Approval { request, .. },
            InteractionModalView::Approval { supports_rules, .. },
        ) = (&request, &mut view)
        {
            *supports_rules = request.rule_grant.is_some();
        }
        if state.modal.is_some() || request.responder_is_closed() {
            return;
        }
        self.active_request = Some(request);
        self.active_armed = false;
        self.modal_drawn = false;
        reduce(state, TuiAction::OpenInteraction(view));
    }

    fn observe_update(&mut self, update: &RunViewUpdate, state: &mut TuiState) {
        match update {
            RunViewUpdate::ToolCallApprovalNeeded {
                call_id,
                name,
                args,
                reason,
            } => self.offer_view(
                InteractionModalView::Approval {
                    supports_rules: false,
                    call_id: *call_id,
                    name: name.clone(),
                    args: args.clone(),
                    reason: reason.clone(),
                    feedback_mode: false,
                    feedback_draft: String::new(),
                },
                state,
            ),
            RunViewUpdate::InputNeeded { input_id, prompt } => self.offer_view(
                InteractionModalView::Input {
                    input_id: *input_id,
                    prompt: prompt.clone(),
                    draft: String::new(),
                },
                state,
            ),
            RunViewUpdate::PlanApprovalNeeded {
                approval_id,
                plan,
                offered_modes,
                actions,
            } => self.offer_view(
                InteractionModalView::PlanApproval {
                    approval_id: *approval_id,
                    plan: plan.clone(),
                    offered_modes: offered_modes.clone(),
                    actions: actions.clone(),
                    feedback_draft: String::new(),
                    editing_feedback: false,
                },
                state,
            ),
            RunViewUpdate::ToolCallCompleted { call_id, .. }
            | RunViewUpdate::ToolCallFailed { call_id, .. } => {
                self.drop_request(*call_id, state);
            }
            RunViewUpdate::RunCompleted { .. } => self.clear(state),
            _ => {}
        }
    }

    fn resolve(&mut self, action: &TerminalAction) {
        let matches = self.active_armed
            && self.active_request.as_ref().is_some_and(|request| {
                !request.responder_is_closed() && action_matches_request(action, request)
            });
        if !matches {
            return;
        }

        let request = self
            .active_request
            .take()
            .expect("matching request was checked above");
        self.active_armed = false;
        self.modal_drawn = false;
        match (request, action) {
            (
                TuiInteractionRequest::Approval {
                    request,
                    respond_to,
                },
                TerminalAction::AllowScopedTool {
                    scope,
                    command_prefix,
                    ..
                },
            ) => {
                let choice = rove_foundation::approval_rules::ApprovalRuleChoice {
                    scope: *scope,
                    command_prefix: if *command_prefix {
                        request
                            .args
                            .get("command")
                            .and_then(|value| value.as_str())
                            .map(str::to_owned)
                    } else {
                        None
                    },
                };
                let valid = !*command_prefix
                    || (request.name == "run_shell" && choice.command_prefix.is_some());
                let allowed = valid
                    && request
                        .rule_grant
                        .as_ref()
                        .is_some_and(|grant| grant.grant(&choice).is_ok());
                let _ = respond_to.send(if allowed {
                    ApprovalDecision::Approve.into()
                } else {
                    ApprovalDecision::Reject.into()
                });
            }
            (
                TuiInteractionRequest::Approval { respond_to, .. },
                TerminalAction::ApproveTool { .. },
            ) => {
                let _ = respond_to.send(ApprovalDecision::Approve.into());
            }
            (
                TuiInteractionRequest::Approval { respond_to, .. },
                TerminalAction::RejectTool { feedback, .. },
            ) => {
                let _ = respond_to.send(ToolApprovalResolution {
                    decision: ApprovalDecision::Reject,
                    feedback: feedback.clone(),
                });
            }
            (
                TuiInteractionRequest::Input { respond_to, .. },
                TerminalAction::SubmitInput { answer, .. },
            ) => {
                let _ = respond_to.send(answer.clone());
            }
            (
                TuiInteractionRequest::PlanApproval {
                    request,
                    respond_to,
                },
                TerminalAction::ResolvePlanApproval {
                    action,
                    policy,
                    feedback,
                    ..
                },
            ) => {
                let feedback = feedback.as_ref().map(|text| PlanApprovalFeedback {
                    feedback: Some(text.clone()),
                    step_comments: Vec::new(),
                });
                let decision = match action {
                    PlanApprovalAction::Approve => {
                        let chosen = policy.unwrap_or_else(|| {
                            request
                                .offered_modes
                                .first()
                                .copied()
                                .unwrap_or(ApprovalPolicy::Ask)
                        });
                        PlanApprovalDecision::Approve(chosen, feedback)
                    }
                    PlanApprovalAction::Revise => PlanApprovalDecision::Revise(feedback),
                    PlanApprovalAction::EndDiscussion => {
                        PlanApprovalDecision::EndDiscussion(feedback)
                    }
                    PlanApprovalAction::Reject => PlanApprovalDecision::Reject(feedback),
                };
                let _ = respond_to.send(decision);
            }
            _ => unreachable!("request/action type was checked above"),
        }
    }

    fn drop_request(&mut self, request_id: CallId, state: &mut TuiState) {
        if self
            .active_request
            .as_ref()
            .is_some_and(|request| request.request_id() == request_id)
        {
            self.active_request = None;
        }
        if self
            .waiting_request
            .as_ref()
            .is_some_and(|request| request.request_id() == request_id)
        {
            self.waiting_request = None;
        }
        if self
            .waiting_view
            .as_ref()
            .is_some_and(|view| view.request_id() == request_id)
        {
            self.waiting_view = None;
        }
        close_modal(state, request_id);
        if self.active_request.is_none() {
            self.active_armed = false;
            self.modal_drawn = false;
        }
    }

    fn clear(&mut self, state: &mut TuiState) {
        self.active_request = None;
        self.waiting_request = None;
        self.waiting_view = None;
        self.active_armed = false;
        self.modal_drawn = false;
        if let Some(modal) = state.modal.as_ref() {
            let kind = modal.kind();
            let request_id = modal.request_id();
            reduce(state, TuiAction::CloseInteraction { kind, request_id });
        }
    }

    fn needs_arming(&self) -> bool {
        self.active_request.is_some() && !self.active_armed
    }

    fn is_armed(&self) -> bool {
        self.active_armed
    }

    fn after_modal_draw(&mut self, no_keys_down: bool) {
        if !self.needs_arming() {
            return;
        }
        if self.modal_drawn && no_keys_down {
            self.active_armed = true;
        } else {
            self.modal_drawn = true;
        }
    }

    fn discard_closed_active(&mut self, state: &mut TuiState) -> bool {
        let Some(request_id) = self
            .active_request
            .as_ref()
            .filter(|request| request.responder_is_closed())
            .map(TuiInteractionRequest::request_id)
        else {
            return false;
        };
        self.drop_request(request_id, state);
        true
    }
}

#[derive(Debug, Default)]
struct PressedKeys {
    keys: HashSet<KeyCode>,
}

impl PressedKeys {
    fn observe(&mut self, event: &Event) -> bool {
        let Event::Key(key) = event else {
            return false;
        };
        match key.kind {
            KeyEventKind::Press => self.keys.insert(key.code),
            KeyEventKind::Repeat => {
                self.keys.insert(key.code);
                false
            }
            KeyEventKind::Release => {
                self.keys.remove(&key.code);
                false
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

fn request_matches_view(request: &TuiInteractionRequest, view: &InteractionModalView) -> bool {
    interaction_kind(request) == view.kind() && request.request_id() == view.request_id()
}

fn interaction_kind(request: &TuiInteractionRequest) -> InteractionModalKind {
    match request.kind() {
        TuiInteractionKind::Approval => InteractionModalKind::Approval,
        TuiInteractionKind::Input => InteractionModalKind::Input,
        TuiInteractionKind::PlanApproval => InteractionModalKind::PlanApproval,
    }
}

fn action_matches_request(action: &TerminalAction, request: &TuiInteractionRequest) -> bool {
    match (action, request) {
        (
            TerminalAction::ApproveTool { call_id }
            | TerminalAction::RejectTool { call_id, .. }
            | TerminalAction::AllowScopedTool { call_id, .. },
            TuiInteractionRequest::Approval { request, .. },
        ) => *call_id == request.call_id,
        (
            TerminalAction::SubmitInput { input_id, .. },
            TuiInteractionRequest::Input {
                input_id: request_id,
                ..
            },
        ) => input_id == request_id,
        (
            TerminalAction::ResolvePlanApproval { approval_id, .. },
            TuiInteractionRequest::PlanApproval { request, .. },
        ) => *approval_id == request.approval_id,
        _ => false,
    }
}

fn close_modal(state: &mut TuiState, request_id: CallId) {
    if let Some(modal) = state.modal.as_ref()
        && modal.request_id() == request_id
    {
        let kind = modal.kind();
        reduce(state, TuiAction::CloseInteraction { kind, request_id });
    }
}

fn discard_queued_interactions(interactions: &mut TuiInteractionReceiver) -> usize {
    let mut discarded = 0;
    while let Ok(request) = interactions.try_recv() {
        drop(request);
        discarded += 1;
    }
    discarded
}

fn clear_interactions(
    controller: &mut InteractionController,
    interactions: &mut TuiInteractionReceiver,
    state: &mut TuiState,
) {
    controller.clear(state);
    discard_queued_interactions(interactions);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownSignal {
    Interrupt,
    #[cfg(unix)]
    Terminate,
}

struct ShutdownInput<'a> {
    receiver: &'a mut mpsc::Receiver<ShutdownSignal>,
    open: &'a mut bool,
}

struct ActiveUiControl<'a> {
    cancel: CancellationToken,
    pressed_keys: &'a mut PressedKeys,
    message_service: &'a MessageDomainService,
    control: &'a RunControlHandle,
    session_id: SessionId,
    run_id: RunId,
}

#[cfg(test)]
fn test_message_service() -> &'static MessageDomainService {
    static SERVICE: std::sync::OnceLock<MessageDomainService> = std::sync::OnceLock::new();
    SERVICE.get_or_init(|| {
        MessageDomainService::new(Arc::new(
            rove_engine::conversation::SqliteMessageRepository::new(
                std::env::temp_dir().join("rove-tui-test-messages.sqlite"),
                100,
            ),
        ))
    })
}

#[cfg(test)]
fn test_control() -> &'static RunControlHandle {
    static CONTROL: std::sync::OnceLock<RunControlHandle> = std::sync::OnceLock::new();
    CONTROL.get_or_init(RunControlHandle::disconnected)
}

pub async fn run(
    runtime: CliRuntime,
    active_resume_state: Option<TaskState>,
    mut interactions: TuiInteractionReceiver,
) -> anyhow::Result<()> {
    if let Some(resume_state) = active_resume_state.as_ref() {
        validate_tui_resume_state(&runtime, resume_state).await?;
    }
    let mut terminal = TerminalSession::enter().context("failed to enter TUI terminal mode")?;
    let interaction_key_mode = terminal.interaction_key_mode();
    let mut events = EventStream::new();
    let (signal_task, mut shutdown) = spawn_shutdown_listener();

    let app_result = run_loop(
        &mut terminal,
        &mut events,
        &mut shutdown,
        &runtime,
        active_resume_state,
        &mut interactions,
        interaction_key_mode,
    )
    .await;
    signal_task.abort();
    discard_queued_interactions(&mut interactions);
    interactions.close();
    let restore_result = terminal.restore();

    match (app_result, restore_result) {
        (Ok(_), Ok(())) => Ok(()),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(error).context("failed to restore terminal state"),
        (Err(error), Err(restore_error)) => {
            Err(error.context(format!("terminal restore also failed: {restore_error}")))
        }
    }
}

async fn validate_tui_resume_state(
    runtime: &CliRuntime,
    resume_state: &TaskState,
) -> anyhow::Result<()> {
    let Some(job) = runtime
        .state_store
        .index
        .job_record_async(resume_state.job_id)
        .await?
    else {
        anyhow::bail!("cannot resume: indexed job is missing");
    };
    let Some(run) = runtime.state_store.index.run_record(resume_state.run_id)? else {
        anyhow::bail!("cannot resume: indexed run is missing");
    };
    if job.session_id != resume_state.session_id
        || job.run_id != Some(resume_state.run_id)
        || run.session_id != resume_state.session_id
        || run.job_id != resume_state.job_id
        || run.status != job.status
        || !is_terminal_index_status(&job.status)
    {
        anyhow::bail!("cannot resume: selected task state is stale or still active");
    }
    Ok(())
}

fn is_terminal_index_status(status: &str) -> bool {
    matches!(status, "done" | "error" | "cancelled" | "interrupted")
}

async fn run_loop<B, E>(
    terminal: &mut Terminal<B>,
    events: &mut E,
    shutdown: &mut mpsc::Receiver<ShutdownSignal>,
    runtime: &CliRuntime,
    active_resume_state: Option<TaskState>,
    interactions: &mut TuiInteractionReceiver,
    interaction_key_mode: InteractionKeyMode,
) -> anyhow::Result<TuiApp>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    let mut app = TuiApp::new(active_resume_state);
    if let Some(state) = app.active_resume_state.as_ref() {
        app.resume_execution = can_resume_execution(runtime, state.run_id).await;
    }
    app.state.interaction_key_mode = interaction_key_mode;
    app.state.workspace_root = runtime.workspace.root.display().to_string();
    app.state.workspace_kind = format!("{:?}", runtime.workspace.kind).to_ascii_lowercase();
    app.state.session_id = app.session_id.to_string();
    app.state.provider_config_path = runtime
        .provider_catalog
        .paths()
        .config_file
        .display()
        .to_string();
    match runtime.selection_for_session(app.session_id) {
        Ok((selection, revision)) => {
            app.state.model_selection = Some(selection);
            app.state.model_selection_revision = revision;
            app.state.provider_status = ProviderStatus::Ready;
        }
        Err(_) => {
            app.state.provider_status = ProviderStatus::OnboardingRequired;
            app.state.model_notice = Some(
                "Provider configuration required; enter the SiliconFlow key or use /provider"
                    .to_string(),
            );
            app.state.overlay = Some(TuiOverlay::ProviderOnboarding(
                ProviderOnboardingState::new(app.state.provider_config_path.clone()),
            ));
        }
    }
    refresh_tui_messages(runtime, &mut app).await;
    restore_selected_history(runtime, &mut app).await;
    let mut shutdown_open = true;
    draw_app(terminal, &mut app.state)?;

    // Memory maintenance for hosts that never run the API tick: one bounded
    // worker pass per launch, detached so startup never waits on it. The
    // pass is the convergence path for erasure obligations — the derived
    // file cleanup and the prose-derivation scan — which the API host drains
    // every 30 seconds but a pure TUI/CLI user otherwise only reaches
    // through the manual `rove memory worker`. Extraction is deliberately
    // not part of it: that needs a provider call, which stays host-driven.
    // Failure is silent-by-design for a background convenience; the manual
    // command reports the same work loudly.
    {
        let workspace_memory = runtime.config.workspace_bounded_durable_memory_dir().ok();
        let user_memory = runtime.config.user_memory_durable_dir();
        // Notes land where `memory.session_dir` resolves — a custom location
        // outside the durable directory is invisible to the store's default
        // `<durable>/sessions` guess, so the corpus names it explicitly.
        let session_notes = runtime.config.memory_session_dir();
        tokio::task::spawn_blocking(move || {
            // The workspace store first, then the user-level store. The user
            // pass scans this workspace's session notes as extra corpus:
            // copies of global facts live in workspace session notes, so a
            // scan limited to the user store's own sessions directory would
            // redact nothing. Other workspaces' notes are only covered by
            // the API host's fleet-wide tick — the documented host-driven
            // bound of user-store erasure.
            let stores: Vec<(std::path::PathBuf, bool)> = workspace_memory
                .iter()
                .map(|directory| (directory.clone(), false))
                .chain(
                    user_memory
                        .iter()
                        .map(|directory| (directory.clone(), true)),
                )
                .collect();
            for (directory, user_store) in stores {
                let sqlite_enabled =
                    rove_state::memory::store::sqlite_memory_enabled(&directory).unwrap_or(false);
                if !sqlite_enabled {
                    continue;
                }
                let pass = rove_state::memory::store::MemoryStore::open(&directory).and_then(
                    |mut store| {
                        store.worker_pass_scanning_coverage(
                            std::slice::from_ref(&session_notes),
                            if user_store {
                                rove_state::memory::worker::ErasureCoverage::Partial
                            } else {
                                rove_state::memory::worker::ErasureCoverage::Complete
                            },
                        )
                    },
                );
                match pass {
                    Ok(report) if report.completed + report.retried + report.dead_lettered > 0 => {
                        tracing::info!(
                            directory = %directory.display(),
                            completed = report.completed,
                            "launch memory maintenance pass processed jobs"
                        );
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(
                            directory = %directory.display(),
                            error = %error,
                            "launch memory maintenance pass failed"
                        );
                    }
                }
            }
        });
    }

    // A successor claimed at a previous final turn is durable before the run it
    // reserved exists, so this launch point is where an interrupted start is
    // completed instead of leaving the claim stranded. When nothing is stranded
    // but queued messages wait (the previous process ended between runs rather
    // than at a final boundary that would already have claimed one), the same
    // drain delivers the oldest queued successor — restart keeps the queue
    // delivery order the product surface promises instead of silently
    // stranding it until the next send.
    let startup_successor = match redrive_stranded_tui_successor(runtime, &mut app).await {
        Some(successor) => Some(successor),
        None => claim_next_tui_successor(runtime, &mut app).await,
    };
    if let Some(successor) = startup_successor {
        let exit_requested = Box::pin(drive_tui_prompt_chain(
            terminal,
            events,
            shutdown,
            &mut shutdown_open,
            runtime,
            &mut app,
            successor,
            interactions,
        ))
        .await?;
        if exit_requested {
            return Ok(app);
        }
        draw_app(terminal, &mut app.state)?;
    }

    loop {
        tokio::select! {
            event = events.next() => {
                let Some(event) = event else {
                    return Ok(app);
                };
                let event = event?;
                let fresh_press = app.pressed_keys.observe(&event);
                let effects = reduce_event(&mut app.state, event, true, fresh_press);
                let prompt = apply_idle_effects(effects, runtime, &mut app).await?;

                if let Some(message) = prompt {
                    let first = (
                        message,
                        std::mem::take(&mut app.pending_startup_events),
                        app.pending_run_id.take(),
                    );
                    if Box::pin(drive_tui_prompt_chain(
                        terminal,
                        events,
                        shutdown,
                        &mut shutdown_open,
                        runtime,
                        &mut app,
                        first,
                        interactions,
                    ))
                    .await?
                    {
                        return Ok(app);
                    }
                }
                if app.state.should_quit {
                    return Ok(app);
                }
                draw_app(terminal, &mut app.state)?;
            }
            signal = shutdown.recv(), if shutdown_open => {
                match signal {
                    Some(ShutdownSignal::Interrupt) => {
                        reduce(
                            &mut app.state,
                            TuiAction::Terminal(TerminalAction::CancelRun),
                        );
                        draw_app(terminal, &mut app.state)?;
                    }
                    #[cfg(unix)]
                    Some(ShutdownSignal::Terminate) => return Ok(app),
                    None => shutdown_open = false,
                }
            }
        }
    }
}

/// Run one prompt, then keep draining the successor queue for as long as each
/// turn ends at a final boundary. Returns `true` when the run asked the TUI to
/// exit.
#[allow(clippy::too_many_arguments)]
async fn drive_tui_prompt_chain<B, E>(
    terminal: &mut Terminal<B>,
    events: &mut E,
    shutdown: &mut mpsc::Receiver<ShutdownSignal>,
    shutdown_open: &mut bool,
    runtime: &CliRuntime,
    app: &mut TuiApp,
    first: (String, Vec<StreamEvent>, Option<RunId>),
    interactions: &mut TuiInteractionReceiver,
) -> anyhow::Result<bool>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    let mut next = Some(first);
    while let Some((message, startup_events, requested_run_id)) = next.take() {
        let result = Box::pin(run_prompt(
            terminal,
            events,
            ShutdownInput {
                receiver: shutdown,
                open: shutdown_open,
            },
            runtime,
            app,
            message,
            startup_events,
            requested_run_id,
            interactions,
        ))
        .await?;
        tracing::debug!(
            run_id = %result.run_id,
            reason = ?result.reason,
            "TUI run finished"
        );
        refresh_tui_messages(runtime, app).await;
        if result.exit_requested {
            return Ok(true);
        }
        if result.reason == TerminationReason::Final {
            // Completing a stranded claim comes first: it is older work, and
            // its run identifier is already reserved.
            next = match redrive_stranded_tui_successor(runtime, app).await {
                Some(successor) => Some(successor),
                None => claim_next_tui_successor(runtime, app).await,
            };
        } else {
            require_tui_message_attention(
                runtime,
                app,
                &format!(
                    "run ended with {}",
                    termination_reason_label(&result.reason)
                ),
            )
            .await;
        }
    }
    Ok(false)
}

fn current_tui_session_id(app: &TuiApp) -> SessionId {
    app.active_resume_state
        .as_ref()
        .map(|state| state.session_id)
        .unwrap_or(app.session_id)
}

async fn refresh_tui_messages(runtime: &CliRuntime, app: &mut TuiApp) {
    let session_id = current_tui_session_id(app).to_string();
    match runtime
        .message_service
        .list(&session_id, MessagePageQuery::latest(MAX_VISIBLE_MESSAGES))
        .await
    {
        Ok(page) => app.state.replace_messages(page.messages),
        Err(error) => app.state.message_error = Some(error.to_string()),
    }
}

async fn select_resume_session(
    runtime: &CliRuntime,
    app: &mut TuiApp,
    resume_state: TaskState,
) -> Result<(), SessionPickerError> {
    let changed_session = app.session_id != resume_state.session_id;
    if app.session_id != resume_state.session_id {
        // Read the target before replacing any visible or executable session
        // state, so a failed load leaves the previous conversation intact.
        let (selection, revision) = runtime
            .selection_for_session(resume_state.session_id)
            .map_err(|_| SessionPickerError::LoadFailed)?;
        let messages = runtime
            .message_service
            .list(
                &resume_state.session_id.to_string(),
                MessagePageQuery::latest(MAX_VISIBLE_MESSAGES),
            )
            .await
            .map_err(|_| SessionPickerError::LoadFailed)?;
        app.pending_model_changes
            .retain(|(id, _)| *id != app.session_id);
        if app.state.model_selection_changed
            && let Some(selection) = &app.state.model_selection
        {
            app.pending_model_changes
                .push_back((app.session_id, selection.clone()));
            if app.pending_model_changes.len() > crate::tui::state::MAX_SESSION_CANDIDATES {
                app.pending_model_changes.pop_front();
            }
        }
        let selection_changed = app
            .pending_model_changes
            .iter()
            .any(|(id, pending)| *id == resume_state.session_id && *pending == selection);
        app.pending_model_changes
            .retain(|(id, _)| *id != resume_state.session_id);
        app.state.clear_run_local_ui();
        app.state.run_history.clear();
        app.state.run_lifecycle = RunLifecycle::Idle;
        app.state.quit_confirmation = false;
        app.state.replace_messages(messages.messages);
        app.state.message_error = None;
        app.state.model_selection = Some(selection);
        app.state.model_selection_revision = revision;
        app.state.model_selection_changed = selection_changed;
        app.state.model_notice = None;
        app.state.provider_health = None;
        app.state.provider_status = ProviderStatus::Ready;
        app.pending_startup_events.clear();
        app.pending_run_id = None;
    }
    app.resume_execution = can_resume_execution(runtime, resume_state.run_id).await;
    app.set_active_resume_state(resume_state);
    if changed_session {
        restore_selected_history(runtime, app).await;
    }
    Ok(())
}

async fn can_resume_execution(runtime: &CliRuntime, run_id: RunId) -> bool {
    runtime
        .state_store
        .load_report(run_id)
        .await
        .map_or(true, |report| {
            report.termination_reason != TerminationReason::Final
        })
}

async fn restore_selected_history(runtime: &CliRuntime, app: &mut TuiApp) {
    let Some(selected) = app.active_resume_state.as_ref() else {
        return;
    };
    match super::history::load_run(
        &runtime.state_store.index,
        selected.session_id,
        selected.run_id,
    )
    .await
    {
        Ok(saved) => {
            app.state.run = saved.view;
            app.state.history_notice = Some(saved.notice);
        }
        Err(_) => {
            app.state.history_notice = Some("Saved history is unavailable. F2 retries browsing; the selected resume target is unchanged.".into());
        }
    }
}

/// Complete the start a claimed successor reserved, if this session has one.
///
/// A surface commits the claim before it starts the run, so the claim is
/// durable on its own: a process killed in between leaves `claimed_successor`
/// with a run identifier that never reached the run index. This reads that fact
/// and returns the run the claim already names, so the caller starts that run
/// instead of reserving a second one. The claim is left untouched when its run
/// is already recorded, which is what keeps a repeated pass from replaying
/// completed work.
///
/// Returns `None` when no claim needs a start, when a Provider selection is
/// missing, or when the claim cannot be attributed to a run.
async fn redrive_stranded_tui_successor(
    runtime: &CliRuntime,
    app: &mut TuiApp,
) -> Option<(String, Vec<StreamEvent>, Option<RunId>)> {
    // Starting a successor needs a model selection a run can be assembled from.
    // Without one the start fails and escalates the queue to `needs_attention`,
    // so this leaves the durable claim for the next boundary or launch and
    // touches neither the claim nor the queue.
    if app.state.provider_status != ProviderStatus::Ready {
        tracing::info!("stranded successor left until a Provider selection is available");
        return None;
    }
    let session_id = current_tui_session_id(app);
    let claim = match runtime
        .state_store
        .index
        .stranded_successor_claims(session_id, STRANDED_SUCCESSOR_SCAN_LIMIT)
    {
        Ok(claims) => claims.into_iter().next()?,
        Err(error) => {
            // The claim and run facts could not be read, so nothing is known
            // about what is safe to start.
            app.state.message_error = Some(format!("successor claim check failed: {error}"));
            return None;
        }
    };
    let Some(run_id) = claim.target_run_id else {
        fail_closed_on_unreserved_tui_successor(runtime, app, session_id, claim).await;
        return None;
    };
    Some((
        claim.content,
        vec![StreamEvent::MessageClaimedSuccessor {
            id: claim.message_id,
        }],
        Some(run_id),
    ))
}

/// Fail closed on a claim that reserved no run.
///
/// The claim carries no run identifier, so there is no run to check and none to
/// start: a surface may have started one under an identifier the claim never
/// recorded. Recording `needs_attention` with the reason is the visible, typed
/// outcome — the message keeps its place in the transcript and stays eligible
/// for the existing revoke route — while this starts nothing.
async fn fail_closed_on_unreserved_tui_successor(
    runtime: &CliRuntime,
    app: &mut TuiApp,
    session_id: SessionId,
    claim: StrandedSuccessorClaim,
) {
    const REASON: &str = "successor claim reserved no run and cannot be started";
    let event = StreamEvent::MessageNeedsAttention {
        id: claim.message_id.clone(),
        reason: REASON.to_string(),
    };
    // The transition records the event's run identifier on the message while it
    // commits. This claim reserved none, and the message is no longer delivered
    // as a successor, so the identifier only names the reconciliation attempt.
    if let Err(error) = runtime
        .message_service
        .observe_event(&session_id.to_string(), RunId::new(), &event)
        .await
    {
        app.state.message_error = Some(error.to_string());
    } else {
        app.state.message_error = Some(format!("message {} {REASON}", claim.message_id));
    }
}

async fn claim_next_tui_successor(
    runtime: &CliRuntime,
    app: &mut TuiApp,
) -> Option<(String, Vec<StreamEvent>, Option<RunId>)> {
    // Same provider gate the stranded path uses: claiming a message without a
    // model selection the engine can be assembled from only spends the claim
    // on a start that is guaranteed to fail.
    if app.state.provider_status != ProviderStatus::Ready {
        return None;
    }
    let session_id = current_tui_session_id(app);
    let run_id = RunId::new();
    match runtime
        .message_service
        .claim_successor(&session_id.to_string(), run_id)
        .await
    {
        Ok(Some(message)) => {
            let content = message.content.clone();
            let id = message.id.clone();
            app.state.upsert_message(message);
            Some((
                content,
                vec![StreamEvent::MessageClaimedSuccessor { id }],
                Some(run_id),
            ))
        }
        Ok(None) => None,
        Err(error) => {
            app.state.message_error = Some(error.to_string());
            None
        }
    }
}

async fn require_tui_message_attention(runtime: &CliRuntime, app: &mut TuiApp, reason: &str) {
    let session_id = current_tui_session_id(app).to_string();
    match runtime
        .message_service
        .require_attention(&session_id, reason)
        .await
    {
        Ok(messages) => {
            for message in messages {
                app.state.upsert_message(message);
            }
        }
        Err(error) => app.state.message_error = Some(error.to_string()),
    }
    refresh_tui_messages(runtime, app).await;
}

async fn mark_claimed_successor_start_failed(
    runtime: &CliRuntime,
    app: &mut TuiApp,
    run_id: RunId,
    startup_events: &[StreamEvent],
    reason: &str,
) {
    let session_id = current_tui_session_id(app).to_string();
    if let Some(message_id) = startup_events.iter().find_map(|event| match event {
        StreamEvent::MessageClaimedSuccessor { id } => Some(id.clone()),
        _ => None,
    }) {
        let event = StreamEvent::MessageNeedsAttention {
            id: message_id.clone(),
            reason: reason.to_string(),
        };
        if let Err(error) = runtime
            .message_service
            .observe_event(&session_id, run_id, &event)
            .await
        {
            app.state.message_error = Some(error.to_string());
        } else {
            app.state.message_error = Some(format!("message {message_id} needs attention"));
        }
    }
    require_tui_message_attention(runtime, app, reason).await;
}

fn termination_reason_label(reason: &TerminationReason) -> &'static str {
    match reason {
        TerminationReason::Final => "final",
        TerminationReason::StepLimit => "step limit",
        TerminationReason::TokenLimit => "token limit",
        TerminationReason::TimeLimit => "time limit",
        TerminationReason::Error => "error",
        TerminationReason::Cancelled => "cancelled",
    }
}

async fn apply_idle_effects(
    effects: Vec<TuiEffect>,
    runtime: &CliRuntime,
    app: &mut TuiApp,
) -> anyhow::Result<Option<String>> {
    let mut queue = VecDeque::from(effects);
    let mut prompt = None;
    while let Some(effect) = queue.pop_front() {
        match effect {
            TuiEffect::LoadHistory { anchor, older } => {
                let mut attempted_run = None;
                let result = tokio::time::timeout(Duration::from_secs(3), async {
                    let run = runtime
                        .state_store
                        .index
                        .session_run_neighbor_async(app.session_id, anchor, older)
                        .await?;
                    match run {
                        Some(run) => {
                            attempted_run = Some(run.run_id);
                            super::history::load_run(
                                &runtime.state_store.index,
                                app.session_id,
                                run.run_id,
                            )
                            .await
                            .map(Some)
                        }
                        None => Ok(None),
                    }
                })
                .await
                .unwrap_or_else(|_| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "history read timed out",
                    ))
                });
                if let Some(TuiOverlay::History(history)) = app.state.overlay.as_mut() {
                    match result {
                        Ok(Some(saved)) => *history = saved.into_history(),
                        Ok(None) => {
                            history.message = Some(
                                if anchor.is_none() {
                                    "No saved history in this session."
                                } else if older {
                                    "No earlier run in this session."
                                } else {
                                    "No later run in this session."
                                }
                                .into(),
                            )
                        }
                        Err(_) => {
                            if let Some(run_id) = attempted_run {
                                history.run_id = Some(run_id);
                                history.text.clear();
                                history.notice = "This saved run could not be read.".into();
                                history.scroll = 0;
                            }
                            history.message = Some(
                                "History unavailable. Left/Right browse adjacent runs; reopen F2 to retry."
                                    .into(),
                            )
                        }
                    }
                }
            }
            TuiEffect::SendMessage {
                content,
                session_state,
                target_run_id,
            } => {
                let session_id = app
                    .active_resume_state
                    .as_ref()
                    .map(|state| state.session_id)
                    .unwrap_or_else(|| app.session_id);
                let run_id = target_run_id
                    .or_else(|| (session_state == SessionDeliveryState::Idle).then(RunId::new));
                match runtime
                    .message_service
                    .send(
                        &session_id.to_string(),
                        SendMessageCommand {
                            content: content.clone(),
                            idempotency_key: None,
                            session_state,
                            target_run_id: run_id,
                            attachments: Vec::new(),
                        },
                    )
                    .await
                {
                    Ok(mutation) => {
                        app.state.upsert_message(mutation.message.clone());
                        if session_state == SessionDeliveryState::Idle {
                            if !mutation.replayed {
                                app.pending_startup_events.push(StreamEvent::MessageQueued {
                                    id: mutation.message.id.clone(),
                                    content: mutation.message.content.clone(),
                                });
                            }
                            if let Some(claimed) = mutation.claimed_successor {
                                app.pending_run_id = claimed.target_run_id.or(run_id);
                                app.state.upsert_message(claimed.clone());
                                app.pending_startup_events
                                    .push(StreamEvent::MessageClaimedSuccessor { id: claimed.id });
                                prompt = Some(claimed.content);
                            }
                        } else if state_is_active(app.state.run_lifecycle) {
                            // Active delivery is published by the run's
                            // canonical control ingress below.
                            app.state.upsert_message(mutation.message);
                        }
                    }
                    Err(error) => app.state.message_error = Some(error.to_string()),
                }
            }
            TuiEffect::Dispatch(TerminalAction::SubmitPrompt(message)) => {
                if let Some(resume_state) = app.active_resume_state.as_ref() {
                    match runtime
                        .state_store
                        .index
                        .claim_job_for_resume_async(resume_state.job_id, resume_state.run_id)
                        .await
                    {
                        Ok(Some(claim)) => {
                            app.resume_claim = Some(claim);
                            prompt = Some(message);
                        }
                        Ok(None) => {
                            reject_busy_resume_submission(app, message);
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "Failed to claim resume job for TUI");
                            reject_resume_submission(app, message, SessionPickerError::LoadFailed);
                        }
                    }
                } else {
                    prompt = Some(message);
                }
            }
            TuiEffect::Dispatch(_) | TuiEffect::ExitAfterRun => {}
            TuiEffect::Exit => {
                app.state.should_quit = true;
            }
            TuiEffect::LoadSessions => {
                let action = match runtime
                    .state_store
                    .list_resumable_task_states_limited(crate::tui::state::MAX_SESSION_CANDIDATES)
                    .await
                {
                    Ok(states) => TuiAction::SessionsLoaded {
                        candidates: states
                            .iter()
                            .map(ResumeCandidate::from_task_state)
                            .collect(),
                    },
                    Err(error) => TuiAction::SessionsLoadFailed {
                        error: classify_io_error(&error),
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::ResolveResume { run_id } => {
                let value = run_id.to_string();
                let candidate = resolving_resume_candidate(&app.state, run_id);
                match resolve_resume_state(&runtime.state_store, Some(&value)).await {
                    Ok(Some(resume_state)) if app.state.can_accept_resume(run_id) => {
                        let identity_matches = candidate.as_ref().is_some_and(|candidate| {
                            candidate.run_id == resume_state.run_id
                                && candidate.job_id == resume_state.job_id
                                && candidate.session_id == resume_state.session_id
                                && resume_state.run_id == run_id
                        });
                        let job = runtime
                            .state_store
                            .index
                            .job_record_async(resume_state.job_id)
                            .await;
                        match job {
                            Ok(Some(job))
                                if identity_matches
                                    && job.run_id == Some(run_id)
                                    && job.session_id == resume_state.session_id
                                    && is_terminal_index_status(&job.status) =>
                            {
                                let action =
                                    match select_resume_session(runtime, app, resume_state).await {
                                        Ok(()) => TuiAction::ResumeSelectionSucceeded { run_id },
                                        Err(error) => {
                                            TuiAction::ResumeSelectionFailed { run_id, error }
                                        }
                                    };
                                queue.extend(reduce(&mut app.state, action));
                            }
                            Ok(Some(job)) if !is_terminal_index_status(&job.status) => {
                                queue.extend(reduce(
                                    &mut app.state,
                                    TuiAction::ResumeSelectionFailed {
                                        run_id,
                                        error: SessionPickerError::Busy,
                                    },
                                ));
                            }
                            Ok(_) => queue.extend(reduce(
                                &mut app.state,
                                TuiAction::ResumeSelectionFailed {
                                    run_id,
                                    error: if identity_matches {
                                        SessionPickerError::Stale
                                    } else {
                                        SessionPickerError::Malformed
                                    },
                                },
                            )),
                            Err(error) => queue.extend(reduce(
                                &mut app.state,
                                TuiAction::ResumeSelectionFailed {
                                    run_id,
                                    error: classify_io_error(&error),
                                },
                            )),
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => queue.extend(reduce(
                        &mut app.state,
                        TuiAction::ResumeSelectionFailed {
                            run_id,
                            error: SessionPickerError::Stale,
                        },
                    )),
                    Err(error) => queue.extend(reduce(
                        &mut app.state,
                        TuiAction::ResumeSelectionFailed {
                            run_id,
                            error: classify_anyhow_error(&error),
                        },
                    )),
                }
            }
            TuiEffect::LoadModels { query, auto_select } => {
                let action = load_model_candidates(runtime, &app.state, query, auto_select);
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::PersistModel {
                selection,
                expected_revision,
            } => {
                let action = match runtime.persist_session_selection(
                    app.session_id,
                    expected_revision,
                    selection,
                ) {
                    Ok(saved) => TuiAction::ModelSelectionPersisted {
                        selection: saved.selection,
                        revision: saved.revision,
                    },
                    Err(error) => TuiAction::ModelSelectionFailed {
                        error: classify_model_error(&error),
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::ResetModel { expected_revision } => {
                let action = match runtime.default_selection().and_then(|selection| {
                    runtime.persist_session_selection(app.session_id, expected_revision, selection)
                }) {
                    Ok(saved) => TuiAction::ModelSelectionPersisted {
                        selection: saved.selection,
                        revision: saved.revision,
                    },
                    Err(error) => TuiAction::ModelSelectionFailed {
                        error: classify_model_error(&error),
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::OnboardSiliconFlow { secret } => {
                let action = match ProviderOnboardingService::new(runtime.provider_catalog.clone())
                    .onboard(ProviderOnboardingRequest {
                        profile_id: ProviderProfileId::new(SILICONFLOW_PROFILE_ID)
                            .expect("built-in profile id is valid"),
                        label: "SiliconFlow DeepSeek V3.2".to_string(),
                        provider_type: "openai".to_string(),
                        base_url: SILICONFLOW_BASE_URL.to_string(),
                        model: SILICONFLOW_MODEL.to_string(),
                        credential: OnboardingCredential::Secret(secret.into_inner()),
                        make_default: true,
                        expected_revision: None,
                    })
                    .await
                {
                    Ok(receipt) => {
                        let selection = rove_app_bootstrap::ModelSelection {
                            profile_id: receipt.profile_id,
                            model: receipt.model,
                            reasoning: "default".to_string(),
                            revision: receipt.catalog_revision,
                        };
                        let health = format!(
                            "verified, {} models, native tools {}",
                            receipt.probe.inventory_count,
                            if receipt.probe.native_tool_calls_supported {
                                "declared"
                            } else {
                                "unavailable"
                            }
                        );
                        TuiAction::ProviderOnboardingSucceeded { selection, health }
                    }
                    Err(error) => TuiAction::ProviderOnboardingFailed {
                        error: classify_provider_onboarding_error(&error),
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::ReloadProvider => {
                let action = match runtime.default_selection() {
                    Ok(selection) => TuiAction::ProviderReloaded { selection },
                    Err(_) => TuiAction::ProviderReloadFailed {
                        error: ProviderOnboardingFailure::Unavailable,
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::ProbeCurrentProvider => {
                let action = match app.state.model_selection.as_ref() {
                    Some(selection) => {
                        match ProviderOnboardingService::new(runtime.provider_catalog.clone())
                            .probe(&selection.profile_id, Some(&selection.model))
                            .await
                        {
                            Ok(receipt) => TuiAction::ProviderProbeSucceeded {
                                health: format!(
                                    "verified, {} models, {}",
                                    receipt.inventory_count, receipt.model
                                ),
                            },
                            Err(error) => TuiAction::ProviderProbeFailed {
                                error: classify_provider_onboarding_error(&error),
                            },
                        }
                    }
                    None => TuiAction::ProviderProbeFailed {
                        error: ProviderOnboardingFailure::Unavailable,
                    },
                };
                queue.extend(reduce(&mut app.state, action));
            }
            TuiEffect::LoadMessages => {
                let session_id = app
                    .active_resume_state
                    .as_ref()
                    .map(|state| state.session_id)
                    .unwrap_or(app.session_id);
                match runtime
                    .message_service
                    .list(
                        &session_id.to_string(),
                        MessagePageQuery::latest(MAX_VISIBLE_MESSAGES),
                    )
                    .await
                {
                    Ok(page) => queue.extend(reduce(
                        &mut app.state,
                        TuiAction::MessagesLoaded {
                            messages: page.messages,
                        },
                    )),
                    Err(error) => queue.extend(reduce(
                        &mut app.state,
                        TuiAction::MessageOperationFailed { error },
                    )),
                }
            }
            TuiEffect::PromoteMessage { .. } | TuiEffect::RevokeMessage { .. } => {}
        }
    }
    Ok(prompt)
}

fn load_model_candidates(
    runtime: &CliRuntime,
    state: &TuiState,
    query: String,
    auto_select: bool,
) -> TuiAction {
    let catalog = match runtime.catalog() {
        Ok(catalog) => catalog,
        Err(_) => {
            return TuiAction::ModelsLoadFailed {
                error: crate::tui::state::ModelPickerError::LoadFailed,
            };
        }
    };
    let current = state.model_selection.as_ref();
    let candidates = catalog
        .profiles()
        .into_iter()
        .map(|profile| {
            let credential_ready = profile
                .auth_source
                .ready(&runtime.provider_catalog.paths().root)
                .unwrap_or(false);
            crate::tui::state::ModelCandidate {
                selection: rove_app_bootstrap::ModelSelection {
                    profile_id: profile.id.clone(),
                    model: profile.model.clone(),
                    reasoning: current
                        .map(|selection| selection.reasoning.clone())
                        .unwrap_or_else(|| "default".to_string()),
                    revision: catalog.revision().to_string(),
                },
                label: profile.label,
                provider_type: profile.provider_type,
                credential_ready,
                inventory_fresh: false,
                current: current.is_some_and(|selection| {
                    selection.profile_id == profile.id && selection.model == profile.model
                }),
            }
        })
        .collect();
    TuiAction::ModelsLoaded {
        candidates,
        query,
        auto_select,
    }
}

fn classify_model_error(error: &anyhow::Error) -> crate::tui::state::ModelPickerError {
    let text = error.to_string();
    if text.contains("revision conflict") {
        crate::tui::state::ModelPickerError::CatalogChanged
    } else if text.contains("credential") || text.contains("provider_unavailable") {
        crate::tui::state::ModelPickerError::CredentialUnavailable
    } else if text.contains("busy") {
        crate::tui::state::ModelPickerError::Busy
    } else {
        crate::tui::state::ModelPickerError::LoadFailed
    }
}

fn classify_provider_onboarding_error(
    error: &ProviderOnboardingError,
) -> ProviderOnboardingFailure {
    match error {
        ProviderOnboardingError::Invalid(_) => ProviderOnboardingFailure::Invalid,
        ProviderOnboardingError::CredentialStore => ProviderOnboardingFailure::CredentialStore,
        ProviderOnboardingError::Probe { kind } => match kind {
            ProviderProbeFailureKind::Unauthorized => ProviderOnboardingFailure::Unauthorized,
            ProviderProbeFailureKind::RateLimited => ProviderOnboardingFailure::RateLimited,
            ProviderProbeFailureKind::Upstream => ProviderOnboardingFailure::Upstream,
            ProviderProbeFailureKind::Timeout => ProviderOnboardingFailure::Timeout,
            ProviderProbeFailureKind::Transport => ProviderOnboardingFailure::Transport,
            ProviderProbeFailureKind::InvalidResponse => ProviderOnboardingFailure::InvalidResponse,
            ProviderProbeFailureKind::ModelUnavailable => {
                ProviderOnboardingFailure::ModelUnavailable
            }
        },
        ProviderOnboardingError::RevisionConflict => ProviderOnboardingFailure::CatalogChanged,
        ProviderOnboardingError::Catalog(_) => ProviderOnboardingFailure::Unavailable,
        ProviderOnboardingError::ReconciliationRequired => {
            ProviderOnboardingFailure::ReconciliationRequired
        }
    }
}

fn classify_io_error(error: &io::Error) -> SessionPickerError {
    match error.kind() {
        io::ErrorKind::InvalidData => SessionPickerError::Malformed,
        io::ErrorKind::NotFound => SessionPickerError::Stale,
        _ => SessionPickerError::LoadFailed,
    }
}

fn classify_anyhow_error(error: &anyhow::Error) -> SessionPickerError {
    for cause in error.chain() {
        if let Some(io_error) = cause.downcast_ref::<io::Error>() {
            return classify_io_error(io_error);
        }
    }
    SessionPickerError::LoadFailed
}

fn resolving_resume_candidate(state: &TuiState, run_id: RunId) -> Option<ResumeCandidate> {
    let Some(TuiOverlay::SessionPicker(SessionPickerState::Ready {
        candidates,
        resolving: Some(resolving),
        ..
    })) = state.overlay.as_ref()
    else {
        return None;
    };
    (*resolving == run_id)
        .then(|| {
            candidates
                .iter()
                .find(|candidate| candidate.run_id == run_id)
        })
        .flatten()
        .cloned()
}

fn reject_busy_resume_submission(app: &mut TuiApp, message: String) {
    reject_resume_submission(app, message, SessionPickerError::Busy);
}

fn reject_resume_submission(app: &mut TuiApp, message: String, error: SessionPickerError) {
    app.clear_active_resume_state();
    app.state.run_lifecycle = RunLifecycle::Idle;
    app.state.composer = message;
    app.state.overlay = Some(TuiOverlay::SessionPicker(SessionPickerState::Ready {
        candidates: Vec::new(),
        selected: 0,
        error: Some(error),
        resolving: None,
    }));
}

fn state_is_active(lifecycle: RunLifecycle) -> bool {
    matches!(lifecycle, RunLifecycle::Running | RunLifecycle::Cancelling)
}

#[allow(clippy::too_many_arguments)]
async fn run_prompt<B, E>(
    terminal: &mut Terminal<B>,
    events: &mut E,
    shutdown: ShutdownInput<'_>,
    runtime: &CliRuntime,
    app: &mut TuiApp,
    message: String,
    startup_events: Vec<StreamEvent>,
    requested_run_id: Option<RunId>,
    interactions: &mut TuiInteractionReceiver,
) -> anyhow::Result<ActiveRunResult>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    discard_queued_interactions(interactions);
    let assembly = match runtime
        .assemble_run(
            &message,
            app.state.model_selection.as_ref(),
            app.active_resume_state.as_ref(),
            app.state.model_selection_changed,
        )
        .await
    {
        Ok(assembly) => assembly,
        Err(error) => {
            if let Some(claim) = app.resume_claim.take() {
                let _ = runtime
                    .state_store
                    .index
                    .release_job_resume_claim_async(claim)
                    .await;
            }
            app.state.run_lifecycle = RunLifecycle::Idle;
            app.state.composer = message;
            if let Some(run_id) = requested_run_id {
                mark_claimed_successor_start_failed(
                    runtime,
                    app,
                    run_id,
                    &startup_events,
                    "successor run could not be assembled",
                )
                .await;
            }
            app.state.provider_status = if error.to_string().contains("provider") {
                ProviderStatus::RecoverableError
            } else {
                app.state.provider_status
            };
            app.state.model_notice = Some(classify_recoverable_run_start_error(&error));
            return Ok(ActiveRunResult {
                run_id: requested_run_id.unwrap_or_default(),
                reason: TerminationReason::Error,
                exit_requested: false,
            });
        }
    };
    app.state.model_selection = Some(assembly.selection.clone());
    app.state.model_selection_changed = false;
    run_prompt_with_engine(
        terminal,
        events,
        shutdown,
        TuiEngineRun {
            runtime,
            engine: &assembly.engine,
            app,
            message,
            startup_events,
            requested_run_id,
            interactions,
        },
    )
    .await
}

fn classify_recoverable_run_start_error(error: &anyhow::Error) -> String {
    let text = error.to_string();
    if text.contains("provider_onboarding_required") {
        "Provider configuration is required; use /provider".to_string()
    } else if text.contains("provider_changed_for_resume") {
        "Saved run uses a different Provider; restore its model or start a new session".to_string()
    } else if text.contains("provider_unavailable") || text.contains("credential") {
        "Provider credential or endpoint is unavailable; use /provider test, then retry".to_string()
    } else if text.contains("revision conflict") {
        "Provider catalog changed; use /provider reload, then retry".to_string()
    } else {
        "Run could not start; the draft was restored and can be retried".to_string()
    }
}

struct TuiEngineRun<'a> {
    runtime: &'a CliRuntime,
    engine: &'a rove_engine::engine::Engine,
    app: &'a mut TuiApp,
    message: String,
    startup_events: Vec<StreamEvent>,
    requested_run_id: Option<RunId>,
    interactions: &'a mut TuiInteractionReceiver,
}

async fn run_prompt_with_engine<B, E>(
    terminal: &mut Terminal<B>,
    events: &mut E,
    shutdown: ShutdownInput<'_>,
    input: TuiEngineRun<'_>,
) -> anyhow::Result<ActiveRunResult>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    let TuiEngineRun {
        runtime,
        engine,
        app,
        message,
        startup_events,
        requested_run_id,
        interactions,
    } = input;
    discard_queued_interactions(interactions);
    let (session_id, job_id, generated_run_id) = app.next_run_identity();
    let run_id = requested_run_id.unwrap_or(generated_run_id);
    let resume_claim = app.resume_claim.take();
    let predecessor = app
        .active_resume_state
        .as_ref()
        .filter(|state| app.resume_execution && state.run_id != run_id)
        .map(|state| state.run_id);
    let run = match runtime.state_store.start_run_with_resume_link(
        session_id,
        job_id,
        run_id,
        predecessor,
    ) {
        Ok(run) => run,
        Err(error) => {
            if let Some(claim) = resume_claim {
                let _ = runtime
                    .state_store
                    .index
                    .release_job_resume_claim_async(claim)
                    .await;
            }
            mark_claimed_successor_start_failed(
                runtime,
                app,
                run_id,
                &startup_events,
                "successor run could not be started",
            )
            .await;
            return Err(error.into());
        }
    };
    let resume_execution = std::mem::take(&mut app.resume_execution);
    let resume_state = app.active_resume_state.clone().map(|mut state| {
        if !resume_execution && state.run_id != run_id {
            state.reset_execution_for_follow_up();
        }
        state
    });
    let request = run.request(message.clone(), Vec::new(), resume_state.clone());
    let trace_writer = run.trace_writer.clone();
    let cancel = CancellationToken::new();
    let mut engine_stream = if resume_execution {
        engine.resume_with_cancel(request, Some(trace_writer), cancel.clone())
    } else {
        engine.run_with_cancel(request, Some(trace_writer), cancel.clone())
    };
    let runtime_identity = Some(engine_stream.runtime_identity().clone());
    let agent_profile = engine_stream.agent_profile().cloned();
    let run_control = engine_stream.control().clone();
    let (message_events_tx, mut message_events_rx) = mpsc::unbounded_channel();
    let message_service = runtime.message_service.clone();
    let message_session_id = session_id.to_string();
    let message_observer = tokio::spawn(async move {
        let mut last_error = None;
        while let Some(event) = message_events_rx.recv().await {
            if let Err(error) = message_service
                .observe_event(&message_session_id, run_id, &event)
                .await
            {
                tracing::warn!(%error, %run_id, "failed to persist TUI message lifecycle event");
                last_error = Some(error.to_string());
            }
        }
        last_error
    });
    let stream = async_stream::stream! {
        let mut startup = startup_events;
        while let Some(event) = engine_stream.next().await {
            let is_started = matches!(event, StreamEvent::RunStarted { .. });
            if is_message_lifecycle_event(&event) {
                let _ = message_events_tx.send(event.clone());
            }
            yield event;
            if is_started {
                for startup_event in startup.drain(..) {
                    if is_message_lifecycle_event(&startup_event) {
                        let _ = message_events_tx.send(startup_event.clone());
                    }
                    yield startup_event;
                }
            }
        }
    };
    let (updates_tx, updates_rx) = mpsc::channel(RUN_UPDATE_CAPACITY);
    let driver = drive_tui_run_events(
        stream,
        TuiRunContext {
            message,
            run,
            resume_state,
            state_store: &runtime.state_store,
            workspace: &runtime.workspace,
            model_id: engine.model_id(),
            runtime_identity,
            agent_profile,
        },
        move |update| {
            let updates_tx = updates_tx.clone();
            async move {
                let _ = updates_tx.send(update).await;
            }
        },
    );
    let ui = active_ui_loop(
        terminal,
        events,
        shutdown,
        updates_rx,
        interactions,
        ActiveUiControl {
            cancel,
            pressed_keys: &mut app.pressed_keys,
            message_service: &runtime.message_service,
            control: &run_control,
            session_id,
            run_id,
        },
        &mut app.state,
    );

    let (outcome, ui_result) = tokio::join!(driver, ui);
    discard_queued_interactions(interactions);
    if let Some(error) = message_observer
        .await
        .context("TUI message observer task failed")?
    {
        app.state.message_error = Some(error);
    }
    let ui_result = ui_result?;
    if !matches!(outcome.reason, TerminationReason::Cancelled)
        && let Ok(latest) = runtime.state_store.load_task_state(run_id).await
    {
        app.set_active_resume_state(latest);
    }

    Ok(ActiveRunResult {
        run_id,
        reason: outcome.reason,
        exit_requested: ui_result.exit_requested,
    })
}

fn is_message_lifecycle_event(event: &StreamEvent) -> bool {
    matches!(
        event,
        StreamEvent::MessageQueued { .. }
            | StreamEvent::MessageInterventionRequested { .. }
            | StreamEvent::MessageAppliedCurrentRun { .. }
            | StreamEvent::MessageClaimedSuccessor { .. }
            | StreamEvent::MessageNeedsAttention { .. }
            | StreamEvent::MessageRevoked { .. }
    )
}

async fn apply_active_effects(
    effects: Vec<TuiEffect>,
    interaction: &mut InteractionController,
    interactions: &mut TuiInteractionReceiver,
    control: &ActiveUiControl<'_>,
    state: &mut TuiState,
    exit_requested: &mut bool,
) {
    for effect in effects {
        match effect {
            TuiEffect::SendMessage {
                content,
                session_state: SessionDeliveryState::Active,
                ..
            } => {
                let mutation = control
                    .message_service
                    .send(
                        &control.session_id.to_string(),
                        SendMessageCommand {
                            content,
                            idempotency_key: None,
                            session_state: SessionDeliveryState::Active,
                            target_run_id: Some(control.run_id),
                            attachments: Vec::new(),
                        },
                    )
                    .await;
                match mutation {
                    Ok(mutation) => {
                        state.upsert_message(mutation.message.clone());
                        let accepted =
                            control
                                .control
                                .try_send_message_event(StreamEvent::MessageQueued {
                                    id: mutation.message.id.clone(),
                                    content: mutation.message.content.clone(),
                                });
                        if !accepted {
                            state.message_error =
                                Some("active run message channel is full".to_string());
                        }
                    }
                    Err(error) => state.message_error = Some(error.to_string()),
                }
            }
            TuiEffect::SendMessage { .. } => {}
            TuiEffect::PromoteMessage { message_id } => {
                match control
                    .message_service
                    .promote(&control.session_id.to_string(), &message_id)
                    .await
                {
                    Ok(message) => {
                        state.upsert_message(message.clone());
                        let message_id = message.id.clone();
                        let _ = control.control.try_send_steer(
                            rove_engine::engine::SteerMessage::for_message(
                                message_id,
                                message.content,
                            ),
                        );
                    }
                    Err(error) => state.message_error = Some(error.to_string()),
                }
            }
            TuiEffect::RevokeMessage { message_id } => {
                match control
                    .message_service
                    .revoke(&control.session_id.to_string(), &message_id)
                    .await
                {
                    Ok(message) => {
                        state.upsert_message(message.clone());
                        let _ = control
                            .control
                            .try_send_message_event(StreamEvent::MessageRevoked { id: message.id });
                    }
                    Err(error) => state.message_error = Some(error.to_string()),
                }
            }
            TuiEffect::Dispatch(
                action @ (TerminalAction::AllowScopedTool { .. }
                | TerminalAction::ApproveTool { .. }
                | TerminalAction::RejectTool { .. }
                | TerminalAction::SubmitInput { .. }
                | TerminalAction::ResolvePlanApproval { .. }),
            ) => {
                // Core cannot enqueue the next legitimate request until this
                // responder is released, so only pre-existing extras are drained.
                discard_queued_interactions(interactions);
                interaction.resolve(&action);
            }
            TuiEffect::Dispatch(TerminalAction::CancelRun) => {
                control.cancel.cancel();
                clear_interactions(interaction, interactions, state);
            }
            TuiEffect::ExitAfterRun => {
                *exit_requested = true;
                control.cancel.cancel();
                clear_interactions(interaction, interactions, state);
            }
            TuiEffect::Exit => {
                *exit_requested = true;
                clear_interactions(interaction, interactions, state);
            }
            TuiEffect::Dispatch(_)
            | TuiEffect::LoadHistory { .. }
            | TuiEffect::LoadSessions
            | TuiEffect::ResolveResume { .. }
            | TuiEffect::LoadModels { .. }
            | TuiEffect::PersistModel { .. }
            | TuiEffect::ResetModel { .. }
            | TuiEffect::OnboardSiliconFlow { .. }
            | TuiEffect::ReloadProvider
            | TuiEffect::ProbeCurrentProvider
            | TuiEffect::LoadMessages => {}
        }
    }
}

fn drain_ready_unarmed_events<E>(
    events: &mut E,
    state: &mut TuiState,
    pressed_keys: &mut PressedKeys,
) -> anyhow::Result<Vec<TuiEffect>>
where
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    let mut effects = Vec::new();
    for _ in 0..MAX_ARMING_DRAIN_EVENTS {
        let Some(event) = events.next().now_or_never() else {
            return Ok(effects);
        };
        let Some(event) = event else {
            return Err(anyhow::anyhow!(
                "terminal input stream closed while arming an interaction"
            ));
        };
        let event = event?;
        let fresh_press = pressed_keys.observe(&event);
        effects.extend(reduce_event(state, event, false, fresh_press));
    }

    Err(anyhow::anyhow!(
        "terminal input backlog exceeded the interaction arming limit"
    ))
}

async fn active_ui_loop<B, E>(
    terminal: &mut Terminal<B>,
    events: &mut E,
    shutdown: ShutdownInput<'_>,
    mut updates: mpsc::Receiver<RunViewUpdate>,
    interactions: &mut TuiInteractionReceiver,
    control: ActiveUiControl<'_>,
    state: &mut TuiState,
) -> anyhow::Result<ActiveUiResult>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
    E: Stream<Item = io::Result<Event>> + Unpin,
{
    let mut exit_requested = false;
    let mut dirty = true;
    let mut interaction = InteractionController::default();
    let mut redraw = tokio::time::interval(FRAME_INTERVAL);
    redraw.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = redraw.tick(), if dirty || interaction.needs_arming() => {
                interaction.discard_closed_active(state);
                if interaction.needs_arming() {
                    let effects = match drain_ready_unarmed_events(
                        events,
                        state,
                        control.pressed_keys,
                    ) {
                        Ok(effects) => effects,
                        Err(error) => {
                            control.cancel.cancel();
                            clear_interactions(&mut interaction, interactions, state);
                            return Err(error);
                        }
                    };
                    apply_active_effects(
                        effects,
                        &mut interaction,
                        interactions,
                        &control,
                        state,
                        &mut exit_requested,
                    ).await;
                }
                if let Err(error) = draw_app(terminal, state) {
                    control.cancel.cancel();
                    clear_interactions(&mut interaction, interactions, state);
                    return Err(error);
                }
                interaction.after_modal_draw(control.pressed_keys.is_empty());
                dirty = false;
            }
            update = updates.recv() => {
                let Some(update) = update else {
                    control.cancel.cancel();
                    clear_interactions(&mut interaction, interactions, state);
                    return Err(anyhow::anyhow!(
                        "runtime event stream ended without a completion update"
                    ));
                };
                let completed = matches!(&update, RunViewUpdate::RunCompleted { .. });
                state.apply_run_update(update.clone());
                interaction.observe_update(&update, state);
                dirty = true;
                if completed {
                    clear_interactions(&mut interaction, interactions, state);
                    draw_app(terminal, state)?;
                    return Ok(ActiveUiResult { exit_requested });
                }
            }
            request = interactions.recv() => {
                let Some(request) = request else {
                    control.cancel.cancel();
                    clear_interactions(&mut interaction, interactions, state);
                    return Err(anyhow::anyhow!("terminal interaction channel closed during an active run"));
                };
                if control.cancel.is_cancelled()
                    || state.run_lifecycle != RunLifecycle::Running
                    || !state.interaction_key_mode.is_available()
                {
                    drop(request);
                } else {
                    interaction.offer_request(request, state);
                }
                dirty = true;
            }
            event = events.next() => {
                let Some(event) = event else {
                    control.cancel.cancel();
                    clear_interactions(&mut interaction, interactions, state);
                    return Err(anyhow::anyhow!("terminal input stream closed during an active run"));
                };
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        control.cancel.cancel();
                        clear_interactions(&mut interaction, interactions, state);
                        return Err(error.into());
                    }
                };
                let fresh_press = control.pressed_keys.observe(&event);
                let effects = reduce_event(state, event, interaction.is_armed(), fresh_press);
                apply_active_effects(
                    effects,
                    &mut interaction,
                    interactions,
                    &control,
                    state,
                    &mut exit_requested,
                ).await;
                dirty = true;
            }
            signal = shutdown.receiver.recv(), if *shutdown.open => {
                match signal {
                    Some(ShutdownSignal::Interrupt) => {
                        reduce(state, TuiAction::Terminal(TerminalAction::CancelRun));
                        control.cancel.cancel();
                        clear_interactions(&mut interaction, interactions, state);
                        dirty = true;
                    }
                    #[cfg(unix)]
                    Some(ShutdownSignal::Terminate) => {
                        reduce(state, TuiAction::Terminal(TerminalAction::CancelRun));
                        exit_requested = true;
                        control.cancel.cancel();
                        clear_interactions(&mut interaction, interactions, state);
                        dirty = true;
                    }
                    None => *shutdown.open = false,
                }
            }
        }
    }
}

fn reduce_event(
    state: &mut TuiState,
    event: Event,
    interaction_armed: bool,
    fresh_press: bool,
) -> Vec<TuiEffect> {
    match event {
        Event::Key(key)
            if state.modal.is_none() || interaction_armed || is_global_key_event(key) =>
        {
            let action = map_key_event_with_overlay_mode(
                key,
                state.modal.as_ref(),
                state.overlay.as_ref(),
                state.interaction_key_mode,
            );
            match action {
                Some(action) if fresh_press || !is_interaction_decision(&action) => {
                    reduce(state, action)
                }
                Some(_) | None => Vec::new(),
            }
        }
        Event::Key(_) => Vec::new(),
        Event::Resize(width, height) => reduce(state, TuiAction::Resize { width, height }),
        Event::Paste(_) if state.modal.is_some() && !interaction_armed => Vec::new(),
        Event::Paste(text) => text
            .chars()
            .flat_map(|ch| reduce(state, TuiAction::InsertChar(ch)))
            .collect(),
        Event::FocusGained | Event::FocusLost | Event::Mouse(_) => Vec::new(),
    }
}

fn is_interaction_decision(action: &TuiAction) -> bool {
    matches!(
        action,
        TuiAction::PrepareApproval { .. }
            | TuiAction::AllowScopedInteraction { .. }
            | TuiAction::ApproveInteraction { .. }
            | TuiAction::RejectInteraction { .. }
            | TuiAction::SubmitInteraction { .. }
    )
}

fn is_global_key_event(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char(ch) if ch.eq_ignore_ascii_case(&'c') || ch.eq_ignore_ascii_case(&'q'))
}

fn draw_app<B>(terminal: &mut Terminal<B>, state: &mut TuiState) -> anyhow::Result<()>
where
    B: Backend,
    B::Error: Error + Send + Sync + 'static,
{
    let size = terminal.backend().size()?;
    let area = Rect::new(0, 0, size.width, size.height);
    sync_viewport(state, area);
    terminal.draw(|frame| render(frame, state))?;
    Ok(())
}

fn spawn_shutdown_listener() -> (tokio::task::JoinHandle<()>, mpsc::Receiver<ShutdownSignal>) {
    let (sender, receiver) = mpsc::channel(1);
    let task = tokio::spawn(listen_for_shutdown_signals(sender));
    (task, receiver)
}

#[cfg(unix)]
async fn listen_for_shutdown_signals(sender: mpsc::Sender<ShutdownSignal>) {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(terminate) => terminate,
        Err(error) => {
            tracing::warn!("failed to install SIGTERM handler: {error}");
            listen_for_interrupts(sender).await;
            return;
        }
    };

    loop {
        let shutdown = tokio::select! {
            interrupt = tokio::signal::ctrl_c() => {
                match interrupt {
                    Ok(()) => ShutdownSignal::Interrupt,
                    Err(error) => {
                        tracing::warn!("failed to listen for Ctrl+C: {error}");
                        return;
                    }
                }
            }
            terminated = terminate.recv() => {
                if terminated.is_none() {
                    tracing::warn!("SIGTERM listener closed unexpectedly");
                    return;
                }
                ShutdownSignal::Terminate
            }
        };

        if sender.send(shutdown).await.is_err() {
            return;
        }
    }
}

#[cfg(not(unix))]
async fn listen_for_shutdown_signals(sender: mpsc::Sender<ShutdownSignal>) {
    listen_for_interrupts(sender).await;
}

async fn listen_for_interrupts(sender: mpsc::Sender<ShutdownSignal>) {
    loop {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!("failed to listen for Ctrl+C: {error}");
            return;
        }
        if sender.send(ShutdownSignal::Interrupt).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::env;
    use std::io;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use futures::stream::BoxStream;
    use futures::{StreamExt, stream};
    use ratatui::Terminal;
    use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::layout::{Position, Size};
    use tokio::sync::{Notify, mpsc, oneshot};
    use tokio_stream::wrappers::ReceiverStream;
    use tokio_util::sync::CancellationToken;

    use crate::cli::args::CliApprovalPolicy;
    use crate::cli::runtime::{
        CliRuntime, CliRuntimeInteraction, CliRuntimeOptions, build_cli_runtime,
    };
    use crate::terminal::action::TerminalAction;
    use crate::terminal::interaction::{
        TerminalInteractionProviders, TerminalInteractionRequest, bounded_interaction_channel,
    };
    use crate::terminal::view::RunViewUpdate;
    use crate::tui::action::TuiAction;
    use crate::tui::reducer::reduce;
    use crate::tui::state::{
        InteractionKeyMode, InteractionModalView, ProviderStatus, RunLifecycle, TuiState,
    };
    use rove_app_bootstrap::tool_registry;
    use rove_core::ToolError;
    use rove_engine::context::ContextManager;
    use rove_engine::conversation::{
        ConversationMessage, MessagePageQuery, MessageStatus, SendMessageCommand,
        SessionDeliveryState,
    };
    use rove_engine::engine::{Engine, EngineConfig};
    use rove_foundation::events::StreamEvent;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::{
        ApprovalDecision, ApprovalPolicy, CallId, JobId, Message, ModelToolSchema,
        PendingToolApproval, PlanApprovalAction, PlanApprovalDecision, PlanApprovalFeedback,
        PlanApprovalRequest, PlanStep, RunId, SessionId, TaskPlan, TerminationReason,
        ToolApprovalProvider, ToolApprovalRequest, ToolApprovalResolution, Usage, UserInputRequest,
    };
    use rove_models::ModelError;
    use rove_models::fake::{FakeModelClient, FakeTurn};
    use rove_models::{ModelClient, ModelClientId, ModelEvent};
    use rove_state::task_state::{PromptCheckpoint, RunRequest, TaskState};

    use super::{
        ActiveUiControl, InteractionController, PressedKeys, ShutdownInput, ShutdownSignal, TuiApp,
        TuiEngineRun, active_ui_loop, apply_idle_effects, claim_next_tui_successor,
        discard_queued_interactions, is_terminal_index_status, redrive_stranded_tui_successor,
        run_loop, run_prompt, run_prompt_with_engine, select_resume_session, test_control,
        test_message_service,
    };

    const REAL_TUI_TURN_TIMEOUT: Duration = Duration::from_secs(300);

    struct FailingDrawBackend {
        inner: TestBackend,
    }

    struct GatedModelClient {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[derive(Clone, Default)]
    struct RecordingApprovalProvider {
        tool_names: Arc<tokio::sync::Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl ToolApprovalProvider for RecordingApprovalProvider {
        async fn begin_approval(
            &self,
            request: ToolApprovalRequest,
        ) -> Result<PendingToolApproval, ToolError> {
            self.tool_names.lock().await.push(request.name);
            Ok(PendingToolApproval::new(async {
                tokio::time::sleep(Duration::from_millis(75)).await;
                ApprovalDecision::Approve
            }))
        }
    }

    impl ModelClient for GatedModelClient {
        fn stream(
            &self,
            _messages: &[Message],
            _tools: &[ModelToolSchema],
        ) -> BoxStream<'_, Result<ModelEvent, ModelError>> {
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            Box::pin(
                stream::once(async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(ModelEvent::TextDelta {
                        text: "TUI_GATED_RESPONSE".to_string(),
                    })
                })
                .chain(stream::iter([Ok(ModelEvent::Usage {
                    usage: Usage::default(),
                })])),
            )
        }

        fn model_id(&self) -> &str {
            "gated-test"
        }

        fn client_id(&self) -> ModelClientId {
            ModelClientId::new("fake", "local", self.model_id())
        }
    }

    impl FailingDrawBackend {
        fn new(width: u16, height: u16) -> Self {
            Self {
                inner: TestBackend::new(width, height),
            }
        }
    }

    impl Backend for FailingDrawBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, _content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            Err(io::Error::other("injected draw failure"))
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor().map_err(|never| match never {})
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor().map_err(|never| match never {})
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner
                .get_cursor_position()
                .map_err(|never| match never {})
        }

        fn set_cursor_position<P: Into<Position>>(
            &mut self,
            position: P,
        ) -> Result<(), Self::Error> {
            self.inner
                .set_cursor_position(position)
                .map_err(|never| match never {})
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear().map_err(|never| match never {})
        }

        fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
            self.inner
                .clear_region(clear_type)
                .map_err(|never| match never {})
        }

        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size().map_err(|never| match never {})
        }

        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size().map_err(|never| match never {})
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush().map_err(|never| match never {})
        }
    }

    /// A `TestBackend` that keeps every frame it was asked to draw.
    ///
    /// The active loop arms an interaction only after it has drawn that
    /// interaction's modal twice, so the frames are the arming itself rather
    /// than a guess about how long the frame timer takes. The loop owns the
    /// terminal for the whole test, so the frames are published to a handle the
    /// test keeps before it hands the terminal over.
    struct FrameRecordingBackend {
        inner: TestBackend,
        frames: Arc<std::sync::Mutex<Vec<String>>>,
    }

    /// The frames a [`FrameRecordingBackend`] has drawn.
    ///
    /// Readable while the loop owns the terminal, which is the only way a test
    /// concurrent with the loop can see what it rendered.
    #[derive(Clone)]
    struct DrawnFrames {
        frames: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl FrameRecordingBackend {
        fn new(width: u16, height: u16) -> (Self, DrawnFrames) {
            let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
            (
                Self {
                    inner: TestBackend::new(width, height),
                    frames: Arc::clone(&frames),
                },
                DrawnFrames { frames },
            )
        }
    }

    impl DrawnFrames {
        fn frames_containing(&self, needle: &str) -> usize {
            self.frames
                .lock()
                .expect("the frame log is only locked for the push and the count")
                .iter()
                .filter(|frame| frame.contains(needle))
                .count()
        }

        /// Wait until `wanted` drawn frames contain `needle`.
        ///
        /// Bounded, and the failure names the text and the count it did reach,
        /// because reaching the count is the condition under test rather than a
        /// duration a loaded runner is allowed to stretch.
        async fn wait_for_frames_containing(&self, needle: &str, wanted: usize, awaited: &str) {
            let started = Instant::now();
            loop {
                let drawn = self.frames_containing(needle);
                if drawn >= wanted {
                    return;
                }
                assert!(
                    started.elapsed() < MODAL_ARM_DEADLINE,
                    "{awaited}: only {drawn} of {wanted} drawn frames contained {needle:?} \
                     after {:?}",
                    started.elapsed()
                );
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }

    /// Flat text of a drawn frame, one line per row so a match cannot span rows.
    fn frame_text(buffer: &Buffer) -> String {
        let mut text = String::with_capacity(buffer.content().len() + 1);
        for row in buffer.content().chunks(usize::from(buffer.area.width)) {
            for cell in row {
                text.push_str(cell.symbol());
            }
            text.push('\n');
        }
        text
    }

    impl Backend for FrameRecordingBackend {
        type Error = io::Error;

        fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner
                .draw(content)
                .map_err(|never| -> io::Error { match never {} })?;
            let frame = frame_text(self.inner.buffer());
            self.frames
                .lock()
                .expect("the frame log is only locked for the push and the count")
                .push(frame);
            Ok(())
        }

        fn hide_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.hide_cursor().map_err(|never| match never {})
        }

        fn show_cursor(&mut self) -> Result<(), Self::Error> {
            self.inner.show_cursor().map_err(|never| match never {})
        }

        fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
            self.inner
                .get_cursor_position()
                .map_err(|never| match never {})
        }

        fn set_cursor_position<P: Into<Position>>(
            &mut self,
            position: P,
        ) -> Result<(), Self::Error> {
            self.inner
                .set_cursor_position(position)
                .map_err(|never| match never {})
        }

        fn clear(&mut self) -> Result<(), Self::Error> {
            self.inner.clear().map_err(|never| match never {})
        }

        fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
            self.inner
                .clear_region(clear_type)
                .map_err(|never| match never {})
        }

        fn size(&self) -> Result<Size, Self::Error> {
            self.inner.size().map_err(|never| match never {})
        }

        fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
            self.inner.window_size().map_err(|never| match never {})
        }

        fn flush(&mut self) -> Result<(), Self::Error> {
            self.inner.flush().map_err(|never| match never {})
        }
    }

    async fn send_and_wait_for_receive<T>(sender: &mpsc::Sender<T>, value: T) {
        sender.send(value).await.unwrap();
        let permit = sender.reserve().await.unwrap();
        drop(permit);
    }

    async fn wait_until_interaction_dequeued(providers: &TerminalInteractionProviders) {
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match providers
                    .input_provider
                    .begin_input(
                        CallId::new(),
                        UserInputRequest {
                            prompt: "capacity probe".to_string(),
                            options: None,
                        },
                    )
                    .await
                {
                    Ok(probe) => {
                        drop(probe);
                        return;
                    }
                    Err(error) if error.to_string().contains("full") => {
                        tokio::task::yield_now().await;
                    }
                    Err(error) => panic!("interaction probe failed unexpectedly: {error}"),
                }
            }
        })
        .await
        .expect("active loop must dequeue the live interaction");
        tokio::task::yield_now().await;
    }

    fn approval_request(
        call_id: CallId,
    ) -> (
        TerminalInteractionRequest,
        oneshot::Receiver<ToolApprovalResolution>,
    ) {
        let (respond_to, response) = oneshot::channel();
        (
            TerminalInteractionRequest::Approval {
                request: ToolApprovalRequest {
                    session_id: None,
                    rule_grant: None,
                    call_id,
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path":"out.txt"}),
                    reason: "writes a file".to_string(),
                },
                respond_to,
            },
            response,
        )
    }

    fn input_request(input_id: CallId) -> (TerminalInteractionRequest, oneshot::Receiver<String>) {
        let (respond_to, response) = oneshot::channel();
        (
            TerminalInteractionRequest::Input {
                input_id,
                request: UserInputRequest {
                    prompt: "Which branch?".to_string(),
                    options: None,
                },
                respond_to,
            },
            response,
        )
    }

    fn approval_view(call_id: CallId) -> InteractionModalView {
        InteractionModalView::Approval {
            supports_rules: false,
            call_id,
            name: "write_file".to_string(),
            args: serde_json::json!({"path":"out.txt"}),
            reason: "writes a file".to_string(),
            feedback_mode: false,
            feedback_draft: String::new(),
        }
    }

    fn input_view(input_id: CallId) -> InteractionModalView {
        InteractionModalView::Input {
            input_id,
            prompt: "Which branch?".to_string(),
            draft: String::new(),
        }
    }

    fn arm_controller(controller: &mut InteractionController) {
        controller.after_modal_draw(true);
        assert!(!controller.is_armed());
        controller.after_modal_draw(true);
        assert!(controller.is_armed());
    }

    #[test]
    fn tui_follow_up_keeps_history_and_resets_terminal_execution() {
        let plan = TaskPlan {
            goal: "completed turn".to_string(),
            steps: vec![PlanStep {
                id: "step-1".to_string(),
                title: "inspect".to_string(),
                done: true,
            }],
            current_step: 1,
        };
        let history = vec![Message::user("first"), Message::assistant("done")];
        let execution_lifecycle = rove_foundation::execution::ExecutionLifecycleState {
            budget_usage: rove_foundation::execution::ExecutionBudgetUsage {
                model_turns: 6,
                wall_time_ms: 300,
                ..Default::default()
            },
            ..Default::default()
        };
        let state = TaskState {
            schema_version: 1,
            session_id: SessionId::new(),
            job_id: JobId::new(),
            run_id: RunId::new(),
            goal: "first turn".to_string(),
            step: 6,
            history: history.clone(),
            summary: Some("completed summary".to_string()),
            checkpoint: Some(PromptCheckpoint {
                observed_files: Vec::new(),
                summary: Some("checkpoint summary".to_string()),
                preserved_tail: history.clone(),
                session: None,
                plan: Some(plan.clone()),
                session_memory_pointer: None,
                durable_memory_pointer: None,
                last_step: 6,
                last_event_seq: Some(42),
                token_estimate: 128,
                compacted_history_messages: 0,
                compaction: Default::default(),
                runtime_identity: None,
                agent_profile: None,
                step_ledger: Default::default(),
                execution_lifecycle: execution_lifecycle.checkpoint(),
                message_deliveries: Vec::new(),
                history_pruned: false,
            }),
            plan: Some(plan),
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle,
        };

        let mut projected = state;
        projected.reset_execution_for_follow_up();

        assert_eq!(projected.step, 0);
        assert!(projected.plan.is_none());
        assert!(projected.execution_lifecycle.is_empty());
        assert_eq!(projected.history, history);
        assert_eq!(projected.summary.as_deref(), Some("completed summary"));
        let checkpoint = projected.checkpoint.unwrap();
        assert_eq!(checkpoint.last_step, 0);
        assert!(checkpoint.plan.is_none());
        assert!(checkpoint.last_event_seq.is_none());
        assert_eq!(checkpoint.execution_lifecycle, Default::default());
        assert_eq!(checkpoint.preserved_tail, history);
        assert_eq!(checkpoint.summary.as_deref(), Some("checkpoint summary"));
    }

    #[test]
    fn cancelled_armed_modal_cannot_stage_scoped_approval() {
        #[derive(Debug)]
        struct CountGrant(std::sync::atomic::AtomicUsize);
        impl rove_foundation::approval_rules::ApprovalRuleGrant for CountGrant {
            fn grant(
                &self,
                _: &rove_foundation::approval_rules::ApprovalRuleChoice,
            ) -> Result<String, rove_core::ToolError> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("receipt".into())
            }
        }
        let grant = Arc::new(CountGrant(std::sync::atomic::AtomicUsize::new(0)));
        let call_id = CallId::new();
        let (mut request, response) = approval_request(call_id);
        if let TerminalInteractionRequest::Approval { request, .. } = &mut request {
            request.rule_grant = Some(grant.clone());
        }
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..Default::default()
        };
        let mut controller = InteractionController::default();
        controller.offer_request(request, &mut state);
        controller.offer_view(approval_view(call_id), &mut state);
        arm_controller(&mut controller);
        drop(response);
        controller.resolve(&TerminalAction::AllowScopedTool {
            call_id,
            scope: rove_foundation::approval_rules::ApprovalRuleScope::Project,
            command_prefix: false,
        });
        assert_eq!(grant.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn controller_requires_both_halves_and_supports_either_arrival_order() {
        let approval_id = CallId::new();
        let (approval, mut approval_response) = approval_request(approval_id);
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut controller = InteractionController::default();

        controller.offer_request(approval, &mut state);
        assert!(state.modal.is_none());
        controller.offer_view(approval_view(approval_id), &mut state);
        assert!(matches!(
            state.modal,
            Some(InteractionModalView::Approval { call_id, .. }) if call_id == approval_id
        ));
        controller.resolve(&TerminalAction::ApproveTool {
            call_id: approval_id,
        });
        assert!(matches!(
            approval_response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        arm_controller(&mut controller);

        let wrong_id = CallId::new();
        controller.resolve(&TerminalAction::ApproveTool { call_id: wrong_id });
        assert!(matches!(
            approval_response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        let effect = reduce(
            &mut state,
            TuiAction::ApproveInteraction {
                call_id: approval_id,
            },
        )
        .pop()
        .unwrap();
        let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
            panic!("approval must produce a dispatch effect");
        };
        controller.resolve(&action);
        assert_eq!(
            approval_response.try_recv().unwrap().decision,
            ApprovalDecision::Approve
        );
        controller.resolve(&action);

        let input_id = CallId::new();
        let (input, mut input_response) = input_request(input_id);
        controller.offer_view(input_view(input_id), &mut state);
        assert!(state.modal.is_none());
        controller.offer_request(input, &mut state);
        assert!(matches!(
            state.modal,
            Some(InteractionModalView::Input { input_id: current, .. }) if current == input_id
        ));
        arm_controller(&mut controller);
        reduce(&mut state, TuiAction::InsertChar(' '));
        reduce(&mut state, TuiAction::InsertChar(' '));
        let effect = reduce(&mut state, TuiAction::SubmitInteraction { input_id })
            .pop()
            .unwrap();
        let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
            panic!("input must produce a dispatch effect");
        };
        controller.resolve(&action);
        assert_eq!(input_response.try_recv().unwrap(), "  ");

        let empty_id = CallId::new();
        let (empty_input, mut empty_response) = input_request(empty_id);
        controller.offer_request(empty_input, &mut state);
        controller.offer_view(input_view(empty_id), &mut state);
        arm_controller(&mut controller);
        let effect = reduce(
            &mut state,
            TuiAction::SubmitInteraction { input_id: empty_id },
        )
        .pop()
        .unwrap();
        let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
            panic!("empty input must still produce a dispatch effect");
        };
        controller.resolve(&action);
        assert_eq!(empty_response.try_recv().unwrap(), "");
    }

    #[test]
    fn controller_fails_closed_for_closed_mismatched_and_extra_requests() {
        let first_id = CallId::new();
        let (closed, closed_response) = approval_request(first_id);
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut controller = InteractionController::default();
        controller.offer_request(closed, &mut state);
        drop(closed_response);
        controller.offer_view(approval_view(first_id), &mut state);
        assert!(state.modal.is_none());
        assert!(controller.active_request.is_none());

        let mismatch_id = CallId::new();
        let (mismatched, mut mismatched_response) = approval_request(mismatch_id);
        controller.offer_request(mismatched, &mut state);
        controller.offer_view(input_view(mismatch_id), &mut state);
        assert!(state.modal.is_none());
        assert!(matches!(
            mismatched_response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        controller.offer_view(approval_view(mismatch_id), &mut state);
        assert!(matches!(
            state.modal,
            Some(InteractionModalView::Approval { call_id, .. }) if call_id == mismatch_id
        ));

        let extra_id = CallId::new();
        let (extra, mut extra_response) = input_request(extra_id);
        controller.offer_request(extra, &mut state);
        assert!(matches!(
            extra_response.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert!(matches!(
            state.modal,
            Some(InteractionModalView::Approval { call_id, .. }) if call_id == mismatch_id
        ));

        controller.clear(&mut state);
        assert!(matches!(
            mismatched_response.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));

        let wrong_view_id = CallId::new();
        let (request, mut response) = approval_request(extra_id);
        controller.offer_request(request, &mut state);
        controller.offer_view(approval_view(wrong_view_id), &mut state);
        assert!(state.modal.is_none());
        assert!(matches!(
            response.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        controller.offer_view(approval_view(extra_id), &mut state);
        assert!(state.modal.is_some());
    }

    #[tokio::test]
    async fn discarding_queued_requests_releases_waiters_before_the_next_run() {
        let (providers, mut interactions) = bounded_interaction_channel(2);
        let pending = providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id: CallId::new(),
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"old.txt"}),
                reason: "old run".to_string(),
            })
            .await
            .unwrap();

        assert_eq!(discard_queued_interactions(&mut interactions), 1);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), pending.resolve())
                .await
                .unwrap(),
            ApprovalDecision::Reject
        );
        assert!(interactions.is_empty());
        assert_eq!(interactions.capacity(), interactions.max_capacity());
    }

    #[tokio::test]
    async fn rejected_tui_approval_never_runs_the_destructive_tool() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        let blocked_path = workspace.root.join("blocked.txt");
        let (providers, mut interactions) = bounded_interaction_channel(2);
        let engine = Engine::with_workspace(
            Box::new(FakeModelClient::with_turns(
                "finished".to_string(),
                vec![
                    FakeTurn::ToolUse {
                        id: "write-1".to_string(),
                        name: "write_file".to_string(),
                        args: serde_json::json!({
                            "path": "blocked.txt",
                            "content": "must not be written"
                        }),
                    },
                    FakeTurn::Text("finished".to_string()),
                ],
            )),
            tool_registry(&workspace),
            ContextManager::new("You are a test agent.".to_string()),
            EngineConfig::new(3, false),
            workspace,
            ApprovalPolicy::Ask,
        )
        .with_approval_provider(providers.approval_provider.clone());
        let cancel = CancellationToken::new();
        let stream = engine.run_with_cancel(
            RunRequest {
                session_id: SessionId::new(),
                job_id: JobId::new(),
                run_id: RunId::new(),
                user_message: "write a blocked file".to_string(),
                content_blocks: Vec::new(),
                resume_state: None,
                start_in_plan_mode: false,
            },
            None,
            cancel,
        );
        futures::pin_mut!(stream);
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut controller = InteractionController::default();
        let mut saw_canonical_approval = false;

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                tokio::select! {
                    request = interactions.recv() => {
                        controller.offer_request(request.unwrap(), &mut state);
                    }
                    event = stream.next() => {
                        let event = event.expect("engine must emit RunCompleted");
                        let canonical_approval =
                            matches!(event, StreamEvent::ToolCallApprovalNeeded { .. });
                        if canonical_approval {
                            saw_canonical_approval = true;
                        }
                        let completed = matches!(event, StreamEvent::RunCompleted { .. });
                        let update = RunViewUpdate::from(&event);
                        state.apply_run_update(update.clone());
                        controller.observe_update(&update, &mut state);
                        if canonical_approval {
                            assert!(
                                controller.waiting_request.is_some()
                                    || controller.active_request.is_some()
                                    || !interactions.is_empty(),
                                "canonical approval must not precede responder registration"
                            );
                        }
                        if completed {
                            break;
                        }
                    }
                }

                if let Some(InteractionModalView::Approval { call_id, .. }) = state.modal.as_ref() {
                    let call_id = *call_id;
                    arm_controller(&mut controller);
                    let effect = reduce(&mut state, TuiAction::RejectInteraction { call_id })
                        .pop()
                        .unwrap();
                    let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
                        panic!("rejection must produce a dispatch effect");
                    };
                    controller.resolve(&action);
                }
            }
        })
        .await
        .expect("rejected destructive run must finish promptly");

        assert!(saw_canonical_approval);
        assert!(!blocked_path.exists());
        assert!(state.modal.is_none());
    }

    #[tokio::test]
    async fn active_loop_approval_requires_a_matching_real_key_press() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (event_tx, event_rx) = mpsc::channel(1);
        let _event_keepalive = event_tx.clone();
        let mut events = ReceiverStream::new(event_rx);
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        let (providers, mut interactions) = bounded_interaction_channel(1);
        let _provider_keepalive = providers.clone();
        let call_id = CallId::new();
        let pending = providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id,
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"approved.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
            .unwrap();
        let decision = tokio::spawn(pending.resolve());
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();

        let producer = async move {
            send_and_wait_for_receive(
                &updates_tx,
                RunViewUpdate::RunStarted {
                    run_id: RunId::new(),
                    job_id: JobId::new(),
                    user_message: "approve safely".to_string(),
                },
            )
            .await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            send_and_wait_for_receive(
                &updates_tx,
                RunViewUpdate::ToolCallApprovalNeeded {
                    call_id,
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path":"approved.txt"}),
                    reason: "writes a file".to_string(),
                },
            )
            .await;
            wait_until_interaction_dequeued(&providers).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!decision.is_finished());

            for event in [
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                )),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Paste("y".to_string()),
            ] {
                send_and_wait_for_receive(&event_tx, Ok(event)).await;
            }
            tokio::task::yield_now().await;
            assert!(!decision.is_finished());
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!decision.is_finished());

            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            let decision = tokio::time::timeout(Duration::from_secs(1), decision)
                .await
                .unwrap()
                .unwrap();
            updates_tx
                .send(RunViewUpdate::RunCompleted {
                    reason: TerminationReason::Final,
                    output: Some("approved".to_string()),
                })
                .await
                .unwrap();
            decision
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel,
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let (decision, ui_result) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(producer, ui) })
                .await
                .unwrap();

        assert_eq!(decision, ApprovalDecision::Approve);
        ui_result.unwrap();
        assert!(state.modal.is_none());
    }

    #[tokio::test]
    async fn active_loop_function_key_mode_requires_fresh_y_then_f8() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (event_tx, event_rx) = mpsc::channel(1);
        let _event_keepalive = event_tx.clone();
        let mut events = ReceiverStream::new(event_rx);
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        let (providers, mut interactions) = bounded_interaction_channel(1);
        let _provider_keepalive = providers.clone();
        let call_id = CallId::new();
        let pending = providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id,
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"approved.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
            .unwrap();
        let decision = tokio::spawn(pending.resolve());
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            interaction_key_mode: InteractionKeyMode::ConfirmWithFunctionKey,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();

        let producer = async move {
            send_and_wait_for_receive(
                &updates_tx,
                RunViewUpdate::ToolCallApprovalNeeded {
                    call_id,
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path":"approved.txt"}),
                    reason: "writes a file".to_string(),
                },
            )
            .await;
            wait_until_interaction_dequeued(&providers).await;
            tokio::time::sleep(Duration::from_millis(100)).await;

            for event in [
                Event::Key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE)),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(8),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Paste("y".to_string()),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                )),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(8),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                )),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(8),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            ] {
                send_and_wait_for_receive(&event_tx, Ok(event)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!decision.is_finished());

            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                ))),
            )
            .await;
            tokio::task::yield_now().await;
            assert!(!decision.is_finished());

            for event in [
                Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
                Event::Paste("f8".to_string()),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(8),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                )),
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::F(8),
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            ] {
                send_and_wait_for_receive(&event_tx, Ok(event)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!decision.is_finished());

            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE))),
            )
            .await;
            let decision = tokio::time::timeout(Duration::from_secs(1), decision)
                .await
                .unwrap()
                .unwrap();
            updates_tx
                .send(RunViewUpdate::RunCompleted {
                    reason: TerminationReason::Final,
                    output: Some("approved".to_string()),
                })
                .await
                .unwrap();
            decision
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel,
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let (decision, ui_result) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(producer, ui) })
                .await
                .unwrap();

        assert_eq!(decision, ApprovalDecision::Approve);
        ui_result.unwrap();
        assert!(state.modal.is_none());
        assert_eq!(state.approval_confirmation, None);
    }

    /// How long this test waits for the loop to arm its input modal, and then
    /// for the submitted answer to come back.
    ///
    /// A hang guard, not a timing assertion. Arming is driven by the loop's own
    /// frame timer, so a budget tight enough to measure the runner is a budget
    /// that fails correct code; an expired budget fails with the frames it saw.
    const MODAL_ARM_DEADLINE: Duration = Duration::from_secs(30);

    /// The prompt both the pending input and its modal view carry. The loop
    /// arms the modal on the frame timer, so the drawn frames are where the
    /// test can see arming happen.
    const INPUT_MODAL_PROMPT: &str = "Exact answer?";

    #[tokio::test]
    async fn active_loop_input_submits_pasted_whitespace_without_normalizing_it() {
        let (backend, frames) = FrameRecordingBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let frames_for_producer = frames.clone();
        let (event_tx, event_rx) = mpsc::channel(1);
        let _event_keepalive = event_tx.clone();
        let mut events = ReceiverStream::new(event_rx);
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        let (providers, mut interactions) = bounded_interaction_channel(1);
        let _provider_keepalive = providers.clone();
        let input_id = CallId::new();
        let pending = providers
            .input_provider
            .begin_input(
                input_id,
                UserInputRequest {
                    prompt: INPUT_MODAL_PROMPT.to_string(),
                    options: None,
                },
            )
            .await
            .unwrap();
        let answer = tokio::spawn(pending.resolve());
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();

        let producer = async move {
            send_and_wait_for_receive(
                &updates_tx,
                RunViewUpdate::InputNeeded {
                    input_id,
                    prompt: INPUT_MODAL_PROMPT.to_string(),
                },
            )
            .await;
            wait_until_interaction_dequeued(&providers).await;
            // The loop accepts input for an interaction only after it has armed
            // it, and it arms on the frame after the one that first drew the
            // modal: a paste that arrives before that is drained as an unarmed
            // event and never reaches the draft. Wait for the frames instead of
            // sleeping long enough that the timer usually got there.
            frames_for_producer
                .wait_for_frames_containing(
                    INPUT_MODAL_PROMPT,
                    2,
                    "the input modal must be armed before this test pastes into it",
                )
                .await;
            send_and_wait_for_receive(&event_tx, Ok(Event::Paste("  \t ".to_string()))).await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            let answer = tokio::time::timeout(MODAL_ARM_DEADLINE, answer)
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the loop must submit the pasted answer within {MODAL_ARM_DEADLINE:?}; \
                         {INPUT_MODAL_PROMPT:?} had been drawn {} times",
                        frames_for_producer.frames_containing(INPUT_MODAL_PROMPT)
                    )
                })
                .unwrap()
                .unwrap();
            updates_tx
                .send(RunViewUpdate::RunCompleted {
                    reason: TerminationReason::Final,
                    output: Some("answered".to_string()),
                })
                .await
                .unwrap();
            answer
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel,
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let (answer, ui_result) =
            tokio::time::timeout(MODAL_ARM_DEADLINE, async { tokio::join!(producer, ui) })
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the loop must finish the pasted-input interaction within \
                         {MODAL_ARM_DEADLINE:?}; {INPUT_MODAL_PROMPT:?} had been drawn {} times",
                        frames.frames_containing(INPUT_MODAL_PROMPT)
                    )
                });

        assert_eq!(answer, "  \t ");
        ui_result.unwrap();
        assert!(state.modal.is_none());
    }

    #[tokio::test]
    async fn active_loop_rejects_interactions_when_key_event_types_are_unreliable() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut events = stream::pending::<io::Result<Event>>();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        let (providers, mut interactions) = bounded_interaction_channel(2);
        let approval_id = CallId::new();
        let input_id = CallId::new();
        let approval = providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id: approval_id,
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"blocked.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
            .unwrap();
        let input = providers
            .input_provider
            .begin_input(
                input_id,
                UserInputRequest {
                    prompt: "Unsafe terminal?".to_string(),
                    options: None,
                },
            )
            .await
            .unwrap();
        let approval = tokio::spawn(approval.resolve());
        let input = tokio::spawn(input.resolve());
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            interaction_key_mode: InteractionKeyMode::Unavailable,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();

        let producer = async move {
            updates_tx
                .send(RunViewUpdate::ToolCallApprovalNeeded {
                    call_id: approval_id,
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path":"blocked.txt"}),
                    reason: "writes a file".to_string(),
                })
                .await
                .unwrap();
            updates_tx
                .send(RunViewUpdate::InputNeeded {
                    input_id,
                    prompt: "Unsafe terminal?".to_string(),
                })
                .await
                .unwrap();
            let approval = approval.await.unwrap();
            let input = input.await.unwrap().unwrap_err();
            updates_tx
                .send(RunViewUpdate::RunCompleted {
                    reason: TerminationReason::Final,
                    output: None,
                })
                .await
                .unwrap();
            (approval, input)
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel,
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let ((approval, input), ui_result) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(producer, ui) })
                .await
                .unwrap();

        assert_eq!(approval, ApprovalDecision::Reject);
        assert!(input.to_string().contains("response was dropped"));
        ui_result.unwrap();
        assert!(state.modal.is_none());
    }

    /// How long this test waits for the stale approval to be rejected and for
    /// the run around it to finish.
    ///
    /// A hang guard, not a timing assertion. The contract this test exists for
    /// is the ordering asserted below — the stale request is discarded before
    /// the next run polls its model — and neither wall clock is part of it, so a
    /// budget that measures the runner is a budget that fails correct code.
    const STALE_INTERACTION_DEADLINE: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn run_prompt_rejects_stale_interaction_before_polling_next_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(tmp.path()).unwrap();
        workspace.ensure_state_dir().unwrap();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let engine = Engine::with_workspace(
            Box::new(GatedModelClient {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            tool_registry(&workspace),
            ContextManager::new("You are a test agent.".to_string()),
            EngineConfig::new(1, false).with_max_model_turns(1),
            workspace.clone(),
            ApprovalPolicy::Never,
        );
        let runtime =
            crate::cli::runtime::build_cli_runtime(crate::cli::runtime::CliRuntimeOptions {
                cwd: Some(workspace.root.clone()),
                data_root: Some(data_root.path().to_path_buf()),
                model: Some("fake".to_string()),
                max_steps: Some(1),
                agent: None,
                trust_project: false,
                approval: crate::cli::args::CliApprovalPolicy::Never,
                task_workspace: None,
                task_base: None,
                initial_fake_response: Some("unused".to_string()),
                interaction: Default::default(),
            })
            .await
            .unwrap();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut events = stream::pending::<io::Result<Event>>();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let mut app = TuiApp::default();
        app.state.run_lifecycle = RunLifecycle::Running;
        let (interaction_providers, mut interactions) = bounded_interaction_channel(8);
        let stale_approval = interaction_providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id: CallId::new(),
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"stale.txt"}),
                reason: "belongs to an earlier run".to_string(),
            })
            .await
            .unwrap();

        let run = Box::pin(run_prompt_with_engine(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            TuiEngineRun {
                runtime: &runtime,
                engine: &engine,
                app: &mut app,
                message: "hello from tui".to_string(),
                startup_events: Vec::new(),
                requested_run_id: None,
                interactions: &mut interactions,
            },
        ));
        let entered_model = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let entered_probe = Arc::clone(&entered_model);
        let stale_before_completion = async {
            entered.notified().await;
            entered_probe.store(true, std::sync::atomic::Ordering::Relaxed);
            // Bounded so that a rejection which never arrives fails the
            // assertion below instead of hanging the join; the bound is a hang
            // guard, and the ordering it protects is that the model is only
            // released once the stale approval has resolved.
            let result =
                tokio::time::timeout(STALE_INTERACTION_DEADLINE, stale_approval.resolve()).await;
            release.notify_one();
            result
        };
        let started = Instant::now();
        let (result, stale_decision) = tokio::time::timeout(STALE_INTERACTION_DEADLINE, async {
            tokio::join!(run, stale_before_completion)
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the run must reject the stale interaction and finish within \
                 {STALE_INTERACTION_DEADLINE:?}: after {:?} the gated model turn was {}",
                started.elapsed(),
                if entered_model.load(std::sync::atomic::Ordering::Relaxed) {
                    "entered, so the run is stuck after reaching the model"
                } else {
                    "never reached, so the run is stuck before it polls the model"
                }
            )
        });
        let result = result.unwrap();

        assert_eq!(result.reason, TerminationReason::Final);
        assert_eq!(
            stale_decision
                .expect("stale interaction must be rejected before the model is released"),
            ApprovalDecision::Reject
        );
        assert!(interactions.is_empty());
        assert_eq!(interactions.capacity(), interactions.max_capacity());
        assert_eq!(app.state.run_lifecycle, RunLifecycle::Completed);
        assert!(app.state.run.assistant_text.contains("TUI_GATED_RESPONSE"));
        let run_dir = runtime.state_store.run_store.run_dir(&result.run_id);
        assert!(run_dir.join("trace.jsonl").exists());
        assert!(run_dir.join("task_state.json").exists());
        assert!(run_dir.join("report.json").exists());
        assert!(
            runtime
                .state_store
                .load_task_state(result.run_id)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn ctrl_c_cancels_an_active_run_and_waits_for_canonical_completion() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (event_tx, event_rx) = mpsc::channel(1);
        let _event_keepalive = event_tx.clone();
        let mut events = ReceiverStream::new(event_rx);
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        let cancel = CancellationToken::new();
        let cancel_for_producer = cancel.clone();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();
        let (interaction_providers, mut interactions) = bounded_interaction_channel(8);
        let _provider_keepalive = interaction_providers.clone();
        let call_id = CallId::new();
        let pending_approval = interaction_providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id,
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"cancelled.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
            .unwrap();
        let run_id = RunId::new();
        let producer = async move {
            updates_tx
                .send(RunViewUpdate::RunStarted {
                    run_id,
                    job_id: JobId::new(),
                    user_message: "cancel me".to_string(),
                })
                .await
                .unwrap();
            send_and_wait_for_receive(
                &updates_tx,
                RunViewUpdate::ToolCallApprovalNeeded {
                    call_id,
                    name: "write_file".to_string(),
                    args: serde_json::json!({"path":"cancelled.txt"}),
                    reason: "writes a file".to_string(),
                },
            )
            .await;
            wait_until_interaction_dequeued(&interaction_providers).await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                    KeyEventKind::Repeat,
                ))),
            )
            .await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                ))),
            )
            .await;
            cancel_for_producer.cancelled().await;
            let decision = tokio::time::timeout(Duration::from_secs(1), pending_approval.resolve())
                .await
                .unwrap();
            updates_tx
                .send(RunViewUpdate::RunCompleted {
                    reason: TerminationReason::Cancelled,
                    output: None,
                })
                .await
                .unwrap();
            decision
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel: cancel.clone(),
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let (decision, result) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(producer, ui) })
                .await
                .unwrap();
        result.unwrap();

        assert!(cancel.is_cancelled());
        assert_eq!(state.run_lifecycle, RunLifecycle::Completed);
        assert!(matches!(
            state.run.completed.as_ref().map(|view| &view.reason),
            Some(TerminationReason::Cancelled)
        ));
        assert!(state.modal.is_none());
        assert_eq!(decision, ApprovalDecision::Reject);
    }

    #[tokio::test]
    async fn idle_loop_keeps_receiving_interrupts_after_the_first_one() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            data_root: Some(data_root.path().to_path_buf()),
            cwd: Some(tmp.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: None,
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Never,
            task_workspace: None,
            task_base: None,
            initial_fake_response: Some("unused".to_string()),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
            },
        })
        .await
        .unwrap();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (event_tx, event_rx) = mpsc::channel(1);
        let mut events = ReceiverStream::new(event_rx);
        let (shutdown_tx, mut shutdown) = mpsc::channel(1);
        let (_interaction_providers, mut interactions) = bounded_interaction_channel(8);

        let producer = async move {
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('x'),
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            send_and_wait_for_receive(&shutdown_tx, ShutdownSignal::Interrupt).await;
            send_and_wait_for_receive(
                &event_tx,
                Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('y'),
                    KeyModifiers::NONE,
                ))),
            )
            .await;
            send_and_wait_for_receive(&shutdown_tx, ShutdownSignal::Interrupt).await;
            event_tx
                .send(Ok(Event::Key(KeyEvent::new(
                    KeyCode::Char('q'),
                    KeyModifiers::CONTROL,
                ))))
                .await
                .unwrap();
        };
        let app = run_loop(
            &mut terminal,
            &mut events,
            &mut shutdown,
            &runtime,
            None,
            &mut interactions,
            InteractionKeyMode::Direct,
        );

        let ((), result) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(producer, app)
        })
        .await
        .expect("the second interrupt must still be consumed");

        assert!(result.unwrap().state.composer.is_empty());
    }

    #[tokio::test]
    async fn run_loop_propagates_terminal_interaction_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            data_root: Some(data_root.path().to_path_buf()),
            cwd: Some(tmp.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: None,
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Never,
            task_workspace: None,
            task_base: None,
            initial_fake_response: Some("unused".to_string()),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
            },
        })
        .await
        .unwrap();
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut events = stream::empty::<io::Result<Event>>();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let (_interaction_providers, mut interactions) = bounded_interaction_channel(1);

        let app = run_loop(
            &mut terminal,
            &mut events,
            &mut shutdown,
            &runtime,
            None,
            &mut interactions,
            InteractionKeyMode::ConfirmWithFunctionKey,
        )
        .await
        .unwrap();

        assert_eq!(
            app.state.interaction_key_mode,
            InteractionKeyMode::ConfirmWithFunctionKey
        );
    }

    #[tokio::test]
    async fn closing_terminal_input_drops_a_full_update_receiver_without_deadlock() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut events = stream::empty::<io::Result<Event>>();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (updates_tx, updates_rx) = mpsc::channel(1);
        updates_tx
            .send(RunViewUpdate::RunStarted {
                run_id: RunId::new(),
                job_id: JobId::new(),
                user_message: "fill the queue".to_string(),
            })
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();
        let (interaction_providers, mut interactions) = bounded_interaction_channel(8);
        let pending_input = interaction_providers
            .input_provider
            .begin_input(
                CallId::new(),
                UserInputRequest {
                    prompt: "must be released".to_string(),
                    options: None,
                },
            )
            .await
            .unwrap();
        let producer = async move {
            loop {
                if updates_tx
                    .send(RunViewUpdate::AssistantDelta {
                        delta: "chunk".to_string(),
                    })
                    .await
                    .is_err()
                {
                    break;
                }
            }
        };
        let ui = active_ui_loop(
            &mut terminal,
            &mut events,
            ShutdownInput {
                receiver: &mut shutdown,
                open: &mut shutdown_open,
            },
            updates_rx,
            &mut interactions,
            ActiveUiControl {
                cancel: cancel.clone(),
                pressed_keys: &mut pressed_keys,
                message_service: test_message_service(),
                control: test_control(),
                session_id: SessionId::new(),
                run_id: RunId::new(),
            },
            &mut state,
        );

        let ((), ui_result) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(producer, ui) })
                .await
                .expect("closed UI receiver must unblock the bounded producer");

        assert!(ui_result.is_err());
        assert!(cancel.is_cancelled());
        let error = tokio::time::timeout(Duration::from_secs(1), pending_input.resolve())
            .await
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("response was dropped"));
    }

    #[tokio::test]
    async fn draw_failure_releases_a_pending_approval_before_returning() {
        let backend = FailingDrawBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut events = stream::pending::<io::Result<Event>>();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (_updates_tx, updates_rx) = mpsc::channel(1);
        let (providers, mut interactions) = bounded_interaction_channel(1);
        let pending = providers
            .approval_provider
            .begin_approval(ToolApprovalRequest {
                session_id: None,
                rule_grant: None,
                call_id: CallId::new(),
                name: "write_file".to_string(),
                args: serde_json::json!({"path":"must-not-exist.txt"}),
                reason: "writes a file".to_string(),
            })
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut pressed_keys = PressedKeys::default();

        let result = tokio::time::timeout(
            Duration::from_secs(1),
            active_ui_loop(
                &mut terminal,
                &mut events,
                ShutdownInput {
                    receiver: &mut shutdown,
                    open: &mut shutdown_open,
                },
                updates_rx,
                &mut interactions,
                ActiveUiControl {
                    cancel: cancel.clone(),
                    pressed_keys: &mut pressed_keys,
                    message_service: test_message_service(),
                    control: test_control(),
                    session_id: SessionId::new(),
                    run_id: RunId::new(),
                },
                &mut state,
            ),
        )
        .await
        .unwrap();

        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("injected draw failure")
        );
        assert!(cancel.is_cancelled());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), pending.resolve())
                .await
                .unwrap(),
            ApprovalDecision::Reject
        );
        assert!(state.modal.is_none());
    }

    #[tokio::test]
    async fn idle_session_effects_list_newest_first_and_reject_stale_resume() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            data_root: Some(data_root.path().to_path_buf()),
            cwd: Some(tmp.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: Some(1),
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Never,
            task_workspace: None,
            task_base: None,
            initial_fake_response: Some("ready".to_string()),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
            },
        })
        .await
        .unwrap();
        let older = TaskState {
            schema_version: 1,
            session_id: SessionId::new(),
            job_id: JobId::new(),
            run_id: RunId::new(),
            goal: "older session".to_string(),
            step: 1,
            history: Vec::new(),
            summary: None,
            checkpoint: None,
            plan: None,
            runtime_identity: None,
            agent_profile: None,
            step_ledger: Default::default(),
            execution_lifecycle: Default::default(),
        };
        let newer = TaskState {
            goal: "newer session".to_string(),
            session_id: SessionId::new(),
            job_id: JobId::new(),
            run_id: RunId::new(),
            ..older.clone()
        };
        runtime.state_store.write_task_state(&older).await.unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        runtime.state_store.write_task_state(&newer).await.unwrap();
        for state in [&older, &newer] {
            runtime
                .state_store
                .index
                .record_report(
                    state.run_id,
                    &runtime
                        .state_store
                        .run_store
                        .run_dir(&state.run_id)
                        .join("report.json"),
                    "success",
                    "final",
                )
                .unwrap();
        }

        let mut app = TuiApp::default();
        let effects = reduce(&mut app.state, TuiAction::OpenSessionPicker);
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let Some(crate::tui::state::TuiOverlay::SessionPicker(picker)) = app.state.overlay.as_ref()
        else {
            panic!("expected session picker");
        };
        assert_eq!(picker.candidates()[0].run_id, newer.run_id);

        let effects = reduce(&mut app.state, TuiAction::ConfirmOverlay);
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        assert_eq!(
            app.active_resume_state.as_ref().map(|state| state.run_id),
            Some(newer.run_id)
        );

        let mut stale_app = TuiApp::default();
        let effects = reduce(&mut stale_app.state, TuiAction::OpenSessionPicker);
        apply_idle_effects(effects, &runtime, &mut stale_app)
            .await
            .unwrap();
        let stale_path = runtime
            .state_store
            .run_store
            .run_dir(&newer.run_id)
            .join("task_state.json");
        tokio::fs::remove_file(stale_path).await.unwrap();
        let effects = reduce(&mut stale_app.state, TuiAction::ConfirmOverlay);
        apply_idle_effects(effects, &runtime, &mut stale_app)
            .await
            .unwrap();
        assert!(stale_app.active_resume_state.is_none());
        assert!(matches!(
            stale_app.state.overlay,
            Some(crate::tui::state::TuiOverlay::SessionPicker(_))
        ));
    }

    #[tokio::test]
    async fn session_picker_switches_model_queue_and_transcript_together() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let target = seeded_task_state(SessionId::new(), JobId::new(), RunId::new());
        runtime.state_store.write_task_state(&target).await.unwrap();
        runtime
            .state_store
            .index
            .record_report(
                target.run_id,
                &runtime
                    .state_store
                    .run_store
                    .run_dir(&target.run_id)
                    .join("report.json"),
                "success",
                "final",
            )
            .unwrap();
        let mut selection = runtime.default_selection().unwrap();
        selection.reasoning = "high".to_string();
        runtime
            .session_selections
            .update(&target.session_id.to_string(), 0, selection.clone())
            .unwrap();
        let target_message = queue_successor_message(
            &runtime,
            &target.session_id.to_string(),
            "target queued message",
        )
        .await;

        let mut app = TuiApp::default();
        let old_message = queue_successor_message(
            &runtime,
            &app.session_id.to_string(),
            "previous queued message",
        )
        .await;
        app.state.messages.push(old_message.clone());
        app.state.message_error = Some("previous queue error".to_string());
        app.state.run.assistant_text = "previous session answer".to_string();
        app.state.run_history.push(app.state.run.clone());
        app.state.run_lifecycle = RunLifecycle::Completed;
        app.state.model_selection = Some(runtime.default_selection().unwrap());
        app.state.model_selection_revision = 9;
        app.state.model_selection_changed = true;
        app.state.provider_health = Some("previous model probe".to_string());
        app.state.model_notice = Some("previous model notice".to_string());
        app.state.composer = "unfinished draft".to_string();

        let effects = reduce(&mut app.state, TuiAction::OpenSessionPicker);
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let effects = reduce(&mut app.state, TuiAction::ConfirmOverlay);
        assert!(
            apply_idle_effects(effects, &runtime, &mut app)
                .await
                .unwrap()
                .is_none()
        );

        assert_eq!(app.session_id, target.session_id);
        assert!(app.state.run.assistant_text.is_empty());
        assert!(app.state.run_history.is_empty());
        assert_eq!(app.state.run_lifecycle, RunLifecycle::Idle);
        assert_eq!(app.state.messages, vec![target_message]);
        assert!(app.state.message_error.is_none());
        assert_eq!(app.state.model_selection, Some(selection));
        assert_eq!(app.state.model_selection_revision, 1);
        assert!(!app.state.model_selection_changed);
        assert!(app.state.provider_health.is_none());
        assert!(app.state.model_notice.is_none());
        assert_eq!(app.state.composer, "unfinished draft");
        let old_messages = runtime
            .message_service
            .list(&old_message.session_id, MessagePageQuery::latest(10))
            .await
            .unwrap();
        assert_eq!(old_messages.messages, vec![old_message]);
    }

    #[tokio::test]
    async fn history_browsing_restores_saved_output_without_changing_resume_or_queue() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let session = SessionId::new();
        let job = JobId::new();
        let mut states = Vec::new();
        for label in ["earlier answer", "latest answer"] {
            let id = RunId::new();
            let run = runtime.state_store.start_run(session, job, id).unwrap();
            run.trace_writer
                .append(&StreamEvent::RunStarted {
                    run_id: id,
                    job_id: job,
                    user_message: label.into(),
                    content_blocks: Vec::new(),
                })
                .unwrap();
            run.trace_writer
                .append(&StreamEvent::RunCompleted {
                    reason: TerminationReason::Final,
                    output: Some(label.into()),
                })
                .unwrap();
            runtime
                .state_store
                .index
                .record_report(id, &run.run_dir.join("report.json"), "success", "final")
                .unwrap();
            states.push(seeded_task_state(session, job, id));
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let queued = queue_successor_message(&runtime, &session.to_string(), "still waiting").await;
        let mut app = TuiApp::default();
        select_resume_session(&runtime, &mut app, states[1].clone())
            .await
            .unwrap();
        assert_eq!(
            app.state.run.completed.as_ref().unwrap().output.as_deref(),
            Some("latest answer")
        );
        assert!(app.state.modal.is_none());
        let effects = reduce(&mut app.state, TuiAction::OpenHistory);
        assert!(
            apply_idle_effects(effects, &runtime, &mut app)
                .await
                .unwrap()
                .is_none()
        );
        let effects = reduce(&mut app.state, TuiAction::HistoryNeighbor { older: true });
        assert!(
            apply_idle_effects(effects, &runtime, &mut app)
                .await
                .unwrap()
                .is_none()
        );
        let Some(crate::tui::state::TuiOverlay::History(history)) = &app.state.overlay else {
            panic!("missing history")
        };
        assert!(history.text.contains("earlier answer"));
        assert_eq!(history.run_id, Some(states[0].run_id));
        assert_eq!(
            app.active_resume_state.as_ref().unwrap().run_id,
            states[1].run_id
        );
        assert_eq!(app.state.run.run_id, Some(states[1].run_id));
        assert_eq!(app.state.messages, vec![queued]);
        let effects = reduce(&mut app.state, TuiAction::HistoryNeighbor { older: false });
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let Some(crate::tui::state::TuiOverlay::History(history)) = &app.state.overlay else {
            panic!("missing history")
        };
        assert!(history.text.contains("latest answer"));
        let effects = reduce(&mut app.state, TuiAction::HistoryNeighbor { older: false });
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let Some(crate::tui::state::TuiOverlay::History(history)) = &app.state.overlay else {
            panic!("missing history")
        };
        assert!(history.text.contains("latest answer"));
        assert!(history.message.as_ref().unwrap().contains("No later"));
        reduce(&mut app.state, TuiAction::CloseOverlay);
        assert!(app.state.overlay.is_none());
        assert_eq!(
            runtime
                .state_store
                .index
                .job_record(job)
                .unwrap()
                .unwrap()
                .run_id,
            Some(states[1].run_id)
        );
    }

    #[tokio::test]
    async fn unreadable_latest_history_does_not_block_earlier_runs() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let mut app = TuiApp::default();
        let job = JobId::new();
        let older = RunId::new();
        let run = runtime
            .state_store
            .start_run(app.session_id, job, older)
            .unwrap();
        run.trace_writer
            .append(&StreamEvent::RunStarted {
                run_id: older,
                job_id: job,
                user_message: "reachable older record".into(),
                content_blocks: Vec::new(),
            })
            .unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
        let latest = RunId::new();
        let corrupt = runtime
            .state_store
            .start_run(app.session_id, job, latest)
            .unwrap();
        corrupt
            .trace_writer
            .append(&StreamEvent::RunStarted {
                run_id: RunId::new(),
                job_id: job,
                user_message: "foreign identity".into(),
                content_blocks: Vec::new(),
            })
            .unwrap();
        let effects = reduce(&mut app.state, TuiAction::OpenHistory);
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let Some(crate::tui::state::TuiOverlay::History(history)) = &app.state.overlay else {
            panic!("missing history")
        };
        assert_eq!(history.run_id, Some(latest));
        assert!(history.text.is_empty());
        assert!(history.notice.contains("could not be read"));
        let effects = reduce(&mut app.state, TuiAction::HistoryNeighbor { older: true });
        apply_idle_effects(effects, &runtime, &mut app)
            .await
            .unwrap();
        let Some(crate::tui::state::TuiOverlay::History(history)) = &app.state.overlay else {
            panic!("missing history")
        };
        assert_eq!(history.run_id, Some(older));
        assert!(history.text.contains("reachable older record"));
        assert!(app.active_resume_state.is_none());
    }

    #[tokio::test]
    async fn failed_session_switch_keeps_previous_session_and_model_intact() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let target = seeded_task_state(SessionId::new(), JobId::new(), RunId::new());
        let selection_root = runtime.workspace.state_dir.join("session-model-selections");
        std::fs::create_dir_all(&selection_root).unwrap();
        std::fs::write(
            selection_root.join(format!("{}.json", target.session_id)),
            b"invalid",
        )
        .unwrap();
        let mut app = TuiApp::new(Some(seeded_task_state(
            SessionId::new(),
            JobId::new(),
            RunId::new(),
        )));
        let previous_id = app.session_id;
        let previous_run = app.active_resume_state.as_ref().unwrap().run_id;
        app.state.model_selection = Some(runtime.default_selection().unwrap());
        app.state.model_selection_revision = 7;
        app.state.model_selection_changed = true;
        app.state.run.assistant_text = "previous answer".to_string();
        let before = format!("{:?}", app.state);

        assert!(
            select_resume_session(&runtime, &mut app, target)
                .await
                .is_err()
        );
        assert_eq!(app.session_id, previous_id);
        assert_eq!(
            app.active_resume_state.as_ref().unwrap().run_id,
            previous_run
        );
        assert_eq!(format!("{:?}", app.state), before);
    }

    #[tokio::test]
    async fn reselecting_current_session_keeps_its_transcript_and_model_change() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let target = seeded_task_state(SessionId::new(), JobId::new(), RunId::new());
        let mut app = TuiApp::new(Some(target.clone()));
        app.state.run.assistant_text = "current answer".to_string();
        app.state.run_history.push(app.state.run.clone());
        app.state.model_selection = Some(runtime.default_selection().unwrap());
        app.state.model_selection_revision = 3;
        app.state.model_selection_changed = true;
        select_resume_session(&runtime, &mut app, target)
            .await
            .unwrap();
        assert_eq!(app.state.run.assistant_text, "current answer");
        assert_eq!(app.state.run_history.len(), 1);
        assert_eq!(app.state.model_selection_revision, 3);
        assert!(app.state.model_selection_changed);
    }

    #[tokio::test]
    async fn pending_model_choice_survives_round_trip_only_for_its_session() {
        let (_workspace, _data, runtime) = successor_runtime().await;
        let first = seeded_task_state(SessionId::new(), JobId::new(), RunId::new());
        let second = seeded_task_state(SessionId::new(), JobId::new(), RunId::new());
        let mut selection = runtime.default_selection().unwrap();
        selection.reasoning = "high".to_string();
        runtime
            .session_selections
            .update(&first.session_id.to_string(), 0, selection.clone())
            .unwrap();
        let mut app = TuiApp::new(Some(first.clone()));
        app.state.model_selection = Some(selection.clone());
        app.state.model_selection_changed = true;

        select_resume_session(&runtime, &mut app, second.clone())
            .await
            .unwrap();
        assert!(!app.state.model_selection_changed);
        select_resume_session(&runtime, &mut app, first.clone())
            .await
            .unwrap();
        assert_eq!(app.state.model_selection, Some(selection.clone()));
        assert!(app.state.model_selection_changed);

        app.state.model_selection_changed = false;
        select_resume_session(&runtime, &mut app, second.clone())
            .await
            .unwrap();
        select_resume_session(&runtime, &mut app, first.clone())
            .await
            .unwrap();
        assert!(!app.state.model_selection_changed);

        app.state.model_selection_changed = true;
        select_resume_session(&runtime, &mut app, second)
            .await
            .unwrap();
        selection.reasoning = "low".to_string();
        runtime
            .session_selections
            .update(&first.session_id.to_string(), 1, selection)
            .unwrap();
        select_resume_session(&runtime, &mut app, first)
            .await
            .unwrap();
        assert!(!app.state.model_selection_changed);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tui_real_use_gate_when_enabled() -> anyhow::Result<()> {
        if env::var("ROVE_TUI_REAL_USE_GATE").as_deref() != Ok("1") {
            return Ok(());
        }

        let workspace_root = PathBuf::from(
            env::var("ROVE_TUI_REAL_USE_WORKSPACE")
                .expect("ROVE_TUI_REAL_USE_WORKSPACE is required for the real TUI gate"),
        );
        let evidence_root = PathBuf::from(
            env::var("ROVE_TUI_REAL_USE_EVIDENCE")
                .expect("ROVE_TUI_REAL_USE_EVIDENCE is required for the real TUI gate"),
        );
        let config_root = PathBuf::from(
            env::var("ROVE_CONFIG_ROOT")
                .expect("ROVE_CONFIG_ROOT must isolate the real TUI catalog"),
        );
        let data_root = PathBuf::from(
            env::var("ROVE_DATA_ROOT").expect("ROVE_DATA_ROOT must isolate the real TUI state"),
        );
        assert!(
            workspace_root.is_dir(),
            "real TUI fixture is not a directory"
        );
        assert!(
            config_root.is_dir(),
            "real TUI config root is not a directory"
        );
        assert!(data_root.is_dir(), "real TUI data root is not a directory");

        let approval_provider = RecordingApprovalProvider::default();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            cwd: Some(workspace_root.clone()),
            model: None,
            max_steps: Some(6),
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Ask,
            task_workspace: None,
            task_base: None,
            initial_fake_response: None,
            data_root: Some(data_root),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: Some(Arc::new(approval_provider.clone())),
                plan_approval_provider: None,
            },
        })
        .await?;

        let selection = runtime.default_selection()?;
        assert_eq!(
            selection.profile_id.to_string(),
            "siliconflow-deepseek-v3-2"
        );
        assert_eq!(selection.model, "deepseek-ai/DeepSeek-V3.2");
        let catalog = runtime.catalog()?;
        let profile = catalog.profile_config(&selection.profile_id)?;
        assert_eq!(profile.provider_type, "openai");
        assert_eq!(profile.base_url, "https://api.siliconflow.cn/v1");
        let safe_profile = catalog
            .profiles()
            .into_iter()
            .find(|profile| profile.id == selection.profile_id)
            .expect("selected profile must have safe catalog metadata");
        assert!(safe_profile.auth_source.ready(&workspace_root)?);

        let mut app = TuiApp::new(None);
        app.state.workspace_root = workspace_root.display().to_string();
        app.state.workspace_kind = "repo".to_string();
        app.state.session_id = app.session_id.to_string();
        app.state.model_selection = Some(selection);
        app.state.provider_status = ProviderStatus::Ready;
        let backend = TestBackend::new(120, 40);
        let mut terminal = Terminal::new(backend)?;
        let mut events = stream::pending::<io::Result<Event>>();
        let (_shutdown_sender, mut shutdown) = mpsc::channel(1);
        let mut shutdown_open = true;
        let (_interaction_providers, mut interactions) = bounded_interaction_channel(8);

        let first = tokio::time::timeout(
            REAL_TUI_TURN_TIMEOUT,
            Box::pin(run_prompt(
                &mut terminal,
                &mut events,
                ShutdownInput {
                    receiver: &mut shutdown,
                    open: &mut shutdown_open,
                },
                &runtime,
                &mut app,
                "Inspect this repository read-only. You must call list_directory with path '.' first, then glob_paths with pattern '**/*.rs', then read_file on 'README.md'. Do not modify files. Base the final answer on those tool results and cite the actual README status line.".to_string(),
                Vec::new(),
                None,
                &mut interactions,
            )),
        )
        .await??;
        assert_eq!(first.reason, TerminationReason::Final);

        const SECOND_PROMPT: &str = "Perform a second read-only check. You must call search_code with query 'Demo status' and path 'README.md', then call read_file on 'README.md'. Do not modify anything. Report the exact status line returned by the tools.";
        let second_attempt = tokio::time::timeout(
            REAL_TUI_TURN_TIMEOUT,
            Box::pin(run_prompt(
                &mut terminal,
                &mut events,
                ShutdownInput {
                    receiver: &mut shutdown,
                    open: &mut shutdown_open,
                },
                &runtime,
                &mut app,
                SECOND_PROMPT.to_string(),
                Vec::new(),
                None,
                &mut interactions,
            )),
        )
        .await??;
        let mut recovered_error_count = 0_u32;
        let second = if second_attempt.reason == TerminationReason::Final {
            second_attempt
        } else {
            assert_eq!(second_attempt.reason, TerminationReason::Error);
            recovered_error_count += 1;
            tokio::time::timeout(
                REAL_TUI_TURN_TIMEOUT,
                Box::pin(run_prompt(
                    &mut terminal,
                    &mut events,
                    ShutdownInput {
                        receiver: &mut shutdown,
                        open: &mut shutdown_open,
                    },
                    &runtime,
                    &mut app,
                    SECOND_PROMPT.to_string(),
                    Vec::new(),
                    None,
                    &mut interactions,
                )),
            )
            .await??
        };
        assert_eq!(second.reason, TerminationReason::Final);

        const MUTATION_PROMPT: &str = "Modify exactly one line in README.md: change `Demo status: pending` to `Demo status: ready`. First call read_file on README.md with offset 0 and limit 65536, then pass that structured result's observation_id and version to edit_file. Do not use an artifact hash or search/list observation for the mutation. Finally call read_file again to verify the result. Do not touch any other path. Report the resulting line and the approval-backed change.";
        let mutation_attempt = tokio::time::timeout(
            REAL_TUI_TURN_TIMEOUT,
            Box::pin(run_prompt(
                &mut terminal,
                &mut events,
                ShutdownInput {
                    receiver: &mut shutdown,
                    open: &mut shutdown_open,
                },
                &runtime,
                &mut app,
                MUTATION_PROMPT.to_string(),
                Vec::new(),
                None,
                &mut interactions,
            )),
        )
        .await??;
        let mutation = if mutation_attempt.reason == TerminationReason::Final {
            mutation_attempt
        } else {
            assert!(matches!(
                mutation_attempt.reason,
                TerminationReason::Error | TerminationReason::StepLimit
            ));
            recovered_error_count += 1;
            tokio::time::timeout(
                REAL_TUI_TURN_TIMEOUT,
                Box::pin(run_prompt(
                    &mut terminal,
                    &mut events,
                    ShutdownInput {
                        receiver: &mut shutdown,
                        open: &mut shutdown_open,
                    },
                    &runtime,
                    &mut app,
                    MUTATION_PROMPT.to_string(),
                    Vec::new(),
                    None,
                    &mut interactions,
                )),
            )
            .await??
        };
        assert_eq!(mutation.reason, TerminationReason::Final);

        let mut tool_names = BTreeSet::new();
        let mut run_summaries = Vec::new();
        let runs = app
            .state
            .run_history
            .iter()
            .chain(std::iter::once(&app.state.run));
        for run in runs {
            for tool in &run.tool_calls {
                tool_names.insert(tool.name.clone());
            }
            run_summaries.push(serde_json::json!({
                "run_id": run.run_id.map(|id| id.to_string()),
                "job_id": run.job_id.map(|id| id.to_string()),
                "tool_count": run.tool_calls.len(),
                "timeline_entries": run.timeline.len(),
                "usage_total_tokens": run.last_usage.as_ref().map(|usage| usage.total_tokens),
                "grounded_final": run.completed.as_ref().is_some_and(|completion| {
                    completion.reason == TerminationReason::Final
                        && completion.output.as_ref().is_some_and(|output| !output.trim().is_empty())
                }),
            }));
        }
        assert!(
            tool_names.contains("list_directory"),
            "missing list_directory tool call"
        );
        assert!(
            tool_names.contains("glob_paths"),
            "missing glob_paths tool call"
        );
        assert!(
            tool_names.contains("search_code"),
            "missing search_code tool call"
        );
        assert!(
            tool_names.contains("read_file"),
            "missing read_file tool call"
        );
        assert!(
            tool_names
                .iter()
                .any(|name| matches!(name.as_str(), "write_file" | "edit_file")),
            "missing mutation tool call"
        );
        let successful_runs = run_summaries
            .iter()
            .filter(|summary| summary["grounded_final"].as_bool() == Some(true))
            .count();
        assert!(run_summaries.iter().all(|summary| {
            summary["timeline_entries"].as_u64().unwrap_or_default() > 0
                && (summary["grounded_final"].as_bool() != Some(true)
                    || summary["usage_total_tokens"].as_u64().unwrap_or_default() > 0)
        }));
        assert!(
            successful_runs >= 3,
            "TUI gate did not complete three successful turns"
        );

        let approved_tools = approval_provider.tool_names.lock().await.clone();
        assert!(
            approved_tools
                .iter()
                .any(|name| matches!(name.as_str(), "write_file" | "edit_file")),
            "mutation did not cross the approval provider"
        );
        let readme = std::fs::read_to_string(workspace_root.join("README.md"))?;
        assert!(readme.contains("Demo status: ready"));

        std::fs::create_dir_all(&evidence_root)?;
        let evidence = serde_json::json!({
            "gate": "tui-real-use",
            "provider": {
                "profile_id": "siliconflow-deepseek-v3-2",
                "provider_type": "openai",
                "base_url": "https://api.siliconflow.cn/v1",
                "model": "deepseek-ai/DeepSeek-V3.2",
            },
            "workspace": workspace_root.display().to_string(),
            "turns": run_summaries,
            "tool_names": tool_names,
            "approved_tools": approved_tools,
            "recovered_error_count": recovered_error_count,
            "mutation_verified": true,
            "secret_material": "not_recorded",
        });
        std::fs::write(
            evidence_root.join("tui-real-use-result.json"),
            serde_json::to_vec_pretty(&evidence)?,
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn completed_tui_turn_claims_queued_successors_in_fifo_order() {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            data_root: Some(data_root.path().to_path_buf()),
            cwd: Some(tmp.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: Some(1),
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Never,
            task_workspace: None,
            task_base: None,
            initial_fake_response: Some("ready".to_string()),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
            },
        })
        .await
        .unwrap();
        let mut app = TuiApp::default();
        let session_id = app.session_id.to_string();
        let first = runtime
            .message_service
            .send(
                &session_id,
                SendMessageCommand {
                    content: "first queued".to_string(),
                    idempotency_key: Some("first-queued".to_string()),
                    session_state: SessionDeliveryState::Active,
                    target_run_id: None,
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap();
        let second = runtime
            .message_service
            .send(
                &session_id,
                SendMessageCommand {
                    content: "second queued".to_string(),
                    idempotency_key: Some("second-queued".to_string()),
                    session_state: SessionDeliveryState::Active,
                    target_run_id: None,
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap();

        let (first_content, first_events, first_run_id) =
            claim_next_tui_successor(&runtime, &mut app)
                .await
                .expect("the completed turn must start its FIFO successor");
        assert_eq!(first_content, first.message.content);
        assert!(first_run_id.is_some());
        assert!(matches!(
            first_events.as_slice(),
            [StreamEvent::MessageClaimedSuccessor { id }] if id == &first.message.id
        ));

        let (second_content, second_events, _) = claim_next_tui_successor(&runtime, &mut app)
            .await
            .expect("the second queued message must remain available");
        assert_eq!(second_content, second.message.content);
        assert!(matches!(
            second_events.as_slice(),
            [StreamEvent::MessageClaimedSuccessor { id }] if id == &second.message.id
        ));
        assert!(claim_next_tui_successor(&runtime, &mut app).await.is_none());

        let page = runtime
            .message_service
            .list(&session_id, MessagePageQuery::latest(2))
            .await
            .unwrap();
        assert_eq!(
            page.messages
                .iter()
                .map(|message| message.status)
                .collect::<Vec<_>>(),
            vec![
                MessageStatus::ClaimedSuccessor,
                MessageStatus::ClaimedSuccessor
            ]
        );
    }

    /// Content of the message an idle boundary send queues behind its claim.
    const CLAIM_SEND_CONTENT: &str = "claim";

    /// How long the launch redrive may take to record a terminal status for the
    /// run it started, and how long the TUI loop may then take to leave that run.
    ///
    /// One budget for both, because they are one wait: the loop cannot leave
    /// while the run it is showing is still active, and the run cannot finish
    /// without the loop seeing its completion. Generous by design — the work
    /// under test is a whole model turn on a loaded runner, and each poll below
    /// pays a SQLite round trip, so a loaded runner stretches the wait that the
    /// test measures by roughly the same factor it stretches the poll.
    const SUCCESSOR_TERMINAL_BUDGET: Duration = Duration::from_secs(30);

    /// The pause between the first exit key and the repeat.
    ///
    /// Long enough that a loop which consumed the first key while already idle
    /// has returned, so the repeat exists only for the case where the first key
    /// arrived before the loop consumed the run's completion.
    const EXIT_KEY_RETRY: Duration = Duration::from_millis(500);

    /// The exit key the TUI maps to `TerminalAction::Exit`, as the input stream
    /// this loop consumes delivers it.
    fn exit_key() -> io::Result<Event> {
        Ok(Event::Key(KeyEvent::new(
            KeyCode::Char('q'),
            KeyModifiers::CONTROL,
        )))
    }

    /// Wait until `run_id` records a status the run can no longer change.
    ///
    /// Returns whether that happened inside `budget`. A key sent before it is
    /// what turned this test into a load-dependent failure, so the caller waits
    /// for the durable fact instead of assuming the run is done, and reports the
    /// status it was left in when the budget runs out.
    async fn await_terminal_run_status(
        index: &rove_state::state::index::StateIndex,
        run_id: RunId,
        budget: Duration,
    ) -> bool {
        let started = Instant::now();
        loop {
            if index
                .run_record(run_id)
                .ok()
                .flatten()
                .is_some_and(|record| is_terminal_index_status(&record.status))
            {
                return true;
            }
            if started.elapsed() >= budget {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn successor_runtime() -> (tempfile::TempDir, tempfile::TempDir, CliRuntime) {
        let tmp = tempfile::TempDir::new().unwrap();
        let data_root = tempfile::TempDir::new().unwrap();
        let runtime = build_cli_runtime(CliRuntimeOptions {
            data_root: Some(data_root.path().to_path_buf()),
            cwd: Some(tmp.path().to_path_buf()),
            model: Some("fake".to_string()),
            max_steps: Some(1),
            agent: None,
            trust_project: false,
            approval: CliApprovalPolicy::Never,
            task_workspace: None,
            task_base: None,
            initial_fake_response: Some("ready".to_string()),
            interaction: CliRuntimeInteraction::Providers {
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
            },
        })
        .await
        .unwrap();
        (tmp, data_root, runtime)
    }

    async fn queue_successor_message(
        runtime: &CliRuntime,
        session_id: &str,
        content: &str,
    ) -> ConversationMessage {
        runtime
            .message_service
            .send(
                session_id,
                SendMessageCommand {
                    content: content.to_string(),
                    idempotency_key: Some(content.to_string()),
                    session_state: SessionDeliveryState::Active,
                    target_run_id: None,
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap()
            .message
    }

    /// Claim the oldest queued message for `target_run_id`, as the TUI does at
    /// a final-turn boundary. `None` is the ambiguous case a claim that
    /// reserved no run leaves behind.
    async fn claim_successor_for(
        runtime: &CliRuntime,
        session_id: &str,
        target_run_id: Option<RunId>,
    ) -> ConversationMessage {
        runtime
            .message_service
            .send(
                session_id,
                SendMessageCommand {
                    content: CLAIM_SEND_CONTENT.to_string(),
                    idempotency_key: Some(format!("claim-{}", RunId::new())),
                    session_state: SessionDeliveryState::Idle,
                    target_run_id,
                    attachments: Vec::new(),
                },
            )
            .await
            .unwrap()
            .claimed_successor
            .expect("an idle send claims the fifo head")
    }

    /// Every run identifier the index knows, so a test can assert exactly which
    /// runs one TUI launch added.
    fn indexed_run_ids(runtime: &CliRuntime) -> BTreeSet<String> {
        runtime
            .state_store
            .index
            .list_run_records(50)
            .unwrap()
            .into_iter()
            .map(|record| record.run_id.to_string())
            .collect()
    }

    fn seeded_task_state(session_id: SessionId, job_id: JobId, run_id: RunId) -> TaskState {
        TaskState {
            schema_version: 1,
            session_id,
            job_id,
            run_id,
            goal: "previous turn".to_string(),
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

    /// The defect this drain exists for: a claim is durable before the run it
    /// reserved exists, so a killed process leaves `claimed_successor` with a
    /// `target_run_id` that never reached the run index. Launching the TUI on
    /// that session must start the reserved run instead of leaving the work
    /// stranded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tui_launch_starts_a_successor_claim_whose_reserved_run_never_started() {
        let (_tmp, _data_root, runtime) = successor_runtime().await;
        let session_id = SessionId::new();
        let job_id = JobId::new();
        let previous_run_id = RunId::new();
        let previous = seeded_task_state(session_id, job_id, previous_run_id);
        runtime
            .state_store
            .write_task_state(&previous)
            .await
            .unwrap();

        let session = session_id.to_string();
        let runs_before = indexed_run_ids(&runtime);
        let queued = queue_successor_message(&runtime, &session, "finish the export").await;
        let reserved = RunId::new();
        let claim = claim_successor_for(&runtime, &session, Some(reserved)).await;
        assert_eq!(claim.id, queued.id);
        assert_eq!(claim.target_run_id, Some(reserved));
        assert!(
            runtime
                .state_store
                .index
                .run_record(reserved)
                .unwrap()
                .is_none(),
            "the reserved run must start absent for this test to mean anything"
        );
        // The claiming send left its own message queued, and the final-turn
        // boundary still drains the queue. Revoke it so this test observes the
        // launch redrive alone: exactly one run, for the claim that was
        // stranded.
        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        for message in page
            .messages
            .iter()
            .filter(|message| message.status == MessageStatus::Queued)
        {
            runtime
                .message_service
                .revoke(&session, &message.id)
                .await
                .unwrap();
        }

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        // Two keys fit, so the exit waits below never block on a full channel.
        let (event_tx, event_rx) = mpsc::channel(2);
        let mut events = ReceiverStream::new(event_rx);
        // The exit key is not how this test's input stream ends. A run that is
        // still active when the stream closes is a typed failure in
        // `active_ui_loop`, not an exit, so the sender stays alive for the whole
        // loop — the same keepalive the other TUI tests here use.
        let event_keepalive = event_tx.clone();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let (_interaction_providers, mut interactions) = bounded_interaction_channel(8);
        let index = runtime.state_store.index.clone();
        let quit = tokio::spawn(async move {
            // Leave only once the redriven turn is terminal, so the exit key
            // cannot turn into a cancellation of the very run under test. The
            // index records that status inside the run's own finalize, which is
            // *before* the TUI consumes the completion, so a key sent the
            // instant the status appears can still arrive while the run is
            // active: there it only arms the quit confirmation, and the sender's
            // drop is then read as a closed input stream during an active run.
            // The second key covers exactly that gap.
            if await_terminal_run_status(&index, reserved, SUCCESSOR_TERMINAL_BUDGET).await {
                let _ = event_tx.send(exit_key()).await;
                tokio::time::sleep(EXIT_KEY_RETRY).await;
                let _ = event_tx.send(exit_key()).await;
            }
        });

        let started = Instant::now();
        let outcome = tokio::time::timeout(
            SUCCESSOR_TERMINAL_BUDGET,
            Box::pin(run_loop(
                &mut terminal,
                &mut events,
                &mut shutdown,
                &runtime,
                Some(previous),
                &mut interactions,
                InteractionKeyMode::Direct,
            )),
        )
        .await;
        let app = match outcome {
            Ok(result) => result.unwrap(),
            Err(_) => panic!(
                "the launch redrive never left the TUI loop within {SUCCESSOR_TERMINAL_BUDGET:?}: \
                 the reserved run recorded {:?} after {:?}",
                runtime
                    .state_store
                    .index
                    .run_record(reserved)
                    .unwrap()
                    .map(|record| record.status),
                started.elapsed()
            ),
        };
        quit.await.unwrap();
        drop(event_keepalive);

        let record = runtime
            .state_store
            .index
            .run_record(reserved)
            .unwrap()
            .expect("the launch drain must start the run the claim reserved");
        assert_eq!(record.session_id, session_id);
        assert_eq!(record.status, "done");
        let trace = std::fs::read_to_string(&record.trace_path).unwrap();
        assert!(
            trace.contains("finish the export"),
            "the redriven run must carry the claimed prompt: {trace}"
        );
        let started = indexed_run_ids(&runtime)
            .difference(&runs_before)
            .cloned()
            .collect::<BTreeSet<_>>();
        assert_eq!(
            started,
            BTreeSet::from([reserved.to_string()]),
            "one launch must start exactly the one reserved run"
        );
        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        let claimed = page
            .messages
            .iter()
            .find(|message| message.id == queued.id)
            .unwrap();
        assert_eq!(claimed.status, MessageStatus::ClaimedSuccessor);
        assert_eq!(claimed.target_run_id, Some(reserved));
        assert!(
            app.state.message_error.is_none(),
            "{:?}",
            app.state.message_error
        );
    }

    #[tokio::test]
    async fn tui_successor_redrive_completes_one_claim_and_never_replays_a_started_run() {
        let (_tmp, _data_root, runtime) = successor_runtime().await;
        let mut app = TuiApp::default();
        let session_id = app.session_id;
        let session = session_id.to_string();
        let queued = queue_successor_message(&runtime, &session, "queued successor").await;
        let reserved = RunId::new();
        let claim = claim_successor_for(&runtime, &session, Some(reserved)).await;
        assert_eq!(claim.id, queued.id);

        let (content, events, run_id) = redrive_stranded_tui_successor(&runtime, &mut app)
            .await
            .expect("the redrive must complete the interrupted start");
        assert_eq!(content, "queued successor");
        assert_eq!(run_id, Some(reserved));
        assert!(matches!(
            events.as_slice(),
            [StreamEvent::MessageClaimedSuccessor { id }] if id == &queued.id
        ));

        // A second pass before the start names the same reserved run, never a
        // second one: the claim itself is the reservation.
        let (_, _, again) = redrive_stranded_tui_successor(&runtime, &mut app)
            .await
            .expect("the claim still has no run");
        assert_eq!(again, Some(reserved));

        // The caller starts that run (it upserts by run identifier), so the
        // settled claim is never redriven again.
        runtime
            .state_store
            .start_run(session_id, JobId::new(), reserved)
            .unwrap();
        assert!(
            redrive_stranded_tui_successor(&runtime, &mut app)
                .await
                .is_none(),
            "a settled claim must not be replayed"
        );

        // The final-turn boundary is unchanged: it still claims the oldest
        // queued message, and that fresh claim is the next thing the redrive
        // completes instead of a second run for the settled one.
        let (next_content, next_events, next_run_id) = claim_next_tui_successor(&runtime, &mut app)
            .await
            .expect("the queue behind the settled claim still drains");
        assert_eq!(next_content, CLAIM_SEND_CONTENT);
        assert_ne!(next_run_id, Some(reserved));
        assert!(matches!(
            next_events.as_slice(),
            [StreamEvent::MessageClaimedSuccessor { id }] if id != &queued.id
        ));
        let (_, _, same_run_id) = redrive_stranded_tui_successor(&runtime, &mut app)
            .await
            .expect("the fresh claim has no run yet");
        assert_eq!(same_run_id, next_run_id);
        runtime
            .state_store
            .start_run(session_id, JobId::new(), next_run_id.unwrap())
            .unwrap();
        assert!(
            redrive_stranded_tui_successor(&runtime, &mut app)
                .await
                .is_none()
        );
        assert_eq!(
            indexed_run_ids(&runtime),
            BTreeSet::from([reserved.to_string(), next_run_id.unwrap().to_string()]),
            "one claim must never start a second run"
        );
    }

    #[tokio::test]
    async fn tui_successor_redrive_fails_closed_on_a_claim_that_reserved_no_run() {
        let (_tmp, _data_root, runtime) = successor_runtime().await;
        let mut app = TuiApp::default();
        let session = app.session_id.to_string();
        let ambiguous = queue_successor_message(&runtime, &session, "ambiguous successor").await;
        let later = queue_successor_message(&runtime, &session, "still queued").await;
        let claim = claim_successor_for(&runtime, &session, None).await;
        assert_eq!(claim.id, ambiguous.id);
        assert_eq!(claim.target_run_id, None);

        assert!(
            redrive_stranded_tui_successor(&runtime, &mut app)
                .await
                .is_none()
        );

        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        let ambiguous_after = page
            .messages
            .iter()
            .find(|message| message.id == ambiguous.id)
            .unwrap();
        assert_eq!(ambiguous_after.status, MessageStatus::NeedsAttention);
        assert!(
            ambiguous_after
                .reason
                .as_deref()
                .unwrap_or_default()
                .contains("reserved no run"),
            "the reason must say why nothing started: {:?}",
            ambiguous_after.reason
        );
        // Failing closed covers the whole pass: the queue behind the
        // unattributable claim is not drained either.
        let later_after = page
            .messages
            .iter()
            .find(|message| message.id == later.id)
            .unwrap();
        assert_eq!(later_after.status, MessageStatus::Queued);
        assert!(
            runtime
                .state_store
                .index
                .list_run_records(10)
                .unwrap()
                .is_empty()
        );
        assert!(app.state.message_error.is_some());

        // Failing closed is not a one-off: nothing about the pass claims the
        // queue behind the unattributable claim, and the message stays visible
        // as the typed outcome instead of being started under a guess.
        assert!(
            redrive_stranded_tui_successor(&runtime, &mut app)
                .await
                .is_none()
        );
        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        let ambiguous_after = page
            .messages
            .iter()
            .find(|message| message.id == ambiguous.id)
            .unwrap();
        assert_eq!(ambiguous_after.status, MessageStatus::NeedsAttention);
        assert_eq!(
            page.messages
                .iter()
                .find(|message| message.id == later.id)
                .map(|message| message.status),
            Some(MessageStatus::Queued)
        );
        assert!(
            runtime
                .state_store
                .index
                .list_run_records(10)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn tui_successor_redrive_defers_while_provider_onboarding_is_required() {
        let (_tmp, _data_root, runtime) = successor_runtime().await;
        let mut app = TuiApp::default();
        let session_id = app.session_id;
        let session = session_id.to_string();
        let queued = queue_successor_message(&runtime, &session, "queued successor").await;
        let reserved = RunId::new();
        claim_successor_for(&runtime, &session, Some(reserved)).await;
        app.state.provider_status = ProviderStatus::OnboardingRequired;

        // Starting a successor without a resolvable model selection would fail
        // and escalate the whole queue, so the pass starts nothing and leaves
        // the durable claim for the next boundary or launch.
        assert!(
            redrive_stranded_tui_successor(&runtime, &mut app)
                .await
                .is_none()
        );
        assert!(
            runtime
                .state_store
                .index
                .run_record(reserved)
                .unwrap()
                .is_none()
        );
        assert!(
            runtime
                .state_store
                .index
                .list_run_records(10)
                .unwrap()
                .is_empty()
        );
        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        let claimed = page
            .messages
            .iter()
            .find(|message| message.id == queued.id)
            .unwrap();
        assert_eq!(claimed.status, MessageStatus::ClaimedSuccessor);
        assert_eq!(claimed.target_run_id, Some(reserved));
    }

    /// F.5: when the previous process ended at a Final boundary without
    /// claiming the queued successor (the send raced an exit, or the process
    /// was killed after the last run finalized but before the boundary drain
    /// ran), the claim is durable but the run it reserved never started.
    /// Launching the TUI on that session must claim the oldest queued message
    /// and start it — the surface owes the queue the same delivery the API
    /// boot path performs for product sessions.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tui_launch_drains_a_queued_successor_left_by_a_prior_final_turn() {
        let (_tmp, _data_root, runtime) = successor_runtime().await;
        let session_id = SessionId::new();
        let job_id = JobId::new();
        let previous_run_id = RunId::new();
        let previous = seeded_task_state(session_id, job_id, previous_run_id);
        runtime
            .state_store
            .write_task_state(&previous)
            .await
            .unwrap();

        let session = session_id.to_string();
        // Only a queued message — no prior claim, no reserved run.
        let queued = queue_successor_message(&runtime, &session, "resume delivery").await;
        let runs_before = indexed_run_ids(&runtime);

        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let (event_tx, event_rx) = mpsc::channel(2);
        let mut events = ReceiverStream::new(event_rx);
        let event_keepalive = event_tx.clone();
        let (_shutdown_tx, mut shutdown) = mpsc::channel(1);
        let (_interaction_providers, mut interactions) = bounded_interaction_channel(8);
        let index = runtime.state_store.index.clone();
        let message_service = runtime.message_service.clone();
        let session_for_quit = session.clone();
        let queued_id = queued.id.clone();
        let quit = tokio::spawn(async move {
            // Wait until the claimed successor's run records a terminal status
            // before asking the loop to leave — same keepalive shape the
            // stranded-redrive test uses. The queued row carries the reserved
            // run id once the drain claims it.
            let deadline = Instant::now() + SUCCESSOR_TERMINAL_BUDGET;
            loop {
                let terminal = match message_service
                    .list(&session_for_quit, MessagePageQuery::latest(8))
                    .await
                {
                    Ok(page) => page
                        .messages
                        .iter()
                        .find(|message| message.id == queued_id)
                        .and_then(|message| message.target_run_id)
                        .is_some_and(|run_id| {
                            index
                                .run_record(run_id)
                                .ok()
                                .flatten()
                                .is_some_and(|record| record.status == "done")
                        }),
                    Err(_) => false,
                };
                if terminal {
                    break;
                }
                if Instant::now() >= deadline {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let _ = event_tx.send(exit_key()).await;
            tokio::time::sleep(EXIT_KEY_RETRY).await;
            let _ = event_tx.send(exit_key()).await;
        });

        let outcome = tokio::time::timeout(
            SUCCESSOR_TERMINAL_BUDGET,
            Box::pin(run_loop(
                &mut terminal,
                &mut events,
                &mut shutdown,
                &runtime,
                Some(previous),
                &mut interactions,
                InteractionKeyMode::Direct,
            )),
        )
        .await;
        let app = match outcome {
            Ok(result) => result.unwrap(),
            Err(_) => panic!("the launch drain never left the TUI loop"),
        };
        quit.await.unwrap();
        drop(event_keepalive);

        let started = indexed_run_ids(&runtime)
            .difference(&runs_before)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            started.len(),
            1,
            "one launch must start exactly the one queued successor"
        );
        let record = runtime
            .state_store
            .index
            .run_record(started[0].parse::<RunId>().unwrap())
            .unwrap()
            .expect("the launch drain must start the run the queued successor reserved");
        assert_eq!(record.session_id, session_id);
        assert_eq!(record.status, "done");
        let trace = std::fs::read_to_string(&record.trace_path).unwrap();
        assert!(
            trace.contains("resume delivery"),
            "the drained run must carry the queued prompt: {trace}"
        );
        let page = runtime
            .message_service
            .list(&session, MessagePageQuery::latest(8))
            .await
            .unwrap();
        let delivered = page
            .messages
            .iter()
            .find(|message| message.id == queued.id)
            .unwrap();
        assert_eq!(delivered.status, MessageStatus::ClaimedSuccessor);
        assert_eq!(
            delivered.target_run_id.map(|id| id.to_string()),
            Some(started[0].clone())
        );
        assert!(
            app.state.message_error.is_none(),
            "{:?}",
            app.state.message_error
        );
    }

    #[test]
    fn controller_resolves_plan_approval_and_tool_rejection_feedback() {
        let approval_id = CallId::new();
        let (respond_to, mut plan_rx) = oneshot::channel();
        let plan = TaskPlan {
            goal: "Ship plan mode".to_string(),
            steps: vec![PlanStep {
                id: "s1".to_string(),
                title: "Wire providers".to_string(),
                done: false,
            }],
            current_step: 0,
        };
        let request = TerminalInteractionRequest::PlanApproval {
            request: PlanApprovalRequest {
                approval_id,
                plan: plan.clone(),
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: PlanApprovalAction::shared_plan_actions(),
            },
            respond_to,
        };
        let mut state = TuiState {
            run_lifecycle: RunLifecycle::Running,
            ..TuiState::default()
        };
        let mut controller = InteractionController::default();
        controller.offer_request(request, &mut state);
        controller.observe_update(
            &RunViewUpdate::PlanApprovalNeeded {
                approval_id,
                plan,
                offered_modes: vec![ApprovalPolicy::Ask, ApprovalPolicy::Auto],
                actions: PlanApprovalAction::shared_plan_actions(),
            },
            &mut state,
        );
        assert!(matches!(
            state.modal,
            Some(InteractionModalView::PlanApproval {
                approval_id: current,
                ..
            }) if current == approval_id
        ));
        arm_controller(&mut controller);
        reduce(&mut state, TuiAction::StartPlanFeedback { approval_id });
        for ch in "check edge cases".chars() {
            reduce(&mut state, TuiAction::InsertChar(ch));
        }
        reduce(&mut state, TuiAction::StopPlanFeedback { approval_id });
        let effect = reduce(
            &mut state,
            TuiAction::ResolvePlanApproval {
                approval_id,
                action: PlanApprovalAction::Revise,
                policy: None,
            },
        )
        .pop()
        .unwrap();
        let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
            panic!("expected plan dispatch effect");
        };
        controller.resolve(&action);
        assert_eq!(
            plan_rx.try_recv().unwrap(),
            PlanApprovalDecision::Revise(Some(PlanApprovalFeedback {
                feedback: Some("check edge cases".to_string()),
                step_comments: Vec::new(),
            }))
        );

        let call_id = CallId::new();
        let (tool_req, mut tool_rx) = approval_request(call_id);
        controller.offer_request(tool_req, &mut state);
        controller.offer_view(approval_view(call_id), &mut state);
        arm_controller(&mut controller);
        reduce(&mut state, TuiAction::StartApprovalFeedback { call_id });
        for ch in "unsafe write".chars() {
            reduce(&mut state, TuiAction::InsertChar(ch));
        }
        let effect = reduce(&mut state, TuiAction::RejectInteraction { call_id })
            .pop()
            .unwrap();
        let crate::tui::effect::TuiEffect::Dispatch(action) = effect else {
            panic!("expected rejection dispatch effect");
        };
        controller.resolve(&action);
        let resolution = tool_rx.try_recv().unwrap();
        assert_eq!(resolution.decision, ApprovalDecision::Reject);
        assert_eq!(resolution.feedback.as_deref(), Some("unsafe write"));
    }
}
