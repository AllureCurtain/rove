//! Product-facing Skill management, run snapshots, and canonical tool factories.
//!
//! This module deliberately does not own routing registration or Engine assembly.
//! The parent product module/router registers these handlers, and assembly attaches
//! the returned frozen snapshot/tools to a run. No function here creates a second
//! execution engine or reads a source file while a Skill tool is executing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use rove_agents::skill::{
    SkillBinding, SkillBindingReason, SkillCatalog, SkillCatalogOptions, SkillRef, SkillResource,
    SkillRunSnapshot as AgentSkillRunSnapshot, SkillScope,
};
use rove_app_bootstrap::{
    CAP_WORKSPACE_INSTRUCTIONS, ProjectActivationState, capability_digest_map,
};
use rove_core::ToolError;
use rove_product_store::{
    AgentRole, ProductErrorCode, ProductSessionId, ProductWorkspace, ProductWorkspaceId,
    SkillDraftInput, SkillDraftRecord, SkillDraftStatus,
    SkillRunSnapshot as ProductSkillRunSnapshot, SkillRunSnapshotInput, WorkbenchControlStore,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::skill_files::{
    DiscoveredSkill, ProductSkillBundle, ProductSkillResourceInput, SkillFileRecord, delete_skill,
    discover_skills, global_skill_root, read_skill, skill_domain_error, validate_bundle,
    write_skill,
};
use super::trust::product_workspace_kind;
use super::workbench_tools::{ApiWorkbenchTool, descriptor, json_output, storage_error};
use crate::docs;
use crate::{ApiError, ApiState};

const MAX_SKILL_RUN_METADATA_BYTES: usize = 64 * 1024;

/// Serializable scope used by management routes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProductSkillScope {
    Global,
    Workspace,
}

impl From<ProductSkillScope> for SkillScope {
    fn from(value: ProductSkillScope) -> Self {
        match value {
            ProductSkillScope::Global => SkillScope::Global,
            ProductSkillScope::Workspace => SkillScope::Workspace,
        }
    }
}

impl From<SkillScope> for ProductSkillScope {
    fn from(value: SkillScope) -> Self {
        match value {
            SkillScope::Global => ProductSkillScope::Global,
            SkillScope::Workspace => ProductSkillScope::Workspace,
        }
    }
}

/// Body-free metadata returned by list/detail routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillSummary {
    pub skill_ref: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub title: String,
    pub trust: String,
    pub source_path: String,
    pub content_hash: String,
    pub tags: Vec<String>,
    pub references: Vec<String>,
    pub eligible: bool,
    pub ineligibility_codes: Vec<String>,
}

/// Resource descriptor returned without resource content in the initial run prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillResourceMetadata {
    pub path: String,
    pub byte_length: usize,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

/// One managed Skill and its current activation blockers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillView {
    pub skill_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<ProductSkillSummary>,
    pub resources: Vec<ProductSkillResourceMetadata>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillListResponse {
    pub workspace_id: ProductWorkspaceId,
    pub skills: Vec<ProductSkillView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillResourceContent {
    pub path: String,
    pub content: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillDetail {
    pub skill: ProductSkillView,
    pub body: String,
    pub resources: Vec<ProductSkillResourceContent>,
}

/// Create/import/update JSON bundle. Physical paths are never accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductSkillWriteRequest {
    pub scope: ProductSkillScope,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub references: Vec<String>,
    pub body: String,
    #[serde(default)]
    pub resources: Vec<ProductSkillResourceInput>,
    #[serde(default)]
    pub overwrite: bool,
}

impl From<ProductSkillWriteRequest> for ProductSkillBundle {
    fn from(value: ProductSkillWriteRequest) -> Self {
        Self {
            name: value.name,
            description: value.description,
            version: value.version,
            title: value.title,
            tags: value.tags,
            references: value.references,
            body: value.body,
            resources: value.resources,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductSkillEnableRequest {
    pub enabled: bool,
}

/// Draft body retains optional metadata in `resources_json` through a private
/// versioned envelope; old drafts containing a bare resource array remain readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillDraftView {
    pub id: String,
    pub workspace_id: ProductWorkspaceId,
    pub session_id: ProductSessionId,
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub references: Vec<String>,
    pub body: String,
    pub resources: Vec<ProductSkillResourceInput>,
    pub status: SkillDraftStatus,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillDraftListResponse {
    pub drafts: Vec<ProductSkillDraftView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProductSkillDraftQuery {
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductSkillDraftSaveRequest {
    pub scope: ProductSkillScope,
    #[serde(default)]
    pub enable: bool,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillDraftSaveResponse {
    pub draft: ProductSkillDraftView,
    pub skill: ProductSkillDetail,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DraftPayload {
    version: Option<String>,
    title: Option<String>,
    tags: Vec<String>,
    references: Vec<String>,
    resources: Vec<ProductSkillResourceInput>,
}

/// Result handed to Engine assembly after current sources have been frozen and
/// their projections persisted under the actual run/session identities.
#[derive(Debug)]
pub struct PreparedSkillRun {
    pub snapshot: Arc<AgentSkillRunSnapshot>,
    pub system_instruction: String,
    pub persisted: Vec<ProductSkillRunSnapshot>,
}

fn control_store(state: &ApiState) -> WorkbenchControlStore {
    // Share the API's pinned path and retain host ownership until each blocking
    // SQLite worker finishes, including a cancelled request.
    super::knowledge::workbench_control(state)
}

async fn workspace_for_id(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
) -> Result<ProductWorkspace, ApiError> {
    Ok(state.product_store()?.get_workspace(workspace_id).await?)
}

fn roots(state: &ApiState, workspace: &ProductWorkspace) -> (PathBuf, PathBuf) {
    (
        workspace.canonical_root.clone(),
        global_skill_root(state.product_store_path()),
    )
}

fn parse_scope(value: &str) -> Result<SkillScope, ApiError> {
    SkillScope::parse(value).ok_or_else(|| {
        ApiError::bad_request_with_code("skill_invalid", "scope must be global or workspace")
    })
}

fn binding_text(reason: &SkillBindingReason) -> String {
    match reason {
        SkillBindingReason::ExplicitAttachment => "explicit attachment".to_string(),
        SkillBindingReason::RoleBinding {
            role_id,
            role_revision,
        } => format!("role skill_refs: {role_id}@revision {role_revision}"),
    }
}

fn resource_metadata(resource: &SkillResource) -> ProductSkillResourceMetadata {
    let metadata = resource.metadata();
    ProductSkillResourceMetadata {
        media_type: Some(super::files::guess_mime(Path::new(&metadata.path))),
        path: metadata.path,
        byte_length: metadata.byte_length,
        content_hash: metadata.content_hash,
    }
}

fn summary(summary: rove_agents::skill::SkillSummary) -> ProductSkillSummary {
    let metadata = summary.metadata;
    ProductSkillSummary {
        skill_ref: metadata.reference.to_string(),
        name: metadata.name,
        description: metadata.description,
        version: metadata.version,
        title: metadata.title,
        trust: metadata.trust.code().to_string(),
        source_path: metadata.source_path,
        content_hash: metadata.content_hash,
        tags: metadata.tags,
        references: metadata.references,
        eligible: summary.eligible,
        ineligibility_codes: summary.ineligibility_codes,
    }
}

fn blocked_workspace_reason(state: &ApiState, workspace: &ProductWorkspace) -> Option<String> {
    let authority = match state.project_trust() {
        Ok(authority) => authority,
        Err(_) => {
            return Some("project_trust_unavailable: workspace Skills cannot activate".to_string());
        }
    };
    let resolution = authority.resolve(
        &workspace.canonical_root,
        product_workspace_kind(&workspace.kind),
        &capability_digest_map(&workspace.canonical_root, None, None),
    );
    match resolution {
        Ok(resolution)
            if resolution.state == ProjectActivationState::Trusted
                && resolution
                    .granted_capabilities
                    .contains(CAP_WORKSPACE_INSTRUCTIONS) =>
        {
            None
        }
        Ok(resolution) if resolution.state == ProjectActivationState::Revoked => {
            Some("project_trust_required: Project Trust was revoked".to_string())
        }
        Ok(_) => Some(
            "project_trust_required: grant workspace_instructions for current Skill content"
                .to_string(),
        ),
        Err(_) => Some("project_trust_unavailable: trust resolution failed".to_string()),
    }
}

pub(crate) fn ensure_workspace_skill_trust(
    state: &ApiState,
    workspace: &ProductWorkspace,
) -> Result<(), ApiError> {
    if let Some(reason) = blocked_workspace_reason(state, workspace) {
        return Err(ApiError::conflict_with_code(
            ProductErrorCode::ProjectTrustRequired.as_str(),
            reason,
        ));
    }
    Ok(())
}

fn invalid_discovered_view(entry: &DiscoveredSkill) -> ProductSkillView {
    let reference = entry
        .reference
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|_| format!("{}:{}", entry.scope.code(), entry.name));
    ProductSkillView {
        skill_ref: reference,
        summary: None,
        resources: Vec::new(),
        enabled: false,
        blocked_reason: Some("skill_invalid: package identity is invalid".to_string()),
        error: entry.reference.as_ref().err().cloned(),
    }
}

fn skill_view(
    reference: &SkillRef,
    record: &SkillFileRecord,
    summary: rove_agents::skill::SkillSummary,
    enabled: bool,
    blocked_reason: Option<String>,
) -> ProductSkillView {
    let mut summary = summary;
    if !enabled {
        summary.eligible = false;
        summary.ineligibility_codes.push("disabled".to_string());
    }
    if let Some(reason) = &blocked_reason {
        summary.eligible = false;
        summary
            .ineligibility_codes
            .push(reason.split(':').next().unwrap_or("blocked").to_string());
    }
    ProductSkillView {
        skill_ref: reference.to_string(),
        summary: Some(self::summary(summary)),
        resources: record.resources.iter().map(resource_metadata).collect(),
        enabled,
        blocked_reason,
        error: None,
    }
}

async fn list_skill_views(
    state: &ApiState,
    workspace: &ProductWorkspace,
) -> Result<Vec<ProductSkillView>, ApiError> {
    let control = control_store(state);
    let states = control.list_skill_states(&workspace.id).await?;
    let enabled = states
        .into_iter()
        .map(|state| (state.skill_ref, state.enabled))
        .collect::<BTreeMap<_, _>>();
    let trust_block = blocked_workspace_reason(state, workspace);
    let (workspace_root, global_root) = roots(state, workspace);
    let mut views = Vec::new();

    for scope in [SkillScope::Global, SkillScope::Workspace] {
        let discovered = discover_skills(scope, &workspace_root, &global_root)?;
        let disabled = discovered
            .iter()
            .filter_map(|entry| entry.reference.as_ref().ok())
            .filter(|reference| enabled.get(&reference.to_string()) == Some(&false))
            .cloned()
            .collect::<BTreeSet<_>>();
        let mut records = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for entry in discovered {
            let Ok(reference) = entry.reference.clone() else {
                views.push(invalid_discovered_view(&entry));
                continue;
            };
            match read_skill(scope, &workspace_root, &global_root, reference.name()) {
                Ok(record) => {
                    records.insert(reference, record);
                }
                Err(error) => {
                    errors.insert(reference, error);
                }
            }
        }
        let catalog = SkillCatalog::compile(
            records.values().map(|record| record.document.clone()),
            SkillCatalogOptions {
                disabled,
                disabled_reason: Some("disabled by operator".to_string()),
            },
        )
        .map_err(skill_domain_error)?;
        for (reference, record) in records {
            let is_enabled = enabled.get(&reference.to_string()) != Some(&false);
            let summary = catalog.summary(&reference).map_err(skill_domain_error)?;
            views.push(skill_view(
                &reference,
                &record,
                summary,
                is_enabled,
                (scope == SkillScope::Workspace)
                    .then(|| trust_block.clone())
                    .flatten(),
            ));
        }
        for (reference, error) in errors {
            views.push(ProductSkillView {
                skill_ref: reference.to_string(),
                summary: None,
                resources: Vec::new(),
                enabled: enabled.get(&reference.to_string()) != Some(&false),
                blocked_reason: Some(format!("{}: package could not be validated", error.code)),
                error: Some("Skill package validation failed".to_string()),
            });
        }
    }
    views.sort_by(|left, right| left.skill_ref.cmp(&right.skill_ref));
    Ok(views)
}

async fn skill_detail(
    state: &ApiState,
    workspace: &ProductWorkspace,
    scope: SkillScope,
    name: &str,
) -> Result<ProductSkillDetail, ApiError> {
    let reference = SkillRef::new(scope, name).map_err(skill_domain_error)?;
    let (workspace_root, global_root) = roots(state, workspace);
    let record = read_skill(scope, &workspace_root, &global_root, name)?;
    let enabled = control_store(state)
        .is_skill_enabled(&workspace.id, &reference.to_string())
        .await?;
    let mut catalog =
        SkillCatalog::from_documents([record.document.clone()]).map_err(skill_domain_error)?;
    if !enabled {
        catalog = SkillCatalog::compile(
            [record.document.clone()],
            SkillCatalogOptions {
                disabled: BTreeSet::from([reference.clone()]),
                disabled_reason: Some("disabled by operator".to_string()),
            },
        )
        .map_err(skill_domain_error)?;
    }
    let summary = catalog.summary(&reference).map_err(skill_domain_error)?;
    let view = skill_view(
        &reference,
        &record,
        summary,
        enabled,
        (scope == SkillScope::Workspace)
            .then(|| blocked_workspace_reason(state, workspace))
            .flatten(),
    );
    // Detail is a management read, so a temporary explicit snapshot supplies the
    // exact resource text through the same guarded projection used by tools.
    let resource_snapshot = SkillCatalog::from_documents([record.document.clone()])
        .map_err(skill_domain_error)?
        .snapshot(
            vec![SkillBinding::explicit(reference.clone())],
            record.resources.clone(),
        )
        .map_err(skill_domain_error)?;
    let mut resources = Vec::with_capacity(record.resources.len());
    for resource in &record.resources {
        let metadata = resource.metadata();
        let projected = resource_snapshot
            .resource(&reference, &metadata.path)
            .map_err(skill_domain_error)?;
        resources.push(ProductSkillResourceContent {
            path: metadata.path.clone(),
            content: projected.content,
            content_hash: metadata.content_hash,
            media_type: Some(super::files::guess_mime(Path::new(&metadata.path))),
        });
    }
    Ok(ProductSkillDetail {
        body: record.document.procedure().body.clone(),
        skill: view,
        resources,
    })
}

async fn save_skill(
    state: &ApiState,
    workspace: &ProductWorkspace,
    request: ProductSkillWriteRequest,
    expected: Option<(&str, &str)>,
) -> Result<ProductSkillDetail, ApiError> {
    if let Some((scope, name)) = expected
        && (request.scope != ProductSkillScope::from(parse_scope(scope)?) || request.name != name)
    {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            "request scope/name must match the resource path",
        ));
    }
    let scope = request.scope.into();
    let overwrite = request.overwrite;
    let bundle = request.into();
    let (workspace_root, global_root) = roots(state, workspace);
    write_skill(scope, &workspace_root, &global_root, &bundle, overwrite)?;
    skill_detail(state, workspace, scope, &bundle.name).await
}

/// Freeze explicitly requested and role-bound Skills for one run.
pub(crate) async fn prepare_skill_run(
    state: &ApiState,
    workspace: &ProductWorkspace,
    session_id: &ProductSessionId,
    run_id: &str,
    explicit_refs: &[SkillRef],
    role: Option<&AgentRole>,
) -> Result<PreparedSkillRun, ApiError> {
    let mut bindings = BTreeMap::<SkillRef, SkillBindingReason>::new();
    for reference in explicit_refs {
        bindings.insert(reference.clone(), SkillBindingReason::ExplicitAttachment);
    }
    if let Some(role) = role {
        for raw in &role.skill_refs {
            let reference = SkillRef::parse(raw).map_err(skill_domain_error)?;
            bindings
                .entry(reference.clone())
                .or_insert_with(|| SkillBindingReason::RoleBinding {
                    role_id: role.id.clone(),
                    role_revision: role.revision,
                });
        }
    }
    if bindings.len() > rove_agents::procedure::selection::MAX_SELECTED_PROCEDURES {
        return Err(ApiError::bad_request_with_code(
            "too_many_skills",
            "explicit and role-bound Skills exceed the per-run attachment limit",
        ));
    }
    let references = bindings.keys().cloned().collect::<Vec<_>>();
    if references
        .iter()
        .any(|reference| reference.scope() == SkillScope::Workspace)
    {
        ensure_workspace_skill_trust(state, workspace)?;
    }
    let control = control_store(state);
    control
        .ensure_skill_refs_enabled(
            &workspace.id,
            references.iter().map(ToString::to_string).collect(),
        )
        .await?;
    let (workspace_root, global_root) = roots(state, workspace);
    let mut documents = Vec::with_capacity(references.len());
    let mut resources = Vec::new();
    for reference in &references {
        let record = read_skill(
            reference.scope(),
            &workspace_root,
            &global_root,
            reference.name(),
        )?;
        documents.push(record.document);
        resources.extend(record.resources);
    }
    // Trust is deliberately checked both before I/O and after the exact source
    // generation has been frozen. A same-process or external edit during capture
    // changes the digest and refuses this run instead of attaching mixed content.
    if references
        .iter()
        .any(|reference| reference.scope() == SkillScope::Workspace)
    {
        ensure_workspace_skill_trust(state, workspace)?;
    }
    let snapshot = SkillCatalog::from_documents(documents)
        .map_err(skill_domain_error)?
        .snapshot(
            bindings
                .iter()
                .map(|(reference, reason)| SkillBinding {
                    reference: reference.clone(),
                    reason: reason.clone(),
                })
                .collect(),
            resources,
        )
        .map_err(skill_domain_error)?;
    let snapshot = Arc::new(snapshot);
    let mut inputs = Vec::with_capacity(snapshot.len());
    for summary in snapshot.summaries() {
        let reference = summary.metadata.reference.clone();
        // Persist the complete frozen source body. Prompt disclosure remains the
        // separate bounded hydration performed by skill_load.
        let body = snapshot
            .source_body(&reference)
            .map_err(skill_domain_error)?
            .to_string();
        let reason = snapshot
            .binding_reason(&reference)
            .map_err(skill_domain_error)?;
        let resource_descriptors = snapshot
            .resource_metadata(&reference)
            .map_err(skill_domain_error)?;
        let mut projections = Vec::with_capacity(resource_descriptors.len());
        for descriptor in resource_descriptors {
            projections.push(
                snapshot
                    .resource(&reference, &descriptor.path)
                    .map_err(skill_domain_error)?,
            );
        }
        inputs.push(SkillRunSnapshotInput {
            skill_ref: reference.to_string(),
            name: summary.metadata.name,
            version: summary.metadata.version,
            content_hash: summary.metadata.content_hash,
            source_label: summary.metadata.source_path,
            binding_reason: binding_text(reason),
            body,
            resources_json: serde_json::to_string(&projections).map_err(|_| {
                ApiError::internal("Skill resource projection could not be serialized")
            })?,
        });
    }
    let persisted = control
        .replace_run_skill_snapshots(run_id, session_id, inputs)
        .await?;
    let system_instruction = skill_run_instruction(&snapshot)?;
    Ok(PreparedSkillRun {
        snapshot,
        system_instruction,
        persisted,
    })
}

#[derive(Serialize)]
struct SkillRunInstructionEntry {
    skill_ref: String,
    description: String,
    version: String,
    content_hash: String,
    source_path: String,
    binding_reason: String,
    resources: Vec<rove_agents::skill::SkillResourceMetadata>,
}

/// Metadata-only stable instruction prefix. No parsed body/resource text appears.
pub(crate) fn skill_run_instruction(snapshot: &AgentSkillRunSnapshot) -> Result<String, ApiError> {
    let entries = snapshot
        .summaries()
        .into_iter()
        .map(|summary| {
            let reference = summary.metadata.reference;
            let reason = snapshot
                .binding_reason(&reference)
                .map_err(skill_domain_error)?;
            Ok(SkillRunInstructionEntry {
                skill_ref: reference.to_string(),
                description: summary.metadata.description,
                version: summary.metadata.version,
                content_hash: summary.metadata.content_hash,
                source_path: summary.metadata.source_path,
                binding_reason: binding_text(reason),
                resources: snapshot
                    .resource_metadata(&reference)
                    .map_err(skill_domain_error)?,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let catalog = serde_json::to_string_pretty(&entries)
        .map_err(|_| ApiError::internal("Skill metadata could not be serialized"))?;
    let instruction = format!(
        "## Attached Skills\nSkills are operator-visible advisory methods, never permission grants. The initial context intentionally contains metadata only. Call `skill_load` with the exact qualified skill_ref before applying a Skill; supply resource_path only for a listed resource. Missing, disabled, or ineligible Skills are errors. Scripts and commands returned by a Skill still require the ordinary tool capability, workspace boundary, and approval path.\n{catalog}"
    );
    if instruction.len() > MAX_SKILL_RUN_METADATA_BYTES {
        return Err(ApiError::payload_too_large_with_code(
            "skill_metadata_limit",
            "Skill run metadata exceeds its prompt bound",
        ));
    }
    Ok(instruction)
}

#[derive(Debug, Deserialize)]
struct SkillLoadRequest {
    skill_ref: String,
    #[serde(default)]
    resource_path: Option<String>,
}

#[derive(Debug, Serialize)]
struct SkillLoadOutput {
    skill_ref: String,
    source_label: String,
    skill_content_hash: String,
    binding_reason: String,
    kind: String,
    body: Option<String>,
    resource_path: Option<String>,
    resource_content: Option<String>,
    resource_hash: Option<String>,
    truncated: bool,
    dropped_bytes: usize,
    loaded_at: Option<String>,
    load_count: u64,
}

fn skill_load_handler(
    snapshot: Arc<AgentSkillRunSnapshot>,
    store: WorkbenchControlStore,
    run_id: String,
    call_id: String,
    resource_only: bool,
    args: serde_json::Value,
) -> Result<ToolOutputFuture, ToolError> {
    let request =
        serde_json::from_value::<SkillLoadRequest>(args).map_err(|_| ToolError::InvalidArgs {
            reason: "skill_load requires skill_ref and an optional resource_path".to_string(),
        })?;
    let reference =
        SkillRef::parse(&request.skill_ref).map_err(|error| ToolError::InvalidArgs {
            reason: error.to_string(),
        })?;
    if resource_only && request.resource_path.as_deref().is_none_or(str::is_empty) {
        return Err(ToolError::InvalidArgs {
            reason: "resource_path is required for resource loading".to_string(),
        });
    }
    Ok(Box::pin(async move {
        let metadata = snapshot
            .summaries()
            .into_iter()
            .find(|summary| summary.metadata.reference == reference)
            .ok_or_else(|| ToolError::PermissionDenied {
                reason: "Skill is not attached to this run".to_string(),
            })?
            .metadata;
        let reason = snapshot.binding_reason(&reference).map_err(storage_error)?;
        let (kind, body, resource_content, resource_hash, truncated, dropped_bytes) =
            if let Some(path) = request.resource_path.clone() {
                let resource = snapshot
                    .resource(&reference, &path)
                    .map_err(storage_error)?;
                (
                    "resource",
                    None,
                    Some(resource.content),
                    Some(resource.content_hash),
                    false,
                    0,
                )
            } else {
                let body = snapshot.body(&reference).map_err(storage_error)?;
                (
                    "body",
                    Some(body.procedure.body),
                    None,
                    None,
                    body.procedure.truncated,
                    body.procedure.dropped_bytes,
                )
            };
        let marked = store
            .mark_run_skill_snapshot_loaded(&run_id, &reference.to_string(), &call_id)
            .await
            .map_err(storage_error)?;
        json_output(&SkillLoadOutput {
            skill_ref: reference.to_string(),
            source_label: metadata.source_path,
            skill_content_hash: metadata.content_hash,
            binding_reason: binding_text(reason),
            kind: kind.to_string(),
            body,
            resource_path: request.resource_path,
            resource_content,
            resource_hash,
            truncated,
            dropped_bytes,
            loaded_at: marked.loaded_at,
            load_count: marked.load_count,
        })
    }))
}

type ToolOutputFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<rove_core::ToolOutput, ToolError>> + Send>,
>;

/// Frozen body/optional-resource loading through the canonical tool contract.
pub(crate) fn skill_load_tool(
    snapshot: Arc<AgentSkillRunSnapshot>,
    store: WorkbenchControlStore,
    run_id: impl Into<String>,
) -> ApiWorkbenchTool {
    let run_id = run_id.into();
    ApiWorkbenchTool::new(
        descriptor(
            "skill_load",
            "Load an explicitly attached Skill body or listed UTF-8 resource from this run's immutable snapshot. No source file is reread and no permission is granted.",
            serde_json::json!({
                "type":"object",
                "properties": {
                    "skill_ref":{"type":"string"},
                    "resource_path":{"type":"string"}
                },
                "required":["skill_ref"],
                "additionalProperties":false
            }),
            "agent.skills.invoke",
            true,
        ),
        move |args, call_id| {
            let snapshot = Arc::clone(&snapshot);
            let store = store.clone();
            let run_id = run_id.clone();
            let call_id = call_id.to_string();
            async move {
                match skill_load_handler(snapshot, store, run_id, call_id, false, args) {
                    Ok(future) => future.await,
                    Err(error) => Err(error),
                }
            }
        },
    )
}

/// Resource-only variant for hosts that expose a separate read capability.
pub(crate) fn skill_resource_load_tool(
    snapshot: Arc<AgentSkillRunSnapshot>,
    store: WorkbenchControlStore,
    run_id: impl Into<String>,
) -> ApiWorkbenchTool {
    let run_id = run_id.into();
    ApiWorkbenchTool::new(
        descriptor(
            "skill_load_resource",
            "Read one listed UTF-8 Skill resource from the immutable run snapshot.",
            serde_json::json!({
                "type":"object",
                "properties": {
                    "skill_ref":{"type":"string"},
                    "resource_path":{"type":"string"}
                },
                "required":["skill_ref","resource_path"],
                "additionalProperties":false
            }),
            "agent.skills.resource.read",
            true,
        ),
        move |args, call_id| {
            let snapshot = Arc::clone(&snapshot);
            let store = store.clone();
            let run_id = run_id.clone();
            let call_id = call_id.to_string();
            async move {
                match skill_load_handler(snapshot, store, run_id, call_id, true, args) {
                    Ok(future) => future.await,
                    Err(error) => Err(error),
                }
            }
        },
    )
}

/// Save a validated ProductStore draft. This tool never writes or activates files.
pub(crate) fn skill_save_draft_tool(
    store: WorkbenchControlStore,
    workspace_id: ProductWorkspaceId,
    session_id: ProductSessionId,
) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "skill_save_draft",
            "Save an editable Skill draft bound to this workspace/session. It does not activate the Skill or execute scripts.",
            serde_json::json!({
                "type":"object",
                "properties": {
                    "name":{"type":"string"},
                    "description":{"type":"string"},
                    "version":{"type":"string"},
                    "title":{"type":"string"},
                    "tags":{"type":"array","items":{"type":"string"}},
                    "references":{"type":"array","items":{"type":"string"}},
                    "body":{"type":"string"},
                    "resources":{"type":"array","items":{"type":"object"}}
                },
                "required":["name","description","body"],
                "additionalProperties":false
            }),
            "agent.skills.draft",
            false,
        ),
        move |args, _call_id| {
            let store = store.clone();
            let workspace_id = workspace_id.clone();
            let session_id = session_id.clone();
            async move {
                let bundle = serde_json::from_value::<ProductSkillBundle>(args).map_err(|_| {
                    ToolError::InvalidArgs {
                        reason: "skill_save_draft received an invalid Skill bundle".to_string(),
                    }
                })?;
                validate_bundle(&bundle, SkillScope::Workspace).map_err(|error| {
                    ToolError::InvalidArgs {
                        reason: format!("invalid Skill bundle: {}", error.code),
                    }
                })?;
                let payload = draft_payload(&bundle);
                let resources_json = serde_json::to_string(&payload).map_err(storage_error)?;
                let record = store
                    .create_skill_draft(SkillDraftInput {
                        workspace_id,
                        session_id,
                        name: bundle.name,
                        description: bundle.description,
                        body: bundle.body,
                        resources_json,
                    })
                    .await
                    .map_err(storage_error)?;
                json_output(&record)
            }
        },
    )
}

fn draft_payload(bundle: &ProductSkillBundle) -> DraftPayload {
    DraftPayload {
        version: bundle.version.clone(),
        title: bundle.title.clone(),
        tags: bundle.tags.clone(),
        references: bundle.references.clone(),
        resources: bundle.resources.clone(),
    }
}

fn parse_draft_payload(record: &SkillDraftRecord) -> Result<DraftPayload, ApiError> {
    match serde_json::from_str(&record.resources_json) {
        Ok(payload) => Ok(payload),
        Err(object_error) => {
            match serde_json::from_str::<Vec<ProductSkillResourceInput>>(&record.resources_json) {
                Ok(resources) => Ok(DraftPayload {
                    resources,
                    ..DraftPayload::default()
                }),
                Err(_) => Err(ApiError::bad_request_with_code(
                    "skill_invalid",
                    format!("Skill draft payload is invalid: {object_error}"),
                )),
            }
        }
    }
}

fn draft_view(record: &SkillDraftRecord) -> Result<ProductSkillDraftView, ApiError> {
    let payload = parse_draft_payload(record)?;
    Ok(ProductSkillDraftView {
        id: record.id.clone(),
        workspace_id: record.workspace_id.clone(),
        session_id: record.session_id.clone(),
        name: record.name.clone(),
        description: record.description.clone(),
        version: payload.version,
        title: payload.title,
        tags: payload.tags,
        references: payload.references,
        body: record.body.clone(),
        resources: payload.resources,
        status: record.status,
        created_at: record.created_at.clone(),
        updated_at: record.updated_at.clone(),
    })
}

fn draft_bundle(record: &SkillDraftRecord) -> Result<ProductSkillBundle, ApiError> {
    let payload = parse_draft_payload(record)?;
    Ok(ProductSkillBundle {
        name: record.name.clone(),
        description: record.description.clone(),
        version: payload.version,
        title: payload.title,
        tags: payload.tags,
        references: payload.references,
        body: record.body.clone(),
        resources: payload.resources,
    })
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/skills",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path)),
    responses((status = 200, description = "Skill metadata and current blockers", body = ProductSkillListResponse))
)]
pub(crate) async fn list_product_skills(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<ProductSkillListResponse>, ApiError> {
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    Ok(Json(ProductSkillListResponse {
        workspace_id,
        skills: list_skill_views(&state, &workspace).await?,
    }))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/skills",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillWriteRequest,
    responses((status = 201, description = "Skill created after complete validation", body = ProductSkillDetail))
)]
pub(crate) async fn create_product_skill(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    body: Result<Json<ProductSkillWriteRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductSkillDetail>), ApiError> {
    let request = super::routes::product_json(body)?;
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    let detail = save_skill(&state, &workspace, request, None).await?;
    state.notify_product_events();
    Ok((StatusCode::CREATED, Json(detail)))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/skills/import",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillWriteRequest,
    responses((status = 201, description = "Validated Skill JSON bundle imported", body = ProductSkillDetail))
)]
pub(crate) async fn import_product_skill(
    state: State<ApiState>,
    workspace_id: AxumPath<ProductWorkspaceId>,
    body: Result<Json<ProductSkillWriteRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductSkillDetail>), ApiError> {
    create_product_skill(state, workspace_id, body).await
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/skills/{scope}/{name}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    responses((status = 200, description = "Exact Skill body and resources", body = ProductSkillDetail))
)]
pub(crate) async fn get_product_skill(
    State(state): State<ApiState>,
    AxumPath((workspace_id, scope, name)): AxumPath<(ProductWorkspaceId, String, String)>,
) -> Result<Json<ProductSkillDetail>, ApiError> {
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    Ok(Json(
        skill_detail(&state, &workspace, parse_scope(&scope)?, &name).await?,
    ))
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/skills/{scope}/{name}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillWriteRequest,
    responses((status = 200, description = "Skill updated; existing run snapshots are unchanged", body = ProductSkillDetail))
)]
pub(crate) async fn update_product_skill(
    State(state): State<ApiState>,
    AxumPath((workspace_id, scope, name)): AxumPath<(ProductWorkspaceId, String, String)>,
    body: Result<Json<ProductSkillWriteRequest>, JsonRejection>,
) -> Result<Json<ProductSkillDetail>, ApiError> {
    let request = super::routes::product_json(body)?;
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    let detail = save_skill(&state, &workspace, request, Some((&scope, &name))).await?;
    state.notify_product_events();
    Ok(Json(detail))
}

#[utoipa::path(
    delete,
    path = "/product/workspaces/{workspace_id}/skills/{scope}/{name}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    responses((status = 204, description = "Skill package removed"))
)]
pub(crate) async fn delete_product_skill(
    State(state): State<ApiState>,
    AxumPath((workspace_id, scope, name)): AxumPath<(ProductWorkspaceId, String, String)>,
) -> Result<StatusCode, ApiError> {
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    let (workspace_root, global_root) = roots(&state, &workspace);
    delete_skill(parse_scope(&scope)?, &workspace_root, &global_root, &name)?;
    state.notify_product_events();
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/skills/{scope}/{name}/enabled",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillEnableRequest,
    responses((status = 200, description = "Explicit enablement state saved", body = ProductSkillView))
)]
pub(crate) async fn set_product_skill_enabled(
    State(state): State<ApiState>,
    AxumPath((workspace_id, scope, name)): AxumPath<(ProductWorkspaceId, String, String)>,
    body: Result<Json<ProductSkillEnableRequest>, JsonRejection>,
) -> Result<Json<ProductSkillView>, ApiError> {
    let enabled = super::routes::product_json(body)?.enabled;
    let workspace = workspace_for_id(&state, &workspace_id).await?;
    let scope = parse_scope(&scope)?;
    let reference = SkillRef::new(scope, &name).map_err(skill_domain_error)?;
    control_store(&state)
        .set_skill_enabled(&workspace.id, &reference.to_string(), enabled)
        .await?;
    let detail = skill_detail(&state, &workspace, scope, &name).await?;
    state.notify_product_events();
    Ok(Json(detail.skill))
}

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/skill-drafts",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path), ProductSkillDraftQuery),
    responses((status = 200, description = "Session-workspace Skill drafts", body = ProductSkillDraftListResponse))
)]
pub(crate) async fn list_product_skill_drafts(
    State(state): State<ApiState>,
    AxumPath(session_id): AxumPath<ProductSessionId>,
    query: Result<Query<ProductSkillDraftQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ProductSkillDraftListResponse>, ApiError> {
    let query = query.map_err(|_| {
        ApiError::bad_request_with_code("skill_invalid", "invalid Skill draft query")
    })?;
    let context = state
        .product_store()?
        .get_session_context(&session_id)
        .await?;
    let page = control_store(&state)
        .list_skill_draft_page(
            &context.workspace.id,
            &session_id,
            query.cursor.as_deref(),
            query.limit.unwrap_or(50).min(200),
        )
        .await?;
    let drafts = page
        .drafts
        .iter()
        .map(draft_view)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(ProductSkillDraftListResponse {
        drafts,
        next_cursor: page.next_cursor,
        has_more: page.has_more,
    }))
}

#[utoipa::path(
    post,
    path = "/product/sessions/{session_id}/skill-drafts",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillBundle,
    responses((status = 201, description = "Validated session-bound Skill draft", body = ProductSkillDraftView))
)]
pub(crate) async fn create_product_skill_draft(
    State(state): State<ApiState>,
    AxumPath(session_id): AxumPath<ProductSessionId>,
    body: Result<Json<ProductSkillBundle>, JsonRejection>,
) -> Result<(StatusCode, Json<ProductSkillDraftView>), ApiError> {
    let bundle = super::routes::product_json(body)?;
    validate_bundle(&bundle, SkillScope::Workspace)?;
    let context = state
        .product_store()?
        .get_session_context(&session_id)
        .await?;
    let resources_json = serde_json::to_string(&draft_payload(&bundle))
        .map_err(|_| ApiError::internal("Skill draft could not be serialized"))?;
    let record = control_store(&state)
        .create_skill_draft(SkillDraftInput {
            workspace_id: context.workspace.id,
            session_id,
            name: bundle.name,
            description: bundle.description,
            body: bundle.body,
            resources_json,
        })
        .await?;
    state.notify_product_events();
    Ok((StatusCode::CREATED, Json(draft_view(&record)?)))
}

#[utoipa::path(
    get,
    path = "/product/skill-drafts/{skill_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    responses((status = 200, description = "Skill draft", body = ProductSkillDraftView))
)]
pub(crate) async fn get_product_skill_draft(
    State(state): State<ApiState>,
    AxumPath(skill_id): AxumPath<String>,
) -> Result<Json<ProductSkillDraftView>, ApiError> {
    let record = control_store(&state)
        .get_skill_draft(&skill_id)
        .await?
        .ok_or_else(|| ApiError::not_found_with_code("skill_not_found", "Skill draft not found"))?;
    Ok(Json(draft_view(&record)?))
}

#[utoipa::path(
    put,
    path = "/product/skill-drafts/{skill_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillBundle,
    responses((status = 200, description = "Updated draft; activation remains separate", body = ProductSkillDraftView))
)]
pub(crate) async fn update_product_skill_draft(
    State(state): State<ApiState>,
    AxumPath(skill_id): AxumPath<String>,
    body: Result<Json<ProductSkillBundle>, JsonRejection>,
) -> Result<Json<ProductSkillDraftView>, ApiError> {
    let bundle = super::routes::product_json(body)?;
    validate_bundle(&bundle, SkillScope::Workspace)?;
    let store = control_store(&state);
    let current = store
        .get_skill_draft(&skill_id)
        .await?
        .ok_or_else(|| ApiError::not_found_with_code("skill_not_found", "Skill draft not found"))?;
    let resources_json = serde_json::to_string(&draft_payload(&bundle))
        .map_err(|_| ApiError::internal("Skill draft could not be serialized"))?;
    let record = store
        .update_skill_draft(
            &skill_id,
            SkillDraftInput {
                workspace_id: current.workspace_id,
                session_id: current.session_id,
                name: bundle.name,
                description: bundle.description,
                body: bundle.body,
                resources_json,
            },
        )
        .await?;
    state.notify_product_events();
    Ok(Json(draft_view(&record)?))
}

#[utoipa::path(
    delete,
    path = "/product/skill-drafts/{skill_id}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    responses((status = 204, description = "Skill draft deleted"))
)]
pub(crate) async fn delete_product_skill_draft(
    State(state): State<ApiState>,
    AxumPath(skill_id): AxumPath<String>,
) -> Result<StatusCode, ApiError> {
    if !control_store(&state).delete_skill_draft(&skill_id).await? {
        return Err(ApiError::not_found_with_code(
            "skill_not_found",
            "Skill draft not found",
        ));
    }
    state.notify_product_events();
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    post,
    path = "/product/skill-drafts/{skill_id}/save",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    request_body = ProductSkillDraftSaveRequest,
    responses((status = 200, description = "Confirmed draft saved to managed files", body = ProductSkillDraftSaveResponse))
)]
pub(crate) async fn save_product_skill_draft(
    State(state): State<ApiState>,
    AxumPath(skill_id): AxumPath<String>,
    body: Result<Json<ProductSkillDraftSaveRequest>, JsonRejection>,
) -> Result<Json<ProductSkillDraftSaveResponse>, ApiError> {
    let request = super::routes::product_json(body)?;
    let store = control_store(&state);
    let current = store
        .get_skill_draft(&skill_id)
        .await?
        .ok_or_else(|| ApiError::not_found_with_code("skill_not_found", "Skill draft not found"))?;
    let workspace = workspace_for_id(&state, &current.workspace_id).await?;
    let bundle = draft_bundle(&current)?;
    let scope = request.scope.into();
    let (workspace_root, global_root) = roots(&state, &workspace);
    write_skill(
        scope,
        &workspace_root,
        &global_root,
        &bundle,
        request.overwrite,
    )?;
    let reference = SkillRef::new(scope, &bundle.name).map_err(skill_domain_error)?;
    store
        .set_skill_enabled(&workspace.id, &reference.to_string(), request.enable)
        .await?;
    let saved = store.save_skill_draft(&skill_id).await?;
    let skill = skill_detail(&state, &workspace, scope, &bundle.name).await?;
    state.notify_product_events();
    Ok(Json(ProductSkillDraftSaveResponse {
        draft: draft_view(&saved)?,
        skill,
    }))
}

const MAX_SKILL_SNAPSHOT_LIST_ITEMS: usize = 128;

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ProductSkillSnapshotQuery {
    /// Restrict inspection to one actual runtime run.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Opaque keyset cursor from a previous history page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// Projected history page size, 1..=200; default 50.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Historical metadata: attachment and actual load accounting, never body text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillSnapshotSummary {
    pub run_id: String,
    pub session_id: ProductSessionId,
    pub skill_ref: String,
    pub name: String,
    pub version: String,
    pub content_hash: String,
    pub source_label: String,
    pub binding_reason: String,
    pub attached_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_at: Option<String>,
    pub load_count: u64,
    pub body_bytes: usize,
    pub resource_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductSkillSnapshotListResponse {
    pub session_id: ProductSessionId,
    pub snapshots: Vec<ProductSkillSnapshotSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

fn snapshot_summary(
    snapshot: rove_product_store::SkillRunSnapshotSummary,
) -> ProductSkillSnapshotSummary {
    ProductSkillSnapshotSummary {
        run_id: snapshot.run_id,
        session_id: snapshot.session_id,
        skill_ref: snapshot.skill_ref,
        name: snapshot.name,
        version: snapshot.version,
        content_hash: snapshot.content_hash,
        source_label: snapshot.source_label,
        binding_reason: snapshot.binding_reason,
        attached_at: snapshot.attached_at,
        loaded_at: snapshot.loaded_at,
        load_count: snapshot.load_count,
        body_bytes: snapshot.body_bytes,
        resource_count: snapshot.resource_count,
    }
}

async fn verify_snapshot_session(
    state: &ApiState,
    session_id: &ProductSessionId,
) -> Result<(), ApiError> {
    state
        .product_store()?
        .get_session_context(session_id)
        .await?;
    Ok(())
}

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/skill-snapshots",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path), ProductSkillSnapshotQuery),
    responses((status = 200, description = "Bounded historical Skill attachment/load metadata", body = ProductSkillSnapshotListResponse))
)]
pub(crate) async fn list_product_skill_snapshots(
    State(state): State<ApiState>,
    AxumPath(session_id): AxumPath<ProductSessionId>,
    query: Result<Query<ProductSkillSnapshotQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ProductSkillSnapshotListResponse>, ApiError> {
    let query = query.map_err(|_| {
        ApiError::bad_request_with_code("skill_invalid", "invalid Skill snapshot query")
    })?;
    verify_snapshot_session(&state, &session_id).await?;
    let page = control_store(&state)
        .list_skill_snapshot_history(
            &session_id,
            query.run_id.as_deref(),
            query.cursor.as_deref(),
            query.limit.unwrap_or(50).min(MAX_SKILL_SNAPSHOT_LIST_ITEMS),
        )
        .await?;
    Ok(Json(ProductSkillSnapshotListResponse {
        session_id,
        snapshots: page.snapshots.into_iter().map(snapshot_summary).collect(),
        next_cursor: page.next_cursor,
    }))
}

#[utoipa::path(
    get,
    path = "/product/sessions/{session_id}/skill-snapshots/{skill_ref}",
    tag = docs::PRODUCT_TAG,
    security(("BearerAuth" = [])),
    params(("session_id" = ProductSessionId, Path), ("skill_ref" = String, Path), ProductSkillSnapshotQuery),
    responses((status = 200, description = "Exact persisted Skill body/resources and load facts", body = ProductSkillRunSnapshot))
)]
pub(crate) async fn get_product_skill_snapshot(
    State(state): State<ApiState>,
    AxumPath((session_id, skill_ref)): AxumPath<(ProductSessionId, String)>,
    query: Result<Query<ProductSkillSnapshotQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ProductSkillRunSnapshot>, ApiError> {
    let query = query.map_err(|_| {
        ApiError::bad_request_with_code("skill_invalid", "invalid Skill snapshot query")
    })?;
    let reference = SkillRef::parse(&skill_ref).map_err(skill_domain_error)?;
    verify_snapshot_session(&state, &session_id).await?;
    let run_id = query.run_id.as_deref().filter(|value| !value.is_empty());
    let Some(run_id) = run_id else {
        return Err(ApiError::bad_request_with_code(
            "skill_invalid",
            "run_id is required for exact Skill snapshot detail",
        ));
    };
    let snapshot = control_store(&state)
        .get_run_skill_snapshot(&session_id, run_id, &reference.to_string())
        .await?
        .ok_or_else(|| {
            ApiError::not_found_with_code("skill_not_found", "Skill run snapshot was not found")
        })?;
    Ok(Json(snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::product::skill_files::workspace_skill_root;
    use rove_app_bootstrap::{ProjectTrustDecision, ProjectTrustRepository};
    use rove_core::{Tool, ToolContext};
    use rove_product_store::{
        CreateProductSessionRequest, CreateProductWorkspaceRequest, ProductWorkspaceKind,
    };
    use tokio_util::sync::CancellationToken;

    struct Fixture {
        _temp: tempfile::TempDir,
        state: ApiState,
        workspace: ProductWorkspace,
        session_id: ProductSessionId,
        trust: Arc<ProjectTrustRepository>,
    }

    async fn fixture() -> Fixture {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let runtime_workspace = rove_foundation::Workspace::detect(&root).unwrap();
        let mut config = rove_app_bootstrap::AppConfig::default();
        config.rebase_to_workspace(&root);
        let trust = Arc::new(ProjectTrustRepository::new(
            temp.path().join("operator/trust.sqlite"),
        ));
        let state =
            ApiState::with_project_trust_repository(runtime_workspace, config, Arc::clone(&trust))
                .unwrap();
        let store = state.product_store().unwrap();
        let workspace = store
            .create_workspace(CreateProductWorkspaceRequest {
                root: root.canonicalize().unwrap(),
                kind: ProductWorkspaceKind::Folder,
                display_name: None,
                pinned: false,
            })
            .await
            .unwrap();
        let session = store
            .create_session(CreateProductSessionRequest {
                workspace_id: workspace.id.clone(),
                title: None,
            })
            .await
            .unwrap();
        Fixture {
            _temp: temp,
            state,
            workspace,
            session_id: session.id,
            trust,
        }
    }

    fn bundle() -> ProductSkillBundle {
        ProductSkillBundle {
            name: "review".to_string(),
            description: "Review with evidence".to_string(),
            version: Some("1.0.0".to_string()),
            title: Some("Review".to_string()),
            tags: vec!["review".to_string()],
            references: vec!["references/checklist.md".to_string()],
            body: "BODY_ONLY_AFTER_LOAD".to_string(),
            resources: vec![ProductSkillResourceInput {
                path: "references/checklist.md".to_string(),
                content: "RESOURCE_ONLY_AFTER_LOAD".to_string(),
                media_type: Some("text/markdown".to_string()),
            }],
        }
    }

    async fn write_workspace_skill(fixture: &Fixture) {
        let (workspace, global) = roots(&fixture.state, &fixture.workspace);
        write_skill(SkillScope::Workspace, &workspace, &global, &bundle(), false).unwrap();
    }

    fn grant_workspace(fixture: &Fixture) {
        fixture
            .trust
            .decide(
                &fixture.workspace.canonical_root,
                rove_foundation::WorkspaceKind::Folder,
                ProjectTrustDecision::Grant,
                BTreeMap::from([(
                    CAP_WORKSPACE_INSTRUCTIONS.to_string(),
                    capability_digest_map(&fixture.workspace.canonical_root, None, None)
                        .get(CAP_WORKSPACE_INSTRUCTIONS)
                        .unwrap()
                        .clone(),
                )]),
            )
            .unwrap();
    }

    async fn commit_run(fixture: &Fixture, run_id: &str) {
        let claim = fixture
            .state
            .product_store()
            .unwrap()
            .claim_session_turn(&fixture.session_id)
            .await
            .unwrap();
        let previous = claim.previous_binding.clone();
        fixture
            .state
            .product_store()
            .unwrap()
            .commit_run_binding(rove_product_store::CommitProductRunBinding {
                claim_id: claim.claim_id.clone(),
                product_session_id: fixture.session_id.clone(),
                runtime_session_id: previous
                    .as_ref()
                    .map(|binding| binding.runtime_session_id)
                    .unwrap_or_else(rove_foundation::types::SessionId::new),
                runtime_job_id: previous
                    .as_ref()
                    .map(|binding| binding.latest_job_id)
                    .unwrap_or_else(rove_foundation::types::JobId::new),
                runtime_run_id: run_id.parse().unwrap(),
                resumed_from_run_id: previous.map(|binding| binding.latest_run_id),
                followup_control_id: None,
                model_config: claim.model_config.clone(),
                run_model_snapshot: None,
            })
            .await
            .unwrap();
        fixture
            .state
            .product_store()
            .unwrap()
            .finish_session_turn(
                &claim.claim_id,
                rove_product_store::ProductSessionStatus::Idle,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn run_metadata_is_body_free_and_tools_use_the_frozen_snapshot() {
        let fixture = fixture().await;
        write_workspace_skill(&fixture).await;
        grant_workspace(&fixture);
        let reference = SkillRef::new(SkillScope::Workspace, "review").unwrap();
        let run_id = rove_foundation::types::RunId::new().to_string();
        let prepared = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            run_id.as_str(),
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap();
        assert!(!prepared.system_instruction.contains("BODY_ONLY_AFTER_LOAD"));
        assert!(
            !prepared
                .system_instruction
                .contains("RESOURCE_ONLY_AFTER_LOAD")
        );
        assert!(prepared.system_instruction.contains("workspace:review"));
        assert!(
            prepared
                .system_instruction
                .contains("references/checklist.md")
        );
        assert_eq!(prepared.persisted.len(), 1);

        let (workspace, global) = roots(&fixture.state, &fixture.workspace);
        let mut edited = bundle();
        edited.body = "NEW_SOURCE_BODY".to_string();
        write_skill(SkillScope::Workspace, &workspace, &global, &edited, true).unwrap();
        // New work reads the newly trusted source generation; the old run remains
        // immutable and its tool continues to use the original frozen snapshot.
        grant_workspace(&fixture);
        let next = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-2",
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap();
        assert_eq!(next.persisted[0].body, "NEW_SOURCE_BODY");
        assert_eq!(
            control_store(&fixture.state)
                .list_run_skill_snapshots(run_id.as_str())
                .await
                .unwrap()[0]
                .body,
            "BODY_ONLY_AFTER_LOAD"
        );
        let tool = skill_load_tool(
            Arc::clone(&prepared.snapshot),
            control_store(&fixture.state),
            run_id.as_str(),
        );
        let context = ToolContext::new(rove_core::CallId::new(), CancellationToken::new());
        let output = tool
            .execute(
                serde_json::json!({"skill_ref":"workspace:review"}),
                &context,
            )
            .await
            .unwrap();
        assert!(output.content.contains("BODY_ONLY_AFTER_LOAD"));
        assert!(!output.content.contains("NEW_SOURCE_BODY"));
        assert!(output.content.contains("explicit attachment"));
        // Replaying the canonical call is idempotent; a distinct call in the same
        // run is a real additional load even if both execute in one millisecond.
        tool.execute(
            serde_json::json!({"skill_ref":"workspace:review"}),
            &context,
        )
        .await
        .unwrap();
        assert_eq!(
            control_store(&fixture.state)
                .list_run_skill_snapshots(run_id.as_str())
                .await
                .unwrap()[0]
                .load_count,
            1
        );
        tool.execute(
            serde_json::json!({"skill_ref":"workspace:review"}),
            &ToolContext::new(rove_core::CallId::new(), CancellationToken::new()),
        )
        .await
        .unwrap();
        let marked = control_store(&fixture.state)
            .list_run_skill_snapshots(run_id.as_str())
            .await
            .unwrap();
        assert_eq!(marked[0].load_count, 2);

        let uncommitted = list_product_skill_snapshots(
            State(fixture.state.clone()),
            AxumPath(fixture.session_id.clone()),
            Ok(Query(ProductSkillSnapshotQuery {
                run_id: Some(run_id.as_str().to_string()),
                ..ProductSkillSnapshotQuery::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert!(uncommitted.snapshots.is_empty());
        commit_run(&fixture, run_id.as_str()).await;

        let listed = list_product_skill_snapshots(
            State(fixture.state.clone()),
            AxumPath(fixture.session_id.clone()),
            Ok(Query(ProductSkillSnapshotQuery {
                run_id: Some(run_id.as_str().to_string()),
                ..ProductSkillSnapshotQuery::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(listed.snapshots.len(), 1);
        assert!(listed.next_cursor.is_none());
        assert_eq!(listed.snapshots[0].load_count, 2);
        assert!(
            !serde_json::to_string(&listed)
                .unwrap()
                .contains("BODY_ONLY_AFTER_LOAD")
        );
        let detail = get_product_skill_snapshot(
            State(fixture.state.clone()),
            AxumPath((fixture.session_id.clone(), "workspace:review".to_string())),
            Ok(Query(ProductSkillSnapshotQuery {
                run_id: Some(run_id.as_str().to_string()),
                ..ProductSkillSnapshotQuery::default()
            })),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(detail.body, "BODY_ONLY_AFTER_LOAD");
        assert!(detail.resources_json.contains("RESOURCE_ONLY_AFTER_LOAD"));
        fixture.state.shutdown().await;
    }

    #[tokio::test]
    async fn untrusted_disabled_and_missing_skills_fail_before_attachment() {
        let fixture = fixture().await;
        write_workspace_skill(&fixture).await;
        let reference = SkillRef::new(SkillScope::Workspace, "review").unwrap();
        let error = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-untrusted",
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "project_trust_required");
        let views = list_skill_views(&fixture.state, &fixture.workspace)
            .await
            .unwrap();
        assert!(views.iter().any(|view| {
            view.blocked_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("project_trust_required"))
        }));

        grant_workspace(&fixture);
        control_store(&fixture.state)
            .set_skill_enabled(&fixture.workspace.id, &reference.to_string(), false)
            .await
            .unwrap();
        let error = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-disabled",
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "product_control_conflict");

        control_store(&fixture.state)
            .set_skill_enabled(&fixture.workspace.id, &reference.to_string(), true)
            .await
            .unwrap();
        delete_skill(
            SkillScope::Workspace,
            &fixture.workspace.canonical_root,
            &global_skill_root(fixture.state.product_store_path()),
            "review",
        )
        .unwrap();
        grant_workspace(&fixture);
        let error = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-missing",
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "skill_not_found");
        fixture.state.shutdown().await;
    }

    #[tokio::test]
    async fn persistence_keeps_full_source_body_and_combined_refs_are_bounded() {
        let fixture = fixture().await;
        let mut long_bundle = bundle();
        long_bundle.body = format!(
            "FULL_BODY_START\n{}\nFULL_BODY_END",
            "x".repeat(rove_agents::procedure::hydration::MAX_HYDRATED_BODY_BYTES + 4_096)
        );
        let (workspace, global) = roots(&fixture.state, &fixture.workspace);
        write_skill(
            SkillScope::Workspace,
            &workspace,
            &global,
            &long_bundle,
            false,
        )
        .unwrap();
        grant_workspace(&fixture);
        let reference = SkillRef::new(SkillScope::Workspace, "review").unwrap();
        let prepared = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-long",
            std::slice::from_ref(&reference),
            None,
        )
        .await
        .unwrap();
        assert_eq!(prepared.persisted[0].body, long_bundle.body);
        assert_eq!(
            prepared.snapshot.source_body(&reference).unwrap(),
            long_bundle.body
        );
        let tool = skill_load_tool(
            Arc::clone(&prepared.snapshot),
            control_store(&fixture.state),
            "run-long",
        );
        let output = tool
            .execute(
                serde_json::json!({"skill_ref":"workspace:review"}),
                &ToolContext::new(rove_core::CallId::new(), CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(output.content.contains("\"truncated\": true"));
        assert!(!output.content.contains("FULL_BODY_END"));

        let too_many = (0..=rove_agents::procedure::selection::MAX_SELECTED_PROCEDURES)
            .map(|index| SkillRef::new(SkillScope::Global, format!("skill-{index}")).unwrap())
            .collect::<Vec<_>>();
        let error = prepare_skill_run(
            &fixture.state,
            &fixture.workspace,
            &fixture.session_id,
            "run-too-many",
            &too_many,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "too_many_skills");
        fixture.state.shutdown().await;
    }

    #[tokio::test]
    async fn draft_endpoint_paginates_only_the_requested_session() {
        let fixture = fixture().await;
        let other = fixture
            .state
            .product_store()
            .unwrap()
            .create_session(CreateProductSessionRequest {
                workspace_id: fixture.workspace.id.clone(),
                title: None,
            })
            .await
            .unwrap();
        let store = control_store(&fixture.state);
        for index in 0..3 {
            for session_id in [&fixture.session_id, &other.id] {
                store
                    .create_skill_draft(SkillDraftInput {
                        workspace_id: fixture.workspace.id.clone(),
                        session_id: session_id.clone(),
                        name: format!("target-{index}"),
                        description: "Draft".to_string(),
                        body: format!("body-{index}"),
                        resources_json: "[]".to_string(),
                    })
                    .await
                    .unwrap();
            }
        }

        let mut cursor = None;
        let mut names = Vec::new();
        for _page in 0..3 {
            let page = list_product_skill_drafts(
                State(fixture.state.clone()),
                AxumPath(fixture.session_id.clone()),
                Ok(Query(ProductSkillDraftQuery {
                    cursor: cursor.clone(),
                    limit: Some(1),
                })),
            )
            .await
            .unwrap()
            .0;
            assert_eq!(page.drafts.len(), 1);
            assert_eq!(page.drafts[0].session_id, fixture.session_id);
            names.push(page.drafts[0].name.clone());
            cursor = page.next_cursor;
            if !page.has_more {
                assert!(cursor.is_none());
                break;
            }
            assert!(cursor.is_some());
        }
        names.sort();
        assert_eq!(names, ["target-0", "target-1", "target-2"]);
        fixture.state.shutdown().await;
    }

    #[tokio::test]
    async fn draft_tool_validates_and_never_activates_a_skill() {
        let fixture = fixture().await;
        let tool = skill_save_draft_tool(
            control_store(&fixture.state),
            fixture.workspace.id.clone(),
            fixture.session_id.clone(),
        );
        let context = ToolContext::new(rove_core::CallId::new(), CancellationToken::new());
        let output = tool
            .execute(serde_json::to_value(bundle()).unwrap(), &context)
            .await
            .unwrap();
        assert!(output.content.contains("draft"));
        assert!(
            !workspace_skill_root(&fixture.workspace.canonical_root)
                .join("review/SKILL.md")
                .exists()
        );
        let drafts = control_store(&fixture.state)
            .list_skill_drafts(&fixture.workspace.id)
            .await
            .unwrap();
        assert_eq!(drafts.len(), 1);
        fixture.state.shutdown().await;
    }
}
