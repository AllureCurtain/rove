//! Engine assembly, workspace/config resolution, background maintenance tasks.

use super::*;

pub(crate) struct JobProviders {
    pub(crate) approval_provider: Option<Arc<dyn ToolApprovalProvider>>,
    pub(crate) plan_approval_provider: Option<Arc<dyn PlanApprovalProvider>>,
}

pub(crate) fn job_providers_for_record(
    record: &Arc<JobRecord>,
    index: &StateIndex,
    approval_policy: ApprovalPolicy,
) -> JobProviders {
    // Product sessions can start in `Auto` or `Never`, enter `/plan`, and
    // approve execution under `Ask`. Mount `ApiApprovalProvider` whenever the
    // job belongs to a product session (or starts in `Ask`) so subsequent
    // destructive tools open approval prompts instead of silently rejecting.
    let approval_provider = (record.product_session_id.is_some()
        || approval_policy == ApprovalPolicy::Ask)
        .then(|| {
            Arc::new(ApiApprovalProvider {
                record: record.clone(),
                index: index.clone(),
            }) as Arc<dyn ToolApprovalProvider>
        });
    // Attach the plan gate for every product-session turn regardless of initial
    // `approval_policy`: shared-loop Plan Mode works under `Ask`, `Auto`, and
    // `Never`, whereas generic `/jobs` runs have no UI surface to answer it.
    let plan_approval_provider = record.product_session_id.is_some().then(|| {
        Arc::new(ApiPlanApprovalProvider {
            record: record.clone(),
        }) as Arc<dyn PlanApprovalProvider>
    });
    JobProviders {
        approval_provider,
        plan_approval_provider,
    }
}

pub(crate) async fn assemble_job_engine(
    state: &ApiState,
    message: &str,
    req: &CreateJobRequest,
    record: Arc<JobRecord>,
    approval_policy: ApprovalPolicy,
) -> anyhow::Result<Engine> {
    let mut config = record.config.clone();
    if record.product_session_id.is_some() {
        config.pinned_mcp_catalog = Some(config.workspace_bounded_mcp_config_path()?);
    }
    let model_id = record
        .run_model_snapshot
        .as_ref()
        .map(|snapshot| snapshot.model.clone())
        .or_else(|| {
            record
                .product_model_config
                .as_ref()
                .map(|model_config| model_config.model.clone())
        })
        .or_else(|| req.model.clone())
        .unwrap_or_else(|| config.provider.model.clone());
    let model: Box<dyn ModelClient> = match model_id.as_str() {
        "fake" => Box::new(FakeModelClient::new(format!("fake response: {message}"))),
        "fake-raw" => Box::new(FakeModelClient::with_compatibility_text(
            message.to_string(),
        )),
        _ => build_model_client_with_health(&config, model_id, state.inner.model_health.clone()),
    };

    let workspace = record.workspace.clone();
    let state_store = state_store_for_record(&record);
    let input_provider: Arc<dyn UserInputProvider> = Arc::new(ApiInputProvider {
        record: record.clone(),
        index: state_store.index.clone(),
    });
    let JobProviders {
        approval_provider,
        plan_approval_provider,
    } = job_providers_for_record(&record, &state_store.index, approval_policy);

    let collaboration_task = match record.product_session_id.as_ref() {
        Some(session_id) => match state.inner.collaboration.as_ref() {
            Some(collaboration) => {
                let task = collaboration
                    .get_task_by_child_session(session_id.to_string())
                    .await?;
                if task.is_none()
                    && collaboration
                        .is_child_session(session_id.to_string())
                        .await?
                {
                    anyhow::bail!("collaboration child session has no role attribution");
                }
                task
            }
            None => None,
        },
        None => None,
    };
    let workbench = match (
        record.product_session_id.as_ref(),
        record.followup_control_id.as_ref(),
    ) {
        (Some(session_id), Some(control_id)) => {
            state
                .workbench_control()
                .map_err(anyhow::Error::new)?
                .get_context(session_id, control_id)
                .await?
        }
        (None, Some(_)) => anyhow::bail!("product workbench control is missing its session"),
        _ => ProductTurnWorkbenchRequest::default(),
    };
    let mut extra_tools: Vec<Box<dyn rove_core::Tool>> = Vec::new();
    let mut knowledge_metadata = Vec::new();
    let mut prepared_skill_run = None;
    if let Some(session_id) = record.product_session_id.as_ref() {
        match product::knowledge::prepare_knowledge_run(
            state,
            &record,
            session_id,
            workbench.action.as_ref(),
        )
        .await
        {
            Ok(knowledge) => {
                knowledge_metadata = knowledge.metadata_instructions;
                extend_product_tools(&mut extra_tools, knowledge.tools)?;
            }
            Err(error)
                if matches!(
                    &workbench.action,
                    Some(ProductTurnWorkbenchAction::KnowledgeProcess { .. })
                ) =>
            {
                return Err(anyhow::Error::new(error));
            }
            Err(error) => {
                tracing::warn!(
                    run_id = %record.run_id,
                    code = error.code,
                    "Knowledge tools are unavailable for an ordinary product turn"
                );
                knowledge_metadata.push(format!(
                    "Local Knowledge is unavailable for this turn ({}); Knowledge tools are omitted. Continue ordinary work without claiming Knowledge access.",
                    error.code
                ));
            }
        }

        let product_workspace = state
            .product_store()
            .map_err(anyhow::Error::new)?
            .get_session_context(session_id)
            .await?
            .workspace;
        let explicit_refs = workbench
            .skill_refs
            .iter()
            .map(|raw| rove_agents::skill::SkillRef::parse(raw).map_err(anyhow::Error::new))
            .collect::<Result<Vec<_>, _>>()?;
        let skills = product::skills::prepare_skill_run(
            state,
            &product_workspace,
            session_id,
            &record.run_id.to_string(),
            &explicit_refs,
            collaboration_task.as_ref().map(|task| &task.role),
        )
        .await
        .map_err(anyhow::Error::new)?;
        if !skills.persisted.is_empty() {
            let control = product::knowledge::workbench_control(state);
            extend_product_tools(
                &mut extra_tools,
                vec![
                    Box::new(product::skills::skill_load_tool(
                        skills.snapshot.clone(),
                        control.clone(),
                        record.run_id.to_string(),
                    )),
                    Box::new(product::skills::skill_resource_load_tool(
                        skills.snapshot.clone(),
                        control,
                        record.run_id.to_string(),
                    )),
                ],
            )?;
        }
        if collaboration_task.is_none()
            && matches!(
                &workbench.action,
                Some(ProductTurnWorkbenchAction::SkillDistill)
            )
        {
            extend_product_tools(
                &mut extra_tools,
                vec![Box::new(product::skills::skill_save_draft_tool(
                    product::knowledge::workbench_control(state),
                    product_workspace.id.clone(),
                    session_id.clone(),
                ))],
            )?;
        }
        prepared_skill_run = Some(skills);
        let canvases = product::canvases::canvas_tools_for_product_job(state, &record).await?;
        extend_product_tools(&mut extra_tools, canvases)?;
    }
    let mut engine = rove_app_bootstrap::assembly::build_engine_with_extra_tools(
        EngineOptions {
            model,
            workspace: &workspace,
            config: &config,
            max_steps: record
                .product_model_config
                .as_ref()
                .map(|model_config| model_config.max_steps)
                .or(req.max_steps)
                .unwrap_or(config.runtime.max_steps),
            agent_selector: req.agent.clone(),
            approval_policy,
            input_provider: Some(input_provider),
            approval_provider,
            plan_approval_provider,
            environment: None,
            run_model_snapshot: record.run_model_snapshot.clone(),
        },
        extra_tools,
    )
    .await?
    // The job's record and this Engine share one registry, so the
    // per-subagent stop route cancels the exact tokens the run's `task`
    // calls register.
    .with_subagents(record.subagents.clone());
    if let Some(task) = collaboration_task {
        if task.desired_stop
            || matches!(
                task.status,
                rove_product_store::SubtaskStatus::Interrupted
                    | rove_product_store::SubtaskStatus::NeedsAttention
                    | rove_product_store::SubtaskStatus::Stopped
            )
        {
            anyhow::bail!("collaboration task requires explicit continuation before execution");
        }
        let role = task.role.clone();
        let role_for_tools = role.clone();
        engine = engine
            .append_system_instructions(&format!(
                "你是本次协作中的子任务角色「{}」。\n职责说明：{}\n工作要求：{}\n你只能使用被授予的能力；遵守工作区边界、审批和权限规则。完成后给出可核对的结果、文件和验证记录。",
                role.name, role.description, role.instructions
            ))
            .restrict_tools_to(move |descriptor| {
                crate::collaboration::role_allows_tool(
                    &role_for_tools,
                    &descriptor.name,
                    descriptor.capability_id.as_deref(),
                )
            })
            .with_collaboration_task(task.id);
    } else if record.product_session_id.is_some() {
        let parent = rove_tools::collaboration::CollaborationParent {
            product_session_id: record
                .product_session_id
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            job_id: record.job_id.to_string(),
            run_id: record.run_id.to_string(),
        };
        engine = engine.with_collaboration(
            parent,
            Arc::new(crate::collaboration::ApiCollaborationHost::new(
                state.clone(),
            )),
        );
        if let Some(collaboration) = state.inner.collaboration.as_ref()
            && let Ok(roles) = collaboration.list_roles().await
            && !roles.is_empty()
        {
            let catalog = roles
                .iter()
                .map(|role| {
                    format!(
                        "- role=\"{}\" (id={}): {}; model={}; capabilities={}; skills={}",
                        role.name,
                        role.id,
                        role.description,
                        role.model.as_deref().unwrap_or("继承主模型"),
                        role.capabilities.join(", "),
                        role.skill_refs.join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            engine = engine.append_system_instructions(&format!(
                "你可以使用 create_subtask_group 把独立工作并行分配给以下已配置角色，并用 wait_subtasks 收集结果：\n{catalog}\n只把互不依赖的工作并行分派；每个任务给出完整上下文和明确产物。子任务会独立执行、等待审批并保留尝试记录。"
            ));
        }
    }
    for instruction in knowledge_metadata {
        engine = engine.append_system_instructions(&instruction);
    }
    if let Some(skills) = prepared_skill_run.as_ref()
        && !skills.persisted.is_empty()
    {
        engine = engine.append_system_instructions(&skills.system_instruction);
    }
    if matches!(
        &workbench.action,
        Some(ProductTurnWorkbenchAction::KnowledgeProcess { .. })
    ) {
        engine = engine.restrict_tools_to(|descriptor| {
            matches!(
                descriptor.name.as_str(),
                "knowledge_navigation"
                    | "knowledge_search"
                    | "knowledge_read_page"
                    | "knowledge_read_source"
                    | "knowledge_apply_source"
            )
        });
    }
    let mcp_config_path = config.workspace_bounded_mcp_config_path()?;
    state.inner.mcp_health.write().await.insert(
        mcp_config_path,
        engine.runtime_identity().mcp_servers.clone(),
    );
    Ok(engine)
}

fn extend_product_tools(
    target: &mut Vec<Box<dyn rove_core::Tool>>,
    additions: Vec<Box<dyn rove_core::Tool>>,
) -> anyhow::Result<()> {
    for tool in additions {
        let name = tool.schema().name;
        if target.iter().any(|existing| existing.schema().name == name) {
            anyhow::bail!("duplicate product tool registration: {name}");
        }
        target.push(tool);
    }
    Ok(())
}

/// Assemble the Engine `POST /product/sessions/{id}/compact` compacts with.
///
/// Compaction runs no tools, dispatches no model turn, and starts no run, so
/// this build reuses the shared product assembly but omits the approval/input
/// providers: nothing on this path can be authorized to do anything. The
/// registry is still built the ordinary way so the context manager, budget, and
/// compaction threshold match what a turn would use.
pub(crate) async fn assemble_compaction_engine(
    state: &ApiState,
    workspace: &Workspace,
    mut config: AppConfig,
    run_model_snapshot: &RunModelSnapshot,
    max_steps: u32,
) -> anyhow::Result<Engine> {
    let mcp_config_path = config.workspace_bounded_mcp_config_path()?;
    config.pinned_mcp_catalog = Some(mcp_config_path);
    let model_id = run_model_snapshot.model.clone();
    let model: Box<dyn ModelClient> = match model_id.as_str() {
        // The fake profiles answer with one fixed script. A summary call wants
        // exactly that: plain text, never a compatibility tool-call parse.
        "fake" | "fake-raw" => Box::new(FakeModelClient::new(
            FAKE_COMPACTION_SUMMARY_SCRIPT.to_string(),
        )),
        _ => build_model_client_with_health(&config, model_id, state.inner.model_health.clone()),
    };
    build_engine(EngineOptions {
        model,
        workspace,
        config: &config,
        max_steps,
        agent_selector: None,
        // No tool call can run here, so no approval can be requested. `Never`
        // states that rather than inheriting a policy this path cannot honour.
        approval_policy: ApprovalPolicy::Never,
        input_provider: None,
        approval_provider: None,
        plan_approval_provider: None,
        environment: None,
        run_model_snapshot: Some(run_model_snapshot.clone()),
    })
    .await
}

/// Scripted summary the `fake`/`fake-raw` profile answers a compaction with.
///
/// Deliberately not the turn script: a test can then tell a summary produced by
/// the compaction call apart from ordinary model output.
pub(crate) const FAKE_COMPACTION_SUMMARY_SCRIPT: &str =
    "Goal: manual compaction of the product session history";

pub(crate) fn state_store_for_api(state: &ApiState) -> StateStore {
    state_store_for_parts(
        &state.inner.workspace,
        &state.inner.config,
        state.inner._ownership.clone(),
    )
}

pub(crate) fn state_store_for_record(record: &JobRecord) -> StateStore {
    state_store_for_parts(&record.workspace, &record.config, record.ownership.clone())
}

pub(crate) fn workspace_and_config_for_create_job(
    state: &ApiState,
    req: &CreateJobRequest,
) -> Result<(Workspace, AppConfig), ApiError> {
    let (workspace, mut config) = workspace_for_create_job(state, req.workspace.as_ref())?;
    if let Some(profile) = &req.provider {
        apply_provider_profile(&mut config, profile, req.model.as_deref())?;
    }
    Ok((workspace, config))
}

pub(crate) async fn workspace_and_config_for_product_job(
    state: &ApiState,
    req: &CreateJobRequest,
    product_workspace: &ProductWorkspace,
    store: &Arc<dyn ProductStore>,
    model_config: &ProductSessionModelConfig,
    resume_expected: bool,
) -> Result<(Workspace, AppConfig, RunModelSnapshot), ApiError> {
    if req.model.is_some()
        || req.max_steps.is_some()
        || req.approval.is_some()
        || req.provider.is_some()
        || req.resume.is_some()
    {
        return Err(ApiError::bad_request(
            "product job requests must leave model, reasoning, approval, provider, max_steps, and resume to the server",
        ));
    }
    product_session_execution_config(
        state,
        product_workspace,
        store,
        model_config,
        req.workspace.as_ref(),
        resume_expected,
    )
    .await
}

/// Resolve the workspace, configuration, and immutable model snapshot that every
/// product-session runtime action runs against.
///
/// Shared by a turn and by manual compaction so both open the same root, apply
/// the same trust resolution, and pin the same Provider selection. The hint is
/// the optional workspace echo a job request carries; compaction has no request
/// body and passes `None`.
pub(crate) async fn product_session_execution_config(
    state: &ApiState,
    product_workspace: &ProductWorkspace,
    store: &Arc<dyn ProductStore>,
    model_config: &ProductSessionModelConfig,
    workspace_hint: Option<&CreateJobWorkspace>,
    resume_expected: bool,
) -> Result<(Workspace, AppConfig, RunModelSnapshot), ApiError> {
    let workspace = open_product_workspace(product_workspace)?;
    if let Some(requested) = workspace_hint {
        validate_product_workspace_hint(requested, product_workspace, &workspace)?;
    }
    let (workspace, mut config) = rebased_workspace_config(state, workspace)?;
    let authority = state.project_trust()?;
    let catalog = state.provider_catalog().await.map_err(|error| {
        if resume_expected {
            ApiError::conflict_with_code(
                ProductErrorCode::ProviderUnavailableForResume.as_str(),
                "the Provider catalog required to resume this session is unavailable",
            )
        } else {
            error
        }
    })?;
    let provider_selector = product::trust::product_provider_capability_selector(
        store,
        &catalog,
        &product_workspace.id,
        &workspace.root,
    )
    .await?;
    let trust = product::trust::resolve_product_workspace_trust(
        &authority,
        &workspace.root,
        workspace.kind.clone(),
        &provider_selector,
    )
    .await?;
    if let Some(delivery) = state.inner.delivery.as_ref()
        && let Some(link) = delivery
            .get_worktree_by_workspace(product_workspace.id.to_string())
            .await?
    {
        product::delivery::ensure_worktree_authority(state, &link).await?;
    }
    if trust.state == ProjectActivationState::Revoked {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            "project trust was revoked for this workspace",
        ));
    }
    config.apply_project_trust_resolution(trust);
    if let Some(requested) = model_config.max_model_turns {
        let execution = &mut config.runtime.execution;
        let effective = execution
            .max_model_turns
            .map_or(requested, |cap| cap.min(requested));
        execution.max_model_turns = Some(effective);
        let default_per_step = rove_foundation::execution::DEFAULT_MAX_MODEL_TURNS_PER_STEP;
        execution.max_model_turns_per_step = Some(
            execution
                .max_model_turns_per_step
                .unwrap_or(default_per_step)
                .min(effective),
        );
        execution.max_finalization_turns = execution
            .max_finalization_turns
            .map(|limit| limit.min(effective));
    }
    let (catalog_profile_id, effective_model) = match model_config.profile_id.as_ref() {
        Some(profile_id) => {
            let provider_identity = store.get_provider_profile(profile_id).await?;
            if provider_identity.provider_type != ProductProviderType::Fake
                && !config.project_capability_allowed(rove_app_bootstrap::CAP_PROVIDER_CREDENTIALS)
            {
                return Err(ApiError::conflict_with_code(
                    ProductErrorCode::ProjectTrustRequired.as_str(),
                    "project trust must grant provider_credentials before using the selected Provider",
                ));
            }
            (
                product::provider_catalog::catalog_id(profile_id)?,
                model_config.model.clone(),
            )
        }
        None => {
            if matches!(model_config.model.as_str(), "fake" | "fake-raw")
                && config
                    .provider
                    .profiles
                    .values()
                    .any(|profile| profile.provider_type == "fake")
            {
                config.provider.model = model_config.model.clone();
                let snapshot = RunModelSnapshot {
                    profile_id: "programmatic-fake".to_string(),
                    provider_type: "fake".to_string(),
                    wire_protocol: "fake".to_string(),
                    endpoint: String::new(),
                    model: model_config.model.clone(),
                    reasoning: model_config.reasoning.as_str().to_string(),
                    catalog_revision: "programmatic".to_string(),
                    safe_config_digest: rove_foundation::prompt_metadata::stable_hash(
                        "programmatic-fake",
                    ),
                };
                return Ok((workspace, config, snapshot));
            }
            if catalog.document().model.default_profile.is_some()
                && let Ok(default_selection) = catalog.default_selection()
            {
                let profile = catalog
                    .profile_config(&default_selection.profile_id)
                    .map_err(|error| {
                        if resume_expected {
                            ApiError::conflict_with_code(
                                ProductErrorCode::ProviderUnavailableForResume.as_str(),
                                "the Provider profile required to resume this session is unavailable",
                            )
                        } else {
                            product::provider_catalog::catalog_error(error)
                        }
                    })?;
                if profile.provider_type != "fake"
                    && !config
                        .project_capability_allowed(rove_app_bootstrap::CAP_PROVIDER_CREDENTIALS)
                {
                    return Err(ApiError::conflict_with_code(
                        ProductErrorCode::ProjectTrustRequired.as_str(),
                        "project trust must grant provider_credentials before using the selected Provider",
                    ));
                }
                let effective_model = if model_config.model.trim().is_empty()
                    || matches!(model_config.model.as_str(), "fake" | "fake-raw")
                {
                    default_selection.model
                } else {
                    model_config.model.clone()
                };
                (default_selection.profile_id, effective_model)
            } else {
                return Err(ApiError::conflict_with_code(
                    ProductErrorCode::ProductProviderProfileUnavailable.as_str(),
                    "product session has no Provider profile selection; configure ~/.rove/config.toml and select a profile",
                ));
            }
        }
    };
    let selection = rove_app_bootstrap::ModelSelection {
        profile_id: catalog_profile_id.clone(),
        model: effective_model.clone(),
        reasoning: model_config.reasoning.as_str().to_string(),
        revision: catalog.revision().to_string(),
    };
    let run_model_snapshot = catalog
        .snapshot(&selection, &workspace.root)
        .map_err(|error| {
            if resume_expected {
                ApiError::conflict_with_code(
                    ProductErrorCode::ProviderUnavailableForResume.as_str(),
                    "the Provider profile required to resume this session is unavailable",
                )
            } else {
                product::provider_catalog::catalog_error(error)
            }
        })?;
    let profile = catalog
        .profile_config(&catalog_profile_id)
        .map_err(|error| {
            if resume_expected {
                ApiError::conflict_with_code(
                    ProductErrorCode::ProviderUnavailableForResume.as_str(),
                    "the Provider profile required to resume this session is unavailable",
                )
            } else {
                product::provider_catalog::catalog_error(error)
            }
        })?
        .clone();
    profile
        .resolve(&workspace.root, true, Some(&effective_model))
        .map_err(|_| {
            let (code, message) = if resume_expected {
                (
                    ProductErrorCode::ProviderUnavailableForResume.as_str(),
                    "the credential required to resume this session is unavailable",
                )
            } else {
                (
                    ProductErrorCode::ProductProviderProfileUnavailable.as_str(),
                    "the selected Provider credential is unavailable",
                )
            };
            ApiError::conflict_with_code(code, message)
        })?;
    config.provider.active = Some(catalog_profile_id.to_string());
    config.provider.profiles.clear();
    config
        .provider
        .profiles
        .insert(catalog_profile_id.to_string(), profile.clone());
    config.provider.fallback_profiles.clear();
    config.provider.fallback_models.clear();
    config.provider.model = effective_model;
    let provider_type = profile.provider_type;
    apply_product_reasoning(&mut config, &provider_type, model_config.reasoning)?;
    Ok((workspace, config, run_model_snapshot))
}

pub(crate) fn apply_product_reasoning(
    config: &mut AppConfig,
    provider_type: &str,
    reasoning: ProductReasoningPreference,
) -> Result<(), ApiError> {
    if reasoning == ProductReasoningPreference::Default {
        return Ok(());
    }
    // Both OpenAI protocols accept the shared `reasoning_effort` option:
    // `openai-responses` maps it to `reasoning.effort`, and `openai` (Chat
    // Completions, including DeepSeek and other compatible gateways) maps it
    // to a flat `reasoning_effort` request field that enables the model's
    // `reasoning_content` stream.
    if !matches!(provider_type, "openai-responses" | "openai") {
        return Err(ApiError::bad_request(
            "the selected provider does not support reasoning controls; choose default reasoning",
        ));
    }
    let active = config
        .provider
        .active
        .clone()
        .ok_or_else(|| ApiError::bad_request("the selected provider has no active protocol"))?;
    let profile =
        config.provider.profiles.get_mut(&active).ok_or_else(|| {
            ApiError::bad_request("the selected provider protocol is unavailable")
        })?;
    profile.protocol_options = serde_json::json!({
        "reasoning_effort": reasoning.as_str(),
    });
    Ok(())
}

pub(crate) fn open_product_workspace(
    product_workspace: &ProductWorkspace,
) -> Result<Workspace, ApiError> {
    let workspace = match product_workspace.kind {
        ProductWorkspaceKind::Folder => Workspace::open_folder(&product_workspace.canonical_root),
        ProductWorkspaceKind::Repo => Workspace::open_repo(&product_workspace.canonical_root),
    }
    .map_err(|error| {
        tracing::warn!(product_workspace_id = %product_workspace.id, "failed to open catalog workspace: {error}");
        ApiError::from(ProductStoreError::new(
            ProductErrorCode::ProductSessionRuntimeStateMissing,
            "the product session workspace is unavailable",
        ))
    })?;
    if workspace.root != product_workspace.canonical_root {
        return Err(ProductStoreError::new(
            ProductErrorCode::ProductBindingCorrupt,
            "the product workspace canonical root no longer matches its catalog binding",
        )
        .into());
    }
    Ok(workspace)
}

pub(crate) fn validate_product_workspace_hint(
    requested: &CreateJobWorkspace,
    product_workspace: &ProductWorkspace,
    server_workspace: &Workspace,
) -> Result<(), ApiError> {
    let kind_matches = matches!(
        (requested.kind, product_workspace.kind),
        (CreateJobWorkspaceKind::Folder, ProductWorkspaceKind::Folder)
            | (CreateJobWorkspaceKind::Repo, ProductWorkspaceKind::Repo)
    );
    if !kind_matches
        || requested.name.is_some()
        || requested.base.is_some()
        || requested.root.is_none()
    {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionWorkspaceMismatch.as_str(),
            "the client workspace hint does not match the product session workspace",
        ));
    }
    let root = requested.root.as_ref().ok_or_else(|| {
        ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionWorkspaceMismatch.as_str(),
            "the client workspace hint does not include the product session workspace root",
        )
    })?;
    let hinted_workspace = match requested.kind {
        CreateJobWorkspaceKind::Folder => Workspace::open_folder(root),
        CreateJobWorkspaceKind::Repo => Workspace::open_repo(root),
        CreateJobWorkspaceKind::Task => unreachable!("task cannot match a product workspace"),
    }
    .map_err(|_| {
        ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionWorkspaceMismatch.as_str(),
            "the client workspace hint does not resolve to the product session workspace",
        )
    })?;
    if hinted_workspace.root != server_workspace.root {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProductSessionWorkspaceMismatch.as_str(),
            "the client workspace hint does not match the product session workspace",
        ));
    }
    Ok(())
}

pub(crate) fn workspace_for_create_job(
    state: &ApiState,
    requested: Option<&CreateJobWorkspace>,
) -> Result<(Workspace, AppConfig), ApiError> {
    let Some(requested) = requested else {
        return Ok((state.inner.workspace.clone(), state.inner.config.clone()));
    };

    match requested.kind {
        CreateJobWorkspaceKind::Task => {
            if requested.root.is_some() {
                return Err(ApiError::bad_request(
                    "task workspace uses name/base, not root",
                ));
            }
            let name = requested
                .name
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("task workspace name is required"))?;
            let base = requested
                .base
                .clone()
                .unwrap_or_else(|| state.inner.config.state_dir().join("tasks"));
            let workspace = Workspace::task(&base, name)
                .map_err(|err| ApiError::bad_request(err.to_string()))?;
            rebased_workspace_config(state, workspace)
        }
        CreateJobWorkspaceKind::Folder | CreateJobWorkspaceKind::Repo => {
            if requested.name.is_some() || requested.base.is_some() {
                return Err(ApiError::bad_request(
                    "folder/repo workspace uses root, not name/base",
                ));
            }
            let root = requested
                .root
                .as_ref()
                .ok_or_else(|| ApiError::bad_request("folder/repo workspace root is required"))?;
            let workspace = match requested.kind {
                CreateJobWorkspaceKind::Folder => Workspace::open_folder(root),
                CreateJobWorkspaceKind::Repo => Workspace::open_repo(root),
                CreateJobWorkspaceKind::Task => unreachable!("task handled above"),
            }
            .map_err(|err| ApiError::bad_request(err.to_string()))?;
            rebased_workspace_config(state, workspace)
        }
    }
}

pub(crate) fn rebased_workspace_config(
    state: &ApiState,
    mut workspace: Workspace,
) -> Result<(Workspace, AppConfig), ApiError> {
    let mut config = state.inner.config.clone();
    config.rebase_to_workspace(&workspace.root);
    workspace.state_dir = config.state_dir();
    workspace
        .ensure_state_dir()
        .map_err(|err| ApiError::internal(err.to_string()))?;
    if config.state_dir_is_contract_managed() {
        config
            .ensure_contract_layout()
            .map_err(|err| ApiError::internal(err.to_string()))?;
    }
    Ok((workspace, config))
}

pub(crate) fn state_store_for_parts(
    workspace: &Workspace,
    config: &AppConfig,
    ownership: Arc<host_ownership::ApiOwnership>,
) -> StateStore {
    let index = StateIndex::with_path(
        &workspace.state_dir,
        config.sqlite_path(),
        config.state.sqlite_busy_timeout_ms,
    )
    .with_lifetime_guard(ownership);
    StateStore::with_index(&workspace.state_dir, index)
}

/// How long a startup backfill may run before the API stops waiting on it.
///
/// The bound exists for the pathological case — an index locked by another
/// process, or a rebuild over a run history far larger than anything we test.
/// Import is idempotent and per-artifact, so abandoning a partial rebuild is
/// safe: the next boot resumes from whatever landed.
pub(crate) const STATE_INDEX_BACKFILL_TIMEOUT: Duration = Duration::from_secs(60);

/// Put back product sessions whose runs survived but whose catalog rows did not.
///
/// The product half of startup recovery. Shares the
/// index backfill's shape — off the boot path, bounded, warn-on-failure — for
/// the same reason: a session list that is briefly incomplete is recoverable,
/// an API that refuses to start is not.
pub(crate) fn spawn_product_ownership_recovery(
    store: Arc<dyn ProductStore>,
    workspace: &Workspace,
    config: &AppConfig,
    ownership: Arc<host_ownership::ApiOwnership>,
    supervisors: &TaskTracker,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!(
            "no async runtime at API construction; skipping product ownership recovery"
        );
        return;
    };
    let runs_dirs = product::ownership::candidate_runs_dirs(
        config.user_state_roots.as_ref().map(|roots| roots.root()),
        &workspace.state_dir,
    );
    if runs_dirs.is_empty() {
        return;
    }
    supervisors.spawn_on(
        async move {
            let _ownership = ownership;
            let sweep = product::ownership::recover_product_ownership(&store, &runs_dirs);
            match tokio::time::timeout(STATE_INDEX_BACKFILL_TIMEOUT, sweep).await {
                Ok(summary) if summary.sessions_recovered > 0 || summary.sessions_failed > 0 => {
                    tracing::info!(
                        records_found = summary.records_found,
                        sessions_found = summary.sessions_found,
                        sessions_recovered = summary.sessions_recovered,
                        runs_recovered = summary.runs_recovered,
                        sessions_failed = summary.sessions_failed,
                        "recovered product sessions from run directories"
                    );
                }
                Ok(summary) => tracing::debug!(
                    records_found = summary.records_found,
                    sessions_found = summary.sessions_found,
                    "product catalog already covers every run on disk"
                ),
                Err(_) => tracing::warn!(
                    timeout_secs = STATE_INDEX_BACKFILL_TIMEOUT.as_secs(),
                    "product ownership recovery did not finish in time; the session list may be \
                 incomplete until the next start"
                ),
            }
        },
        &handle,
    );
}

/// Reclaim unreferenced attachment payloads, off the boot path.
///
/// The same shape as [`spawn_product_ownership_recovery`] — fire-and-forget,
/// bounded per run, warn-on-failure — for the same reason: a payload that
/// lingers costs disk, while an API that refuses to start costs the product. The
/// first run waits [`ATTACHMENT_CLEANUP_FIRST_DELAY_SECONDS`] so a start never
/// queues behind a filesystem walk.
///
/// Each run is bounded by [`product::attachments::AttachmentCleanupLimits`], so
/// the work is proportional to the limits rather than to the data root. A run
/// that hits a bound is not "incomplete" in a way that needs resuming: the next
/// run reads the same ordered sets and continues past what this one finished,
/// and nothing is deleted that a durable row still names.
///
/// The task is cancelled by the state's shutdown token, so a test or a clean
/// shutdown does not leave an interval running.
pub(crate) fn spawn_attachment_cleanup(
    store: Arc<dyn ProductStore>,
    storage: product::attachments::AttachmentStorage,
    shutdown: CancellationToken,
    ownership: Arc<host_ownership::ApiOwnership>,
    supervisors: &TaskTracker,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("no async runtime at API construction; skipping attachment cleanup");
        return;
    };
    supervisors.spawn_on(
        async move {
            let _ownership = ownership;
            let start = tokio::time::Instant::now()
                + Duration::from_secs(product::attachments::ATTACHMENT_CLEANUP_FIRST_DELAY_SECONDS);
            let period =
                Duration::from_secs(product::attachments::ATTACHMENT_CLEANUP_INTERVAL_SECONDS);
            let mut ticker = tokio::time::interval_at(start, period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {}
                }
                if shutdown.is_cancelled() {
                    return;
                }
                let outcome = product::attachments::run_attachment_cleanup(
                    store.as_ref(),
                    &storage,
                    product::attachments::AttachmentCleanupLimits::default(),
                )
                .await;
                // Counts only. An attachment's display name, its bytes, and its path
                // never reach a log line.
                tracing::debug!(
                    expired_rows = outcome.expired_rows,
                    removed_expired_payloads = outcome.removed_expired_payloads,
                    removed_orphan_payloads = outcome.removed_orphan_payloads,
                    reclaimed_partials = outcome.reclaimed_partials,
                    failures = outcome.failures,
                    "attachment cleanup run finished"
                );
            }
        },
        &handle,
    );
}

/// Heal the runtime index from the run directories, off the boot path.
///
/// The filesystem is the record and the index is a
/// rebuildable cache, so a deleted or truncated `state.sqlite` has to recover
/// on its own rather than wait for someone to notice and run `rove repair`.
/// Deliberately fire-and-forget: a failed or slow rebuild degrades history
/// lookups, and serving requests without history beats refusing to boot.
pub(crate) fn spawn_state_index_backfill(
    workspace: &Workspace,
    config: &AppConfig,
    ownership: Arc<host_ownership::ApiOwnership>,
    supervisors: &TaskTracker,
) {
    // The constructor is synchronous and is also called from tests that never
    // enter a runtime, so the spawn is conditional rather than assumed.
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!("no async runtime at API construction; skipping state index backfill");
        return;
    };
    let state_dir = workspace.state_dir.clone();
    let db_path = config.sqlite_path();
    let busy_timeout_ms = config.state.sqlite_busy_timeout_ms;
    supervisors.spawn_on(
        async move {
            let index = StateIndex::with_path(&state_dir, db_path, busy_timeout_ms)
                .with_lifetime_guard(ownership);
            let store = StateStore::with_index(&state_dir, index);
            match tokio::time::timeout(STATE_INDEX_BACKFILL_TIMEOUT, store.backfill_missing_runs())
                .await
            {
                Ok(Ok(result)) => match result.repair {
                    Some(repair) => tracing::info!(
                        runs_on_disk = result.runs_on_disk,
                        runs_missing = result.runs_missing,
                        task_states = repair.task_state_count,
                        events = repair.event_count,
                        reports = repair.report_count,
                        corrupt_trace_lines = repair.corrupt_trace_line_count,
                        "rebuilt state index entries missing for runs on disk"
                    ),
                    None => tracing::debug!(
                        runs_on_disk = result.runs_on_disk,
                        "state index already covers every run on disk"
                    ),
                },
                Ok(Err(err)) => {
                    tracing::warn!("state index backfill failed: {err}");
                }
                Err(_) => tracing::warn!(
                    timeout_secs = STATE_INDEX_BACKFILL_TIMEOUT.as_secs(),
                    "state index backfill did not finish in time; history may be incomplete \
                 until the next start"
                ),
            }
        },
        &handle,
    );
}
