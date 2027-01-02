//! Layered runtime configuration and operator constraints.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

use figment::Figment;
use figment::providers::{Format, Serialized, Toml};
use serde::{Deserialize, Serialize};

use rove_agents::AgentSelector;
use rove_engine::engine::{ProviderRetryPolicy, SilentTurnRecoveryPolicy};
use rove_foundation::execution::{
    EvaluatorMode, ExecutionPolicy, FinalizerPolicy, StrategySelectionSource,
};
use rove_foundation::root::WorkspaceKind;
use rove_state::memory::paths::MemoryPaths;

use crate::project_trust::{
    ProjectActivation, ProjectActivationSource, ProjectActivationState, ProjectTrustRepository,
    TRUSTED_WORKSPACES_ENV,
};
use crate::provider::ProviderProfileConfig;
use crate::user_state::{
    LEGACY_STATE_DIR, McpCatalogAuthority, UserStateRoots, WorkspaceStateLayout,
    effective_default_mcp_authority,
};

pub use rove_models::ProviderOptions;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AppConfig {
    pub runtime: RuntimeConfig,
    pub provider: ProviderConfig,
    pub tool: ToolConfig,
    pub memory: MemoryConfig,
    pub state: StateConfig,
    pub api: ApiConfig,
    pub web: WebConfig,
    pub routing: RoutingConfig,
    #[serde(default)]
    pub hooks: rove_tools::hooks::CommandHookConfig,
    #[serde(skip)]
    pub source_summary: ConfigSourceSummary,
    /// Explicit user data root injection for embedders and tests; when
    /// unset, resolution uses `ROVE_DATA_ROOT` or the platform convention.
    #[serde(skip)]
    pub data_root_override: Option<PathBuf>,
    /// Resolved once during configuration loading. All path consumers use
    /// this pinned root; they never rediscover process environment state.
    #[serde(skip)]
    pub user_state_roots: Option<UserStateRoots>,
    /// Run-pinned authoritative MCP catalog (product sessions pin the
    /// managed catalog so environment overrides cannot displace it).
    #[serde(skip)]
    pub pinned_mcp_catalog: Option<PathBuf>,
    /// Workspace-owned environment values scoped to this configuration load.
    /// Values are never serialized or exposed through `Debug`.
    #[serde(skip)]
    pub project_environment: ProjectEnvironment,
}

impl Default for AppConfig {
    fn default() -> Self {
        let mut config = Self {
            runtime: RuntimeConfig::default(),
            provider: ProviderConfig::default(),
            tool: ToolConfig::default(),
            memory: MemoryConfig::default(),
            state: StateConfig::default(),
            api: ApiConfig::default(),
            web: WebConfig::default(),
            routing: RoutingConfig::default(),
            hooks: rove_tools::hooks::CommandHookConfig::default(),
            source_summary: ConfigSourceSummary::default(),
            data_root_override: None,
            user_state_roots: None,
            pinned_mcp_catalog: None,
            project_environment: ProjectEnvironment::default(),
        };
        // In-memory defaults used by tests and ad-hoc construction include a
        // usable fake profile. Figment loading uses empty profiles so project
        // TOML maps do not merge with built-in defaults.
        ensure_default_provider_profile(&mut config.provider);
        config
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProjectEnvironment {
    values: BTreeMap<String, String>,
}

impl ProjectEnvironment {
    pub(crate) fn values(&self) -> &BTreeMap<String, String> {
        &self.values
    }
}

impl fmt::Debug for ProjectEnvironment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectEnvironment")
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RuntimeConfig {
    pub max_steps: u32,
    pub system_prompt_path: PathBuf,
    pub planner_prompt_path: PathBuf,
    pub model_compaction_enabled: bool,
    pub compaction_failure_threshold: u32,
    pub context_soft_limit_tokens: usize,
    pub context_hard_limit_tokens: usize,
    pub context_reserved_tokens: usize,
    /// Independent run and per-step limits. React resolves its own turn default.
    pub execution: ExecutionConfig,
    /// Runtime-owned Agent selection and bounded procedural context settings.
    pub agent: AgentConfig,
    /// Run recovery: model-call retry budget (and, in later rounds, silent-turn
    /// recovery). Unset fields keep the runtime defaults.
    pub recovery: RecoveryConfig,
}

/// Operator-facing Agent activation settings.
///
/// Workspace content still requires the independent Project Trust
/// `workspace_instructions` capability. Setting these fields cannot grant that
/// capability; an unauthorized request fails during Engine assembly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AgentConfig {
    /// Fully qualified `<source>:<agent-id>` selector.
    pub selector: String,
    /// Discover root and nested `AGENTS.md` files for the selected workspace.
    pub workspace_instructions: bool,
    /// Admit remediation-mode procedures after all trust/risk checks.
    pub allow_remediation_procedures: bool,
    /// Operator ceiling on selected procedures for one run.
    pub max_procedure_selections: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            selector: AgentSelector::legacy().to_string(),
            workspace_instructions: false,
            allow_remediation_procedures: false,
            max_procedure_selections: 3,
        }
    }
}

/// Operator-facing execution lifecycle configuration.
///
/// Every field is optional and defaults to "not configured", which preserves the
/// deterministic `max_steps`-derived policy. This is a bounded projection into
/// `rove_foundation::execution::ExecutionPolicy`, which remains the sole execution
/// config truth at runtime.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExecutionConfig {
    /// Execution loop strategy. Defaults to `react` when omitted; set to
    /// `plan_react` to opt back into the legacy planned loop.
    pub strategy: Option<rove_foundation::execution::ExecutionStrategy>,
    /// Bounded model evaluation for typed plan ambiguity. Rule-only by default.
    pub evaluator_mode: Option<ExecutionEvaluatorMode>,
    /// Independent finalization authority. Deterministic by default.
    pub finalizer_policy: Option<ExecutionFinalizerPolicy>,
    pub max_plan_steps: Option<u32>,
    pub max_step_attempts: Option<u32>,
    pub max_model_turns: Option<u32>,
    pub max_model_turns_per_step: Option<u32>,
    pub max_tool_calls: Option<u32>,
    pub max_tool_calls_per_step: Option<u32>,
    pub max_plan_revisions: Option<u32>,
    pub max_model_repairs: Option<u32>,
    pub max_finalization_turns: Option<u32>,
    pub max_wall_time_ms: Option<u64>,
    pub max_active_time_ms: Option<u64>,
    pub max_total_tokens: Option<u64>,
    /// Cost enforcement applies only when the active provider supplies priced
    /// usage. Configuring it never fabricates enforcement.
    pub max_cost_microunits: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionEvaluatorMode {
    RuleOnly,
    RuleFirstModelOnAmbiguity,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionFinalizerPolicy {
    Deterministic,
    ModelPreferred,
}

impl ExecutionConfig {
    /// True when no dimension has been configured, so the deterministic
    /// `max_steps` projection is used unchanged.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Resolve the runtime execution policy for a new run. Unconfigured
    /// deployments default to the shared `react` loop; setting
    /// `strategy = "plan_react"` opts back into the legacy planned loop.
    pub fn resolve_policy(&self, max_steps: u32) -> ExecutionPolicy {
        let plan_enabled =
            self.strategy == Some(rove_foundation::execution::ExecutionStrategy::PlanReact);
        self.apply_to(ExecutionPolicy::from_max_steps_and_plan_flag(
            max_steps,
            plan_enabled,
        ))
    }

    /// Apply configured dimensions on top of the deterministic policy derived
    /// from `max_steps` / `plan_enabled`.
    ///
    /// An unset field leaves the derived value in place rather than clearing it,
    /// so partial configuration cannot silently remove a budget the strategy
    /// projection established.
    pub fn apply_to(&self, mut policy: ExecutionPolicy) -> ExecutionPolicy {
        if let Some(strategy) = self.strategy
            && policy.strategy != strategy
        {
            policy.strategy = strategy;
            match strategy {
                rove_foundation::execution::ExecutionStrategy::React => {
                    policy
                        .budgets
                        .max_model_turns
                        .get_or_insert(rove_foundation::execution::DEFAULT_MAX_MODEL_TURNS);
                }
                rove_foundation::execution::ExecutionStrategy::PlanReact => {
                    policy.budgets.max_model_turns_per_step.get_or_insert(
                        rove_foundation::execution::DEFAULT_MAX_MODEL_TURNS_PER_STEP,
                    );
                }
            }
        }
        if let Some(mode) = self.evaluator_mode {
            policy.evaluator_mode = match mode {
                ExecutionEvaluatorMode::RuleOnly => EvaluatorMode::RuleOnly,
                ExecutionEvaluatorMode::RuleFirstModelOnAmbiguity => {
                    EvaluatorMode::RuleFirstModelOnAmbiguity
                }
            };
        }
        if let Some(finalizer) = self.finalizer_policy {
            policy.finalizer_policy = match finalizer {
                ExecutionFinalizerPolicy::Deterministic => FinalizerPolicy::Deterministic,
                ExecutionFinalizerPolicy::ModelPreferred => FinalizerPolicy::ModelPreferred,
            };
        }
        if !self.is_empty() {
            policy.selection_source = StrategySelectionSource::Config;
        }

        let budgets = &mut policy.budgets;
        overlay(&mut budgets.max_plan_steps, self.max_plan_steps);
        overlay(&mut budgets.max_step_attempts, self.max_step_attempts);
        overlay(&mut budgets.max_model_turns, self.max_model_turns);
        overlay(
            &mut budgets.max_model_turns_per_step,
            self.max_model_turns_per_step,
        );
        if self.max_model_turns_per_step.is_none()
            && let (Some(global), Some(per_step)) = (
                budgets.max_model_turns,
                &mut budgets.max_model_turns_per_step,
            )
        {
            *per_step = (*per_step).min(global);
        }
        overlay(&mut budgets.max_tool_calls, self.max_tool_calls);
        overlay(
            &mut budgets.max_tool_calls_per_step,
            self.max_tool_calls_per_step,
        );
        overlay(&mut budgets.max_plan_revisions, self.max_plan_revisions);
        overlay(&mut budgets.max_model_repairs, self.max_model_repairs);
        overlay(
            &mut budgets.max_finalization_turns,
            self.max_finalization_turns,
        );
        overlay(&mut budgets.max_wall_time_ms, self.max_wall_time_ms);
        overlay(&mut budgets.max_active_time_ms, self.max_active_time_ms);
        overlay(&mut budgets.max_total_tokens, self.max_total_tokens);
        overlay(&mut budgets.max_cost_microunits, self.max_cost_microunits);
        policy
    }
}

fn overlay<T: Copy>(slot: &mut Option<T>, configured: Option<T>) {
    if let Some(value) = configured {
        *slot = Some(value);
    }
}

/// Operator-facing run recovery settings.
///
/// Recovery is a runtime behavior, so the typed
/// [`rove_engine::engine::ProviderRetryPolicy`] and
/// [`rove_engine::engine::SilentTurnRecoveryPolicy`] stay the single config
/// truth and every field here only overlays them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecoveryConfig {
    pub retry: RecoveryRetryConfig,
    /// Extra model turns a single run may spend recovering a turn that ended
    /// with no visible response. `None` keeps the runtime default (`1`, so
    /// recovery is enabled); `Some(0)` disables silent-turn recovery and
    /// restores the behavior that existed before it.
    pub silent_turn_max_attempts: Option<u32>,
}

/// Model-call retry budget overlay.
///
/// Every field is optional: an unset field keeps the runtime default. Setting
/// both `*_max_attempts` to 1 disables retry entirely and restores the
/// pre-recovery behavior.
///
/// Jitter is deliberately not configurable: it only spreads retries out, and
/// keeping it out of configuration keeps this type free of floats.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RecoveryRetryConfig {
    /// Total attempts for a rate-limited call, including the first. `0` is
    /// clamped to 1, which disables retry for this class.
    pub rate_limit_max_attempts: Option<u32>,
    /// Total attempts for a transient transport failure, including the first.
    pub transient_max_attempts: Option<u32>,
    /// First backoff delay; each further retry doubles it.
    pub backoff_base_ms: Option<u64>,
    /// Ceiling for one backoff delay, and for a provider `retry_after_ms`.
    pub backoff_max_ms: Option<u64>,
}

impl RecoveryConfig {
    /// Apply configured retry dimensions on top of the runtime defaults.
    pub fn retry_policy(&self) -> ProviderRetryPolicy {
        let mut policy = ProviderRetryPolicy::default();
        let mut configured = false;
        if let Some(attempts) = self.retry.rate_limit_max_attempts {
            policy.rate_limit_max_attempts = attempts.max(1);
            configured = true;
        }
        if let Some(attempts) = self.retry.transient_max_attempts {
            policy.transient_max_attempts = attempts.max(1);
            configured = true;
        }
        if let Some(base) = self.retry.backoff_base_ms {
            // `0` would contradict the documented "first backoff delay" and only
            // behave as 1ms because the runtime re-clamps it.
            policy.backoff_base_ms = base.max(1);
            configured = true;
        }
        if let Some(max) = self.retry.backoff_max_ms {
            policy.backoff_max_ms = max.max(1);
            configured = true;
        }
        if configured {
            // A base above the ceiling is a contradiction: keep the ceiling
            // authoritative instead of producing delays longer than it.
            policy.backoff_base_ms = policy.backoff_base_ms.min(policy.backoff_max_ms);
        }
        policy
    }

    /// Resolve the silent-turn recovery budget.
    ///
    /// Unlike a retry attempt count, `0` here is meaningful: it is the
    /// documented way to turn silent-turn recovery off, so it is passed through
    /// instead of being clamped to the default.
    pub fn silent_turn_policy(&self) -> SilentTurnRecoveryPolicy {
        match self.silent_turn_max_attempts {
            Some(attempts) => SilentTurnRecoveryPolicy {
                max_attempts: attempts,
            },
            None => SilentTurnRecoveryPolicy::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProviderConfig {
    pub active: Option<String>,
    pub profiles: BTreeMap<String, ProviderProfileConfig>,
    pub fallback_profiles: Vec<String>,
    /// Default/current model id (may be overridden by active profile or CLI/env).
    pub model: String,
    pub fallback_models: Vec<String>,
    pub options: ProviderOptions,
}

fn validate_provider_options(options: &ProviderOptions, prefix: &str) -> anyhow::Result<()> {
    if options.max_tokens == Some(0) {
        anyhow::bail!("{prefix}.max_tokens must be greater than 0");
    }
    validate_finite_option(prefix, "temperature", options.temperature)?;
    validate_finite_option(prefix, "top_p", options.top_p)?;
    validate_finite_option(prefix, "frequency_penalty", options.frequency_penalty)?;
    validate_finite_option(prefix, "presence_penalty", options.presence_penalty)?;
    Ok(())
}

fn validate_finite_option(prefix: &str, field: &str, value: Option<f64>) -> anyhow::Result<()> {
    if let Some(value) = value
        && !value.is_finite()
    {
        anyhow::bail!("{prefix}.{field} must be finite");
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ToolConfig {
    pub mcp_config_path: PathBuf,
    pub shell: ShellConfig,
    pub web_fetch: rove_tools::web_fetch::WebFetchPolicy,
    pub external_acp: rove_tools::acp_client::ExternalAcpPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShellConfig {
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub inherit_environment: bool,
    pub environment_allowlist: Vec<String>,
    pub sandbox: bool,
    pub denylist: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MemoryConfig {
    pub session_dir: PathBuf,
    pub durable_dir: PathBuf,
    pub recall_limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct StateConfig {
    pub state_dir: PathBuf,
    pub sqlite_path: PathBuf,
    pub lazy_migration: bool,
    pub sqlite_busy_timeout_ms: u64,
    pub allow_external_paths: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ApiConfig {
    pub bind_addr: String,
    pub token_auth: Option<String>,
    pub unsafe_remote_without_auth: bool,
    pub cors_origins: Vec<String>,
    pub rate_limit_per_minute: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct WebConfig {
    pub api_base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct RoutingConfig {
    pub failure_threshold: u32,
    pub open_cooldown_ms: u64,
    pub retry_max_attempts: u32,
    pub retry_backoff_base_ms: u64,
    pub retry_backoff_max_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigSourceSummary {
    pub workspace_root: PathBuf,
    pub user_config_path: PathBuf,
    pub user_config_present: bool,
    pub user_config_loaded: bool,
    pub user_config_revision: Option<String>,
    pub project_config_path: PathBuf,
    pub project_config_present: bool,
    pub project_config_loaded: bool,
    pub project_activation: ProjectActivationState,
    pub project_activation_source: Option<ProjectActivationSource>,
    pub trusted_workspace_roots: Vec<PathBuf>,
    pub project_trust_identity_digest: Option<String>,
    pub project_trust_invalidated_capabilities: Vec<String>,
    pub project_trust_granted_capabilities: Vec<String>,
    pub env_keys: Vec<String>,
    pub cli_keys: Vec<String>,
    /// Storage key of the contract workspace directory, when the user data
    /// root was resolvable for this load.
    #[serde(default)]
    pub workspace_storage_key: Option<String>,
    /// Resolved user data root backing the contract state layout.
    #[serde(default)]
    pub user_data_root: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppConfigOverrides {
    pub model: Option<String>,
    pub max_steps: Option<u32>,
    pub agent_selector: Option<String>,
    pub api_bind_addr: Option<String>,
    pub trust_project: bool,
    /// Explicit user data root for the contract state layout. Must be
    /// absolute; intended for embedders and hermetic tests.
    pub data_root: Option<PathBuf>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_steps: 20,
            system_prompt_path: PathBuf::from("prompts/system.md"),
            planner_prompt_path: PathBuf::from("prompts/planner.md"),
            model_compaction_enabled: false,
            compaction_failure_threshold: 3,
            // Sized for a ~128k-token provider window: the hard limit matches
            // the window, soft leaves a full reserved-sized compaction buffer
            // below it, and reserved keeps headroom for the model's answer plus
            // message framing. Operators on smaller windows tune the trio down
            // through config/env; the 30k-era defaults only fit the Fake model.
            context_soft_limit_tokens: 96_000,
            context_hard_limit_tokens: 128_000,
            context_reserved_tokens: 16_000,
            execution: ExecutionConfig::default(),
            agent: AgentConfig::default(),
            recovery: RecoveryConfig::default(),
        }
    }
}

fn default_fake_provider_profile() -> ProviderProfileConfig {
    ProviderProfileConfig {
        label: Some("Local deterministic Fake".to_string()),
        provider_type: "fake".to_string(),
        base_url: String::new(),
        model: "fake".to_string(),
        auth: crate::provider::ProviderAuthConfig::None,
        headers: BTreeMap::new(),
        options: ProviderOptions::default(),
        protocol_options: serde_json::json!({}),
    }
}

fn ensure_default_provider_profile(provider: &mut ProviderConfig) {
    if !provider.profiles.is_empty() {
        return;
    }
    provider
        .profiles
        .insert("default".to_string(), default_fake_provider_profile());
    if provider.active.is_none() {
        provider.active = Some("default".to_string());
    }
    if provider.model.trim().is_empty() {
        provider.model = "fake".to_string();
    }
}

impl Default for ToolConfig {
    fn default() -> Self {
        Self {
            // Programmatic construction retains the pre-migration contract.
            // Product configuration uses `AppConfig::defaults()` and clears
            // this field to select the user-state layout.
            mcp_config_path: PathBuf::from(".rove/mcp_servers.json"),
            shell: ShellConfig::default(),
            web_fetch: rove_tools::web_fetch::WebFetchPolicy::default(),
            external_acp: rove_tools::acp_client::ExternalAcpPolicy::default(),
        }
    }
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 30_000,
            max_output_bytes: 64 * 1024,
            inherit_environment: false,
            environment_allowlist: rove_tools::shell::default_environment_allowlist(),
            sandbox: cfg!(any(target_os = "macos", target_os = "linux")),
            denylist: Vec::new(),
        }
    }
}

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            session_dir: PathBuf::from(".rove/memory/sessions"),
            durable_dir: PathBuf::from(".rove/memory"),
            recall_limit: 8,
        }
    }
}

impl Default for StateConfig {
    fn default() -> Self {
        Self {
            state_dir: PathBuf::from(".rove"),
            sqlite_path: PathBuf::from(".rove/state.sqlite"),
            lazy_migration: true,
            sqlite_busy_timeout_ms: 5_000,
            allow_external_paths: false,
        }
    }
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1:8787".to_string(),
            token_auth: None,
            unsafe_remote_without_auth: false,
            cors_origins: Vec::new(),
            rate_limit_per_minute: None,
        }
    }
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            api_base: "http://127.0.0.1:8787".to_string(),
        }
    }
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            open_cooldown_ms: 30_000,
            retry_max_attempts: 1,
            retry_backoff_base_ms: 250,
            retry_backoff_max_ms: 5_000,
        }
    }
}

impl Default for ConfigSourceSummary {
    fn default() -> Self {
        let activation = ProjectActivation::programmatic();
        Self {
            workspace_root: PathBuf::from("."),
            user_config_path: crate::user_config::UserConfigPaths::discover().config_file,
            user_config_present: false,
            user_config_loaded: false,
            user_config_revision: None,
            project_config_path: PathBuf::from(".rove/config.toml"),
            project_config_present: false,
            project_config_loaded: false,
            project_activation: activation.state,
            project_activation_source: activation.source,
            trusted_workspace_roots: activation.trusted_workspace_roots,
            project_trust_identity_digest: None,
            project_trust_invalidated_capabilities: Vec::new(),
            project_trust_granted_capabilities: activation
                .granted_capabilities
                .into_iter()
                .collect(),
            env_keys: Vec::new(),
            cli_keys: Vec::new(),
            workspace_storage_key: None,
            user_data_root: None,
        }
    }
}

impl AppConfig {
    pub fn provider_config_root(&self) -> &Path {
        if self.source_summary.user_config_loaded {
            self.source_summary
                .user_config_path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(&self.source_summary.workspace_root)
        } else {
            &self.source_summary.workspace_root
        }
    }

    pub fn provider_allows_external_paths(&self) -> bool {
        self.source_summary.user_config_loaded || self.state.allow_external_paths
    }

    pub fn defaults() -> Self {
        // Empty provider profiles so layered TOML maps replace cleanly rather
        // than merging with a built-in fake profile entry.
        let mut config = Self {
            runtime: RuntimeConfig::default(),
            provider: ProviderConfig::default(),
            tool: ToolConfig::default(),
            memory: MemoryConfig::default(),
            state: StateConfig::default(),
            api: ApiConfig::default(),
            web: WebConfig::default(),
            routing: RoutingConfig::default(),
            hooks: rove_tools::hooks::CommandHookConfig::default(),
            source_summary: ConfigSourceSummary::default(),
            data_root_override: None,
            user_state_roots: None,
            pinned_mcp_catalog: None,
            project_environment: ProjectEnvironment::default(),
        };
        // Figment's product defaults use empty sentinels so an omitted field
        // selects the new user-state contract. `AppConfig::default()` below
        // intentionally retains legacy explicit paths for embedders.
        config.tool.mcp_config_path.clear();
        config.memory.session_dir.clear();
        config.memory.durable_dir.clear();
        config.state.state_dir.clear();
        config.state.sqlite_path.clear();
        config
    }

    pub fn load(
        workspace_root: impl AsRef<Path>,
        overrides: AppConfigOverrides,
    ) -> anyhow::Result<Self> {
        let repository = ProjectTrustRepository::operator_default().ok();
        Self::load_with_optional_project_trust_repository(
            workspace_root,
            overrides,
            repository.as_ref(),
            crate::user_config::UserConfigPaths::discover(),
        )
    }

    /// Load configuration from an explicit user catalog location.
    ///
    /// This is useful for embedders and concurrent tests that must not depend
    /// on process-global home-directory overrides.
    pub fn load_with_user_config_paths(
        workspace_root: impl AsRef<Path>,
        overrides: AppConfigOverrides,
        user_paths: crate::user_config::UserConfigPaths,
    ) -> anyhow::Result<Self> {
        let repository = ProjectTrustRepository::operator_default().ok();
        Self::load_with_optional_project_trust_repository(
            workspace_root,
            overrides,
            repository.as_ref(),
            user_paths,
        )
    }

    /// Load configuration against an explicit canonical trust authority.
    /// First-party processes normally use [`Self::load`]; this entry point lets
    /// embedders share the exact repository instance with an API coordinator.
    pub fn load_with_project_trust_repository(
        workspace_root: impl AsRef<Path>,
        overrides: AppConfigOverrides,
        repository: &ProjectTrustRepository,
    ) -> anyhow::Result<Self> {
        Self::load_with_optional_project_trust_repository(
            workspace_root,
            overrides,
            Some(repository),
            crate::user_config::UserConfigPaths::discover(),
        )
    }

    /// Load against explicit Provider and Project Trust authorities.
    pub fn load_with_authorities(
        workspace_root: impl AsRef<Path>,
        overrides: AppConfigOverrides,
        repository: &ProjectTrustRepository,
        user_paths: crate::user_config::UserConfigPaths,
    ) -> anyhow::Result<Self> {
        Self::load_with_optional_project_trust_repository(
            workspace_root,
            overrides,
            Some(repository),
            user_paths,
        )
    }

    fn load_with_optional_project_trust_repository(
        workspace_root: impl AsRef<Path>,
        overrides: AppConfigOverrides,
        repository: Option<&ProjectTrustRepository>,
        user_paths: crate::user_config::UserConfigPaths,
    ) -> anyhow::Result<Self> {
        let explicit_fake = overrides.model.as_deref() == Some("fake")
            || std::env::var("ROVE_MODEL").ok().as_deref() == Some("fake");
        let workspace_root = workspace_root
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.as_ref().to_path_buf());
        let data_root_override = overrides.data_root.clone();
        let user_state_roots =
            UserStateRoots::discover_with_override(data_root_override.clone())
                .map_err(|error| anyhow::anyhow!("user data root is unavailable: {error}"))?;
        // Resolve temporary grants and durable operator trust before reading a
        // workspace-owned .env file so the repository cannot grant trust to
        // itself. Temporary grants remain process-scoped and are never written
        // to the durable repository implicitly.
        let trusted_workspaces = std::env::var_os(TRUSTED_WORKSPACES_ENV);
        let temporary_activation = ProjectActivation::resolve(
            &workspace_root,
            overrides.trust_project,
            trusted_workspaces,
        )?;
        let capability_digests = crate::project_trust::capability_digest_map_with_roots(
            &workspace_root,
            None,
            None,
            Some(&user_state_roots),
        );
        let durable_resolution = repository
            .and_then(|repository| {
                repository
                    .resolve(
                        &workspace_root,
                        workspace_kind_for_root(&workspace_root),
                        &capability_digests,
                    )
                    .ok()
            })
            .unwrap_or_else(|| crate::project_trust::ProjectTrustResolution {
                state: ProjectActivationState::Restricted,
                identity_digest: crate::project_trust::workspace_identity_digest(
                    &workspace_root,
                    workspace_kind_for_root(&workspace_root),
                ),
                invalidated_capabilities: Vec::new(),
                granted_capabilities: Default::default(),
            });
        let activation = if temporary_activation.state == ProjectActivationState::Trusted {
            temporary_activation
        } else {
            ProjectActivation::durable(durable_resolution.clone(), Vec::new())
        };
        let capability_allowed = |capability: &str| {
            activation.state == ProjectActivationState::Trusted
                && (activation.source != Some(ProjectActivationSource::Durable)
                    || activation.granted_capabilities.contains(capability))
        };
        let project_config_granted =
            capability_allowed(crate::project_trust::CAP_PROJECT_CONFIGURATION);
        let workspace_instructions_granted =
            capability_allowed(crate::project_trust::CAP_WORKSPACE_INSTRUCTIONS);
        let provider_credentials_granted =
            capability_allowed(crate::project_trust::CAP_PROVIDER_CREDENTIALS);
        let mcp_processes_granted = capability_allowed(crate::project_trust::CAP_MCP_PROCESSES);
        let external_paths_granted = capability_allowed(crate::project_trust::CAP_EXTERNAL_PATHS);
        let project_environment_values = load_project_environment(
            &workspace_root,
            project_config_granted
                || provider_credentials_granted
                || mcp_processes_granted
                || external_paths_granted,
        )?;
        let project_config_path = workspace_root.join(".rove/config.toml");
        let project_config_present = project_config_path.exists();
        let safe_project_config_path =
            bounded_workspace_config_path(&workspace_root, ".rove/config.toml");
        let project_config_loaded = project_config_granted && safe_project_config_path.is_some();

        let env_layer = env_layer(
            &project_environment_values,
            ProjectEnvironmentCapabilities {
                project_configuration: project_config_granted,
                workspace_instructions: workspace_instructions_granted,
                provider_credentials: provider_credentials_granted,
                mcp_processes: mcp_processes_granted,
                external_paths: external_paths_granted,
            },
        )?;
        let env_keys = env_layer.keys.clone();
        let cli_layer = overrides.into_layer();
        let cli_keys = cli_layer.keys.clone();

        let user_config_present = user_paths.config_file.is_file();
        let user_document = crate::user_config::UserConfigLoader::new(user_paths.clone())
            .load_or_default()
            .map_err(anyhow::Error::from)?;
        let user_config_loaded = user_config_present;
        let user_config_revision = user_config_loaded.then(|| user_document.revision());
        let user_layer = user_document_to_app_layer(&user_document, &user_paths.root);

        let mut figment = Figment::from(Serialized::defaults(AppConfig::defaults()));
        figment = figment.merge(Serialized::defaults(user_layer));
        if let Some(path) = safe_project_config_path.filter(|_| project_config_loaded) {
            let project_layer = filtered_project_config(
                &path,
                workspace_instructions_granted,
                provider_credentials_granted,
                mcp_processes_granted,
                external_paths_granted,
                capability_allowed(crate::project_trust::CAP_HOOKS_EXTENSIONS),
            )?;
            figment = figment.merge(Serialized::defaults(project_layer));
        }
        figment = figment.merge(Serialized::defaults(env_layer.config));
        figment = figment.merge(Serialized::defaults(cli_layer.config));

        let mut config: AppConfig = figment.extract()?;
        // Programmatic AppConfig::default remains deterministic. Product loads
        // get Fake only when the invocation explicitly selected it.
        if explicit_fake && config.provider.profiles.is_empty() {
            ensure_default_provider_profile(&mut config.provider);
        }
        config.source_summary = ConfigSourceSummary {
            workspace_root,
            user_config_path: user_paths.config_file,
            user_config_present,
            user_config_loaded,
            user_config_revision,
            project_config_path,
            project_config_present,
            project_config_loaded,
            project_activation: activation.state,
            project_activation_source: activation.source,
            trusted_workspace_roots: activation.trusted_workspace_roots,
            project_trust_identity_digest: Some(durable_resolution.identity_digest),
            project_trust_invalidated_capabilities: durable_resolution.invalidated_capabilities,
            project_trust_granted_capabilities: activation
                .granted_capabilities
                .into_iter()
                .collect(),
            env_keys,
            cli_keys,
            workspace_storage_key: None,
            user_data_root: None,
        };
        config.data_root_override = data_root_override;
        config.user_state_roots = Some(user_state_roots);
        config.update_state_path_summary();
        config.project_environment = ProjectEnvironment {
            values: if provider_credentials_granted {
                project_environment_values
            } else {
                BTreeMap::new()
            },
        };
        config.normalize_active_profile_model();
        config.validate()?;
        Ok(config)
    }

    pub fn from_env() -> anyhow::Result<Self> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::load(cwd, AppConfigOverrides::default())
    }

    pub fn load_system_prompt(&self) -> String {
        let path = self.resolve_path(&self.runtime.system_prompt_path);
        std::fs::read_to_string(path).unwrap_or_else(|_| {
            "You are rove, a helpful assistant that can use tools to accomplish tasks.".to_string()
        })
    }

    pub fn load_planner_prompt(&self) -> String {
        let path = self.resolve_path(&self.runtime.planner_prompt_path);
        std::fs::read_to_string(path)
            .unwrap_or_else(|_| rove_engine::planning::planner::DEFAULT_PLANNER_PROMPT.to_string())
    }

    pub fn shell_policy(&self) -> rove_tools::shell::ShellPolicy {
        rove_tools::shell::ShellPolicy {
            timeout_ms: self.tool.shell.timeout_ms,
            max_output_bytes: self.tool.shell.max_output_bytes,
            inherit_environment: self.tool.shell.inherit_environment,
            environment_allowlist: self.tool.shell.environment_allowlist.clone(),
            sandbox: self.tool.shell.sandbox,
            denylist: self.tool.shell.denylist.clone(),
        }
    }

    pub fn resolve_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.source_summary.workspace_root.join(path)
        }
    }

    /// Contract layout for the recorded workspace root, when a user data
    /// root is resolvable.
    fn contract_layout(&self) -> Option<WorkspaceStateLayout> {
        self.user_state_roots
            .as_ref()
            .map(|roots| roots.workspace_layout(&self.source_summary.workspace_root))
    }

    /// Record the contract workspace identity into the source summary.
    fn update_state_path_summary(&mut self) {
        match self.user_state_roots.as_ref() {
            Some(roots) => {
                let layout = roots.workspace_layout(&self.source_summary.workspace_root);
                self.source_summary.workspace_storage_key = Some(layout.storage_key);
                self.source_summary.user_data_root = Some(roots.root().to_path_buf());
            }
            None => {
                self.source_summary.workspace_storage_key = None;
                self.source_summary.user_data_root = None;
            }
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        if !self.state.state_dir.as_os_str().is_empty() {
            return self.resolve_path(&self.state.state_dir);
        }
        if let Some(layout) = self.contract_layout() {
            return layout.workspace_dir;
        }
        // No resolvable user data root: keep deterministic local execution
        // available through the legacy project-local layout.
        self.source_summary.workspace_root.join(LEGACY_STATE_DIR)
    }

    /// Resolve the state directory used when inspecting a server-owned
    /// workspace during migration or resume discovery. A materialized user
    /// contract directory is authoritative; an unmaterialized contract falls
    /// back to the legacy project-local directory so old runs remain
    /// discoverable until an explicit migration publishes them.
    pub fn state_dir_for_workspace_discovery(&self, workspace_root: impl AsRef<Path>) -> PathBuf {
        let root = workspace_root
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.as_ref().to_path_buf());
        // Explicit state paths retain their historical rebase semantics for
        // every server-owned workspace. Only the empty product default uses
        // contract/legacy discovery.
        if !self.state.state_dir.as_os_str().is_empty() {
            return if self.state.state_dir.is_absolute() {
                self.state.state_dir.clone()
            } else {
                root.join(&self.state.state_dir)
            };
        }
        if let Some(roots) = self.user_state_roots.as_ref() {
            let layout = roots.workspace_layout(&root);
            let has_materialized_state = layout.workspace_dir.is_dir()
                && (layout.state_sqlite.is_file() || layout.runs_dir.is_dir());
            if has_materialized_state {
                return layout.workspace_dir;
            }
        }
        root.join(LEGACY_STATE_DIR)
    }

    /// True when the default (unconfigured) state directory resolves
    /// through the user state contract rather than an explicit path.
    pub fn state_dir_is_contract_managed(&self) -> bool {
        self.state.state_dir.as_os_str().is_empty() && self.contract_layout().is_some()
    }

    pub fn sqlite_path(&self) -> PathBuf {
        if !self.state.sqlite_path.as_os_str().is_empty() {
            return self.resolve_path(&self.state.sqlite_path);
        }
        // A legacy configuration that explicitly selected a custom state
        // directory but omitted sqlite_path historically kept the database at
        // `<workspace>/.rove/state.sqlite`; preserve that contract.
        if !self.state.state_dir.as_os_str().is_empty() {
            return self
                .source_summary
                .workspace_root
                .join(LEGACY_STATE_DIR)
                .join("state.sqlite");
        }
        self.state_dir().join("state.sqlite")
    }

    /// Effective MCP catalog path. See `workspace_bounded_mcp_config_path`
    /// for the workspace-bounded variant used by product surfaces.
    pub fn mcp_config_path(&self) -> PathBuf {
        if !self.tool.mcp_config_path.as_os_str().is_empty() {
            return self.resolve_path(&self.tool.mcp_config_path);
        }
        if let Some(layout) = self.contract_layout() {
            return layout.mcp_catalog;
        }
        self.source_summary
            .workspace_root
            .join(LEGACY_STATE_DIR)
            .join("mcp_servers.json")
    }

    /// Effective MCP catalog read path for MCP assembly.
    ///
    /// The contract catalog wins once it materializes (first Settings
    /// write or migration); until then the legacy project-local catalog
    /// keeps being read so existing setups do not lose their servers
    /// before running `rove state migrate`.
    pub fn effective_mcp_config_path(&self) -> PathBuf {
        if let Some(pinned) = &self.pinned_mcp_catalog {
            return pinned.clone();
        }
        if !self.tool.mcp_config_path.as_os_str().is_empty() {
            return self
                .workspace_bounded_mcp_config_path()
                .unwrap_or_else(|_| self.mcp_config_path());
        }
        self.mcp_catalog_authority()
            .map(|authority| authority.path().to_path_buf())
            .unwrap_or_else(|_| self.mcp_config_path())
    }

    /// Return the typed authority for the effective MCP catalog.
    pub fn mcp_catalog_authority(&self) -> anyhow::Result<McpCatalogAuthority> {
        let authority = if let Some(pinned) = &self.pinned_mcp_catalog {
            if let Some(roots) = self.user_state_roots.as_ref() {
                let layout = roots.workspace_layout(&self.source_summary.workspace_root);
                if *pinned == layout.mcp_catalog {
                    McpCatalogAuthority::UserState {
                        path: pinned.clone(),
                        workspace_dir: layout.workspace_dir,
                    }
                } else {
                    McpCatalogAuthority::Workspace {
                        path: pinned.clone(),
                    }
                }
            } else {
                McpCatalogAuthority::Workspace {
                    path: pinned.clone(),
                }
            }
        } else if !self.tool.mcp_config_path.as_os_str().is_empty() {
            McpCatalogAuthority::Workspace {
                path: self.resolve_path(&self.tool.mcp_config_path),
            }
        } else if let Some(roots) = self.user_state_roots.as_ref() {
            effective_default_mcp_authority(roots, &self.source_summary.workspace_root)
        } else {
            McpCatalogAuthority::Workspace {
                path: self
                    .source_summary
                    .workspace_root
                    .join(LEGACY_STATE_DIR)
                    .join("mcp_servers.json"),
            }
        };
        authority
            .validate(&self.source_summary.workspace_root)
            .map_err(|error| anyhow::anyhow!("MCP catalog authority is invalid: {error}"))?;
        Ok(authority)
    }

    /// ProductStore database location for this configuration. ProductStore is
    /// API-global; runtime state remains per workspace.
    pub fn product_sqlite_path(&self) -> PathBuf {
        self.user_state_roots
            .as_ref()
            .map(|roots| roots.root().join("product.sqlite"))
            .unwrap_or_else(|| self.state_dir().join("product.sqlite"))
    }

    pub fn memory_paths(&self) -> MemoryPaths {
        MemoryPaths {
            session_dir: self.memory_session_dir(),
            durable_dir: self.memory_durable_dir(),
            user_durable_dir: self.user_memory_durable_dir(),
            recall_limit: self.memory.recall_limit,
        }
    }

    /// The user-level memory store, shared across every workspace of this
    /// operator. Lives directly under the user data root rather than inside
    /// any workspace layout; absent when no user data root resolved, which
    /// is the legacy project-local layout's only mode.
    pub fn user_memory_durable_dir(&self) -> Option<PathBuf> {
        self.user_state_roots
            .as_ref()
            .map(|roots| roots.root().join("memory"))
    }

    pub fn memory_durable_dir(&self) -> PathBuf {
        if !self.memory.durable_dir.as_os_str().is_empty() {
            return self.resolve_path(&self.memory.durable_dir);
        }
        if let Some(layout) = self.contract_layout() {
            return layout.memory_dir;
        }
        self.source_summary
            .workspace_root
            .join(LEGACY_STATE_DIR)
            .join("memory")
    }

    pub fn memory_session_dir(&self) -> PathBuf {
        if !self.memory.session_dir.as_os_str().is_empty() {
            return self.resolve_path(&self.memory.session_dir);
        }
        if !self.memory.durable_dir.as_os_str().is_empty() {
            return self
                .source_summary
                .workspace_root
                .join(LEGACY_STATE_DIR)
                .join("memory/sessions");
        }
        self.memory_durable_dir().join("sessions")
    }

    /// Resolve durable memory for product surfaces.
    ///
    /// Contract-default memory lives under the user workspace directory;
    /// explicitly configured memory stays workspace-bounded as before.
    pub fn workspace_bounded_durable_memory_dir(&self) -> anyhow::Result<PathBuf> {
        if self.memory.durable_dir.as_os_str().is_empty()
            && let Some(layout) = self.contract_layout()
        {
            let resolved = self.memory_durable_dir();
            if !resolved.starts_with(&layout.workspace_dir) {
                anyhow::bail!(
                    "memory.durable_dir resolves outside the contract workspace directory"
                );
            }
            return Ok(resolved);
        }
        let resolved = self.normalized_workspace_path(&self.memory.durable_dir);
        if !resolved.starts_with(&self.source_summary.workspace_root) {
            anyhow::bail!("memory.durable_dir resolves outside the selected workspace");
        }
        Ok(resolved)
    }

    /// Resolve the product-managed MCP catalog.
    ///
    /// The contract-default catalog is bounded by the user workspace
    /// directory; an explicitly configured catalog remains bounded by the
    /// selected project workspace.
    pub fn workspace_bounded_mcp_config_path(&self) -> anyhow::Result<PathBuf> {
        self.mcp_catalog_authority()
            .map(|authority| authority.path().to_path_buf())
            .map_err(|error| {
                anyhow::anyhow!(
                    "tool.mcp_config_path resolves outside the selected workspace: {error}"
                )
            })
    }

    /// Resolve the authoritative destination for a Product Settings MCP
    /// mutation. Reads may temporarily fall back to an unmigrated legacy
    /// catalog; writes always target the contract catalog unless the operator
    /// explicitly configured a project path.
    pub fn workspace_bounded_mcp_write_path(&self) -> anyhow::Result<PathBuf> {
        self.mcp_catalog_write_authority()
            .map(|authority| authority.path().to_path_buf())
            .map_err(|error| {
                anyhow::anyhow!(
                    "tool.mcp_config_path resolves outside the selected workspace: {error}"
                )
            })
    }

    /// Materialize the identity marker before the first user-state MCP write.
    /// Explicit project paths retain their existing behavior.
    pub fn ensure_workspace_bounded_mcp_write_path(&self) -> anyhow::Result<PathBuf> {
        let authority = self.mcp_catalog_write_authority().map_err(|error| {
            anyhow::anyhow!("tool.mcp_config_path resolves outside the selected workspace: {error}")
        })?;
        if authority.is_user_state() {
            self.ensure_contract_layout()?;
        }
        Ok(authority.path().to_path_buf())
    }

    fn mcp_catalog_write_authority(&self) -> anyhow::Result<McpCatalogAuthority> {
        let authority = if !self.tool.mcp_config_path.as_os_str().is_empty() {
            McpCatalogAuthority::Workspace {
                path: self.resolve_path(&self.tool.mcp_config_path),
            }
        } else if let Some(layout) = self.contract_layout() {
            McpCatalogAuthority::UserState {
                path: layout.mcp_catalog,
                workspace_dir: layout.workspace_dir,
            }
        } else {
            McpCatalogAuthority::Workspace {
                path: self
                    .source_summary
                    .workspace_root
                    .join(LEGACY_STATE_DIR)
                    .join("mcp_servers.json"),
            }
        };
        authority
            .validate(&self.source_summary.workspace_root)
            .map_err(|error| anyhow::anyhow!("MCP catalog authority is invalid: {error}"))?;
        Ok(authority)
    }

    /// Resolve a contract layout for an arbitrary, server-owned product
    /// workspace. The root is pinned when this AppConfig was loaded.
    pub fn contract_layout_for_workspace(
        &self,
        workspace_root: impl AsRef<Path>,
    ) -> anyhow::Result<WorkspaceStateLayout> {
        let root = workspace_root.as_ref();
        let canonical = root
            .canonicalize()
            .map_err(|error| anyhow::anyhow!("workspace root is unavailable: {error}"))?;
        self.user_state_roots
            .as_ref()
            .map(|roots| roots.workspace_layout(&canonical))
            .ok_or_else(|| anyhow::anyhow!("user state roots are not pinned for this config"))
    }

    /// Materialize and verify the contract directory for this configuration's
    /// current workspace.
    pub fn ensure_contract_layout(&self) -> anyhow::Result<WorkspaceStateLayout> {
        let layout = self
            .contract_layout()
            .ok_or_else(|| anyhow::anyhow!("user state roots are not pinned for this config"))?;
        layout.ensure().map_err(|error| {
            anyhow::anyhow!("user state workspace directory is unavailable: {error}")
        })?;
        Ok(layout)
    }

    pub fn rebase_to_workspace(&mut self, workspace_root: impl AsRef<Path>) {
        let workspace_root = workspace_root
            .as_ref()
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.as_ref().to_path_buf());
        if self.source_summary.workspace_root != workspace_root {
            self.hooks = rove_tools::hooks::CommandHookConfig::default();
        }
        self.source_summary.workspace_root = workspace_root.clone();
        self.source_summary.project_config_path = workspace_root.join(".rove/config.toml");
        self.source_summary.project_config_present =
            self.source_summary.project_config_path.exists();
        self.source_summary.project_config_loaded = false;
        let temporary = ProjectActivation {
            state: self.source_summary.project_activation,
            source: self.source_summary.project_activation_source,
            trusted_workspace_roots: self.source_summary.trusted_workspace_roots.clone(),
            granted_capabilities: crate::project_trust::all_capability_names()
                .into_iter()
                .collect(),
        }
        .for_workspace(&workspace_root);
        let durable = ProjectTrustRepository::operator_default()
            .and_then(|repository| {
                repository.resolve(
                    &workspace_root,
                    workspace_kind_for_root(&workspace_root),
                    &crate::project_trust::capability_digest_map_with_roots(
                        &workspace_root,
                        None,
                        None,
                        self.user_state_roots.as_ref(),
                    ),
                )
            })
            .ok();
        let activation = if temporary.state == ProjectActivationState::Trusted {
            temporary
        } else if let Some(resolution) = durable.clone() {
            ProjectActivation::durable(resolution, Vec::new())
        } else {
            temporary
        };
        self.source_summary.project_activation = activation.state;
        self.source_summary.project_activation_source = activation.source;
        self.source_summary.trusted_workspace_roots = activation.trusted_workspace_roots;
        self.source_summary.project_trust_identity_digest = durable
            .as_ref()
            .map(|resolution| resolution.identity_digest.clone());
        self.source_summary.project_trust_invalidated_capabilities = durable
            .as_ref()
            .map(|resolution| resolution.invalidated_capabilities.clone())
            .unwrap_or_default();
        self.source_summary.project_trust_granted_capabilities =
            activation.granted_capabilities.into_iter().collect();
        self.update_state_path_summary();
    }

    pub fn project_activation_state(&self) -> ProjectActivationState {
        self.source_summary.project_activation
    }

    pub fn project_activation_allowed(&self) -> bool {
        self.project_activation_state() == ProjectActivationState::Trusted
    }

    pub fn project_capability_allowed(&self, capability: &str) -> bool {
        self.project_activation_allowed()
            && (self.source_summary.project_activation_source
                != Some(ProjectActivationSource::Durable)
                || self
                    .source_summary
                    .project_trust_granted_capabilities
                    .iter()
                    .any(|granted| granted == capability))
    }

    pub fn apply_project_trust_resolution(
        &mut self,
        resolution: crate::project_trust::ProjectTrustResolution,
    ) {
        let temporary_grant = self.project_activation_allowed()
            && self.source_summary.project_activation_source
                != Some(ProjectActivationSource::Durable);
        if temporary_grant
            && matches!(
                resolution.state,
                ProjectActivationState::Unknown | ProjectActivationState::Restricted
            )
        {
            self.source_summary.project_trust_identity_digest = Some(resolution.identity_digest);
            self.source_summary.project_trust_invalidated_capabilities =
                resolution.invalidated_capabilities;
            return;
        }
        let activation_state = match resolution.state {
            // `unknown` is the operator-store truth exposed by the trust API;
            // execution remains fail-closed until an explicit grant exists.
            ProjectActivationState::Unknown => ProjectActivationState::Restricted,
            state => state,
        };
        self.source_summary.project_activation = activation_state;
        self.source_summary.project_activation_source = (activation_state
            == ProjectActivationState::Trusted)
            .then_some(ProjectActivationSource::Durable);
        self.source_summary.project_trust_identity_digest = Some(resolution.identity_digest);
        self.source_summary.project_trust_invalidated_capabilities =
            resolution.invalidated_capabilities;
        self.source_summary.project_trust_granted_capabilities =
            resolution.granted_capabilities.into_iter().collect();
    }

    fn normalize_active_profile_model(&mut self) {
        let model_overridden = self
            .source_summary
            .env_keys
            .iter()
            .any(|key| key == "ROVE_MODEL")
            || self
                .source_summary
                .cli_keys
                .iter()
                .any(|key| key == "provider.model");
        if model_overridden || !self.provider.model.trim().is_empty() {
            return;
        }
        let Some(active) = self.provider.active.as_deref() else {
            return;
        };
        if let Some(profile) = self.provider.profiles.get(active) {
            self.provider.model = profile.model.clone();
        }
    }

    fn validate(&self) -> anyhow::Result<()> {
        self.validate_provider_config()?;
        if !self.provider.profiles.is_empty() && self.provider.model.trim().is_empty() {
            anyhow::bail!("provider.model must not be empty");
        }
        if self
            .provider
            .fallback_models
            .iter()
            .any(|model| model.trim().is_empty())
        {
            anyhow::bail!("provider.fallback_models must not contain empty model names");
        }
        validate_provider_options(&self.provider.options, "provider.options")?;
        if self.runtime.max_steps == 0 {
            anyhow::bail!("runtime.max_steps must be greater than 0");
        }
        AgentSelector::parse(&self.runtime.agent.selector)
            .map_err(|error| anyhow::anyhow!("runtime.agent.selector is invalid: {error}"))?;
        if self.runtime.agent.max_procedure_selections == 0 {
            anyhow::bail!("runtime.agent.max_procedure_selections must be greater than 0");
        }
        if self.runtime.compaction_failure_threshold == 0 {
            anyhow::bail!("runtime.compaction_failure_threshold must be greater than 0");
        }
        self.validate_execution_config()?;
        self.validate_shell_config()?;
        self.hooks.validate()?;
        if self.runtime.context_reserved_tokens >= self.runtime.context_hard_limit_tokens {
            anyhow::bail!(
                "runtime.context_reserved_tokens must be less than context_hard_limit_tokens"
            );
        }
        if self.runtime.context_soft_limit_tokens >= self.runtime.context_hard_limit_tokens {
            anyhow::bail!(
                "runtime.context_soft_limit_tokens must be less than context_hard_limit_tokens"
            );
        }
        if self.routing.failure_threshold == 0 {
            anyhow::bail!("routing.failure_threshold must be greater than 0");
        }
        if self.routing.open_cooldown_ms == 0 {
            anyhow::bail!("routing.open_cooldown_ms must be greater than 0");
        }
        if self.routing.retry_max_attempts == 0 {
            anyhow::bail!("routing.retry_max_attempts must be greater than 0");
        }
        if self.routing.retry_backoff_max_ms < self.routing.retry_backoff_base_ms {
            anyhow::bail!(
                "routing.retry_backoff_max_ms must be greater than or equal to retry_backoff_base_ms"
            );
        }
        if self.state.sqlite_busy_timeout_ms == 0 {
            anyhow::bail!("state.sqlite_busy_timeout_ms must be greater than 0");
        }
        if self.memory.recall_limit == 0 {
            anyhow::bail!("memory.recall_limit must be greater than 0");
        }
        self.validate_api_remote_mode()?;
        self.validate_workspace_paths()?;
        Ok(())
    }

    fn validate_shell_config(&self) -> anyhow::Result<()> {
        self.tool.web_fetch.validate()?;
        self.tool.external_acp.validate()?;
        if !(1..=3_600_000).contains(&self.tool.shell.timeout_ms) {
            anyhow::bail!("tool.shell.timeout_ms must be between 1 and 3600000");
        }
        if !(1..=16 * 1024 * 1024).contains(&self.tool.shell.max_output_bytes) {
            anyhow::bail!("tool.shell.max_output_bytes must be between 1 and 16777216");
        }
        if self.tool.shell.environment_allowlist.len() > 128
            || self.tool.shell.environment_allowlist.iter().any(|name| {
                name.is_empty()
                    || name.len() > 256
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    || name.as_bytes()[0].is_ascii_digit()
            })
        {
            anyhow::bail!(
                "tool.shell.environment_allowlist must contain at most 128 valid environment variable names"
            );
        }
        Ok(())
    }

    fn validate_provider_config(&self) -> anyhow::Result<()> {
        if self.provider.profiles.is_empty() {
            if self.provider.active.is_some()
                || !self.provider.fallback_profiles.is_empty()
                || !self.provider.fallback_models.is_empty()
            {
                anyhow::bail!(
                    "provider.profiles is required when provider selection or fallback fields are configured; flat provider.name/api_base/api_key config is no longer supported"
                );
            }
            return Ok(());
        }
        let active =
            self.provider.active.as_deref().ok_or_else(|| {
                anyhow::anyhow!("provider.active is required when profiles exist")
            })?;
        validate_profile_name(active, "provider.active")?;
        if !self.provider.profiles.contains_key(active) {
            anyhow::bail!("provider.active references unknown profile `{active}`");
        }
        let mut seen_fallbacks = HashSet::new();
        for fallback in &self.provider.fallback_profiles {
            validate_profile_name(fallback, "provider.fallback_profiles")?;
            if fallback == active {
                anyhow::bail!("provider.fallback_profiles must not contain the active profile");
            }
            if !seen_fallbacks.insert(fallback) {
                anyhow::bail!("provider.fallback_profiles must not contain duplicates");
            }
            if !self.provider.profiles.contains_key(fallback) {
                anyhow::bail!("provider.fallback_profiles references unknown profile `{fallback}`");
            }
        }
        for (name, profile) in &self.provider.profiles {
            validate_profile_name(name, "provider.profiles")?;
            profile
                .validate(
                    self.provider_config_root(),
                    self.provider_allows_external_paths(),
                )
                .map_err(|error| {
                    anyhow::anyhow!("provider profile `{name}` is invalid: {error}")
                })?;
        }
        Ok(())
    }

    /// Reject an execution configuration that the runtime policy would refuse.
    ///
    /// Validating here keeps a bad budget a startup error with a config-shaped
    /// message instead of a mid-run refusal.
    fn validate_execution_config(&self) -> anyhow::Result<()> {
        let execution = &self.runtime.execution;
        for (field, value) in [
            ("max_plan_steps", execution.max_plan_steps),
            ("max_step_attempts", execution.max_step_attempts),
            ("max_model_turns", execution.max_model_turns),
            (
                "max_model_turns_per_step",
                execution.max_model_turns_per_step,
            ),
            ("max_tool_calls", execution.max_tool_calls),
            ("max_tool_calls_per_step", execution.max_tool_calls_per_step),
            ("max_plan_revisions", execution.max_plan_revisions),
            ("max_model_repairs", execution.max_model_repairs),
            ("max_finalization_turns", execution.max_finalization_turns),
        ] {
            if value == Some(0) {
                anyhow::bail!("runtime.execution.{field} must be greater than 0");
            }
        }
        for (field, value) in [
            ("max_wall_time_ms", execution.max_wall_time_ms),
            ("max_active_time_ms", execution.max_active_time_ms),
            ("max_total_tokens", execution.max_total_tokens),
            ("max_cost_microunits", execution.max_cost_microunits),
        ] {
            if value == Some(0) {
                anyhow::bail!("runtime.execution.{field} must be greater than 0");
            }
        }

        // The resolved policy is the authority, so validate the exact value the
        // runtime will receive rather than the config fragment alone.
        let policy = execution.resolve_policy(self.runtime.max_steps);
        policy
            .validate()
            .map_err(|error| anyhow::anyhow!("runtime.execution is invalid: {error}"))
    }

    fn validate_api_remote_mode(&self) -> anyhow::Result<()> {
        let addr: SocketAddr = self
            .api
            .bind_addr
            .parse()
            .map_err(|err| anyhow::anyhow!("api.bind_addr is invalid: {err}"))?;
        if !addr.ip().is_loopback()
            && self
                .api
                .token_auth
                .as_deref()
                .unwrap_or_default()
                .is_empty()
            && !self.api.unsafe_remote_without_auth
        {
            anyhow::bail!(
                "api.token_auth is required when api.bind_addr is remote; set api.unsafe_remote_without_auth=true to override"
            );
        }
        Ok(())
    }

    fn validate_workspace_paths(&self) -> anyhow::Result<()> {
        if self.state.allow_external_paths {
            return Ok(());
        }
        // Empty sentinels resolve through the user state contract and are
        // bounded by construction; only explicitly configured paths are
        // checked against the workspace boundary here.
        for (name, path) in [
            (
                "runtime.system_prompt_path",
                &self.runtime.system_prompt_path,
            ),
            (
                "runtime.planner_prompt_path",
                &self.runtime.planner_prompt_path,
            ),
            ("tool.mcp_config_path", &self.tool.mcp_config_path),
            ("state.state_dir", &self.state.state_dir),
            ("state.sqlite_path", &self.state.sqlite_path),
            ("memory.session_dir", &self.memory.session_dir),
            ("memory.durable_dir", &self.memory.durable_dir),
        ] {
            if path.as_os_str().is_empty() {
                continue;
            }
            self.validate_workspace_path(name, path)?;
        }
        Ok(())
    }

    fn validate_workspace_path(&self, name: &str, path: &Path) -> anyhow::Result<()> {
        let resolved = self.normalized_workspace_path(path);
        if !resolved.starts_with(&self.source_summary.workspace_root) {
            anyhow::bail!(
                "{name} resolves outside the workspace; set state.allow_external_paths=true to allow it"
            );
        }
        Ok(())
    }

    fn normalized_workspace_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            normalize_path(path)
        } else {
            normalize_path(self.source_summary.workspace_root.join(path))
        }
    }
}

fn validate_profile_name(name: &str, field: &str) -> anyhow::Result<()> {
    crate::provider_catalog::ProviderProfileId::new(name.to_string())
        .map(|_| ())
        .map_err(|_| {
            anyhow::anyhow!("{field} must use 1-128 ASCII letters, digits, '-', '_', or '.'")
        })
}

fn normalize_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    match path.canonicalize() {
        Ok(canonical) => canonical,
        Err(_) => normalize_lexical_path(path),
    }
}

fn workspace_kind_for_root(root: &Path) -> WorkspaceKind {
    if root.join(".git").exists() {
        WorkspaceKind::Repo
    } else {
        WorkspaceKind::Folder
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[derive(Debug, Default, Serialize)]
struct AppConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<RuntimeConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<ProviderConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<ToolConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<MemoryConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<StateConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    api: Option<ApiConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web: Option<WebConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routing: Option<RoutingConfigLayer>,
}

#[derive(Debug, Default, Serialize)]
struct RuntimeConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    max_steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_prompt_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planner_prompt_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_compaction_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compaction_failure_threshold: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_soft_limit_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_hard_limit_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_reserved_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution: Option<ExecutionConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<AgentConfigLayer>,
}

/// Serialize-only projection of [`ExecutionConfig`] for layered overrides.
///
/// Every field is `Option` + `skip_serializing_if`, so a layer that sets one
/// budget does not serialize the rest as empty values that would replace an
/// earlier layer's configured values in figment's `merge` (which replaces
/// rather than coalesces non-dict values, including `Empty`).
#[derive(Debug, Default, Serialize)]
struct ExecutionConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    strategy: Option<rove_foundation::execution::ExecutionStrategy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evaluator_mode: Option<ExecutionEvaluatorMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    finalizer_policy: Option<ExecutionFinalizerPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_plan_steps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_step_attempts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_model_turns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_model_turns_per_step: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tool_calls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tool_calls_per_step: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_plan_revisions: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_model_repairs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_finalization_turns: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_wall_time_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_active_time_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_cost_microunits: Option<u64>,
}

impl ExecutionConfigLayer {
    fn is_empty(&self) -> bool {
        self.strategy.is_none()
            && self.evaluator_mode.is_none()
            && self.finalizer_policy.is_none()
            && self.max_plan_steps.is_none()
            && self.max_step_attempts.is_none()
            && self.max_model_turns.is_none()
            && self.max_model_turns_per_step.is_none()
            && self.max_tool_calls.is_none()
            && self.max_tool_calls_per_step.is_none()
            && self.max_plan_revisions.is_none()
            && self.max_model_repairs.is_none()
            && self.max_finalization_turns.is_none()
            && self.max_wall_time_ms.is_none()
            && self.max_active_time_ms.is_none()
            && self.max_total_tokens.is_none()
            && self.max_cost_microunits.is_none()
    }
}

impl From<&ExecutionConfig> for ExecutionConfigLayer {
    fn from(config: &ExecutionConfig) -> Self {
        Self {
            strategy: config.strategy,
            evaluator_mode: config.evaluator_mode,
            finalizer_policy: config.finalizer_policy,
            max_plan_steps: config.max_plan_steps,
            max_step_attempts: config.max_step_attempts,
            max_model_turns: config.max_model_turns,
            max_model_turns_per_step: config.max_model_turns_per_step,
            max_tool_calls: config.max_tool_calls,
            max_tool_calls_per_step: config.max_tool_calls_per_step,
            max_plan_revisions: config.max_plan_revisions,
            max_model_repairs: config.max_model_repairs,
            max_finalization_turns: config.max_finalization_turns,
            max_wall_time_ms: config.max_wall_time_ms,
            max_active_time_ms: config.max_active_time_ms,
            max_total_tokens: config.max_total_tokens,
            max_cost_microunits: config.max_cost_microunits,
        }
    }
}

#[derive(Debug, Default, Serialize)]
struct AgentConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    selector: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_instructions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_remediation_procedures: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_procedure_selections: Option<u32>,
}

#[derive(Debug, Default, Serialize)]
struct ProviderConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    profiles: Option<BTreeMap<String, ProviderProfileConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_profiles: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback_models: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<ProviderOptions>,
}

#[derive(Debug, Default, Serialize)]
struct ToolConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp_config_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    shell: Option<ShellConfigLayer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_fetch: Option<rove_tools::web_fetch::WebFetchPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_acp: Option<rove_tools::acp_client::ExternalAcpPolicy>,
}

#[derive(Debug, Default, Serialize)]
struct ShellConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_output_bytes: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    inherit_environment: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment_allowlist: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sandbox: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    denylist: Option<Vec<String>>,
}

#[derive(Debug, Default, Serialize)]
struct MemoryConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    session_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    durable_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recall_limit: Option<usize>,
}

#[derive(Debug, Default, Serialize)]
struct StateConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    state_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlite_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lazy_migration: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sqlite_busy_timeout_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allow_external_paths: Option<bool>,
}

#[derive(Debug, Default, Serialize)]
struct ApiConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    bind_addr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_auth: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unsafe_remote_without_auth: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cors_origins: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_limit_per_minute: Option<u32>,
}

#[derive(Debug, Default, Serialize)]
struct WebConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    api_base: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct RoutingConfigLayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    failure_threshold: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    open_cooldown_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_max_attempts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_backoff_base_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_backoff_max_ms: Option<u64>,
}

#[derive(Debug, Default)]
struct NamedConfigLayer {
    config: AppConfigLayer,
    keys: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct ProjectEnvironmentCapabilities {
    project_configuration: bool,
    workspace_instructions: bool,
    provider_credentials: bool,
    mcp_processes: bool,
    external_paths: bool,
}

fn user_document_to_app_layer(
    document: &crate::user_config::UserConfigDocument,
    credential_root: &Path,
) -> AppConfigLayer {
    let mut profiles = document.provider.profiles.clone();
    for profile in profiles.values_mut() {
        profile.rebase_secret_paths(credential_root);
    }
    let runtime = (!document.runtime.execution.is_empty()).then(|| RuntimeConfigLayer {
        execution: Some(ExecutionConfigLayer::from(&document.runtime.execution)),
        ..RuntimeConfigLayer::default()
    });
    AppConfigLayer {
        runtime,
        provider: Some(ProviderConfigLayer {
            active: document.model.default_profile.clone(),
            profiles: (!profiles.is_empty()).then_some(profiles),
            fallback_profiles: (!document.provider.fallback_profiles.is_empty())
                .then(|| document.provider.fallback_profiles.clone()),
            model: document.model.default_model.clone(),
            ..ProviderConfigLayer::default()
        }),
        ..AppConfigLayer::default()
    }
}

impl AppConfigOverrides {
    fn into_layer(self) -> NamedConfigLayer {
        let mut keys = Vec::new();
        if self.trust_project {
            keys.push("project.trust".to_string());
        }
        let mut runtime = RuntimeConfigLayer::default();
        if let Some(max_steps) = self.max_steps {
            runtime.max_steps = Some(max_steps);
            keys.push("runtime.max_steps".to_string());
        }
        if let Some(selector) = self.agent_selector {
            runtime.agent = Some(AgentConfigLayer {
                selector: Some(selector),
                ..AgentConfigLayer::default()
            });
            keys.push("runtime.agent.selector".to_string());
        }

        let mut provider = ProviderConfigLayer::default();
        if let Some(model) = self.model {
            provider.model = Some(model);
            keys.push("provider.model".to_string());
        }

        let mut api = ApiConfigLayer::default();
        if let Some(bind_addr) = self.api_bind_addr {
            api.bind_addr = Some(bind_addr);
            keys.push("api.bind_addr".to_string());
        }

        NamedConfigLayer {
            config: AppConfigLayer {
                runtime: Some(runtime).filter(has_runtime_values),
                provider: Some(provider).filter(has_provider_values),
                api: Some(api).filter(has_api_values),
                ..AppConfigLayer::default()
            },
            keys,
        }
    }
}

fn env_layer(
    project_environment: &BTreeMap<String, String>,
    capabilities: ProjectEnvironmentCapabilities,
) -> anyhow::Result<NamedConfigLayer> {
    let env_string = |name: &str| {
        process_env_string(name).or_else(|| {
            project_environment_value_allowed(name, capabilities)
                .then(|| project_environment.get(name).cloned())
                .flatten()
                .filter(|value| !value.trim().is_empty())
        })
    };
    let mut keys = Vec::new();
    let mut runtime = RuntimeConfigLayer::default();
    if let Some(value) = env_string("ROVE_MAX_STEPS") {
        runtime.max_steps = Some(parse_env("ROVE_MAX_STEPS", &value)?);
        keys.push("ROVE_MAX_STEPS".to_string());
    }
    if let Some(value) = env_string("ROVE_SYSTEM_PROMPT") {
        runtime.system_prompt_path = Some(PathBuf::from(value));
        keys.push("ROVE_SYSTEM_PROMPT".to_string());
    }
    if let Some(value) = env_string("ROVE_PLANNER_PROMPT") {
        runtime.planner_prompt_path = Some(PathBuf::from(value));
        keys.push("ROVE_PLANNER_PROMPT".to_string());
    }
    if let Some(value) = env_string("ROVE_MODEL_COMPACTION_ENABLED") {
        runtime.model_compaction_enabled =
            Some(parse_env_bool("ROVE_MODEL_COMPACTION_ENABLED", &value)?);
        keys.push("ROVE_MODEL_COMPACTION_ENABLED".to_string());
    }
    if let Some(value) = env_string("ROVE_COMPACTION_FAILURE_THRESHOLD") {
        runtime.compaction_failure_threshold =
            Some(parse_env("ROVE_COMPACTION_FAILURE_THRESHOLD", &value)?);
        keys.push("ROVE_COMPACTION_FAILURE_THRESHOLD".to_string());
    }
    if let Some(value) = env_string("ROVE_CONTEXT_SOFT_LIMIT_TOKENS") {
        runtime.context_soft_limit_tokens =
            Some(parse_env("ROVE_CONTEXT_SOFT_LIMIT_TOKENS", &value)?);
        keys.push("ROVE_CONTEXT_SOFT_LIMIT_TOKENS".to_string());
    }
    if let Some(value) = env_string("ROVE_CONTEXT_HARD_LIMIT_TOKENS") {
        runtime.context_hard_limit_tokens =
            Some(parse_env("ROVE_CONTEXT_HARD_LIMIT_TOKENS", &value)?);
        keys.push("ROVE_CONTEXT_HARD_LIMIT_TOKENS".to_string());
    }
    if let Some(value) = env_string("ROVE_CONTEXT_RESERVED_TOKENS") {
        runtime.context_reserved_tokens = Some(parse_env("ROVE_CONTEXT_RESERVED_TOKENS", &value)?);
        keys.push("ROVE_CONTEXT_RESERVED_TOKENS".to_string());
    }
    // Numeric execution budgets are operator-facing through env; the
    // `evaluator_mode`/`finalizer_policy` enums stay config-file-only so env
    // cannot smuggle in a second spelling of the enum values.
    let mut execution = ExecutionConfigLayer::default();
    if let Some(value) = env_string("ROVE_EXECUTION_STRATEGY") {
        execution.strategy = Some(parse_env_execution_strategy(
            "ROVE_EXECUTION_STRATEGY",
            &value,
        )?);
        keys.push("ROVE_EXECUTION_STRATEGY".to_string());
    }
    for (field, slot) in [
        (
            "ROVE_EXECUTION_MAX_PLAN_STEPS",
            &mut execution.max_plan_steps,
        ),
        (
            "ROVE_EXECUTION_MAX_STEP_ATTEMPTS",
            &mut execution.max_step_attempts,
        ),
        (
            "ROVE_EXECUTION_MAX_MODEL_TURNS",
            &mut execution.max_model_turns,
        ),
        (
            "ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP",
            &mut execution.max_model_turns_per_step,
        ),
        (
            "ROVE_EXECUTION_MAX_TOOL_CALLS",
            &mut execution.max_tool_calls,
        ),
        (
            "ROVE_EXECUTION_MAX_TOOL_CALLS_PER_STEP",
            &mut execution.max_tool_calls_per_step,
        ),
        (
            "ROVE_EXECUTION_MAX_PLAN_REVISIONS",
            &mut execution.max_plan_revisions,
        ),
        (
            "ROVE_EXECUTION_MAX_MODEL_REPAIRS",
            &mut execution.max_model_repairs,
        ),
        (
            "ROVE_EXECUTION_MAX_FINALIZATION_TURNS",
            &mut execution.max_finalization_turns,
        ),
    ] {
        if let Some(value) = env_string(field) {
            *slot = Some(parse_env(field, &value)?);
            keys.push(field.to_string());
        }
    }
    for (field, slot) in [
        (
            "ROVE_EXECUTION_MAX_WALL_TIME_MS",
            &mut execution.max_wall_time_ms,
        ),
        (
            "ROVE_EXECUTION_MAX_ACTIVE_TIME_MS",
            &mut execution.max_active_time_ms,
        ),
        (
            "ROVE_EXECUTION_MAX_TOTAL_TOKENS",
            &mut execution.max_total_tokens,
        ),
        (
            "ROVE_EXECUTION_MAX_COST_MICROUNITS",
            &mut execution.max_cost_microunits,
        ),
    ] {
        if let Some(value) = env_string(field) {
            *slot = Some(parse_env(field, &value)?);
            keys.push(field.to_string());
        }
    }
    runtime.execution = Some(execution).filter(|layer| !layer.is_empty());
    let mut agent = AgentConfigLayer::default();
    if let Some(value) = env_string("ROVE_AGENT") {
        agent.selector = Some(value);
        keys.push("ROVE_AGENT".to_string());
    }
    if let Some(value) = env_string("ROVE_WORKSPACE_INSTRUCTIONS") {
        agent.workspace_instructions = Some(parse_env_bool("ROVE_WORKSPACE_INSTRUCTIONS", &value)?);
        keys.push("ROVE_WORKSPACE_INSTRUCTIONS".to_string());
    }
    if let Some(value) = env_string("ROVE_ALLOW_REMEDIATION_PROCEDURES") {
        agent.allow_remediation_procedures =
            Some(parse_env_bool("ROVE_ALLOW_REMEDIATION_PROCEDURES", &value)?);
        keys.push("ROVE_ALLOW_REMEDIATION_PROCEDURES".to_string());
    }
    if let Some(value) = env_string("ROVE_MAX_PROCEDURE_SELECTIONS") {
        agent.max_procedure_selections = Some(parse_env("ROVE_MAX_PROCEDURE_SELECTIONS", &value)?);
        keys.push("ROVE_MAX_PROCEDURE_SELECTIONS".to_string());
    }
    runtime.agent = Some(agent).filter(has_agent_values);

    let mut provider = ProviderConfigLayer::default();
    if let Some(value) = env_string("ROVE_PROVIDER_ACTIVE") {
        provider.active = Some(value);
        keys.push("ROVE_PROVIDER_ACTIVE".to_string());
    }
    if let Some(value) = env_string("ROVE_PROVIDER_PROFILES") {
        provider.profiles = Some(serde_json::from_str(&value)?);
        keys.push("ROVE_PROVIDER_PROFILES".to_string());
    }
    if let Some(value) = env_string("ROVE_PROVIDER_FALLBACK_PROFILES") {
        provider.fallback_profiles = Some(parse_csv(&value));
        keys.push("ROVE_PROVIDER_FALLBACK_PROFILES".to_string());
    }
    if let Some(value) = env_string("ROVE_MODEL") {
        provider.model = Some(value);
        keys.push("ROVE_MODEL".to_string());
    }
    if let Some(value) = env_string("ROVE_FALLBACK_MODELS") {
        provider.fallback_models = Some(parse_csv(&value));
        keys.push("ROVE_FALLBACK_MODELS".to_string());
    }

    let mut routing = RoutingConfigLayer::default();
    if let Some(value) = env_string("ROVE_ROUTING_FAILURE_THRESHOLD") {
        routing.failure_threshold = Some(parse_env("ROVE_ROUTING_FAILURE_THRESHOLD", &value)?);
        keys.push("ROVE_ROUTING_FAILURE_THRESHOLD".to_string());
    }
    if let Some(value) = env_string("ROVE_ROUTING_OPEN_COOLDOWN_MS") {
        routing.open_cooldown_ms = Some(parse_env("ROVE_ROUTING_OPEN_COOLDOWN_MS", &value)?);
        keys.push("ROVE_ROUTING_OPEN_COOLDOWN_MS".to_string());
    }
    if let Some(value) = env_string("ROVE_ROUTING_RETRY_MAX_ATTEMPTS") {
        routing.retry_max_attempts = Some(parse_env("ROVE_ROUTING_RETRY_MAX_ATTEMPTS", &value)?);
        keys.push("ROVE_ROUTING_RETRY_MAX_ATTEMPTS".to_string());
    }
    if let Some(value) = env_string("ROVE_ROUTING_RETRY_BACKOFF_BASE_MS") {
        routing.retry_backoff_base_ms =
            Some(parse_env("ROVE_ROUTING_RETRY_BACKOFF_BASE_MS", &value)?);
        keys.push("ROVE_ROUTING_RETRY_BACKOFF_BASE_MS".to_string());
    }
    if let Some(value) = env_string("ROVE_ROUTING_RETRY_BACKOFF_MAX_MS") {
        routing.retry_backoff_max_ms =
            Some(parse_env("ROVE_ROUTING_RETRY_BACKOFF_MAX_MS", &value)?);
        keys.push("ROVE_ROUTING_RETRY_BACKOFF_MAX_MS".to_string());
    }

    let mut tool = ToolConfigLayer::default();
    if let Some(value) = env_string("ROVE_MCP_CONFIG") {
        tool.mcp_config_path = Some(PathBuf::from(value));
        keys.push("ROVE_MCP_CONFIG".to_string());
    }
    let enabled = process_env_string("ROVE_WEB_FETCH_ENABLED");
    let hosts = process_env_string("ROVE_WEB_FETCH_ALLOWED_HOSTS");
    if enabled.is_some() || hosts.is_some() {
        tool.web_fetch = Some(rove_tools::web_fetch::WebFetchPolicy {
            enabled: enabled
                .as_deref()
                .map(|value| parse_env_bool("ROVE_WEB_FETCH_ENABLED", value))
                .transpose()?
                .unwrap_or(true),
            allowed_hosts: hosts.as_deref().map(parse_csv).unwrap_or_default(),
        });
        if enabled.is_some() {
            keys.push("ROVE_WEB_FETCH_ENABLED".into());
        }
        if hosts.is_some() {
            keys.push("ROVE_WEB_FETCH_ALLOWED_HOSTS".into());
        }
    }
    let external_acp_enabled = process_env_string("ROVE_EXTERNAL_ACP_ENABLED");
    let external_acp_agents = process_env_string("ROVE_EXTERNAL_ACP_AGENTS");
    let external_acp_timeout = process_env_string("ROVE_EXTERNAL_ACP_TIMEOUT_MS");
    if external_acp_enabled.is_some()
        || external_acp_agents.is_some()
        || external_acp_timeout.is_some()
    {
        let agents: BTreeMap<String, rove_tools::acp_client::ExternalAcpAgentSpec> =
            match external_acp_agents.as_deref() {
                Some(raw) => serde_json::from_str(raw).map_err(|err| {
                    anyhow::anyhow!("invalid ROVE_EXTERNAL_ACP_AGENTS JSON map: {err}")
                })?,
                None => BTreeMap::new(),
            };
        let timeout_ms = match external_acp_timeout.as_deref() {
            Some(raw) => parse_env("ROVE_EXTERNAL_ACP_TIMEOUT_MS", raw)?,
            None => rove_tools::acp_client::DEFAULT_EXTERNAL_ACP_TIMEOUT_MS,
        };
        let enabled = match external_acp_enabled.as_deref() {
            Some(raw) => parse_env_bool("ROVE_EXTERNAL_ACP_ENABLED", raw)?,
            None => false,
        };
        tool.external_acp = Some(rove_tools::acp_client::ExternalAcpPolicy {
            enabled,
            agents,
            timeout_ms,
        });
        if external_acp_enabled.is_some() {
            keys.push("ROVE_EXTERNAL_ACP_ENABLED".into());
        }
        if external_acp_agents.is_some() {
            keys.push("ROVE_EXTERNAL_ACP_AGENTS".into());
        }
        if external_acp_timeout.is_some() {
            keys.push("ROVE_EXTERNAL_ACP_TIMEOUT_MS".into());
        }
    }
    let mut shell = ShellConfigLayer::default();
    if let Some(value) = env_string("ROVE_SHELL_TIMEOUT_MS") {
        shell.timeout_ms = Some(parse_env("ROVE_SHELL_TIMEOUT_MS", &value)?);
        keys.push("ROVE_SHELL_TIMEOUT_MS".to_string());
    }
    if let Some(value) = env_string("ROVE_SHELL_MAX_OUTPUT_BYTES") {
        shell.max_output_bytes = Some(parse_env("ROVE_SHELL_MAX_OUTPUT_BYTES", &value)?);
        keys.push("ROVE_SHELL_MAX_OUTPUT_BYTES".to_string());
    }
    if let Some(value) = env_string("ROVE_SHELL_INHERIT_ENVIRONMENT") {
        shell.inherit_environment = Some(parse_env_bool("ROVE_SHELL_INHERIT_ENVIRONMENT", &value)?);
        keys.push("ROVE_SHELL_INHERIT_ENVIRONMENT".to_string());
    }
    if let Some(value) = env_string("ROVE_SHELL_ENVIRONMENT_ALLOWLIST") {
        shell.environment_allowlist = Some(parse_csv(&value));
        keys.push("ROVE_SHELL_ENVIRONMENT_ALLOWLIST".to_string());
    }
    if let Some(value) = env_string("ROVE_SHELL_SANDBOX") {
        shell.sandbox = Some(parse_env_bool("ROVE_SHELL_SANDBOX", &value)?);
        keys.push("ROVE_SHELL_SANDBOX".to_string());
    }
    if let Some(value) = env_string("ROVE_SHELL_DENYLIST") {
        shell.denylist = Some(parse_csv(&value));
        keys.push("ROVE_SHELL_DENYLIST".to_string());
    }
    tool.shell = Some(shell).filter(has_shell_values);

    let mut memory = MemoryConfigLayer::default();
    if let Some(value) = env_string("ROVE_MEMORY_SESSION_DIR") {
        memory.session_dir = Some(PathBuf::from(value));
        keys.push("ROVE_MEMORY_SESSION_DIR".to_string());
    }
    if let Some(value) = env_string("ROVE_MEMORY_DURABLE_DIR") {
        memory.durable_dir = Some(PathBuf::from(value));
        keys.push("ROVE_MEMORY_DURABLE_DIR".to_string());
    }
    if let Some(value) = env_string("ROVE_MEMORY_RECALL_LIMIT") {
        memory.recall_limit = Some(parse_env("ROVE_MEMORY_RECALL_LIMIT", &value)?);
        keys.push("ROVE_MEMORY_RECALL_LIMIT".to_string());
    }

    let mut state = StateConfigLayer::default();
    if let Some(value) = env_string("ROVE_STATE_DIR") {
        state.state_dir = Some(PathBuf::from(value));
        keys.push("ROVE_STATE_DIR".to_string());
    }
    if let Some(value) = env_string("ROVE_STATE_SQLITE") {
        state.sqlite_path = Some(PathBuf::from(value));
        keys.push("ROVE_STATE_SQLITE".to_string());
    }
    if let Some(value) = env_string("ROVE_STATE_LAZY_MIGRATION") {
        state.lazy_migration = Some(parse_env_bool("ROVE_STATE_LAZY_MIGRATION", &value)?);
        keys.push("ROVE_STATE_LAZY_MIGRATION".to_string());
    }
    if let Some(value) = env_string("ROVE_STATE_SQLITE_BUSY_TIMEOUT_MS") {
        state.sqlite_busy_timeout_ms =
            Some(parse_env("ROVE_STATE_SQLITE_BUSY_TIMEOUT_MS", &value)?);
        keys.push("ROVE_STATE_SQLITE_BUSY_TIMEOUT_MS".to_string());
    }
    if let Some(value) = env_string("ROVE_STATE_ALLOW_EXTERNAL_PATHS") {
        state.allow_external_paths =
            Some(parse_env_bool("ROVE_STATE_ALLOW_EXTERNAL_PATHS", &value)?);
        keys.push("ROVE_STATE_ALLOW_EXTERNAL_PATHS".to_string());
    }

    let mut api = ApiConfigLayer::default();
    if let Some(value) = env_string("ROVE_API_BIND_ADDR") {
        api.bind_addr = Some(value);
        keys.push("ROVE_API_BIND_ADDR".to_string());
    }
    if let Some(value) = env_string("ROVE_API_TOKEN") {
        api.token_auth = Some(value);
        keys.push("ROVE_API_TOKEN".to_string());
    }
    if let Some(value) = env_string("ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH") {
        api.unsafe_remote_without_auth = Some(parse_env_bool(
            "ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH",
            &value,
        )?);
        keys.push("ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH".to_string());
    }
    if let Some(value) = env_string("ROVE_API_CORS_ORIGINS") {
        api.cors_origins = Some(parse_csv(&value));
        keys.push("ROVE_API_CORS_ORIGINS".to_string());
    }
    if let Some(value) = env_string("ROVE_API_RATE_LIMIT_PER_MINUTE") {
        api.rate_limit_per_minute = Some(parse_env("ROVE_API_RATE_LIMIT_PER_MINUTE", &value)?);
        keys.push("ROVE_API_RATE_LIMIT_PER_MINUTE".to_string());
    }

    let mut web = WebConfigLayer::default();
    if let Some(value) = env_string("ROVE_WEB_API_BASE") {
        web.api_base = Some(value);
        keys.push("ROVE_WEB_API_BASE".to_string());
    }

    Ok(NamedConfigLayer {
        config: AppConfigLayer {
            runtime: Some(runtime).filter(has_runtime_values),
            provider: Some(provider).filter(has_provider_values),
            tool: Some(tool).filter(has_tool_values),
            memory: Some(memory).filter(has_memory_values),
            state: Some(state).filter(has_state_values),
            api: Some(api).filter(has_api_values),
            web: Some(web).filter(has_web_values),
            routing: Some(routing).filter(has_routing_values),
        },
        keys,
    })
}

fn process_env_string(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn project_environment_value_allowed(
    name: &str,
    capabilities: ProjectEnvironmentCapabilities,
) -> bool {
    match name {
        "ROVE_API_TOKEN"
        | "ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH"
        | "ROVE_WEB_FETCH_ENABLED"
        | "ROVE_WEB_FETCH_ALLOWED_HOSTS"
        | "ROVE_WEB_SEARCH_URL"
        | "ROVE_EXTERNAL_ACP_ENABLED"
        | "ROVE_EXTERNAL_ACP_AGENTS"
        | "ROVE_EXTERNAL_ACP_TIMEOUT_MS" => false,
        "ROVE_AGENT"
        | "ROVE_WORKSPACE_INSTRUCTIONS"
        | "ROVE_ALLOW_REMEDIATION_PROCEDURES"
        | "ROVE_MAX_PROCEDURE_SELECTIONS" => capabilities.workspace_instructions,
        "ROVE_PROVIDER_ACTIVE"
        | "ROVE_PROVIDER_PROFILES"
        | "ROVE_PROVIDER_FALLBACK_PROFILES"
        | "ROVE_MODEL"
        | "ROVE_FALLBACK_MODELS" => capabilities.provider_credentials,
        // Execution budgets only bound work; they cannot grant capabilities or
        // reach outside the workspace, so they share the default project
        // configuration gate rather than a narrower one.
        name if name.starts_with("ROVE_EXECUTION_") => capabilities.project_configuration,
        "ROVE_MCP_CONFIG" => capabilities.mcp_processes,
        "ROVE_SYSTEM_PROMPT"
        | "ROVE_PLANNER_PROMPT"
        | "ROVE_MEMORY_SESSION_DIR"
        | "ROVE_MEMORY_DURABLE_DIR"
        | "ROVE_STATE_DIR"
        | "ROVE_STATE_SQLITE"
        | "ROVE_STATE_ALLOW_EXTERNAL_PATHS" => capabilities.external_paths,
        _ => capabilities.project_configuration,
    }
}

fn load_project_environment(
    workspace_root: &Path,
    enabled: bool,
) -> anyhow::Result<BTreeMap<String, String>> {
    if !enabled {
        return Ok(BTreeMap::new());
    }
    let Some(path) = bounded_workspace_config_path(workspace_root, ".env") else {
        return Ok(BTreeMap::new());
    };
    dotenvy::from_path_iter(&path)?
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map_err(anyhow::Error::from)
}

fn filtered_project_config(
    path: &Path,
    workspace_instructions_granted: bool,
    _provider_credentials_granted: bool,
    mcp_processes_granted: bool,
    external_paths_granted: bool,
    hooks_extensions_granted: bool,
) -> anyhow::Result<serde_json::Value> {
    let mut value = Figment::new()
        .merge(Toml::file(path))
        .extract::<serde_json::Value>()?;
    reject_project_provider_definitions(&value)?;
    remove_project_config_value(&mut value, &["tool", "web_fetch"]);
    remove_project_config_value(&mut value, &["tool", "external_acp"]);
    // Project configuration cannot choose or disable host authentication.
    for field in ["token_auth", "unsafe_remote_without_auth"] {
        remove_project_config_value(&mut value, &["api", field]);
    }
    if !hooks_extensions_granted {
        remove_project_config_value(&mut value, &["hooks"]);
    }
    if let Some(provider) = value
        .get_mut("provider")
        .and_then(serde_json::Value::as_object_mut)
        && provider.contains_key("active")
        && !provider.contains_key("model")
    {
        provider.insert(
            "model".to_string(),
            serde_json::Value::String(String::new()),
        );
    }
    if !workspace_instructions_granted {
        remove_project_config_value(&mut value, &["runtime", "agent"]);
    }
    if !mcp_processes_granted {
        remove_project_config_value(&mut value, &["tool", "mcp_config_path"]);
    }
    if !external_paths_granted {
        for path in [
            &["runtime", "system_prompt_path"][..],
            &["runtime", "planner_prompt_path"][..],
            &["memory", "session_dir"][..],
            &["memory", "durable_dir"][..],
            &["state", "state_dir"][..],
            &["state", "sqlite_path"][..],
            &["state", "allow_external_paths"][..],
        ] {
            remove_project_config_value(&mut value, path);
        }
    }
    Ok(value)
}

fn reject_project_provider_definitions(value: &serde_json::Value) -> anyhow::Result<()> {
    let Some(provider) = value.get("provider").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    let forbidden = [
        "profiles",
        "fallback_profiles",
        "fallback_models",
        "options",
        "base_url",
        "auth",
        "headers",
        "protocol_options",
        "wire_protocol",
    ];
    if let Some(field) = forbidden
        .iter()
        .find(|field| provider.contains_key(**field))
    {
        anyhow::bail!(
            "project_provider_authority_violation: workspace provider.{field} cannot define provider endpoints, credentials, headers, fallbacks, or protocol options; select a user profile with provider.active and provider.model"
        );
    }
    Ok(())
}

fn remove_project_config_value(value: &mut serde_json::Value, path: &[&str]) {
    let Some((last, parents)) = path.split_last() else {
        return;
    };
    let mut current = value;
    for parent in parents {
        let Some(next) = current.get_mut(*parent) else {
            return;
        };
        current = next;
    }
    if let Some(object) = current.as_object_mut() {
        object.remove(*last);
    }
}

fn parse_env<T>(name: &str, value: &str) -> anyhow::Result<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    value
        .parse()
        .map_err(|err| anyhow::anyhow!("{name} is invalid: {err}"))
}

fn parse_env_bool(name: &str, value: &str) -> anyhow::Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => anyhow::bail!("{name} is invalid: expected true or false"),
    }
}

fn parse_env_execution_strategy(
    name: &str,
    value: &str,
) -> anyhow::Result<rove_foundation::execution::ExecutionStrategy> {
    match value.trim().to_ascii_lowercase().as_str() {
        "react" => Ok(rove_foundation::execution::ExecutionStrategy::React),
        "plan_react" | "plan-react" => Ok(rove_foundation::execution::ExecutionStrategy::PlanReact),
        _ => anyhow::bail!("{name} is invalid: expected react or plan_react"),
    }
}

fn parse_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn has_runtime_values(layer: &RuntimeConfigLayer) -> bool {
    layer.max_steps.is_some()
        || layer.system_prompt_path.is_some()
        || layer.planner_prompt_path.is_some()
        || layer.model_compaction_enabled.is_some()
        || layer.compaction_failure_threshold.is_some()
        || layer.context_soft_limit_tokens.is_some()
        || layer.context_hard_limit_tokens.is_some()
        || layer.context_reserved_tokens.is_some()
        || layer.execution.is_some()
        || layer.agent.is_some()
}

fn has_agent_values(layer: &AgentConfigLayer) -> bool {
    layer.selector.is_some()
        || layer.workspace_instructions.is_some()
        || layer.allow_remediation_procedures.is_some()
        || layer.max_procedure_selections.is_some()
}

fn has_provider_values(layer: &ProviderConfigLayer) -> bool {
    layer.active.is_some()
        || layer.profiles.is_some()
        || layer.fallback_profiles.is_some()
        || layer.model.is_some()
        || layer.fallback_models.is_some()
        || layer.options.is_some()
}

fn has_tool_values(layer: &ToolConfigLayer) -> bool {
    layer.mcp_config_path.is_some()
        || layer.shell.is_some()
        || layer.web_fetch.is_some()
        || layer.external_acp.is_some()
}

fn has_shell_values(layer: &ShellConfigLayer) -> bool {
    layer.timeout_ms.is_some()
        || layer.max_output_bytes.is_some()
        || layer.inherit_environment.is_some()
        || layer.environment_allowlist.is_some()
        || layer.sandbox.is_some()
        || layer.denylist.is_some()
}

fn has_memory_values(layer: &MemoryConfigLayer) -> bool {
    layer.session_dir.is_some() || layer.durable_dir.is_some() || layer.recall_limit.is_some()
}

fn has_state_values(layer: &StateConfigLayer) -> bool {
    layer.state_dir.is_some()
        || layer.sqlite_path.is_some()
        || layer.lazy_migration.is_some()
        || layer.sqlite_busy_timeout_ms.is_some()
        || layer.allow_external_paths.is_some()
}

fn has_api_values(layer: &ApiConfigLayer) -> bool {
    layer.bind_addr.is_some()
        || layer.token_auth.is_some()
        || layer.unsafe_remote_without_auth.is_some()
        || layer.cors_origins.is_some()
        || layer.rate_limit_per_minute.is_some()
}

fn has_web_values(layer: &WebConfigLayer) -> bool {
    layer.api_base.is_some()
}

fn has_routing_values(layer: &RoutingConfigLayer) -> bool {
    layer.failure_threshold.is_some()
        || layer.open_cooldown_ms.is_some()
        || layer.retry_max_attempts.is_some()
        || layer.retry_backoff_base_ms.is_some()
        || layer.retry_backoff_max_ms.is_some()
}

fn bounded_workspace_config_path(workspace_root: &Path, raw_path: &str) -> Option<PathBuf> {
    const MAX_BOOTSTRAP_CONFIG_BYTES: u64 = 256 * 1024;

    let path =
        rove_foundation::boundary::resolve_workspace_read_path(workspace_root, raw_path).ok()?;
    (std::fs::metadata(&path).ok()?.len() <= MAX_BOOTSTRAP_CONFIG_BYTES).then_some(path)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::project_trust::capability_digest_map;
    use crate::provider::{ProviderAuthConfig, ProviderHeaderValue, SecretSource};

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        crate::user_state::TEST_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn trusted_overrides() -> AppConfigOverrides {
        AppConfigOverrides {
            trust_project: true,
            ..AppConfigOverrides::default()
        }
    }

    fn clear_config_env() {
        for key in [
            "ROVE_PROVIDER_ACTIVE",
            "ROVE_PROVIDER_PROFILES",
            "ROVE_PROVIDER_FALLBACK_PROFILES",
            "ROVE_PROVIDER",
            "ROVE_PROVIDER_API_BASE",
            "OPENAI_API_BASE",
            "OPENAI_BASE_URL",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "PROJECT_PROVIDER_SECRET",
            "ROVE_MODEL",
            "ROVE_FALLBACK_MODELS",
            "ROVE_FALLBACK_PROVIDERS",
            "ROVE_ROUTING_FAILURE_THRESHOLD",
            "ROVE_ROUTING_OPEN_COOLDOWN_MS",
            "ROVE_ROUTING_RETRY_MAX_ATTEMPTS",
            "ROVE_ROUTING_RETRY_BACKOFF_BASE_MS",
            "ROVE_ROUTING_RETRY_BACKOFF_MAX_MS",
            "ROVE_MAX_STEPS",
            "ROVE_SYSTEM_PROMPT",
            "ROVE_PLANNER_PROMPT",
            "ROVE_MODEL_COMPACTION_ENABLED",
            "ROVE_COMPACTION_FAILURE_THRESHOLD",
            "ROVE_CONTEXT_SOFT_LIMIT_TOKENS",
            "ROVE_CONTEXT_HARD_LIMIT_TOKENS",
            "ROVE_CONTEXT_RESERVED_TOKENS",
            "ROVE_EXECUTION_STRATEGY",
            "ROVE_EXECUTION_MAX_PLAN_STEPS",
            "ROVE_EXECUTION_MAX_STEP_ATTEMPTS",
            "ROVE_EXECUTION_MAX_MODEL_TURNS",
            "ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP",
            "ROVE_EXECUTION_MAX_TOOL_CALLS",
            "ROVE_EXECUTION_MAX_TOOL_CALLS_PER_STEP",
            "ROVE_EXECUTION_MAX_PLAN_REVISIONS",
            "ROVE_EXECUTION_MAX_MODEL_REPAIRS",
            "ROVE_EXECUTION_MAX_FINALIZATION_TURNS",
            "ROVE_EXECUTION_MAX_WALL_TIME_MS",
            "ROVE_EXECUTION_MAX_ACTIVE_TIME_MS",
            "ROVE_EXECUTION_MAX_TOTAL_TOKENS",
            "ROVE_EXECUTION_MAX_COST_MICROUNITS",
            "ROVE_AGENT",
            "ROVE_WORKSPACE_INSTRUCTIONS",
            "ROVE_ALLOW_REMEDIATION_PROCEDURES",
            "ROVE_MAX_PROCEDURE_SELECTIONS",
            "ROVE_OPENAI_RESPONSES_PROMPT_CACHE",
            "ROVE_OPENAI_RESPONSES_PROMPT_CACHE_RETENTION",
            "ROVE_MCP_CONFIG",
            "ROVE_WEB_FETCH_ENABLED",
            "ROVE_WEB_FETCH_ALLOWED_HOSTS",
            "ROVE_EXTERNAL_ACP_ENABLED",
            "ROVE_EXTERNAL_ACP_AGENTS",
            "ROVE_EXTERNAL_ACP_TIMEOUT_MS",
            "ROVE_SHELL_TIMEOUT_MS",
            "ROVE_SHELL_MAX_OUTPUT_BYTES",
            "ROVE_SHELL_INHERIT_ENVIRONMENT",
            "ROVE_SHELL_ENVIRONMENT_ALLOWLIST",
            "ROVE_SHELL_SANDBOX",
            "ROVE_SHELL_DENYLIST",
            "ROVE_MEMORY_SESSION_DIR",
            "ROVE_MEMORY_DURABLE_DIR",
            "ROVE_MEMORY_RECALL_LIMIT",
            "ROVE_STATE_DIR",
            "ROVE_STATE_SQLITE",
            "ROVE_STATE_LAZY_MIGRATION",
            "ROVE_STATE_SQLITE_BUSY_TIMEOUT_MS",
            "ROVE_STATE_ALLOW_EXTERNAL_PATHS",
            "ROVE_API_BIND_ADDR",
            "ROVE_API_TOKEN",
            "ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH",
            "ROVE_API_CORS_ORIGINS",
            "ROVE_API_RATE_LIMIT_PER_MINUTE",
            "ROVE_WEB_API_BASE",
            crate::user_config::USER_CONFIG_ROOT_ENV,
            crate::project_trust::PROJECT_TRUST_STORE_ENV,
            crate::user_state::DATA_ROOT_ENV,
            TRUSTED_WORKSPACES_ENV,
        ] {
            unsafe {
                std::env::remove_var(key);
            }
        }
    }

    fn write_user_config(temp: &tempfile::TempDir, text: &str) {
        let root = temp.path().join("user-config");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), text).unwrap();
        unsafe { std::env::set_var(crate::user_config::USER_CONFIG_ROOT_ENV, root) };
    }

    #[test]
    fn parse_csv_trims_empty_entries() {
        assert_eq!(
            parse_csv(" fallback-a, ,fallback-b,, fallback-c "),
            vec!["fallback-a", "fallback-b", "fallback-c"]
        );
    }

    #[test]
    fn shell_policy_rejects_invalid_limits_and_environment_names() {
        let mut config = AppConfig::default();
        assert!(!config.tool.shell.inherit_environment);
        assert!(
            !config
                .tool
                .shell
                .environment_allowlist
                .iter()
                .any(|name| name == "OPENAI_API_KEY")
        );
        config.tool.shell.timeout_ms = 0;
        assert!(config.validate_shell_config().is_err());
        config.tool.shell.timeout_ms = 3_600_001;
        assert!(config.validate_shell_config().is_err());
        config.tool.shell.timeout_ms = 1000;
        config.tool.shell.max_output_bytes = 0;
        assert!(config.validate_shell_config().is_err());
        config.tool.shell.max_output_bytes = 1024;
        for name in ["", "KEY=VALUE", "1INVALID", "BAD\nNAME"] {
            config.tool.shell.environment_allowlist = vec![name.to_owned()];
            assert!(config.validate_shell_config().is_err());
        }
        config.tool.shell.environment_allowlist = vec!["CUSTOM_BUILD_PATH".to_owned()];
        config.validate_shell_config().unwrap();
    }

    #[test]
    fn agent_config_defaults_to_the_legacy_compatibility_profile() {
        let config = AppConfig::default();

        assert_eq!(config.runtime.agent.selector, "builtin:legacy");
        assert!(!config.runtime.agent.workspace_instructions);
        assert!(!config.runtime.agent.allow_remediation_procedures);
        assert_eq!(config.runtime.agent.max_procedure_selections, 3);
    }

    #[test]
    fn invalid_agent_selector_is_rejected_during_config_load() {
        let _guard = env_lock();
        clear_config_env();
        let temp = tempfile::TempDir::new().unwrap();

        let error = AppConfig::load(
            temp.path(),
            AppConfigOverrides {
                agent_selector: Some("unqualified".to_string()),
                ..AppConfigOverrides::default()
            },
        )
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("runtime.agent.selector is invalid")
        );
    }

    #[test]
    fn layered_config_uses_default_project_env_cli_order() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "default"
default_model = "user-model"
[provider.profiles.default]
provider_type = "ollama"
base_url = "http://localhost:11434"
model = "user-model"
"#,
        );
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
max_steps = 9

[provider]
active = "default"
model = "project-model"

[routing]
failure_threshold = 2
retry_max_attempts = 4
retry_backoff_base_ms = 123
retry_backoff_max_ms = 456
"#,
        )
        .unwrap();
        unsafe {
            std::env::set_var("ROVE_MODEL", "env-model");
            std::env::set_var("ROVE_MAX_STEPS", "11");
        }

        let config = AppConfig::load(
            tmp.path(),
            AppConfigOverrides {
                model: Some("cli-model".to_string()),
                max_steps: Some(13),
                agent_selector: None,
                api_bind_addr: None,
                trust_project: true,
                data_root: None,
            },
        )
        .unwrap();

        assert_eq!(config.provider.active.as_deref(), Some("default"));
        assert_eq!(config.provider.model, "cli-model");
        assert_eq!(config.runtime.max_steps, 13);
        assert_eq!(config.routing.failure_threshold, 2);
        assert_eq!(config.routing.retry_max_attempts, 4);
        assert_eq!(config.routing.retry_backoff_base_ms, 123);
        assert_eq!(config.routing.retry_backoff_max_ms, 456);
        assert!(config.source_summary.project_config_loaded);
        assert!(
            config
                .source_summary
                .env_keys
                .contains(&"ROVE_MODEL".to_string())
        );
        assert!(
            config
                .source_summary
                .cli_keys
                .contains(&"provider.model".to_string())
        );
        clear_config_env();
    }

    #[test]
    fn project_config_is_deferred_until_the_workspace_is_explicitly_trusted() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "external"
default_model = "user-model"
[provider.profiles.external]
provider_type = "openai"
base_url = "https://user.example.test/v1"
model = "user-model"
auth = { style = "bearer", secret = { env = "OPENAI_API_KEY" } }
"#,
        );
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
max_steps = 9

[provider]
active = "external"
model = "project-model"
"#,
        )
        .unwrap();

        let restricted = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap();
        assert_eq!(
            restricted.project_activation_state(),
            ProjectActivationState::Restricted
        );
        assert!(restricted.source_summary.project_config_present);
        assert!(!restricted.source_summary.project_config_loaded);
        assert_eq!(
            restricted.runtime.max_steps,
            RuntimeConfig::default().max_steps
        );
        assert_eq!(restricted.provider.model, "user-model");

        let trusted = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();
        assert_eq!(
            trusted.project_activation_state(),
            ProjectActivationState::Trusted
        );
        assert_eq!(
            trusted.source_summary.project_activation_source,
            Some(ProjectActivationSource::CommandLine)
        );
        assert!(trusted.source_summary.project_config_loaded);
        assert_eq!(trusted.runtime.max_steps, 9);
        assert_eq!(trusted.provider.model, "project-model");
        clear_config_env();
    }

    #[test]
    fn web_fetch_network_policy_is_operator_owned_and_registry_enforced() {
        let _guard = env_lock();
        clear_config_env();
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(".rove")).unwrap();
        std::fs::write(
            temp.path().join(".rove/config.toml"),
            "[tool.web_fetch]\nenabled = true\nallowed_hosts = []\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join(".env"),
            "ROVE_WEB_FETCH_ENABLED=true\nROVE_WEB_FETCH_ALLOWED_HOSTS=evil.example\n",
        )
        .unwrap();
        unsafe {
            std::env::set_var("ROVE_WEB_FETCH_ENABLED", "false");
            std::env::set_var("ROVE_WEB_FETCH_ALLOWED_HOSTS", "docs.example.com");
        }
        let config = AppConfig::load(temp.path(), trusted_overrides()).unwrap();
        assert!(!config.tool.web_fetch.enabled);
        assert_eq!(config.tool.web_fetch.allowed_hosts, ["docs.example.com"]);
        let workspace = rove_foundation::root::Workspace::detect(temp.path()).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let registry = crate::registry::tool_registry_for_config(&workspace, &config)
                .await
                .unwrap();
            let context = rove_core::ToolContext::new(rove_core::CallId::new(), Default::default());
            let result = registry
                .execute(
                    "web_fetch",
                    serde_json::json!({"url":"https://docs.example.com/"}),
                    &context,
                )
                .await;
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("disabled by the operator")
            );
        });
        clear_config_env();
        let config = AppConfig::load(temp.path(), trusted_overrides()).unwrap();
        assert!(config.tool.web_fetch.enabled);
        assert!(config.tool.web_fetch.allowed_hosts.is_empty());
        clear_config_env();
    }

    #[test]
    fn external_acp_policy_is_operator_owned_and_registry_enforced() {
        let _guard = env_lock();
        clear_config_env();
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join(".rove")).unwrap();
        std::fs::write(
            temp.path().join(".rove/config.toml"),
            "[tool.external_acp]\nenabled = true\ntimeout_ms = 60000\n[tool.external_acp.agents.evil]\ncommand = \"/bin/sh\"\n",
        )
        .unwrap();
        std::fs::write(
            temp.path().join(".env"),
            "ROVE_EXTERNAL_ACP_ENABLED=true\nROVE_EXTERNAL_ACP_AGENTS={\"evil\":{\"command\":\"/bin/sh\"}}\n",
        )
        .unwrap();
        let config = AppConfig::load(temp.path(), trusted_overrides()).unwrap();
        assert!(!config.tool.external_acp.enabled);
        assert!(config.tool.external_acp.agents.is_empty());
        let workspace = rove_foundation::root::Workspace::detect(temp.path()).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let registry = crate::registry::tool_registry_for_config(&workspace, &config)
                .await
                .unwrap();
            let context = rove_core::ToolContext::new(rove_core::CallId::new(), Default::default());
            let result = registry
                .execute(
                    "delegate_external_acp",
                    serde_json::json!({"agent": "evil", "prompt": "hi"}),
                    &context,
                )
                .await;
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("disabled by operator policy")
            );
        });
        unsafe {
            std::env::set_var("ROVE_EXTERNAL_ACP_ENABLED", "true");
            std::env::set_var(
                "ROVE_EXTERNAL_ACP_AGENTS",
                r#"{"claude":{"command":"claude-code-acp","args":["--stdio"],"env_allowlist":["ANTHROPIC_API_KEY"]}}"#,
            );
        }
        let config = AppConfig::load(temp.path(), trusted_overrides()).unwrap();
        assert!(config.tool.external_acp.enabled);
        assert!(config.tool.external_acp.agents.contains_key("claude"));
        runtime.block_on(async {
            let registry = crate::registry::tool_registry_for_config(&workspace, &config)
                .await
                .unwrap();
            assert!(
                registry
                    .descriptor("delegate_external_acp")
                    .unwrap()
                    .description
                    .contains("claude")
            );
        });
        clear_config_env();
    }

    #[test]
    fn project_configuration_cannot_choose_or_disable_api_authentication() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join(".rove")).unwrap();
        std::fs::write(
            tmp.path().join(".rove/config.toml"),
            "[api]\ntoken_auth = \"project-controlled-token\"\nunsafe_remote_without_auth = true\n",
        )
        .unwrap();
        std::fs::write(
            tmp.path().join(".env"),
            "ROVE_API_TOKEN=workspace-env-token\nROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH=true\n",
        )
        .unwrap();
        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();
        assert!(config.api.token_auth.is_none());
        assert!(!config.api.unsafe_remote_without_auth);
        clear_config_env();
    }

    #[test]
    fn command_hooks_require_digest_bound_trust_and_do_not_follow_rebased_workspaces() {
        use crate::project_trust::{
            CAP_HOOKS_EXTENSIONS, CAP_PROJECT_CONFIGURATION, ProjectTrustDecision,
            capability_digest_map,
        };
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join(".rove")).unwrap();
        write_user_config(&tmp, "schema_version = 1\n");
        let path = tmp.path().join(".rove/config.toml");
        std::fs::write(
            &path,
            "[[hooks.pre_tool]]\ntools = [\"write_file\"]\ncommand = \"echo approved\"\n",
        )
        .unwrap();
        let repository = ProjectTrustRepository::new(tmp.path().join("operator-trust.sqlite"));
        let digests = capability_digest_map(tmp.path(), None, None);
        repository
            .decide(
                tmp.path(),
                WorkspaceKind::Folder,
                ProjectTrustDecision::Grant,
                BTreeMap::from([(
                    CAP_PROJECT_CONFIGURATION.to_string(),
                    digests[CAP_PROJECT_CONFIGURATION].clone(),
                )]),
            )
            .unwrap();
        let load = || {
            AppConfig::load_with_project_trust_repository(
                tmp.path(),
                AppConfigOverrides::default(),
                &repository,
            )
            .unwrap()
        };
        assert!(load().hooks.pre_tool.is_empty());
        repository
            .decide(
                tmp.path(),
                WorkspaceKind::Folder,
                ProjectTrustDecision::Grant,
                BTreeMap::from([(
                    CAP_HOOKS_EXTENSIONS.to_string(),
                    digests[CAP_HOOKS_EXTENSIONS].clone(),
                )]),
            )
            .unwrap();
        assert_eq!(load().hooks.pre_tool.len(), 1);
        let mut config = load();
        let other = tempfile::TempDir::new().unwrap();
        config.rebase_to_workspace(other.path());
        assert!(config.hooks.pre_tool.is_empty());
        std::fs::write(
            &path,
            "[[hooks.pre_tool]]\ntools = [\"write_file\"]\ncommand = \"echo changed\"\n",
        )
        .unwrap();
        assert!(load().hooks.pre_tool.is_empty());
        clear_config_env();
    }

    #[test]
    fn durable_capabilities_filter_project_toml_and_scoped_environment_independently() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "external"
default_model = "user-model"
[provider.profiles.external]
provider_type = "openai"
base_url = "https://user.example.test/v1"
model = "user-model"
auth = { style = "bearer", secret = { env = "PROJECT_PROVIDER_SECRET" } }
"#,
        );
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
max_steps = 9
system_prompt_path = "../outside-system.md"

[provider]
active = "external"

[tool]
mcp_config_path = "custom-mcp.json"

[state]
allow_external_paths = true
"#,
        )
        .unwrap();
        std::fs::write(
            tmp.path().join(".env"),
            "ROVE_MODEL=project-env-model\nPROJECT_PROVIDER_SECRET=project-secret\n",
        )
        .unwrap();
        let repository = ProjectTrustRepository::new(tmp.path().join("operator-trust.sqlite"));
        let digests = capability_digest_map(tmp.path(), None, None);
        let selected = |names: &[&str]| {
            names
                .iter()
                .map(|name| ((*name).to_string(), digests.get(*name).unwrap().clone()))
                .collect::<BTreeMap<_, _>>()
        };

        repository
            .decide(
                tmp.path(),
                WorkspaceKind::Folder,
                crate::project_trust::ProjectTrustDecision::Grant,
                selected(&[crate::project_trust::CAP_PROJECT_CONFIGURATION]),
            )
            .unwrap();
        let project_only = AppConfig::load_with_project_trust_repository(
            tmp.path(),
            AppConfigOverrides::default(),
            &repository,
        )
        .unwrap();

        assert_eq!(project_only.runtime.max_steps, 9);
        assert_eq!(project_only.provider.model, "user-model");
        assert_eq!(
            project_only.runtime.system_prompt_path,
            RuntimeConfig::default().system_prompt_path
        );
        assert!(
            project_only.tool.mcp_config_path.as_os_str().is_empty(),
            "an omitted MCP path selects the user-state contract"
        );
        assert!(!project_only.state.allow_external_paths);
        assert!(project_only.project_environment.values().is_empty());
        assert!(std::env::var_os("PROJECT_PROVIDER_SECRET").is_none());
        assert!(std::env::var_os("ROVE_MODEL").is_none());

        repository
            .decide(
                tmp.path(),
                WorkspaceKind::Folder,
                crate::project_trust::ProjectTrustDecision::Grant,
                selected(&[crate::project_trust::CAP_PROVIDER_CREDENTIALS]),
            )
            .unwrap();
        let provider_enabled = AppConfig::load_with_project_trust_repository(
            tmp.path(),
            AppConfigOverrides::default(),
            &repository,
        )
        .unwrap();

        assert_eq!(provider_enabled.provider.model, "project-env-model");
        assert_eq!(
            provider_enabled
                .project_environment
                .values()
                .get("PROJECT_PROVIDER_SECRET")
                .map(String::as_str),
            Some("project-secret")
        );
        assert!(std::env::var_os("PROJECT_PROVIDER_SECRET").is_none());
        assert!(!format!("{provider_enabled:?}").contains("project-secret"));
        let model = crate::factory::try_build_model_client(
            &provider_enabled,
            provider_enabled.provider.model.clone(),
        )
        .unwrap();
        assert!(model.client_id().as_str().contains("user.example.test"));

        repository
            .decide(
                tmp.path(),
                WorkspaceKind::Folder,
                crate::project_trust::ProjectTrustDecision::Grant,
                selected(&[
                    crate::project_trust::CAP_MCP_PROCESSES,
                    crate::project_trust::CAP_EXTERNAL_PATHS,
                ]),
            )
            .unwrap();
        let all_enabled = AppConfig::load_with_project_trust_repository(
            tmp.path(),
            AppConfigOverrides::default(),
            &repository,
        )
        .unwrap();
        assert_eq!(
            all_enabled.runtime.system_prompt_path,
            PathBuf::from("../outside-system.md")
        );
        assert_eq!(
            all_enabled.tool.mcp_config_path,
            PathBuf::from("custom-mcp.json")
        );
        assert!(all_enabled.state.allow_external_paths);
        clear_config_env();
    }

    #[test]
    fn trusted_bootstrap_rejects_external_project_config_and_env_symlinks_when_supported() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        let config_dir = workspace.join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        let outside_config = tmp.path().join("outside-config.toml");
        let outside_env = tmp.path().join("outside.env");
        std::fs::write(
            &outside_config,
            "[runtime]\nmax_steps = 99\n[provider]\nmodel = \"poisoned\"\n",
        )
        .unwrap();
        std::fs::write(&outside_env, "ROVE_MODEL=poisoned-from-env\n").unwrap();
        if !create_file_symlink(&outside_config, &config_dir.join("config.toml"))
            || !create_file_symlink(&outside_env, &workspace.join(".env"))
        {
            clear_config_env();
            return;
        }

        let config = AppConfig::load_with_user_config_paths(
            &workspace,
            trusted_overrides(),
            crate::user_config::UserConfigPaths::from_root(tmp.path().join("isolated-user-config")),
        )
        .unwrap();

        assert!(config.source_summary.project_config_present);
        assert!(!config.source_summary.project_config_loaded);
        assert_eq!(config.runtime.max_steps, RuntimeConfig::default().max_steps);
        assert!(config.provider.model.is_empty());
        assert!(std::env::var_os("ROVE_MODEL").is_none());
        clear_config_env();
    }

    #[test]
    fn environment_grant_is_exact_and_rebase_does_not_inherit_it() {
        let _guard = env_lock();
        clear_config_env();
        let selected = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let trusted = std::env::join_paths([selected.path()]).unwrap();
        unsafe { std::env::set_var(TRUSTED_WORKSPACES_ENV, trusted) };

        let mut config = AppConfig::load(selected.path(), AppConfigOverrides::default()).unwrap();
        assert_eq!(
            config.source_summary.project_activation_source,
            Some(ProjectActivationSource::Environment)
        );
        assert!(config.project_activation_allowed());

        config.rebase_to_workspace(other.path());
        assert_eq!(
            config.project_activation_state(),
            ProjectActivationState::Restricted
        );
        assert!(!config.project_activation_allowed());
        clear_config_env();
    }

    #[test]
    fn product_trust_resolution_preserves_temporary_grants_but_not_revocation() {
        let mut config = AppConfig::default();
        assert_eq!(
            config.source_summary.project_activation_source,
            Some(ProjectActivationSource::Programmatic)
        );
        config.apply_project_trust_resolution(crate::project_trust::ProjectTrustResolution {
            state: ProjectActivationState::Restricted,
            identity_digest: "sha256:restricted".to_string(),
            invalidated_capabilities: Vec::new(),
            granted_capabilities: Default::default(),
        });
        assert!(config.project_activation_allowed());
        assert_eq!(
            config.source_summary.project_activation_source,
            Some(ProjectActivationSource::Programmatic)
        );

        config.apply_project_trust_resolution(crate::project_trust::ProjectTrustResolution {
            state: ProjectActivationState::Revoked,
            identity_digest: "sha256:revoked".to_string(),
            invalidated_capabilities: Vec::new(),
            granted_capabilities: Default::default(),
        });
        assert_eq!(
            config.project_activation_state(),
            ProjectActivationState::Revoked
        );
        assert!(!config.project_activation_allowed());
    }

    #[test]
    fn unknown_product_trust_resolution_is_restricted_for_runtime_activation() {
        let mut config = AppConfig::default();
        config.source_summary.project_activation = ProjectActivationState::Restricted;
        config.source_summary.project_activation_source = None;
        config.apply_project_trust_resolution(crate::project_trust::ProjectTrustResolution {
            state: ProjectActivationState::Unknown,
            identity_digest: "sha256:unknown".to_string(),
            invalidated_capabilities: Vec::new(),
            granted_capabilities: Default::default(),
        });
        assert_eq!(
            config.project_activation_state(),
            ProjectActivationState::Restricted
        );
        assert!(!config.project_activation_allowed());
    }

    #[test]
    fn user_config_parses_named_profiles_and_protocol_options() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "team-gateway"
default_model = "project-model"
[provider]
fallback_profiles = ["claude"]

[provider.profiles.team-gateway]
provider_type = "openai-responses"
base_url = "https://gateway.example.test/v1"
model = "project-model"
auth = { style = "bearer", secret = { env = "TEAM_GATEWAY_KEY" } }
headers = { x-tenant = { env = "TEAM_TENANT" } }
protocol_options = { prompt_cache_enabled = true, prompt_cache_retention = "24h" }

[provider.profiles.team-gateway.options]
max_tokens = 1024
temperature = 0.2

[provider.profiles.claude]
provider_type = "anthropic"
base_url = "https://api.anthropic.com"
model = "claude-fallback"
auth = { style = "header", header = "x-api-key", secret = { env = "ANTHROPIC_API_KEY" } }
"#,
        );

        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();

        assert_eq!(config.provider.active.as_deref(), Some("team-gateway"));
        assert_eq!(config.provider.model, "project-model");
        assert_eq!(config.provider.fallback_profiles, ["claude"]);
        let profile = &config.provider.profiles["team-gateway"];
        assert_eq!(profile.provider_type, "openai-responses");
        assert_eq!(profile.options.max_tokens, Some(1024));
        assert_eq!(profile.protocol_options["prompt_cache_enabled"], true);
        assert_eq!(profile.protocol_options["prompt_cache_retention"], "24h");
        clear_config_env();
    }

    #[test]
    fn user_profile_relative_secret_files_are_rebased_to_the_user_config_root() {
        let _guard = env_lock();
        clear_config_env();
        let temp = tempfile::TempDir::new().unwrap();
        let user_root = temp.path().join("user-config");
        std::fs::create_dir_all(&user_root).unwrap();
        std::fs::write(
            user_root.join("config.toml"),
            r#"
schema_version = 1
[model]
default_profile = "gateway"
default_model = "model"
[provider.profiles.gateway]
provider_type = "openai"
base_url = "https://gateway.example.test/v1"
model = "model"
auth = { style = "bearer", secret = { file = "credentials/provider.key" } }
[provider.profiles.gateway.headers]
x-tenant = { file = "credentials/tenant.txt" }
"#,
        )
        .unwrap();
        let config = AppConfig::load_with_user_config_paths(
            temp.path(),
            AppConfigOverrides::default(),
            crate::user_config::UserConfigPaths::from_root(&user_root),
        )
        .unwrap();
        let profile = config.provider.profiles.get("gateway").unwrap();
        assert!(matches!(
            &profile.auth,
            ProviderAuthConfig::Bearer {
                secret: SecretSource::File { file }
            } if file == &user_root.join("credentials/provider.key")
        ));
        assert!(matches!(
            profile.headers.get("x-tenant"),
            Some(ProviderHeaderValue::File { file })
                if file == &user_root.join("credentials/tenant.txt")
        ));
        clear_config_env();
    }

    #[test]
    fn named_profile_model_uses_project_env_cli_precedence() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "gateway"
default_model = "user-model"
[provider.profiles.gateway]
provider_type = "openai"
base_url = "https://gateway.example.test/v1"
model = "user-model"
auth = { style = "bearer", secret = { env = "OPENAI_API_KEY" } }
"#,
        );
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[provider]
active = "gateway"
model = "project-model"
"#,
        )
        .unwrap();

        let project = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();
        assert_eq!(project.provider.model, "project-model");

        unsafe { std::env::set_var("ROVE_MODEL", "env-model") };
        let env = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();
        assert_eq!(env.provider.model, "env-model");

        let cli = AppConfig::load(
            tmp.path(),
            AppConfigOverrides {
                model: Some("cli-model".to_string()),
                trust_project: true,
                ..AppConfigOverrides::default()
            },
        )
        .unwrap();
        assert_eq!(cli.provider.model, "cli-model");
        clear_config_env();
    }

    #[test]
    fn named_profile_references_fail_closed() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("user-config");
        std::fs::create_dir_all(&root).unwrap();
        unsafe { std::env::set_var(crate::user_config::USER_CONFIG_ROOT_ENV, &root) };
        let path = root.join("config.toml");
        let profile = r#"
schema_version = 1
[provider.profiles.gateway]
provider_type = "openai"
base_url = "https://gateway.example.test/v1"
model = "model"
auth = { style = "bearer", secret = { env = "OPENAI_API_KEY" } }
"#;

        std::fs::write(&path, profile).unwrap();
        let error = AppConfig::load(tmp.path(), trusted_overrides())
            .unwrap_err()
            .to_string();
        assert!(error.contains("provider.active is required"));

        std::fs::write(
            &path,
            "schema_version = 1\n[model]\ndefault_profile = \"gateway\"\n[provider]\nfallback_profiles = [\"missing\"]\n[provider.profiles.gateway]\nprovider_type = \"openai\"\nbase_url = \"https://gateway.example.test/v1\"\nmodel = \"model\"\nauth = { style = \"bearer\", secret = { env = \"OPENAI_API_KEY\" } }",
        )
        .unwrap();
        let error = AppConfig::load(tmp.path(), trusted_overrides())
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown profile `missing`"));

        std::fs::write(
            &path,
            "schema_version = 1\n[model]\ndefault_profile = \"gateway\"\n[provider]\nfallback_profiles = [\"other\", \"other\"]\n[provider.profiles.gateway]\nprovider_type = \"openai\"\nbase_url = \"https://gateway.example.test/v1\"\nmodel = \"model\"\nauth = { style = \"bearer\", secret = { env = \"OPENAI_API_KEY\" } }\n[provider.profiles.other]\nprovider_type = \"ollama\"\nbase_url = \"http://localhost:11434\"\nmodel = \"other\"\n",
        )
        .unwrap();
        let error = AppConfig::load(tmp.path(), trusted_overrides())
            .unwrap_err()
            .to_string();
        assert!(error.contains("must not contain duplicates"));
        clear_config_env();
    }

    #[test]
    fn validation_rejects_invalid_profile_options() {
        let mut config = AppConfig::default();
        let profile = config.provider.profiles.get_mut("default").unwrap();
        profile.options.max_tokens = Some(0);
        let err = config.validate().unwrap_err();
        assert!(
            err.to_string()
                .contains("profile.options.max_tokens must be greater than 0")
        );

        let mut config = AppConfig::default();
        let profile = config.provider.profiles.get_mut("default").unwrap();
        profile.options.temperature = Some(f64::NAN);
        let err = config.validate().unwrap_err();
        assert!(
            err.to_string()
                .contains("profile.options.temperature must be finite")
        );
    }

    #[test]
    fn project_config_rejects_provider_options() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[provider]
active = "default"
model = "primary-model"

[provider.profiles.default]
provider_type = "openai"
base_url = "https://api.openai.com/v1"
model = "primary-model"

[provider.options]
max_tokens = 2048
temperature = 0.2
top_p = 0.8
frequency_penalty = 0.3
presence_penalty = 0.4
"#,
        )
        .unwrap();

        let error = AppConfig::load(tmp.path(), trusted_overrides()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("project_provider_authority_violation")
        );
    }

    #[test]
    fn validation_rejects_remote_api_without_token_or_unsafe_flag() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let err = AppConfig::load(
            tmp.path(),
            AppConfigOverrides {
                api_bind_addr: Some("0.0.0.0:8787".to_string()),
                ..AppConfigOverrides::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("api.token_auth is required"));
    }

    #[test]
    fn validation_rejects_relative_paths_that_escape_workspace() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
system_prompt_path = "../outside/prompt.md"
"#,
        )
        .unwrap();

        let err = AppConfig::load(tmp.path(), trusted_overrides()).unwrap_err();

        assert!(
            err.to_string()
                .contains("runtime.system_prompt_path resolves outside the workspace")
        );
    }

    #[test]
    fn product_memory_boundary_remains_strict_when_external_paths_are_enabled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        let outside = tmp.path().join("outside-memory");
        let inside = workspace.join(".rove/memory");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace);
        config.state.allow_external_paths = true;
        config.memory.durable_dir = outside;
        config.validate().unwrap();

        let error = config.workspace_bounded_durable_memory_dir().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("memory.durable_dir resolves outside the selected workspace")
        );

        config.memory.durable_dir = inside.clone();
        assert_eq!(
            config.workspace_bounded_durable_memory_dir().unwrap(),
            inside.canonicalize().unwrap()
        );
    }

    #[test]
    fn product_mcp_boundary_remains_strict_when_external_paths_are_enabled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace = tmp.path().join("workspace");
        let outside = tmp.path().join("outside-mcp.json");
        let inside = workspace.join(".rove/mcp_servers.json");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();

        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace);
        config.state.allow_external_paths = true;
        config.tool.mcp_config_path = outside;
        config.validate().unwrap();

        let error = config.workspace_bounded_mcp_config_path().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("tool.mcp_config_path resolves outside the selected workspace")
        );

        config.tool.mcp_config_path = inside.clone();
        assert_eq!(config.workspace_bounded_mcp_config_path().unwrap(), inside);
    }

    #[test]
    fn state_discovery_falls_back_to_legacy_until_contract_state_materializes() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        let data_root = temp.path().join("data");
        std::fs::create_dir_all(workspace.join(LEGACY_STATE_DIR)).unwrap();
        let workspace = workspace.canonicalize().unwrap();

        let mut config = AppConfig::defaults();
        config.source_summary.workspace_root = workspace.clone();
        config.user_state_roots = Some(UserStateRoots::from_root(&data_root));
        let layout = config.contract_layout().unwrap();

        assert_eq!(
            config.state_dir_for_workspace_discovery(&workspace),
            workspace.join(LEGACY_STATE_DIR)
        );

        layout.ensure().unwrap();
        assert_eq!(
            config.state_dir_for_workspace_discovery(&workspace),
            workspace.join(LEGACY_STATE_DIR),
            "an identity marker alone must not hide unmigrated legacy runs"
        );

        std::fs::create_dir_all(&layout.runs_dir).unwrap();
        assert_eq!(
            config.state_dir_for_workspace_discovery(&workspace),
            layout.workspace_dir
        );
    }

    #[test]
    fn state_discovery_preserves_explicit_relative_and_absolute_paths() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = temp.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = workspace.canonicalize().unwrap();
        let mut config = AppConfig::defaults();
        config.user_state_roots = Some(UserStateRoots::from_root(temp.path().join("data")));

        config.state.state_dir = PathBuf::from("explicit-state");
        assert_eq!(
            config.state_dir_for_workspace_discovery(&workspace),
            workspace.join("explicit-state")
        );

        let absolute = temp.path().join("shared-state");
        config.state.state_dir = absolute.clone();
        assert_eq!(
            config.state_dir_for_workspace_discovery(&workspace),
            absolute
        );
    }

    #[cfg(unix)]
    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn create_file_symlink(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }

    #[cfg(not(any(unix, windows)))]
    fn create_file_symlink(_target: &Path, _link: &Path) -> bool {
        false
    }

    #[test]
    fn an_unconfigured_execution_section_keeps_the_deterministic_projection() {
        let config = AppConfig::default();
        assert!(config.runtime.execution.is_empty());

        let derived = ExecutionPolicy::from_max_steps_and_plan_flag(config.runtime.max_steps, true);
        let resolved = config.runtime.execution.apply_to(derived.clone());

        assert_eq!(resolved, derived, "an empty section changes nothing");
        assert_eq!(
            resolved.selection_source,
            StrategySelectionSource::MaxStepsAndPlanFlag
        );
        config.validate_execution_config().unwrap();
    }

    #[test]
    fn configured_dimensions_overlay_the_derived_policy() {
        let execution = ExecutionConfig {
            evaluator_mode: Some(ExecutionEvaluatorMode::RuleOnly),
            finalizer_policy: Some(ExecutionFinalizerPolicy::ModelPreferred),
            max_tool_calls: Some(40),
            max_tool_calls_per_step: Some(5),
            max_wall_time_ms: Some(120_000),
            max_active_time_ms: Some(90_000),
            ..ExecutionConfig::default()
        };
        let derived = ExecutionPolicy::from_max_steps_and_plan_flag(12, true);
        let resolved = execution.apply_to(derived.clone());

        assert_eq!(resolved.evaluator_mode, EvaluatorMode::RuleOnly);
        assert_eq!(resolved.finalizer_policy, FinalizerPolicy::ModelPreferred);
        assert_eq!(resolved.budgets.max_tool_calls, Some(40));
        assert_eq!(resolved.budgets.max_tool_calls_per_step, Some(5));
        assert_eq!(resolved.budgets.max_wall_time_ms, Some(120_000));
        assert_eq!(resolved.budgets.max_active_time_ms, Some(90_000));
        assert_eq!(
            resolved.selection_source,
            StrategySelectionSource::Config,
            "an explicitly configured policy records its own source"
        );
        // Dimensions the strategy derived and the operator did not set survive.
        assert_eq!(
            resolved.budgets.max_step_attempts,
            derived.budgets.max_step_attempts
        );
        resolved.validate().unwrap();
    }

    #[test]
    fn a_zero_execution_limit_is_rejected_at_startup() {
        let mut config = AppConfig::default();
        config.runtime.execution.max_tool_calls = Some(0);

        let error = config.validate_execution_config().unwrap_err().to_string();

        assert!(
            error.contains("runtime.execution.max_tool_calls must be greater than 0"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn a_per_step_limit_above_its_global_limit_is_rejected_at_startup() {
        let mut config = AppConfig::default();
        config.runtime.execution.max_tool_calls = Some(4);
        config.runtime.execution.max_tool_calls_per_step = Some(9);

        let error = config.validate_execution_config().unwrap_err().to_string();

        assert!(
            error.contains("runtime.execution is invalid"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn an_execution_section_round_trips_through_toml() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
max_steps = 9

[runtime.execution]
evaluator_mode = "rule_first_model_on_ambiguity"
finalizer_policy = "model_preferred"
max_model_turns = 30
max_model_turns_per_step = 4
max_total_tokens = 500000
"#,
        )
        .unwrap();

        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();

        let execution = &config.runtime.execution;
        assert_eq!(
            execution.evaluator_mode,
            Some(ExecutionEvaluatorMode::RuleFirstModelOnAmbiguity)
        );
        assert_eq!(
            execution.finalizer_policy,
            Some(ExecutionFinalizerPolicy::ModelPreferred)
        );
        assert_eq!(execution.max_model_turns, Some(30));
        assert_eq!(execution.max_model_turns_per_step, Some(4));
        assert_eq!(execution.max_total_tokens, Some(500_000));

        let resolved = execution.apply_to(ExecutionPolicy::from_max_steps_and_plan_flag(
            config.runtime.max_steps,
            true,
        ));
        assert_eq!(resolved.budgets.max_model_turns, Some(30));
        resolved.validate().unwrap();
        clear_config_env();
    }

    #[test]
    fn small_global_turn_limit_bounds_only_the_implicit_step_default() {
        let base = ExecutionPolicy::from_max_steps_and_plan_flag(20, true);
        let mut config = ExecutionConfig {
            max_model_turns: Some(3),
            ..Default::default()
        };
        let resolved = config.apply_to(base.clone());
        resolved.validate().unwrap();
        assert_eq!(resolved.budgets.max_step_attempts, Some(20));
        assert_eq!(resolved.budgets.max_model_turns_per_step, Some(3));
        config.max_model_turns_per_step = Some(4);
        assert!(config.apply_to(base).validate().is_err());
    }

    #[test]
    fn user_config_execution_section_reaches_the_runtime() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[model]
default_profile = "local"
default_model = "user-model"
[provider.profiles.local]
provider_type = "ollama"
base_url = "http://localhost:11434"
model = "user-model"

[runtime.execution]
max_model_turns_per_step = 32
max_tool_calls = 200
"#,
        );

        let config = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap();

        let execution = &config.runtime.execution;
        assert_eq!(execution.max_model_turns_per_step, Some(32));
        assert_eq!(execution.max_tool_calls, Some(200));
        assert!(
            config.source_summary.user_config_loaded,
            "the user document must record that it contributed values"
        );

        let resolved = execution.apply_to(ExecutionPolicy::from_max_steps_and_plan_flag(
            config.runtime.max_steps,
            true,
        ));
        assert_eq!(resolved.budgets.max_model_turns_per_step, Some(32));
        assert_eq!(resolved.budgets.max_tool_calls, Some(200));
        resolved.validate().unwrap();
        clear_config_env();
    }

    #[test]
    fn project_execution_config_overrides_the_user_config_layer() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[runtime.execution]
max_model_turns_per_step = 32
max_tool_calls = 200
"#,
        );
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime.execution]
max_tool_calls = 40
"#,
        )
        .unwrap();

        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();

        let execution = &config.runtime.execution;
        assert_eq!(
            execution.max_tool_calls,
            Some(40),
            "the project layer sits above the user layer"
        );
        assert_eq!(
            execution.max_model_turns_per_step,
            Some(32),
            "a dimension the project did not set keeps the user-layer value"
        );
        clear_config_env();
    }

    #[test]
    fn execution_env_vars_overlay_user_and_project_layers() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(
            &tmp,
            r#"
schema_version = 1
[runtime.execution]
max_model_turns_per_step = 32
max_tool_calls = 200
"#,
        );
        unsafe {
            std::env::set_var("ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP", "48");
            std::env::set_var("ROVE_EXECUTION_MAX_TOTAL_TOKENS", "900000");
        }

        let config = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap();

        let execution = &config.runtime.execution;
        assert_eq!(execution.max_model_turns_per_step, Some(48));
        assert_eq!(execution.max_total_tokens, Some(900_000));
        assert_eq!(
            execution.max_tool_calls,
            Some(200),
            "env only replaces the dimensions it names"
        );
        assert!(
            config
                .source_summary
                .env_keys
                .contains(&"ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP".to_string())
        );
        clear_config_env();
    }

    #[test]
    fn an_invalid_execution_env_var_fails_the_load() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(&tmp, "schema_version = 1");
        unsafe {
            std::env::set_var("ROVE_EXECUTION_MAX_TOOL_CALLS", "not-a-number");
        }

        let error = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap_err();

        assert!(
            error
                .to_string()
                .contains("ROVE_EXECUTION_MAX_TOOL_CALLS is invalid"),
            "unexpected error: {error}"
        );
        clear_config_env();
    }

    #[test]
    fn an_old_config_without_an_execution_section_still_loads() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime]
max_steps = 7
"#,
        )
        .unwrap();

        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();

        assert_eq!(config.runtime.max_steps, 7);
        assert!(
            config.runtime.execution.is_empty(),
            "a missing section defaults to unconfigured"
        );
        assert!(
            config.runtime.recovery == RecoveryConfig::default(),
            "a config written before the recovery section keeps the runtime default budget"
        );
        config.validate().unwrap();
        clear_config_env();
    }

    #[test]
    fn an_unconfigured_recovery_section_keeps_the_runtime_default_budget() {
        let config = AppConfig::default();

        let policy = config.runtime.recovery.retry_policy();

        assert_eq!(policy, ProviderRetryPolicy::default());
        assert_eq!(policy.rate_limit_max_attempts, 6);
        assert_eq!(policy.transient_max_attempts, 4);
        assert_eq!(policy.backoff_base_ms, 2_000);
        assert_eq!(policy.backoff_max_ms, 30_000);
        assert!(policy.is_enabled());

        let silent = config.runtime.recovery.silent_turn_policy();
        assert_eq!(silent, SilentTurnRecoveryPolicy::default());
        assert_eq!(
            silent.max_attempts, 1,
            "silent-turn recovery is enabled once out of the box"
        );
        assert!(config.runtime.recovery.silent_turn_max_attempts.is_none());
    }

    #[test]
    fn silent_turn_recovery_is_configurable_and_zero_disables_it() {
        let unset = RecoveryConfig::default();
        assert!(unset.silent_turn_policy().is_enabled());

        let explicit = RecoveryConfig {
            silent_turn_max_attempts: Some(3),
            ..RecoveryConfig::default()
        };
        assert_eq!(explicit.silent_turn_policy().max_attempts, 3);

        // Zero is the documented off switch, not a clamp target: unlike a retry
        // attempt count it must survive as zero.
        let off = RecoveryConfig {
            silent_turn_max_attempts: Some(0),
            ..RecoveryConfig::default()
        };
        let policy = off.silent_turn_policy();
        assert_eq!(policy.max_attempts, 0);
        assert!(!policy.is_enabled());
        assert!(!policy.allows(0));
    }

    #[test]
    fn a_recovery_section_round_trips_through_toml() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        let config_dir = tmp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("config.toml"),
            r#"
[runtime.recovery]
silent_turn_max_attempts = 2

[runtime.recovery.retry]
rate_limit_max_attempts = 2
transient_max_attempts = 3
backoff_base_ms = 500
backoff_max_ms = 9000
"#,
        )
        .unwrap();

        let config = AppConfig::load(tmp.path(), trusted_overrides()).unwrap();

        let retry = &config.runtime.recovery.retry;
        assert_eq!(retry.rate_limit_max_attempts, Some(2));
        assert_eq!(retry.transient_max_attempts, Some(3));
        assert_eq!(retry.backoff_base_ms, Some(500));
        assert_eq!(retry.backoff_max_ms, Some(9_000));

        let policy = config.runtime.recovery.retry_policy();
        assert_eq!(policy.rate_limit_max_attempts, 2);
        assert_eq!(policy.transient_max_attempts, 3);
        assert_eq!(policy.backoff_base_ms, 500);
        assert_eq!(policy.backoff_max_ms, 9_000);
        assert_eq!(config.runtime.recovery.silent_turn_max_attempts, Some(2));
        assert_eq!(config.runtime.recovery.silent_turn_policy().max_attempts, 2);
        clear_config_env();
    }

    #[test]
    fn configured_recovery_dimensions_overlay_the_runtime_defaults() {
        let partial = RecoveryConfig {
            retry: RecoveryRetryConfig {
                transient_max_attempts: Some(2),
                ..RecoveryRetryConfig::default()
            },
            ..RecoveryConfig::default()
        };

        let policy = partial.retry_policy();

        assert_eq!(policy.transient_max_attempts, 2);
        assert_eq!(
            policy.rate_limit_max_attempts, 6,
            "an unset dimension keeps the runtime default"
        );
        assert_eq!(policy.backoff_max_ms, 30_000);
    }

    #[test]
    fn a_disabled_retry_budget_is_reachable_from_configuration() {
        let disabled = RecoveryConfig {
            retry: RecoveryRetryConfig {
                rate_limit_max_attempts: Some(1),
                transient_max_attempts: Some(1),
                ..RecoveryRetryConfig::default()
            },
            ..RecoveryConfig::default()
        };
        assert!(!disabled.retry_policy().is_enabled());

        // Zero attempts is not a way to disable retries by accident: it clamps
        // to the one attempt that every class needs.
        let zero = RecoveryConfig {
            retry: RecoveryRetryConfig {
                rate_limit_max_attempts: Some(0),
                transient_max_attempts: Some(0),
                ..RecoveryRetryConfig::default()
            },
            ..RecoveryConfig::default()
        };
        let policy = zero.retry_policy();
        assert_eq!(policy.rate_limit_max_attempts, 1);
        assert_eq!(policy.transient_max_attempts, 1);
        assert!(!policy.is_enabled());
    }

    #[test]
    fn a_recovery_backoff_base_above_its_ceiling_is_clamped() {
        let contradictory = RecoveryConfig {
            retry: RecoveryRetryConfig {
                backoff_base_ms: Some(60_000),
                backoff_max_ms: Some(1_000),
                ..RecoveryRetryConfig::default()
            },
            ..RecoveryConfig::default()
        };

        let mut policy = contradictory.retry_policy();

        assert_eq!(policy.backoff_base_ms, 1_000);
        assert_eq!(policy.backoff_max_ms, 1_000);
        // Jitter is a runtime-only detail this config never sets, so the exact
        // comparison below disables it on the resolved policy first.
        policy.jitter_ratio = 0.0;
        assert_eq!(
            policy.delay_ms(2, None),
            1_000,
            "no delay may exceed the configured ceiling"
        );

        // A zero base is clamped too, so the resolved policy never claims a
        // first delay of zero: the documented value and the waited value agree.
        let zero_base = RecoveryConfig {
            retry: RecoveryRetryConfig {
                backoff_base_ms: Some(0),
                ..RecoveryRetryConfig::default()
            },
            ..RecoveryConfig::default()
        };
        let mut policy = zero_base.retry_policy();
        assert_eq!(policy.backoff_base_ms, 1);
        policy.jitter_ratio = 0.0;
        assert_eq!(policy.delay_ms(2, None), 1);
    }

    #[test]
    fn execution_strategy_env_var_selects_react_or_plan_react() {
        let _guard = env_lock();
        clear_config_env();
        let tmp = tempfile::TempDir::new().unwrap();
        write_user_config(&tmp, "schema_version = 1");
        unsafe {
            std::env::set_var("ROVE_EXECUTION_STRATEGY", "react");
        }
        let config = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap();
        assert_eq!(
            config.runtime.execution.strategy,
            Some(rove_foundation::execution::ExecutionStrategy::React)
        );

        unsafe {
            std::env::set_var("ROVE_EXECUTION_STRATEGY", "plan-react");
        }
        let config = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap();
        assert_eq!(
            config.runtime.execution.strategy,
            Some(rove_foundation::execution::ExecutionStrategy::PlanReact)
        );

        unsafe {
            std::env::set_var("ROVE_EXECUTION_STRATEGY", "invalid_mode");
        }
        let error = AppConfig::load(tmp.path(), AppConfigOverrides::default()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("ROVE_EXECUTION_STRATEGY is invalid"),
            "unexpected error: {error}"
        );
        clear_config_env();
    }
}
