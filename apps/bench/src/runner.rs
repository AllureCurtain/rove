//! Benchmark execution through the shared runtime.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use rove_agents::validation::OperatorConstraints;
use rove_agents::{AgentActivationConfig, AgentSelector};
use rove_app_bootstrap::tool_registry_with_shell_policy;
use rove_engine::context::ContextManager;
use rove_engine::engine::{Engine, EngineConfig};
use rove_foundation::boundary::resolve_workspace_write_path;
use rove_foundation::events::{RunMeta, StreamEvent, TraceEntry, TraceLink};
use rove_foundation::execution::{ExecutionBudgetUsage, ExecutionPolicy};
use rove_foundation::root::{Workspace, WorkspaceKind};
use rove_foundation::types::{
    ApprovalDecision, ApprovalPolicy, JobId, RunId, SessionId, TerminationReason,
};
use rove_models::ModelClient;
use rove_models::fake::{FakeModelClient, FakeTurn};
use rove_state::state::artifacts::RunArtifactRecorder;
use rove_state::state::report::RunReport;
use rove_state::state::store::{RunHandle, StateStore};
use rove_state::state::trace::TraceLine;
use rove_state::task_state::{RunRequest, TaskState};
use rove_tools::shell::ShellPolicy;

use super::checks::run_check;
use super::evidence::{render_summary_md, sanitize_path_component};
use super::schema::{
    BenchmarkArtifacts, BenchmarkFile, BenchmarkOutcome, BenchmarkReport, BenchmarkResumeState,
    BenchmarkSuite, BenchmarkTask, BenchmarkTaskReport, BenchmarkTurn,
};

pub async fn load_benchmark_suite(path: impl AsRef<Path>) -> std::io::Result<BenchmarkSuite> {
    let bytes = tokio::fs::read(path).await?;
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

pub async fn run_benchmark_suite(
    suite: &BenchmarkSuite,
    output_root: impl AsRef<Path>,
    profile: &str,
) -> std::io::Result<BenchmarkReport> {
    let output_root = output_root.as_ref();
    let started_at = chrono::Utc::now().to_rfc3339();
    let run_stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let evidence_root = output_root.join(format!(
        "{}-{}-{}",
        run_stamp,
        sanitize_path_component(&suite.name),
        sanitize_path_component(profile)
    ));
    tokio::fs::create_dir_all(&evidence_root).await?;

    let mut tasks = Vec::new();
    for task in &suite.tasks {
        tasks.push(
            run_benchmark_task_with_options(task, &evidence_root, &BenchmarkRunOptions::default())
                .await?,
        );
    }

    let finished_at = chrono::Utc::now().to_rfc3339();
    let passed_count = tasks
        .iter()
        .filter(|t| t.outcome == BenchmarkOutcome::Passed)
        .count();
    let failed_count = tasks.len() - passed_count;

    let report = BenchmarkReport {
        suite: suite.name.clone(),
        profile: profile.to_string(),
        passed: failed_count == 0,
        started_at,
        finished_at,
        total_tasks: tasks.len(),
        passed_tasks: passed_count,
        failed_tasks: failed_count,
        tasks,
        evidence_root: evidence_root.clone(),
    };

    tokio::fs::write(
        evidence_root.join("metrics.json"),
        serde_json::to_string_pretty(&report).unwrap(),
    )
    .await?;
    tokio::fs::write(evidence_root.join("summary.md"), render_summary_md(&report)).await?;

    Ok(report)
}

/// Builds one `ModelClient` per engine construction. A cancel-resume task
/// builds two engines, so the factory is called once per engine rather than
/// sharing a single client across the whole task.
pub(crate) type ModelClientFactory =
    Box<dyn Fn() -> std::io::Result<Box<dyn ModelClient>> + Send + Sync>;

pub(crate) struct BenchmarkRunOptions {
    pub agent_selector: Option<AgentSelector>,
    pub workspace_agent_authorized: bool,
    pub load_workspace_instructions: bool,
    pub allow_remediation_procedures: bool,
    pub max_procedure_selections: Option<u32>,
    pub execution_policy: Option<ExecutionPolicy>,
    pub approval_policy: ApprovalPolicy,
    pub approval_decision: ApprovalDecision,
    /// Model-client factory injected by the caller. Called once per engine
    /// construction (a cancel-resume task builds two engines). `None` keeps
    /// the deterministic scripted `FakeModelClient` driven by `task.turns`.
    pub model_client_factory: Option<ModelClientFactory>,
    /// Skips the exact-match V1 assertions (expected_output_contains,
    /// expected_files content, expected_summary_contains, terminal==final)
    /// that a non-scripted model cannot deterministically satisfy. Oracle
    /// evaluation still runs on the real trace and report.
    pub capability_oracle_mode: bool,
}

impl Default for BenchmarkRunOptions {
    fn default() -> Self {
        Self {
            agent_selector: None,
            workspace_agent_authorized: false,
            load_workspace_instructions: false,
            allow_remediation_procedures: false,
            max_procedure_selections: None,
            execution_policy: None,
            approval_policy: ApprovalPolicy::Auto,
            approval_decision: ApprovalDecision::Reject,
            model_client_factory: None,
            capability_oracle_mode: false,
        }
    }
}

pub(crate) async fn run_benchmark_task_with_options(
    task: &BenchmarkTask,
    evidence_root: &Path,
    options: &BenchmarkRunOptions,
) -> std::io::Result<BenchmarkTaskReport> {
    Ok(
        run_benchmark_task_with_evidence(task, evidence_root, options)
            .await?
            .0,
    )
}

pub(crate) async fn run_benchmark_task_with_evidence(
    task: &BenchmarkTask,
    evidence_root: &Path,
    options: &BenchmarkRunOptions,
) -> std::io::Result<(BenchmarkTaskReport, Option<MergedRun>)> {
    let task_dir = evidence_root
        .join("tasks")
        .join(sanitize_path_component(&task.name));
    let workspace_root = task_dir.join("workspace");
    let state_dir = task_dir.join(".rove");
    tokio::fs::create_dir_all(&workspace_root).await?;
    tokio::fs::create_dir_all(&state_dir).await?;
    write_files(&workspace_root, &task.setup_files).await?;

    let workspace = Workspace {
        root: workspace_root.clone(),
        kind: WorkspaceKind::Task,
        state_dir: state_dir.clone(),
    };

    let max_steps = if task.max_steps > 0 {
        task.max_steps
    } else {
        rove_foundation::execution::DEFAULT_MAX_MODEL_TURNS
    };

    let (reason, output, mut steps, mut tool_calls, mut tool_failures, artifacts, resumed) =
        if let Some(cancel_after) = task.cancel_resume_after_turns {
            Box::pin(run_task_with_cancel_resume(
                task,
                &workspace,
                &state_dir,
                max_steps,
                cancel_after,
                options,
            ))
            .await?
        } else {
            let state_store = StateStore::new(&state_dir);
            state_store
                .index
                .initialize()
                .map_err(std::io::Error::other)?;

            let session_id = SessionId::new();
            let job_id = JobId::new();
            let run_id = RunId::new();
            let resume_task_state = task
                .resume_state
                .as_ref()
                .map(|rs| build_resume_state(session_id, job_id, run_id, rs));
            let run = state_store.start_run(session_id, job_id, run_id)?;
            let artifacts = artifacts_for_run(&run);
            let engine = benchmark_engine(
                &workspace,
                task.turns.iter().cloned().map(Into::into).collect(),
                max_steps,
                options,
            )?;
            let (reason, output, steps, tool_calls, tool_failures) =
                Box::pin(run_engine_collect_output(
                    &engine,
                    &state_store,
                    run,
                    task.message.clone(),
                    resume_task_state,
                    CancellationToken::new(),
                ))
                .await;
            (
                reason,
                output,
                steps,
                tool_calls,
                tool_failures,
                artifacts,
                false,
            )
        };

    let merged = merge_run_reports(
        &artifacts.run_dir,
        resumed || task.cancel_resume_after_turns.is_some(),
    )
    .await?;
    if let Some(merged) = &merged {
        steps = merged.report.steps;
        tool_calls = merged.report.tool_calls;
        tool_failures = merged.report.tool_failures;
    }
    let mut check_results = Vec::new();
    let mut failures = Vec::new();
    if task.cancel_resume_after_turns.is_some() && !resumed {
        failures.push("cancel-resume checkpoint could not be restored".into());
    }

    // Capability-oracle mode runs a real (non-scripted) model. The exact
    // content/count assertions below encode the scripted transcript and cannot
    // hold for a real agent; what the run must still produce is a completed
    // report plus trace, which the oracle layer then scores behaviourally.
    if !options.capability_oracle_mode {
        for expected in &task.expected_output_contains {
            if !output.as_deref().unwrap_or_default().contains(expected) {
                failures.push(format!("output did not contain {expected:?}"));
            }
        }
        for expected in &task.expected_files {
            let path = workspace_root.join(&expected.path);
            if !tokio::fs::try_exists(&path).await.unwrap_or(false) {
                failures.push(format!("expected file missing: {}", expected.path));
            } else if !expected.content.is_empty() {
                match tokio::fs::read_to_string(&path).await {
                    Ok(actual) if actual == expected.content => {}
                    Ok(_) => {
                        failures.push(format!("expected file content mismatch: {}", expected.path))
                    }
                    Err(error) => failures.push(format!(
                        "failed to read expected file {}: {error}",
                        expected.path
                    )),
                }
            }
        }
        if !task.expected_summary_contains.is_empty() {
            match tokio::fs::read_to_string(&artifacts.task_state_json).await {
                Ok(state_content) => {
                    for expected in &task.expected_summary_contains {
                        if !state_content.contains(expected) {
                            failures.push(format!(
                                "task_state did not contain expected summary {expected:?}"
                            ));
                        }
                    }
                }
                Err(e) => {
                    failures.push(format!("failed to read task_state for summary check: {e}"))
                }
            }
        }
        if reason != TerminationReason::Final {
            failures.push(format!("expected final termination, got {reason:?}"));
        }

        let report_value = merged
            .as_ref()
            .map(|run| serde_json::to_value(&run.report))
            .transpose()
            .map_err(std::io::Error::other)?;
        for check in &task.checks {
            let result = run_check(
                check,
                &workspace_root,
                &artifacts.run_dir,
                report_value.as_ref(),
                merged.as_ref().map(|run| run.trace.as_slice()),
            )
            .await;
            if !result.passed {
                failures.push(format!(
                    "[{}] {}: {}",
                    result.kind, result.description, result.detail
                ));
            }
            check_results.push(result);
        }
    }

    // Artifact existence is asserted in both modes — the oracle layer cannot
    // score a run whose report or trace is missing.
    for artifact in [
        &artifacts.trace_jsonl,
        &artifacts.task_state_json,
        &artifacts.report_json,
    ] {
        if !tokio::fs::try_exists(artifact).await.unwrap_or(false) {
            failures.push(format!("artifact missing: {}", artifact.display()));
        }
    }

    let task_report = BenchmarkTaskReport {
        name: task.name.clone(),
        outcome: if failures.is_empty() {
            BenchmarkOutcome::Passed
        } else {
            BenchmarkOutcome::Failed
        },
        termination_reason: format!("{reason:?}").to_lowercase(),
        steps,
        tool_calls,
        tool_failures,
        artifacts,
        output,
        check_results,
        failures,
        resumed,
        incomplete_segment_chain: merged.as_ref().is_none_or(|run| run.incomplete),
        total_usage: merged
            .as_ref()
            .map(|run| run.report.total_usage.clone())
            .unwrap_or_default(),
        budget_usage: merged
            .as_ref()
            .map(|run| run.report.execution_lifecycle.budget_usage.clone())
            .unwrap_or_default(),
    };
    Ok((task_report, merged))
}

fn build_resume_state(
    session_id: SessionId,
    job_id: JobId,
    run_id: RunId,
    rs: &BenchmarkResumeState,
) -> TaskState {
    TaskState {
        schema_version: 1,
        session_id,
        job_id,
        run_id,
        goal: rs.goal.clone(),
        step: 0,
        history: Vec::new(),
        summary: rs.summary.clone(),
        checkpoint: None,
        plan: None,
        runtime_identity: None,
        agent_profile: None,
        step_ledger: Default::default(),
        execution_lifecycle: Default::default(),
    }
}

async fn run_task_with_cancel_resume(
    task: &BenchmarkTask,
    workspace: &Workspace,
    state_dir: &Path,
    max_steps: u32,
    cancel_after_turns: usize,
    options: &BenchmarkRunOptions,
) -> std::io::Result<(
    TerminationReason,
    Option<String>,
    u32,
    u32,
    u32,
    BenchmarkArtifacts,
    bool,
)> {
    let mut turns_1: Vec<FakeTurn> = task.turns.iter().cloned().map(Into::into).collect();
    let mut split_at = cancel_after_turns
        .max(1)
        .min(turns_1.len().saturating_sub(1));
    while split_at > 1 {
        if matches!(turns_1[split_at - 1], FakeTurn::Text(_)) {
            split_at -= 1;
        } else {
            break;
        }
    }
    let turns_2 = turns_1.split_off(split_at);

    let cancel_token = CancellationToken::new();
    let state_store = StateStore::new(state_dir);
    state_store
        .index
        .initialize()
        .map_err(std::io::Error::other)?;
    let session_id = SessionId::new();
    let job_id = JobId::new();
    let run_id_1 = RunId::new();
    let run1 = state_store.start_run(session_id, job_id, run_id_1)?;
    let run_dir_1 = run1.run_dir.clone();

    let engine1 = benchmark_engine(workspace, turns_1, max_steps, options)?;
    let req1 = run1.request(task.message.clone(), Vec::new(), None);
    let RunHandle {
        session_id: s1,
        job_id: j1,
        run_id: r1,
        run_dir: _,
        trace_writer: tw1,
        ..
    } = &run1;
    let mut rec1 = RunArtifactRecorder::new(
        *s1,
        *j1,
        *r1,
        task.message.clone(),
        None,
        Some(engine1.runtime_identity()),
    );
    let mut stream1 =
        std::pin::pin!(engine1.run_with_cancel(req1, Some(tw1.clone()), cancel_token.clone()));
    rec1.set_runtime_identity(stream1.runtime_identity().clone());
    rec1.set_agent_profile(stream1.agent_profile().cloned());
    let mut llm_count = 0u32;
    let mut cancel_after_tool = false;
    while let Some(event) = stream1.next().await {
        rec1.record_event(&event, &state_store).await;
        match &event {
            StreamEvent::LlmMessage { tool_calls, .. } => {
                llm_count += 1;
                if llm_count >= split_at as u32 {
                    if tool_calls.is_empty() {
                        cancel_token.cancel();
                    } else {
                        cancel_after_tool = true;
                    }
                }
            }
            StreamEvent::ToolCallFailed { .. } if cancel_after_tool => {
                cancel_token.cancel();
            }
            StreamEvent::ToolCallCompleted { .. } if cancel_after_tool => {
                cancel_token.cancel();
            }
            _ => {}
        }
    }
    if tw1.has_failed() {
        return Err(std::io::Error::other("Run trace could not be persisted"));
    }
    rec1.finalize(&state_store, workspace, engine1.model_id(), &run_dir_1)
        .await?;

    let Some((run2, saved)) = start_resumed_run(&state_store, &run1).await? else {
        // The first segment can already have mutated the workspace. Keep
        // its evidence for aggregation and stop before building a new engine.
        return Ok((
            TerminationReason::Error,
            None,
            llm_count,
            0,
            0,
            artifacts_for_run(&run1),
            false,
        ));
    };
    let run_dir_2 = run2.run_dir.clone();
    let engine2 = benchmark_engine(workspace, turns_2, max_steps, options)?;
    let saved_for_recorder = saved.clone();
    let req2 = run2.request(task.message.clone(), Vec::new(), Some(saved));
    let RunHandle {
        session_id: s2,
        job_id: j2,
        run_id: r2,
        run_dir: rd2,
        trace_writer: tw2,
        ..
    } = &run2;
    let mut rec2 = RunArtifactRecorder::new(
        *s2,
        *j2,
        *r2,
        task.message.clone(),
        Some(&saved_for_recorder),
        Some(engine2.runtime_identity()),
    );
    let mut stream2 = std::pin::pin!(engine2.resume_with_cancel(
        req2,
        Some(tw2.clone()),
        CancellationToken::new()
    ));
    rec2.set_runtime_identity(stream2.runtime_identity().clone());
    rec2.set_agent_profile(stream2.agent_profile().cloned());
    let mut reason = TerminationReason::Error;
    let mut output = None;
    let mut total_steps = 0u32;
    let mut total_tc = 0u32;
    let mut total_tf = 0u32;
    while let Some(event) = stream2.next().await {
        rec2.record_event(&event, &state_store).await;
        match &event {
            StreamEvent::LlmMessage { .. } => total_steps += 1,
            StreamEvent::ToolCallStarted { .. } => total_tc += 1,
            StreamEvent::ToolCallFailed { .. } => total_tf += 1,
            StreamEvent::RunCompleted {
                reason: event_reason,
                output: event_output,
            } => {
                reason = event_reason.clone();
                output = event_output.clone();
            }
            _ => {}
        }
    }
    if tw2.has_failed() {
        return Err(std::io::Error::other("Run trace could not be persisted"));
    }
    rec2.finalize(&state_store, workspace, engine2.model_id(), rd2)
        .await?;

    Ok((
        reason,
        output,
        total_steps,
        total_tc,
        total_tf,
        artifacts_for_run_dir(&run_dir_2),
        true,
    ))
}

async fn start_resumed_run(
    store: &StateStore,
    previous: &RunHandle,
) -> std::io::Result<Option<(RunHandle, TaskState)>> {
    let saved = match store.load_task_state(previous.run_id).await {
        Ok(state) if state.session_id == previous.session_id && state.job_id == previous.job_id => {
            state
        }
        Ok(_) => {
            tracing::warn!("cancel-resume checkpoint identity mismatch");
            return Ok(None);
        }
        Err(error) => {
            tracing::warn!(kind = ?error.kind(), "cancel-resume checkpoint load failed");
            return Ok(None);
        }
    };
    let next = store.start_run_with_resume_link(
        previous.session_id,
        previous.job_id,
        RunId::new(),
        Some(previous.run_id),
    )?;
    Ok(Some((next, saved)))
}

fn benchmark_engine(
    workspace: &Workspace,
    turns: Vec<FakeTurn>,
    max_steps: u32,
    options: &BenchmarkRunOptions,
) -> std::io::Result<Engine> {
    let model: Box<dyn ModelClient> = match &options.model_client_factory {
        Some(factory) => factory()?,
        None => Box::new(FakeModelClient::with_turns(
            "benchmark fallback response".to_string(),
            turns,
        )),
    };
    let policy = ShellPolicy {
        timeout_ms: 10_000,
        max_output_bytes: 64 * 1024,
        ..ShellPolicy::default()
    };
    let registry = tool_registry_with_shell_policy(workspace, policy);
    let mut engine = Engine::with_workspace_and_approval_decision(
        model,
        registry,
        ContextManager::new("You are the rove benchmark runner.".to_string()),
        EngineConfig::new(max_steps, false).with_max_model_turns(max_steps),
        workspace.clone(),
        options.approval_policy,
        options.approval_decision,
    );
    if let Some(policy) = options.execution_policy.clone() {
        engine = engine
            .with_execution_policy(policy)
            .map_err(std::io::Error::other)?;
    }
    if let Some(selector) = options.agent_selector.clone() {
        engine = engine
            .with_agent_activation(AgentActivationConfig {
                selector,
                workspace_source_authorized: options.workspace_agent_authorized,
                load_workspace_instructions: options.load_workspace_instructions,
                allow_remediation_procedures: options.allow_remediation_procedures,
                constraints: OperatorConstraints {
                    max_steps_cap: Some(max_steps),
                    max_model_turns_cap: options
                        .execution_policy
                        .as_ref()
                        .map_or(Some(max_steps), |policy| policy.budgets.max_model_turns),
                    max_tool_calls_cap: options
                        .execution_policy
                        .as_ref()
                        .and_then(|policy| policy.budgets.max_tool_calls),
                    max_procedure_selections_cap: options.max_procedure_selections,
                    ..OperatorConstraints::unconstrained()
                },
                context_tokens: Some(32_000),
            })
            .map_err(std::io::Error::other)?;
    }
    Ok(engine)
}

async fn run_engine_collect_output(
    engine: &Engine,
    state_store: &StateStore,
    run: RunHandle,
    message: String,
    resume_state: Option<TaskState>,
    cancel_token: CancellationToken,
) -> (TerminationReason, Option<String>, u32, u32, u32) {
    let RunHandle {
        session_id,
        job_id,
        run_id,
        run_dir,
        trace_writer,
        ..
    } = run;

    let req = RunRequest {
        content_blocks: Vec::new(),
        session_id,
        job_id,
        run_id,
        user_message: message,
        resume_state,
        start_in_plan_mode: false,
    };
    let mut recorder = RunArtifactRecorder::new(
        session_id,
        job_id,
        run_id,
        req.user_message.clone(),
        req.resume_state.as_ref(),
        Some(engine.runtime_identity()),
    );
    let mut stream =
        std::pin::pin!(engine.run_with_cancel(req, Some(trace_writer.clone()), cancel_token));
    recorder.set_runtime_identity(stream.runtime_identity().clone());
    recorder.set_agent_profile(stream.agent_profile().cloned());
    let mut reason = TerminationReason::Error;
    let mut output = None;
    let mut steps = 0u32;
    let mut tool_calls = 0u32;
    let mut tool_failures = 0u32;

    while let Some(event) = stream.next().await {
        recorder.record_event(&event, state_store).await;
        match &event {
            StreamEvent::LlmMessage { .. } => steps += 1,
            StreamEvent::ToolCallStarted { .. } => tool_calls += 1,
            StreamEvent::ToolCallFailed { .. } => tool_failures += 1,
            StreamEvent::RunCompleted {
                reason: event_reason,
                output: event_output,
            } => {
                reason = event_reason.clone();
                output = event_output.clone();
            }
            _ => {}
        }
    }
    if trace_writer.has_failed()
        || recorder
            .finalize(state_store, engine.workspace(), engine.model_id(), &run_dir)
            .await
            .is_err()
    {
        reason = TerminationReason::Error;
        output = Some("Run artifacts could not be persisted".to_owned());
    }
    (reason, output, steps, tool_calls, tool_failures)
}

fn artifacts_for_run(run: &RunHandle) -> BenchmarkArtifacts {
    artifacts_for_run_dir(&run.run_dir)
}

fn artifacts_for_run_dir(run_dir: &Path) -> BenchmarkArtifacts {
    BenchmarkArtifacts {
        run_dir: run_dir.to_path_buf(),
        trace_jsonl: run_dir.join("trace.jsonl"),
        task_state_json: run_dir.join("task_state.json"),
        report_json: run_dir.join("report.json"),
    }
}

async fn write_files(root: &Path, files: &[BenchmarkFile]) -> std::io::Result<()> {
    for file in files {
        let path = resolve_workspace_write_path(root, &file.path).map_err(std::io::Error::other)?;
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, &file.content).await?;
    }
    Ok(())
}

pub(crate) struct MergedRun {
    pub report: RunReport,
    pub trace: Vec<StreamEvent>,
    pub segment_dirs: Vec<PathBuf>,
    pub incomplete: bool,
}

pub(crate) async fn merge_run_reports(
    last_dir: &Path,
    resumed: bool,
) -> std::io::Result<Option<MergedRun>> {
    let last_report: RunReport = match tokio::fs::read(last_dir.join("report.json")).await {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let runs_dir = last_dir
        .parent()
        .ok_or_else(|| std::io::Error::other("missing runs directory"))?;
    let mut seen_runs = HashSet::new();
    let mut segments = Vec::new();
    let mut run_id = last_report.run_id;
    let mut through_seq = u64::MAX;
    let mut incomplete = false;
    let mut directory = last_dir.to_path_buf();
    'chain: loop {
        if !seen_runs.insert(run_id) {
            incomplete = true;
            break;
        }
        let contents = match tokio::fs::read(directory.join("trace.jsonl")).await {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                incomplete = true;
                break;
            }
            Err(error) => return Err(error),
        };
        let mut events = Vec::new();
        let mut predecessor = None;
        // History and links share the per-run sequence space. The optional
        // identity header occupies zero and never counts towards the cutoff.
        let mut seen_sequences = HashSet::new();
        let mut last_seq = 0;
        for bytes in contents.split(|byte| *byte == b'\n') {
            if bytes.trim_ascii().is_empty() {
                continue;
            }
            let line: TraceLine = match serde_json::from_slice(bytes) {
                Ok(line) => line,
                Err(_) => {
                    incomplete = true;
                    continue;
                }
            };
            if line.seq > through_seq {
                continue;
            }
            if let TraceEntry::Meta(RunMeta::RunIdentity {
                session_id,
                job_id,
                run_id: recorded_run,
                ..
            }) = &line.event
                && (*recorded_run != run_id
                    || *session_id != last_report.session_id
                    || *job_id != last_report.job_id)
            {
                incomplete = true;
                break 'chain;
            }
            if line.seq == 0 && !matches!(line.event, TraceEntry::Meta(_)) {
                incomplete = true;
                continue;
            }
            if line.seq != 0 && !seen_sequences.insert(line.seq) {
                continue;
            }
            last_seq = last_seq.max(line.seq);
            match line.event {
                TraceEntry::Ui(event) => events.push((line.seq, event)),
                TraceEntry::Link(TraceLink::ResumedFrom {
                    from_run,
                    through_seq,
                })
                | TraceEntry::Meta(RunMeta::RunIdentity {
                    resume_link:
                        Some(TraceLink::ResumedFrom {
                            from_run,
                            through_seq,
                        }),
                    ..
                }) => {
                    let link = (from_run, through_seq);
                    if predecessor
                        .replace(link)
                        .is_some_and(|previous| previous != link)
                    {
                        incomplete = true;
                    }
                }
                TraceEntry::History(_) | TraceEntry::Meta(_) => {}
            }
            // A predecessor may have a torn or even non-UTF-8 tail after
            // the last durable record selected by the successor.
            if seen_sequences.len() as u64 == through_seq {
                break;
            }
        }
        incomplete |= seen_sequences.len() as u64 != last_seq;
        incomplete |= (through_seq != u64::MAX && last_seq < through_seq) || events.is_empty();
        events.sort_unstable_by_key(|(seq, _)| *seq);
        segments.push((directory, events));
        match predecessor {
            Some((from_run, seq)) => {
                directory = runs_dir.join(from_run.to_string());
                run_id = from_run;
                through_seq = seq;
            }
            None => {
                incomplete |= resumed && segments.len() == 1;
                break;
            }
        }
    }

    if segments.is_empty() {
        return Ok(Some(MergedRun {
            report: last_report,
            trace: Vec::new(),
            segment_dirs: vec![last_dir.to_path_buf()],
            incomplete: true,
        }));
    }
    let mut report = last_report;
    report.steps = 0;
    report.total_usage = Default::default();
    report.tool_calls = 0;
    report.tool_failures = 0;
    report.tool_mutations.clear();
    let mut budget = ExecutionBudgetUsage::default();

    let mut trace = Vec::new();
    let mut segment_dirs = Vec::new();
    for (dir, events) in segments.into_iter().rev() {
        segment_dirs.push(dir);
        let mut segment = ExecutionBudgetUsage::default();
        let mut saw_budget = false;
        let mut started_tools = 0u32;
        let is_successor = segment_dirs.len() > 1;
        for (_, event) in events {
            segment.observe_model_usage(&event);
            if matches!(event, StreamEvent::LlmMessage { .. }) {
                report.steps = report.steps.saturating_add(1);
            }
            observe_benchmark_tools(&event, &mut started_tools, &mut report);
            if let StreamEvent::ExecutionBudgetUpdated { snapshot, .. } = &event {
                saw_budget = true;
                // The snapshot covers preceding events only. Later observations
                // are added until another cumulative snapshot supersedes them.
                let baseline = snapshot.segment_baseline.as_ref();
                let current = &snapshot.consumed;
                let empty = ExecutionBudgetUsage::default();
                if is_successor {
                    incomplete |= baseline.is_none() && budget != empty;
                } else {
                    // A nonempty baseline at the apparent root proves that
                    // an earlier segment is missing, even in a multi-hop chain.
                    incomplete |= baseline.is_some_and(|prior| prior != &empty);
                }
                let baseline = baseline.unwrap_or(if is_successor { &budget } else { &empty });
                segment.reconcile_segment(current, baseline);
            }
            trace.push(event);
        }
        incomplete |= !saw_budget;
        // Reservations can precede ToolCallStarted, including nested calls.
        segment.tool_calls = segment.tool_calls.max(started_tools);
        macro_rules! add_segment {
            ($($field:ident),+ $(,)?) => {$(
                budget.$field = budget.$field.saturating_add(segment.$field);
            )+};
        }
        add_segment!(
            step_attempts,
            model_turns,
            tool_calls,
            plan_revisions,
            model_repairs,
            planner_turns,
            evaluator_turns,
            replanner_turns,
            finalization_turns,
            wall_time_ms,
            active_execution_ms,
            user_wait_ms,
            offline_gap_ms,
            model_attempts,
            compaction_turns,
            subagent_turns,
            requested_tool_calls,
            dispatched_tool_calls,
            skipped_tool_calls,
            succeeded_tool_calls,
            failed_tool_calls,
            cost_microunits,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens,
            cache_creation_tokens
        );
        budget.cost_unknown |= segment.cost_unknown;
        budget.usage_incomplete |= segment.usage_incomplete;
        budget.plan_steps = segment.plan_steps;
    }
    report.total_usage = budget.token_usage();
    report.tool_calls = budget.tool_calls;
    report.execution_lifecycle.budget_usage = budget;
    Ok(Some(MergedRun {
        report,
        trace,
        segment_dirs,
        incomplete,
    }))
}

fn observe_benchmark_tools(event: &StreamEvent, started_tools: &mut u32, report: &mut RunReport) {
    match event {
        StreamEvent::ToolCallStarted { .. } => {
            *started_tools = started_tools.saturating_add(1);
        }
        StreamEvent::ToolCallFailed { .. } => {
            report.tool_failures = report.tool_failures.saturating_add(1);
        }
        StreamEvent::ToolCallCompleted { result, .. } => {
            report
                .tool_mutations
                .extend(result.mutations.iter().cloned());
        }
        StreamEvent::SubagentEvent { event, .. } => {
            observe_benchmark_tools(event, started_tools, report)
        }
        _ => {}
    }
}

impl From<BenchmarkTurn> for FakeTurn {
    fn from(turn: BenchmarkTurn) -> Self {
        match turn {
            BenchmarkTurn::Text { text } => FakeTurn::Text(text),
            BenchmarkTurn::ToolUse { id, name, args } => FakeTurn::ToolUse { id, name, args },
            BenchmarkTurn::ToolBatch { calls } => FakeTurn::ToolBatch(
                calls
                    .into_iter()
                    .map(|call| (call.id, call.name, call.args))
                    .collect(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_foundation::execution::{ExecutionBudgetSnapshot, ExecutionPhase};
    use rove_models::Usage;

    fn trace_line(seq: u64, event: TraceEntry) -> String {
        serde_json::to_string(&TraceLine {
            ts: "2026-12-31T00:00:00Z".into(),
            seq,
            event,
        })
        .unwrap()
    }

    fn budget_event(consumed: ExecutionBudgetUsage, baseline: ExecutionBudgetUsage) -> TraceEntry {
        TraceEntry::Ui(StreamEvent::ExecutionBudgetUpdated {
            phase: ExecutionPhase::Run,
            snapshot: Box::new(ExecutionBudgetSnapshot {
                consumed,
                segment_baseline: Some(baseline),
                ..Default::default()
            }),
        })
    }

    #[tokio::test]
    async fn missing_or_foreign_checkpoint_never_starts_a_replacement_run() {
        let temp = tempfile::tempdir().unwrap();
        let store = StateStore::new(temp.path());
        store.index.initialize().unwrap();
        let previous = store
            .start_run(SessionId::new(), JobId::new(), RunId::new())
            .unwrap();
        assert!(
            start_resumed_run(&store, &previous)
                .await
                .unwrap()
                .is_none()
        );
        let foreign = build_resume_state(
            previous.session_id,
            JobId::new(),
            previous.run_id,
            &BenchmarkResumeState::default(),
        );
        store.write_task_state(&foreign).await.unwrap();
        assert!(
            start_resumed_run(&store, &previous)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            std::fs::read_dir(previous.run_dir.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn missing_sequence_or_unlinked_inherited_usage_marks_evidence_incomplete() {
        let temp = tempfile::tempdir().unwrap();
        let report = RunReport::new(
            SessionId::new(),
            JobId::new(),
            RunId::new(),
            temp.path().to_path_buf(),
            WorkspaceKind::Folder,
            "fake".into(),
            TerminationReason::Final,
        );
        std::fs::write(
            temp.path().join("report.json"),
            serde_json::to_vec(&report).unwrap(),
        )
        .unwrap();
        let prior = ExecutionBudgetUsage {
            model_turns: 1,
            ..Default::default()
        };
        for (seq, baseline) in [(2, ExecutionBudgetUsage::default()), (1, prior)] {
            let current = ExecutionBudgetUsage {
                model_turns: baseline.model_turns + 1,
                ..Default::default()
            };
            let trace = trace_line(seq, budget_event(current, baseline));
            std::fs::write(temp.path().join("trace.jsonl"), trace).unwrap();
            let merged = merge_run_reports(temp.path(), false)
                .await
                .unwrap()
                .unwrap();
            assert!(merged.incomplete, "sequence {seq}");
            assert_eq!(
                merged.report.execution_lifecycle.budget_usage.model_turns,
                1
            );
        }
    }

    #[tokio::test]
    async fn resumes_three_segments_at_their_cutoffs_without_rewriting_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let session = SessionId::new();
        let job = JobId::new();
        let mut predecessor = None;
        let mut baseline = ExecutionBudgetUsage::default();
        let mut original_evidence = Vec::new();
        for segment in 1..=3 {
            let run = RunId::new();
            let dir = temp.path().join(run.to_string());
            std::fs::create_dir(&dir).unwrap();
            let report = RunReport::new(
                session,
                job,
                run,
                temp.path().to_path_buf(),
                WorkspaceKind::Folder,
                "fake".into(),
                TerminationReason::Final,
            );
            let report_bytes = serde_json::to_vec(&report).unwrap();
            let mut lines = Vec::new();
            if let Some(from_run) = predecessor {
                lines.push(trace_line(
                    1,
                    TraceEntry::Link(TraceLink::ResumedFrom {
                        from_run,
                        through_seq: 4,
                    }),
                ));
            } else {
                lines.push(trace_line(
                    1,
                    TraceEntry::Ui(StreamEvent::RunStarted {
                        run_id: run,
                        job_id: job,
                        user_message: "start".into(),
                        content_blocks: Vec::new(),
                    }),
                ));
            }
            let message = trace_line(
                2,
                TraceEntry::Ui(StreamEvent::LlmMessage {
                    full: format!("segment {segment}"),
                    usage: Usage {
                        prompt_tokens: 10,
                        completion_tokens: 4,
                        total_tokens: 14,
                        cached_tokens: 3,
                        cache_creation_tokens: 2,
                    },
                    tool_calls: vec![],
                    assistant_turn: None,
                    aborted: false,
                }),
            );
            lines.extend([message.clone(), message]);
            let consumed = ExecutionBudgetUsage {
                model_turns: segment,
                tool_calls: segment * 2,
                wall_time_ms: u64::from(segment) * 125,
                cost_microunits: u64::from(segment) * 5,
                prompt_tokens: u64::from(segment) * 13,
                completion_tokens: u64::from(segment) * 4,
                total_tokens: u64::from(segment) * 17,
                cached_tokens: u64::from(segment) * 3,
                cache_creation_tokens: segment * 2,
                ..Default::default()
            };
            lines.push(trace_line(
                3,
                budget_event(consumed.clone(), baseline.clone()),
            ));
            lines.push(trace_line(
                4,
                TraceEntry::Ui(StreamEvent::ToolCallStarted {
                    call_id: rove_foundation::types::CallId::new(),
                    hook: None,
                    tool_use_id: None,
                    name: "read_file".into(),
                    args: serde_json::json!({}),
                }),
            ));
            if segment == 3 {
                // A crash after a model message and before the next budget
                // snapshot preserves the observed tail over planner usage.
                lines.push(trace_line(
                    5,
                    TraceEntry::Ui(StreamEvent::LlmMessage {
                        full: "tail".into(),
                        usage: Usage {
                            prompt_tokens: 5,
                            total_tokens: 5,
                            ..Usage::default()
                        },
                        tool_calls: vec![],
                        assistant_turn: None,
                        aborted: false,
                    }),
                ));
            }
            if segment < 3 {
                lines.push(trace_line(
                    5,
                    budget_event(
                        ExecutionBudgetUsage {
                            model_turns: 1000,
                            ..Default::default()
                        },
                        baseline,
                    ),
                ));
            }
            baseline = consumed;
            predecessor = Some(run);
            let mut trace = lines.join("\n").into_bytes();
            if segment < 3 {
                // A crash can split a UTF-8 code point beyond the resume cutoff.
                trace.extend_from_slice(b"\n{\"ts\":\"\xe4");
            }
            std::fs::write(dir.join("report.json"), &report_bytes).unwrap();
            std::fs::write(dir.join("trace.jsonl"), &trace).unwrap();
            original_evidence.push((dir, report_bytes, trace));
        }
        let last_dir = &original_evidence[2].0;
        let merged = merge_run_reports(last_dir, true).await.unwrap().unwrap();
        assert!(!merged.incomplete);
        assert_eq!(
            merged.segment_dirs,
            original_evidence
                .iter()
                .map(|(dir, _, _)| dir.clone())
                .collect::<Vec<_>>()
        );
        assert_eq!(merged.report.steps, 4);
        assert_eq!(
            merged.report.total_usage,
            Usage {
                prompt_tokens: 44,
                completion_tokens: 12,
                total_tokens: 56,
                cached_tokens: 9,
                cache_creation_tokens: 6,
            }
        );
        let usage = merged.report.execution_lifecycle.budget_usage;
        assert_eq!(usage.model_turns, 4);
        assert_eq!(usage.tool_calls, 6);
        assert_eq!(usage.wall_time_ms, 375);
        assert_eq!(usage.cost_microunits, 15);
        for (dir, report, trace) in &original_evidence {
            assert_eq!(&std::fs::read(dir.join("report.json")).unwrap(), report);
            assert_eq!(&std::fs::read(dir.join("trace.jsonl")).unwrap(), trace);
        }
        std::fs::remove_file(original_evidence[0].0.join("trace.jsonl")).unwrap();
        let partial = merge_run_reports(last_dir, true).await.unwrap().unwrap();
        assert!(partial.incomplete);
        assert_eq!(partial.report.total_usage.prompt_tokens, 31);
    }
}
