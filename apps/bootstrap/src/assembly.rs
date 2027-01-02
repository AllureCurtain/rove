//! Shared normal and read-only Review Engine assembly.

use std::sync::Arc;

use rove_agents::{AgentActivationConfig, AgentSelector};
use rove_core::{Tool, ToolRegistry};
use rove_engine::context::{ContextBudget, ContextManager};
use rove_engine::engine::{
    Engine, EngineConfig, EngineEnvironmentOptions, ProviderRetryPolicy, SilentTurnRecoveryPolicy,
};
use rove_foundation::environment::{
    ExecutionEnvironment, LocalExecutionEnvironment, default_environment,
};
use rove_foundation::execution::ExecutionPolicy;
use rove_foundation::root::Workspace;
use rove_foundation::runtime_identity::RunModelSnapshot;
use rove_foundation::types::{
    ApprovalDecision, ApprovalPolicy, PlanApprovalProvider, ToolApprovalProvider, UserInputProvider,
};
use rove_models::ModelClient;
use rove_review::ReviewSubmissionStore;
use rove_review::{ReviewTargetSnapshot, resolve_external_state_root};
use rove_tools::hooks::HookRegistry;

use crate::config::AppConfig;
use crate::project_trust::CAP_WORKSPACE_INSTRUCTIONS;
use crate::registry::review_tool_registry;
use crate::registry::{register_extra_tools, tool_registry_for_config_with_environment};

/// Options shared by first-party CLI/API engine construction.
pub struct EngineOptions<'a> {
    pub model: Box<dyn ModelClient>,
    pub workspace: &'a Workspace,
    pub config: &'a AppConfig,
    pub max_steps: u32,
    /// Request-scoped selector override. Product/API callers use this instead
    /// of mutating the persisted application configuration.
    pub agent_selector: Option<String>,
    pub approval_policy: ApprovalPolicy,
    pub input_provider: Option<Arc<dyn UserInputProvider>>,
    pub approval_provider: Option<Arc<dyn ToolApprovalProvider>>,
    pub plan_approval_provider: Option<Arc<dyn PlanApprovalProvider>>,
    pub environment: Option<Arc<dyn ExecutionEnvironment>>,
    pub run_model_snapshot: Option<RunModelSnapshot>,
}

/// Build the shared first-party Engine used by CLI and API.
pub async fn build_engine(options: EngineOptions<'_>) -> anyhow::Result<Engine> {
    build_engine_with_extra_tools(options, Vec::new()).await
}

/// Build the same Engine with host-owned tools added to the ordinary registry.
/// Existing callers retain the empty-tool behavior through [`build_engine`].
pub async fn build_engine_with_extra_tools(
    mut options: EngineOptions<'_>,
    extra_tools: Vec<Box<dyn Tool>>,
) -> anyhow::Result<Engine> {
    let environment = options
        .environment
        .clone()
        .unwrap_or_else(|| default_environment(options.workspace));
    let mut registry = tool_registry_for_config_with_environment(
        options.workspace,
        options.config,
        environment.clone(),
    )
    .await?;
    register_extra_tools(&mut registry, extra_tools);
    options.environment = Some(environment);
    build_engine_with_registry(options, registry)
}

/// Build a product Engine when the caller already assembled a registry.
pub fn build_engine_with_registry(
    options: EngineOptions<'_>,
    registry: ToolRegistry,
) -> anyhow::Result<Engine> {
    let context_manager = ContextManager::with_token_budget(
        options.config.load_system_prompt(),
        ContextBudget {
            soft_limit_tokens: options.config.runtime.context_soft_limit_tokens,
            hard_limit_tokens: options.config.runtime.context_hard_limit_tokens,
            reserved_tokens: options.config.runtime.context_reserved_tokens,
        },
    );

    let environment = options
        .environment
        .unwrap_or_else(|| default_environment(options.workspace));
    let checkpoints = if environment.identity().adapter == "local" {
        workspace_checkpoint_store(options.config, options.workspace)?
    } else {
        None
    };
    let execution_policy = options
        .config
        .runtime
        .execution
        .resolve_policy(options.max_steps);
    let plan_enabled =
        execution_policy.strategy == rove_foundation::execution::ExecutionStrategy::PlanReact;
    let selector_text = options
        .agent_selector
        .as_deref()
        .unwrap_or(&options.config.runtime.agent.selector);
    let selector = AgentSelector::parse(selector_text).map_err(anyhow::Error::new)?;
    let context_tokens = u32::try_from(options.config.runtime.context_hard_limit_tokens).ok();
    let agent_activation = AgentActivationConfig {
        selector,
        workspace_source_authorized: options
            .config
            .project_capability_allowed(CAP_WORKSPACE_INSTRUCTIONS),
        load_workspace_instructions: options.config.runtime.agent.workspace_instructions,
        allow_remediation_procedures: options.config.runtime.agent.allow_remediation_procedures,
        constraints: rove_agents::validation::OperatorConstraints {
            max_steps_cap: Some(options.max_steps),
            max_model_turns_cap: execution_policy.budgets.max_model_turns,
            max_tool_calls_cap: execution_policy.budgets.max_tool_calls,
            max_procedure_selections_cap: Some(
                options.config.runtime.agent.max_procedure_selections,
            ),
            ..rove_agents::validation::OperatorConstraints::unconstrained()
        },
        context_tokens,
    };

    let mut hooks = HookRegistry::with_default_post_run_hooks();
    if options
        .config
        .project_capability_allowed(crate::project_trust::CAP_HOOKS_EXTENSIONS)
    {
        hooks = hooks.with_commands(options.config.hooks.clone())?;
    }

    let mut engine = Engine::with_workspace_and_approval_decision_and_environment(
        options.model,
        registry,
        context_manager,
        EngineConfig {
            max_steps: options.max_steps,
            plan_enabled,
            // Configured dimensions overlay the deterministic projection, so an
            // unconfigured deployment keeps its existing behavior exactly.
            execution_policy: Some(execution_policy),
            // Recovery is a runtime behavior: configured retry dimensions
            // overlay the runtime default policy.
            provider_retry: options.config.runtime.recovery.retry_policy(),
            silent_turn_recovery: options.config.runtime.recovery.silent_turn_policy(),
        },
        options.workspace.clone(),
        EngineEnvironmentOptions {
            approval_policy: options.approval_policy,
            approval_decision: ApprovalDecision::Reject,
            environment,
        },
    )
    .with_hooks(hooks)
    .with_planner_prompt(options.config.load_planner_prompt())
    .with_memory_paths(options.config.memory_paths())
    .with_model_compaction(
        options.config.runtime.model_compaction_enabled,
        options.config.runtime.compaction_failure_threshold,
    )
    .with_run_model_snapshot(options.run_model_snapshot)
    .with_agent_activation(agent_activation)
    .map_err(anyhow::Error::new)?;

    if let Some(input_provider) = options.input_provider {
        engine = engine.with_input_provider(input_provider);
    }
    if let Some(checkpoints) = checkpoints {
        engine = engine.with_workspace_checkpoints(checkpoints);
    }
    if let Some(approval_provider) = options.approval_provider {
        let provider = if let Some(store) =
            crate::approval_rules::ApprovalRuleStore::for_config(options.config)?
        {
            Arc::new(crate::approval_rules::RuleApprovalProvider {
                store,
                inner: approval_provider,
            }) as Arc<dyn ToolApprovalProvider>
        } else {
            approval_provider
        };
        engine = engine.with_approval_provider(provider);
    }
    if let Some(plan_approval_provider) = options.plan_approval_provider {
        engine = engine.with_plan_approval_provider(plan_approval_provider);
    }

    Ok(engine)
}

pub fn workspace_checkpoint_store(
    config: &AppConfig,
    workspace: &Workspace,
) -> anyhow::Result<Option<rove_state::state::workspace_checkpoints::WorkspaceCheckpointStore>> {
    let Some(roots) = &config.user_state_roots else {
        return Ok(None);
    };
    let layout = roots.workspace_layout(&workspace.root);
    layout.ensure()?;
    Ok(Some(
        rove_state::state::workspace_checkpoints::WorkspaceCheckpointStore::new(
            workspace,
            layout.workspace_dir.join("workspace-checkpoints"),
        ),
    ))
}

/// Options identifying one Review run's engine.
///
/// Grouping them keeps the Review profile explicit at the call site: a Review
/// engine is assembled from an immutable target snapshot, an external state
/// root, and the same configured recovery budget as any other run.
pub struct ReviewEngineOptions<'a> {
    pub snapshot: Arc<ReviewTargetSnapshot>,
    pub review_id: String,
    pub state_root: Option<&'a std::path::Path>,
    pub run_model_snapshot: Option<RunModelSnapshot>,
    /// The configured model-call retry budget, resolved by the caller so a
    /// Review run does not silently fall back to the runtime default.
    pub provider_retry: ProviderRetryPolicy,
    /// The configured silent-turn recovery budget. A Review run's model text is
    /// always redacted, so its turns are never detected as silent; the field is
    /// carried so Review does not silently run a different recovery policy.
    pub silent_turn_recovery: SilentTurnRecoveryPolicy,
    pub max_steps: u32,
}

/// Build the shared Engine under the hard read-only Review profile. The target
/// snapshot is supplied by the caller and every registered read tool closes
/// over it; the live workspace is never used as a model-read authority.
pub fn build_review_engine(
    model: Box<dyn ModelClient>,
    workspace: &Workspace,
    options: ReviewEngineOptions<'_>,
) -> anyhow::Result<(Engine, ReviewSubmissionStore)> {
    let ReviewEngineOptions {
        snapshot,
        review_id,
        state_root,
        run_model_snapshot,
        provider_retry,
        silent_turn_recovery,
        max_steps,
    } = options;
    let external_state =
        resolve_external_state_root(workspace, state_root).map_err(anyhow::Error::new)?;
    let mut review_workspace = workspace.clone();
    review_workspace.state_dir = external_state;
    let (registry, submission_store) = review_tool_registry(snapshot, review_id);
    let context = ContextManager::with_token_budget(
        "You are Rove's hard read-only code review agent. Analyze only the immutable target snapshot. Use the review tools, submit one complete bounded finding set, and never claim that unchecked files were inspected.".to_string(),
        ContextBudget {
            soft_limit_tokens: 12_000,
            hard_limit_tokens: 16_000,
            reserved_tokens: 2_000,
        },
    );
    let environment: Arc<dyn ExecutionEnvironment> =
        Arc::new(LocalExecutionEnvironment::read_only(&review_workspace));
    let engine = Engine::with_workspace_and_approval_decision_and_environment(
        model,
        registry,
        context,
        EngineConfig {
            max_steps: max_steps.clamp(1, 256),
            plan_enabled: false,
            execution_policy: Some(ExecutionPolicy::react_with_model_turns(
                max_steps.clamp(1, 256),
            )),
            provider_retry,
            silent_turn_recovery,
        },
        review_workspace.clone(),
        EngineEnvironmentOptions {
            approval_policy: ApprovalPolicy::Never,
            approval_decision: ApprovalDecision::Reject,
            environment,
        },
    )
    .with_hooks(HookRegistry::default())
    .with_memory_paths(rove_state::memory::paths::MemoryPaths {
        session_dir: review_workspace.state_dir.join("memory").join("sessions"),
        durable_dir: review_workspace.state_dir.join("memory"),
        // Review engines are projection surfaces, not conversation runs:
        // no user memory reaches them regardless of host configuration.
        user_durable_dir: None,
        recall_limit: 0,
    })
    .with_model_compaction(false, 1)
    .with_run_model_snapshot(run_model_snapshot)
    .with_run_mode(rove_foundation::types::RunMode::Review);
    Ok((engine, submission_store))
}

#[cfg(test)]
mod tests {
    use rove_agents::AgentActivationError;
    use rove_core::ToolRegistry;
    use rove_foundation::root::Workspace;
    use rove_foundation::types::ApprovalPolicy;
    use rove_models::fake::FakeModelClient;

    use crate::{AppConfig, ProjectActivationState};

    use super::{EngineOptions, build_engine_with_registry};

    #[test]
    fn workspace_agent_source_requires_the_independent_trust_capability() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace.root);
        config.runtime.agent.selector = "workspace:ops".to_string();
        config.source_summary.project_activation = ProjectActivationState::Restricted;
        config
            .source_summary
            .project_trust_granted_capabilities
            .clear();

        let result = build_engine_with_registry(
            EngineOptions {
                model: Box::new(FakeModelClient::new("unused".to_string())),
                workspace: &workspace,
                config: &config,
                max_steps: 2,
                agent_selector: None,
                approval_policy: ApprovalPolicy::Never,
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
                environment: None,
                run_model_snapshot: None,
            },
            ToolRegistry::new(),
        );
        let error = match result {
            Ok(_) => panic!("unauthorized workspace Agent must fail assembly"),
            Err(error) => error,
        };

        let activation_error = error
            .downcast_ref::<AgentActivationError>()
            .expect("activation error must remain downcastable through anyhow");
        assert_eq!(activation_error.code(), "workspace_source_not_authorized");
    }

    #[test]
    fn default_execution_uses_react_and_explicit_plan_react_preserves_step_budgets() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut default_config = AppConfig::default();
        default_config.rebase_to_workspace(&workspace.root);

        let default_engine = build_engine_with_registry(
            EngineOptions {
                model: Box::new(FakeModelClient::new("unused".to_string())),
                workspace: &workspace,
                config: &default_config,
                max_steps: 8,
                agent_selector: None,
                approval_policy: ApprovalPolicy::Never,
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
                environment: None,
                run_model_snapshot: None,
            },
            ToolRegistry::new(),
        )
        .unwrap();

        let default_policy = default_engine
            .runtime_identity()
            .execution_policy
            .expect("engine assembly always resolves an execution policy");
        assert_eq!(
            default_policy.strategy,
            rove_foundation::execution::ExecutionStrategy::React
        );
        assert_eq!(
            default_policy.budgets.max_model_turns,
            Some(rove_foundation::execution::DEFAULT_MAX_MODEL_TURNS)
        );
        assert_eq!(default_policy.budgets.max_step_attempts, None);

        let mut planned_config = AppConfig::default();
        planned_config.rebase_to_workspace(&workspace.root);
        planned_config.runtime.execution.strategy =
            Some(rove_foundation::execution::ExecutionStrategy::PlanReact);
        planned_config.runtime.execution.max_model_turns_per_step = Some(32);
        planned_config.runtime.execution.max_tool_calls = Some(200);

        let planned_engine = build_engine_with_registry(
            EngineOptions {
                model: Box::new(FakeModelClient::new("unused".to_string())),
                workspace: &workspace,
                config: &planned_config,
                max_steps: 8,
                agent_selector: None,
                approval_policy: ApprovalPolicy::Never,
                input_provider: None,
                approval_provider: None,
                plan_approval_provider: None,
                environment: None,
                run_model_snapshot: None,
            },
            ToolRegistry::new(),
        )
        .unwrap();

        let planned_policy = planned_engine
            .runtime_identity()
            .execution_policy
            .expect("engine assembly always resolves an execution policy");
        assert_eq!(
            planned_policy.strategy,
            rove_foundation::execution::ExecutionStrategy::PlanReact
        );
        assert_eq!(planned_policy.budgets.max_model_turns_per_step, Some(32));
        assert_eq!(planned_policy.budgets.max_tool_calls, Some(200));
        assert_eq!(
            planned_policy.budgets.max_step_attempts,
            Some(8),
            "explicit plan_react keeps the max_steps projection"
        );
    }
}
