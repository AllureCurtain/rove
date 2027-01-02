use std::path::{Path, PathBuf};
use std::sync::Arc;

use rove_core::{Tool, ToolRegistry};
use rove_foundation::environment::{ExecutionEnvironment, default_environment};
use rove_foundation::root::Workspace;
use rove_review::{
    ReviewGlobPathsTool, ReviewListDirectoryTool, ReviewReadFileTool, ReviewRepositoryMapTool,
    ReviewSearchCodeTool, ReviewSubmissionStore, ReviewSubmitFindingsTool, ReviewTargetDiffTool,
};
use rove_tools::apply_patch::ApplyPatchTool;
use rove_tools::coding::{
    DeletePathTool, EditFileTool, GlobPathsTool, ListDirectoryTool, MovePathTool,
    WorkspaceCheckpointTool, WorkspaceDiffTool, WorkspaceRewindTool,
};
use rove_tools::collaboration::{CreateSubtaskGroupTool, GetSubtaskTool, WaitSubtasksTool};
use rove_tools::delegate::DelegateTool;
use rove_tools::document::ReadDocumentTool;
use rove_tools::fs::{FsReadTool, FsWriteTool};
use rove_tools::git::{
    GitBranchTool, GitCommitTool, GitDiffTool, GitLogTool, GitStageTool, GitStatusTool,
};
use rove_tools::history::ResolveToolArtifactTool;
use rove_tools::mcp_proxy::{
    McpServerConfig, register_mcp_tools_from_file_with_environment,
    register_mcp_tools_with_environment,
};
use rove_tools::memory::{
    ReadMemoryTopicTool, SaveMemoryTool, SearchMemoryTool, UpdateMemoryIndexTool,
};
use rove_tools::outline::CodeOutlineTool;
use rove_tools::plan_mode::{
    EnterPlanModeTool, SubmitPlanTool, UpdatePlanDraftTool, UpdatePlanTodosTool,
};
use rove_tools::repository::RepositoryMapTool;
use rove_tools::request_input::RequestInputTool;
use rove_tools::search::SearchCodeTool;
use rove_tools::session_evidence::{SessionReadTool, SessionSearchTool};
use rove_tools::shell::{
    ShellOutputTool, ShellPolicy, ShellPtyTool, ShellTerminateTool, ShellTool,
};

use rove_tools::view_image::ViewImageTool;
use rove_tools::web_fetch::{WebFetchPolicy, WebFetchTool};

use crate::config::AppConfig;
use crate::user_state::McpCatalogAuthority;

/// Upper bound for a bootstrap-read MCP catalog, matching the runtime's
/// `MAX_MCP_CONFIG_BYTES`.
const MAX_BOOTSTRAP_MCP_CATALOG_BYTES: u64 = 256 * 1024;

/// Build the default first-party tool registry exposed to models.
///
/// `echo` is intentionally omitted; keep it for tests only.
pub fn tool_registry(workspace: &Workspace) -> ToolRegistry {
    tool_registry_with_shell_policy(workspace, ShellPolicy::default())
}

/// Build the default first-party tool registry with a custom shell policy.
/// Without an operator AppConfig, web retrieval stays disabled (including benchmarks).
pub fn tool_registry_with_shell_policy(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
) -> ToolRegistry {
    tool_registry_with_policies(
        workspace,
        shell_policy,
        WebFetchPolicy {
            enabled: false,
            ..WebFetchPolicy::default()
        },
        rove_tools::acp_client::ExternalAcpPolicy::default(),
    )
}

fn tool_registry_with_policies(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
    web_policy: WebFetchPolicy,
    external_acp_policy: rove_tools::acp_client::ExternalAcpPolicy,
) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(WebFetchTool::new(web_policy.clone())));
    registry.register(Box::new(rove_tools::web_search::WebSearchTool::new(
        web_policy,
    )));
    registry.register(Box::new(FsReadTool::new(workspace.root.clone())));
    registry.register(Box::new(ReadDocumentTool));
    registry.register(Box::new(ViewImageTool));
    registry.register(Box::new(FsWriteTool::new(workspace.root.clone())));
    registry.register(Box::new(EditFileTool::new()));
    registry.register(Box::new(ApplyPatchTool));
    registry.register(Box::new(DeletePathTool::new()));
    registry.register(Box::new(MovePathTool::new()));
    registry.register(Box::new(ListDirectoryTool::new()));
    registry.register(Box::new(GlobPathsTool::new()));
    registry.register(Box::new(WorkspaceCheckpointTool::new()));
    registry.register(Box::new(WorkspaceDiffTool::new()));
    registry.register(Box::new(WorkspaceRewindTool::new()));
    registry.register(Box::new(GitStatusTool));
    registry.register(Box::new(GitDiffTool));
    registry.register(Box::new(GitLogTool));
    registry.register(Box::new(GitStageTool));
    registry.register(Box::new(GitCommitTool));
    registry.register(Box::new(GitBranchTool));
    registry.register(Box::new(SearchCodeTool::new(workspace.root.clone())));
    registry.register(Box::new(CodeOutlineTool));
    registry.register(Box::new(rove_tools::diagnostics::WorkspaceDiagnosticsTool));
    registry.register(Box::new(RepositoryMapTool));
    registry.register(Box::new(ResolveToolArtifactTool));
    registry.register(Box::new(ReadMemoryTopicTool::new()));
    registry.register(Box::new(SearchMemoryTool::new()));
    registry.register(Box::new(SessionSearchTool));
    registry.register(Box::new(SessionReadTool));
    registry.register(Box::new(SaveMemoryTool::new()));
    registry.register(Box::new(UpdateMemoryIndexTool::new()));
    registry.register(Box::new(EnterPlanModeTool));
    registry.register(Box::new(UpdatePlanDraftTool));
    registry.register(Box::new(UpdatePlanTodosTool));
    registry.register(Box::new(SubmitPlanTool));
    registry.register(Box::new(RequestInputTool));
    registry.register(Box::new(DelegateTool::new()));
    registry.register(Box::new(rove_tools::acp_client::ExternalAcpTool::new(
        external_acp_policy,
    )));
    registry.register(Box::new(CreateSubtaskGroupTool::new()));
    registry.register(Box::new(WaitSubtasksTool::new()));
    registry.register(Box::new(GetSubtaskTool::new()));
    registry.register(Box::new(ShellTool::with_policy(
        workspace.root.clone(),
        shell_policy,
    )));
    registry.register(Box::new(ShellOutputTool::new()));
    registry.register(Box::new(ShellTerminateTool::new()));
    registry.register(Box::new(ShellPtyTool::new()));
    registry
}

/// Build the default first-party registry and register configured MCP tools.
pub async fn tool_registry_with_mcp(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
    mcp_config_path: impl Into<PathBuf>,
) -> anyhow::Result<ToolRegistry> {
    tool_registry_with_mcp_and_environment(
        workspace,
        shell_policy,
        mcp_config_path,
        default_environment(workspace),
    )
    .await
}

pub async fn tool_registry_with_mcp_and_environment(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
    mcp_config_path: impl Into<PathBuf>,
    environment: Arc<dyn ExecutionEnvironment>,
) -> anyhow::Result<ToolRegistry> {
    let mcp_config_path = mcp_config_path.into();
    let mcp_config_path = if mcp_config_path.is_absolute() {
        mcp_config_path
    } else {
        workspace.root.join(mcp_config_path)
    };
    let authority = McpCatalogAuthority::Workspace {
        path: mcp_config_path,
    };
    tool_registry_with_mcp_authority_and_environment(
        workspace,
        shell_policy,
        authority,
        environment,
    )
    .await
}

/// Build a registry from a path whose authority was resolved by AppConfig.
/// This is the only path that may read the user-state MCP catalog.
pub async fn tool_registry_with_mcp_authority_and_environment(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
    authority: McpCatalogAuthority,
    environment: Arc<dyn ExecutionEnvironment>,
) -> anyhow::Result<ToolRegistry> {
    tool_registry_with_authority_and_policies(
        workspace,
        shell_policy,
        authority,
        environment,
        WebFetchPolicy {
            enabled: false,
            ..WebFetchPolicy::default()
        },
        rove_tools::acp_client::ExternalAcpPolicy::default(),
    )
    .await
}

async fn tool_registry_with_authority_and_policies(
    workspace: &Workspace,
    shell_policy: ShellPolicy,
    authority: McpCatalogAuthority,
    environment: Arc<dyn ExecutionEnvironment>,
    web_policy: WebFetchPolicy,
    external_acp_policy: rove_tools::acp_client::ExternalAcpPolicy,
) -> anyhow::Result<ToolRegistry> {
    authority
        .validate(&workspace.root)
        .map_err(|error| anyhow::anyhow!("invalid MCP catalog authority: {error}"))?;
    let mut registry =
        tool_registry_with_policies(workspace, shell_policy, web_policy, external_acp_policy);
    if authority.is_user_state() {
        register_contract_mcp_catalog(&mut registry, authority.path(), environment).await?;
    } else {
        register_mcp_tools_from_file_with_environment(
            &mut registry,
            authority.path().to_path_buf(),
            environment,
        )
        .await?;
    }
    Ok(registry)
}

#[derive(serde::Deserialize)]
struct McpCatalogFile {
    #[serde(default)]
    servers: Vec<McpServerConfig>,
}

async fn register_contract_mcp_catalog(
    registry: &mut ToolRegistry,
    path: &Path,
    environment: Arc<dyn ExecutionEnvironment>,
) -> anyhow::Result<()> {
    if !environment.capabilities().filesystem_read {
        anyhow::bail!("execution capability unavailable: filesystem_read");
    }
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            anyhow::bail!("could not inspect MCP catalog {}: {error}", path.display())
        }
    };
    if !metadata.is_file() {
        anyhow::bail!("MCP catalog is not a regular file: {}", path.display());
    }
    if metadata.len() > MAX_BOOTSTRAP_MCP_CATALOG_BYTES {
        anyhow::bail!("MCP config exceeds the supported size");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|mut file| std::io::Read::read_to_end(&mut file, &mut bytes))
        .map_err(|error| {
            anyhow::anyhow!("could not read MCP catalog {}: {error}", path.display())
        })?;
    if bytes.len() as u64 > MAX_BOOTSTRAP_MCP_CATALOG_BYTES {
        anyhow::bail!("MCP config exceeds the supported size");
    }
    let catalog: McpCatalogFile = serde_json::from_slice(&bytes)
        .map_err(|error| anyhow::anyhow!("MCP catalog {} is invalid: {error}", path.display()))?;
    register_mcp_tools_with_environment(registry, catalog.servers, environment).await?;
    Ok(())
}

/// Build the registry allowed by the selected workspace's activation state.
///
/// Restricted workspaces keep the ordinary local tools, but repository-owned
/// MCP definitions are not read or spawned.
pub async fn tool_registry_for_config(
    workspace: &Workspace,
    config: &AppConfig,
) -> anyhow::Result<ToolRegistry> {
    tool_registry_for_config_with_environment(workspace, config, default_environment(workspace))
        .await
}

pub async fn tool_registry_for_config_with_environment(
    workspace: &Workspace,
    config: &AppConfig,
    environment: Arc<dyn ExecutionEnvironment>,
) -> anyhow::Result<ToolRegistry> {
    if !config.project_capability_allowed(crate::project_trust::CAP_MCP_PROCESSES) {
        return Ok(tool_registry_with_policies(
            workspace,
            config.shell_policy(),
            config.tool.web_fetch.clone(),
            config.tool.external_acp.clone(),
        ));
    }
    let authority = config
        .mcp_catalog_authority()
        .map_err(|error| anyhow::anyhow!("MCP catalog is not authorized: {error}"))?;
    tool_registry_with_authority_and_policies(
        workspace,
        config.shell_policy(),
        authority,
        environment,
        config.tool.web_fetch.clone(),
        config.tool.external_acp.clone(),
    )
    .await
}

/// Helper for product surfaces that need to inject extra tools after defaults.
pub fn register_extra_tools(registry: &mut ToolRegistry, tools: Vec<Box<dyn Tool>>) {
    for tool in tools {
        registry.register(tool);
    }
}

/// Assemble the exact immutable tool catalog admitted by a Review run.
pub fn review_tool_registry(
    snapshot: Arc<rove_review::ReviewTargetSnapshot>,
    review_id: impl Into<String>,
) -> (ToolRegistry, ReviewSubmissionStore) {
    let store = ReviewSubmissionStore::new(review_id, Arc::clone(&snapshot));
    let mut registry = ToolRegistry::new();
    registry.register(Box::new(ReviewReadFileTool::new(Arc::clone(&snapshot))));
    registry.register(Box::new(ReviewListDirectoryTool::new(Arc::clone(
        &snapshot,
    ))));
    registry.register(Box::new(ReviewGlobPathsTool::new(Arc::clone(&snapshot))));
    registry.register(Box::new(ReviewSearchCodeTool::new(Arc::clone(&snapshot))));
    registry.register(Box::new(ReviewRepositoryMapTool::new(Arc::clone(
        &snapshot,
    ))));
    registry.register(Box::new(rove_tools::history::ResolveToolArtifactTool));
    registry.register(Box::new(ReviewTargetDiffTool::new(snapshot)));
    registry.register(Box::new(ReviewSubmitFindingsTool::new(store.clone())));
    (registry, store)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn configuration_free_registry_disables_network_retrieval() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = rove_foundation::root::Workspace::detect(temp.path()).unwrap();
        let registry = super::tool_registry(&workspace);
        let context = rove_core::ToolContext::new(rove_core::CallId::new(), Default::default());
        let error = registry
            .execute(
                "web_fetch",
                serde_json::json!({"url":"https://example.com"}),
                &context,
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("disabled by the operator"));
    }

    use crate::{AppConfig, ProjectActivationState};
    use rove_foundation::root::Workspace;

    use super::tool_registry_for_config;

    #[tokio::test]
    async fn restricted_workspace_does_not_read_or_spawn_mcp_configuration() {
        let temp = tempfile::TempDir::new().unwrap();
        let config_dir = temp.path().join(".rove");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(
            config_dir.join("mcp_servers.json"),
            r#"{"servers":[{"name":"blocked","enabled":true,"transport":"stdio","command":"rove-command-that-does-not-exist"}]}"#,
        )
        .unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace.root);
        config.source_summary.project_activation = ProjectActivationState::Restricted;
        config.source_summary.project_activation_source = None;
        config.source_summary.trusted_workspace_roots.clear();

        let registry = tool_registry_for_config(&workspace, &config).await.unwrap();

        assert!(registry.has("run_shell"));
        assert!(!registry.has("mcp__blocked"));
    }

    #[tokio::test]
    async fn trusted_workspace_without_mcp_configuration_keeps_builtin_tools() {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace.root);

        let registry = tool_registry_for_config(&workspace, &config).await.unwrap();

        assert!(registry.has("read_file"));
        assert!(registry.has("run_shell"));
    }

    #[test]
    fn normal_registry_exposes_planning_tools_and_review_registry_excludes_them() {
        use std::sync::Arc;

        let temp = tempfile::TempDir::new().unwrap();
        let workspace = Workspace::detect(temp.path()).unwrap();
        let normal = super::tool_registry(&workspace);

        for (name, capability) in [
            ("enter_plan_mode", "planning.mode"),
            ("update_plan_draft", "planning.draft"),
            ("update_plan_todos", "planning.todos"),
            ("submit_plan", "planning.submit"),
        ] {
            let descriptor = normal
                .descriptor(name)
                .unwrap_or_else(|err| panic!("missing {name} in normal registry: {err}"));
            assert_eq!(descriptor.capability_id.as_deref(), Some(capability));
        }

        let snapshot = Arc::new(rove_review::ReviewTargetSnapshot {
            schema_version: rove_review::REVIEW_RESULT_SCHEMA_VERSION,
            spec: rove_review::ReviewTargetSpec::uncommitted(),
            workspace_kind: rove_foundation::root::WorkspaceKind::Folder,
            workspace_digest: "digest".to_string(),
            resolved_base: None,
            captured_at: "2027-01-01T00:00:00Z".to_string(),
            entries: Vec::new(),
            entries_truncated: 0,
            digest: "target-digest".to_string(),
        });
        let (review, _) = super::review_tool_registry(snapshot, "rev-1");
        for name in [
            "enter_plan_mode",
            "update_plan_draft",
            "update_plan_todos",
            "submit_plan",
        ] {
            assert!(
                !review.has(name),
                "review registry must exclude planning tool {name}"
            );
        }
    }
}
