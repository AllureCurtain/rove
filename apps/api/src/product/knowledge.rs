//! Workspace Knowledge/Wiki HTTP contracts and Product Session orchestration.
//!
//! Knowledge facts live in the workspace StateIndex. This module owns only API
//! validation, safe workspace-file access, and the ordinary Product Session turn
//! that performs a processing batch. ProductStore retains scheduler settings and
//! the turn/workbench binding; no second runtime or event family is introduced.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::rejection::{BytesRejection, JsonRejection};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderValue, StatusCode};
use axum::response::Response;
use chrono::{DateTime, Utc};
use rove_core::Tool;
use rove_product_store::{
    CanvasEvidence, CanvasEvidenceKind, CreateProductMessageRequest, CreateProductSessionRequest,
    ProductControlId, ProductSessionId, ProductTurnWorkbenchAction, ProductTurnWorkbenchRequest,
    ProductWorkspace, ProductWorkspaceId, WorkbenchControlStore, WorkspaceKnowledgeSettings,
};
use rove_state::knowledge::{
    DEFAULT_WIKI_SEARCH_LIMIT, MAX_WIKI_SEARCH_FILTERS, WikiError, WikiJobAttempt, WikiJobDetail,
    WikiJobStatus, WikiLink, WikiNavigationSection, WikiPage, WikiSearchQuery, WikiSource,
    WikiSourceFormat, WikiSourceGroup, WikiSourceMediaKind, WikiSourceStatus,
    WikiSourceStorageKind, validate_page_id, validate_page_key, validate_workspace_relative_path,
    wiki_sha256,
};
use rove_state::knowledge_store::{
    KnowledgeStore, WIKI_CORRUPT_ROW, WIKI_INVALID_JOB_REQUEST, WIKI_INVALID_SOURCE,
    WIKI_JOB_NOT_FOUND, WIKI_JOB_STATE_CONFLICT, WIKI_PAGE_NOT_FOUND, WIKI_REVISION_CONFLICT,
    WIKI_SOURCE_NOT_FOUND, WIKI_STORAGE_FAILURE, WIKI_STORE_NOT_FOUND, WikiExtractionStatus,
    WikiLinkedSourceImport, WikiManagedSourceImport, WikiProcessingJobRequest,
    WikiSourceDescription, WikiSourceFingerprint, WikiSourceText, WikiSourceUpdate,
};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use utoipa::ToSchema;

use crate::error::json_body;
use crate::{ApiError, ApiState, JobRecord};

#[path = "knowledge_scheduler.rs"]
pub(crate) mod scheduler;
#[path = "knowledge_tools.rs"]
pub(crate) mod tools;
#[path = "knowledge_watch.rs"]
pub(crate) mod watch;

pub const MAX_KNOWLEDGE_SOURCE_BYTES: usize = 32 * 1024 * 1024;
pub const DEFAULT_KNOWLEDGE_PAGE_LIMIT: usize = 50;
pub const MAX_KNOWLEDGE_PAGE_LIMIT: usize = 200;
pub const MAX_KNOWLEDGE_SOURCES: usize = 1_000;
pub const MAX_KNOWLEDGE_GROUPS: usize = 256;
pub const DEFAULT_KNOWLEDGE_JOB_LIMIT: usize = 20;
pub const MAX_KNOWLEDGE_JOB_LIMIT: usize = 50;
pub const MAX_KNOWLEDGE_PROCESS_SOURCES: usize = 500;
pub const MAX_KNOWLEDGE_APPLY_PAGES: usize = 512;
pub const MAX_KNOWLEDGE_APPLY_BODY_BYTES: usize = 4 * 1024 * 1024;
pub const KNOWLEDGE_PROCESS_MARKER: &str = "KNOWLEDGE_PROCESS";
const DEFAULT_SOURCE_GROUP: &str = "default";
const KNOWLEDGE_INVALID_BODY: &str = "knowledge_invalid_request";
const KNOWLEDGE_BODY_TOO_LARGE: &str = "knowledge_source_too_large";
const KNOWLEDGE_JOB_ACTIVE: &str = "knowledge_job_active";
const KNOWLEDGE_BINDING_CONFLICT: &str = "knowledge_job_session_mismatch";

/// The API host has exclusive ProductStore ownership; this short process-local
/// launch lock closes the check/create race between manual and scheduled jobs.
static KNOWLEDGE_PROCESS_LAUNCH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Body-free page metadata used by list, navigation, search, and tool results.
/// The Markdown body appears only in an explicit page read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgePageDescriptor {
    pub page_id: String,
    pub key: String,
    pub title: String,
    pub summary: String,
    pub path: String,
    pub tags: Vec<String>,
    pub source_ids: Vec<String>,
    pub section: String,
    pub revision: u64,
    pub updated_at: DateTime<Utc>,
}

impl From<WikiPage> for KnowledgePageDescriptor {
    fn from(page: WikiPage) -> Self {
        Self {
            page_id: page.page_id,
            key: page.key,
            title: page.title,
            summary: page.summary,
            path: page.path,
            tags: page.tags,
            source_ids: page.source_ids,
            section: page.section,
            revision: page.revision,
            updated_at: page.updated_at,
        }
    }
}

impl From<&WikiPage> for KnowledgePageDescriptor {
    fn from(page: &WikiPage) -> Self {
        Self {
            page_id: page.page_id.clone(),
            key: page.key.clone(),
            title: page.title.clone(),
            summary: page.summary.clone(),
            path: page.path.clone(),
            tags: page.tags.clone(),
            source_ids: page.source_ids.clone(),
            section: page.section.clone(),
            revision: page.revision,
            updated_at: page.updated_at,
        }
    }
}

/// Stable diagnostics and the exact processing lineage for one failed source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgeSourceFailure {
    pub code: String,
    pub reason: String,
    pub job_id: Option<String>,
    pub item_id: Option<String>,
    pub attempt_id: Option<String>,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSourceView {
    pub source: WikiSource,
    pub dirty: bool,
    pub failure: Option<KnowledgeSourceFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeExtractionState {
    Pending,
    Ready,
    Error,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeExtractionView {
    pub source_id: String,
    pub source_hash: String,
    pub source_revision: u64,
    pub text: Option<String>,
    pub status: KnowledgeExtractionState,
    pub parser: String,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub updated_at: DateTime<Utc>,
}

impl From<WikiSourceText> for KnowledgeExtractionView {
    fn from(value: WikiSourceText) -> Self {
        Self {
            source_id: value.source_id,
            source_hash: value.source_hash,
            source_revision: value.source_revision,
            text: value.text,
            status: match value.status {
                WikiExtractionStatus::Pending => KnowledgeExtractionState::Pending,
                WikiExtractionStatus::Ready => KnowledgeExtractionState::Ready,
                WikiExtractionStatus::Error => KnowledgeExtractionState::Error,
            },
            parser: value.parser,
            error_code: value.error_code,
            error_message: value.error_message,
            updated_at: value.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSourceDetailResponse {
    pub source: KnowledgeSourceView,
    pub extraction: Option<KnowledgeExtractionView>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSourceGroupView {
    pub group: WikiSourceGroup,
    pub sources: Vec<KnowledgeSourceView>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeDashboardResponse {
    pub workspace_id: ProductWorkspaceId,
    pub groups: Vec<KnowledgeSourceGroupView>,
    pub pages: Vec<KnowledgePageDescriptor>,
    pub navigation: Vec<WikiNavigationSection>,
    pub jobs: Vec<WikiJobDetail>,
    pub settings: WorkspaceKnowledgeSettings,
    pub watch_directories: Vec<String>,
    pub partial: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkKnowledgeSourceRequest {
    /// Existing workspace-relative regular file. Absolute paths and traversal
    /// are refused before any filesystem operation.
    pub path: String,
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportKnowledgeSourceQuery {
    /// Display filename used for format selection, never an arbitrary host path.
    pub filename: String,
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    /// Logical workspace-relative source path; defaults to `imports/<filename>`.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateKnowledgeSourceRequest {
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
}

impl UpdateKnowledgeSourceRequest {
    fn validate(&self) -> Result<(), ApiError> {
        if self.group_name.is_none() && self.display_name.is_none() && self.path.is_none() {
            return Err(invalid_knowledge(
                "at least one source field must be supplied",
            ));
        }
        if let Some(path) = &self.path {
            validate_source_path(path)?;
        }
        if let Some(group) = &self.group_name {
            validate_group_name(group)?;
        }
        if let Some(name) = &self.display_name {
            validate_display_name(name)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DeleteKnowledgeSourceResponse {
    pub source_id: String,
    pub deleted: bool,
    /// Always true for linked sources. Deletion only removes Knowledge metadata
    /// and derived content; it never removes the workspace file.
    pub workspace_file_preserved: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListKnowledgePagesQuery {
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeLinkWindow {
    pub outgoing: Vec<WikiLink>,
    pub unresolved_outgoing: Vec<WikiLink>,
    pub backlinks: Vec<rove_state::knowledge::WikiBacklink>,
    pub outgoing_has_more: bool,
    pub unresolved_outgoing_has_more: bool,
    pub backlinks_has_more: bool,
    pub next_outgoing: Option<String>,
    pub next_unresolved_outgoing: Option<String>,
    pub next_backlink: Option<String>,
    pub partial: bool,
}

impl From<rove_state::knowledge_store::WikiAdjacencyPage> for KnowledgeLinkWindow {
    fn from(page: rove_state::knowledge_store::WikiAdjacencyPage) -> Self {
        let partial = page.adjacency.outgoing_has_more
            || page.adjacency.unresolved_outgoing_has_more
            || page.adjacency.backlinks_has_more;
        Self {
            outgoing: page.adjacency.outgoing,
            unresolved_outgoing: page.adjacency.unresolved_outgoing,
            backlinks: page.adjacency.backlinks,
            outgoing_has_more: page.adjacency.outgoing_has_more,
            unresolved_outgoing_has_more: page.adjacency.unresolved_outgoing_has_more,
            backlinks_has_more: page.adjacency.backlinks_has_more,
            next_outgoing: page.next_outgoing,
            next_unresolved_outgoing: page.next_unresolved_outgoing,
            next_backlink: page.next_backlink,
            partial,
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgePageListEntry {
    pub page: KnowledgePageDescriptor,
    pub outgoing: Vec<WikiLink>,
    pub unresolved_outgoing: Vec<WikiLink>,
    pub backlinks: Vec<rove_state::knowledge::WikiBacklink>,
    pub links: KnowledgeLinkWindow,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgePagesResponse {
    pub pages: Vec<KnowledgePageListEntry>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgePageResponse {
    pub page: WikiPage,
    pub outgoing: Vec<WikiLink>,
    pub unresolved_outgoing: Vec<WikiLink>,
    pub backlinks: Vec<rove_state::knowledge::WikiBacklink>,
    pub links: KnowledgeLinkWindow,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeLinksQuery {
    pub outgoing_after: Option<String>,
    pub unresolved_outgoing_after: Option<String>,
    pub backlinks_after: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeLinksResponse {
    pub page_id: String,
    pub page_key: String,
    pub links: KnowledgeLinkWindow,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveKnowledgePageRequest {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeNavigationResponse {
    pub sections: Vec<WikiNavigationSection>,
}

/// Repeated query values are accepted (`tags_all=a&tags_all=b`). A comma-separated
/// value is also accepted for simple clients; tags containing commas can use the
/// repeated form without ambiguity.
#[derive(Debug, Clone, Default, ToSchema)]
pub struct SearchKnowledgeQuery {
    pub q: Option<String>,
    pub tags_all: Vec<String>,
    pub tags_any: Vec<String>,
    pub source: Vec<String>,
    pub group: Vec<String>,
    pub limit: Option<u32>,
}

/// serde_urlencoded presents every value as a scalar, including repeated keys.
/// A small map visitor accumulates them explicitly instead of asking it to turn
/// a scalar into Vec (which fails before the handler can apply domain bounds).
impl<'de> Deserialize<'de> for SearchKnowledgeQuery {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct QueryVisitor;
        impl<'de> serde::de::Visitor<'de> for QueryVisitor {
            type Value = SearchKnowledgeQuery;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a bounded Knowledge search query")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut query = SearchKnowledgeQuery::default();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value::<String>()?;
                    if value.len() > 8_192 {
                        return Err(serde::de::Error::custom(
                            "Knowledge search filter exceeds its byte limit",
                        ));
                    }
                    let target = match key.as_str() {
                        "tags_all" => Some(&mut query.tags_all),
                        "tags_any" => Some(&mut query.tags_any),
                        "source" => Some(&mut query.source),
                        "group" => Some(&mut query.group),
                        _ => None,
                    };
                    if let Some(target) = target {
                        if target.len() >= MAX_WIKI_SEARCH_FILTERS {
                            return Err(serde::de::Error::custom(
                                "Knowledge search has too many filters",
                            ));
                        }
                        target.push(value);
                        continue;
                    }
                    match key.as_str() {
                        "q" if query.q.is_none() => query.q = Some(value),
                        "limit" if query.limit.is_none() => {
                            query.limit = Some(value.parse::<u32>().map_err(|_| {
                                serde::de::Error::custom("Knowledge search limit is invalid")
                            })?);
                        }
                        "q" | "limit" => {
                            return Err(serde::de::Error::custom(
                                "q and limit may be supplied only once",
                            ));
                        }
                        _ => {
                            return Err(serde::de::Error::unknown_field(
                                &key,
                                &["q", "tags_all", "tags_any", "source", "group", "limit"],
                            ));
                        }
                    }
                }
                Ok(query)
            }
        }
        deserializer.deserialize_map(QueryVisitor)
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSearchHit {
    pub page: KnowledgePageDescriptor,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSearchResponse {
    pub hits: Vec<KnowledgeSearchHit>,
    pub limit: u32,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessKnowledgeRequest {
    /// Empty means every currently dirty source, optionally within `group_name`.
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default)]
    pub group_name: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgeManifestItem {
    pub source_id: String,
    pub source_revision: u64,
    pub source_sha256: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeSessionLink {
    pub session_id: ProductSessionId,
    pub title: String,
    pub api_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct KnowledgeScanIssue {
    pub source_id: String,
    pub code: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeProcessResponse {
    pub job: WikiJobDetail,
    pub attempt: Option<WikiJobAttempt>,
    pub session: Option<KnowledgeSessionLink>,
    pub message_id: Option<ProductControlId>,
    pub manifest: Vec<KnowledgeManifestItem>,
    pub manifest_sha256: String,
    /// Item-local linked-file scan failures. They never imply deletion and never
    /// prevent other readable dirty sources from creating a processing session.
    pub scan_errors: Vec<KnowledgeScanIssue>,
    pub discovery: watch::KnowledgeDiscoveryReport,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListKnowledgeJobsQuery {
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct KnowledgeJobsResponse {
    pub jobs: Vec<WikiJobDetail>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetKnowledgeSettingsRequest {
    pub auto_enabled: bool,
    pub interval_seconds: u32,
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses(
        (status = 200, description = "Bounded aggregate Knowledge dashboard", body = KnowledgeDashboardResponse),
        (status = 404, description = "Workspace not found", body = crate::ApiErrorResponse),
        (status = 500, description = "Knowledge storage failure", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_dashboard(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<KnowledgeDashboardResponse>, ApiError> {
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let control = workbench_control(&state);
    let settings = control.get_knowledge_settings(&workspace_id).await?;
    let watch_directories = store
        .list_watch_directories()
        .await
        .map_err(wiki_api_error)?;
    let mut jobs = store
        .list_processing_jobs(workspace.id.as_str(), DEFAULT_KNOWLEDGE_JOB_LIMIT + 1)
        .await
        .map_err(wiki_api_error)?;
    let jobs_partial = jobs.len() > DEFAULT_KNOWLEDGE_JOB_LIMIT;
    jobs.truncate(DEFAULT_KNOWLEDGE_JOB_LIMIT);
    let sources = store
        .list_sources(workspace.id.as_str(), None, false, MAX_KNOWLEDGE_SOURCES)
        .await
        .map_err(wiki_api_error)?;
    // KnowledgeStore accepts at most MAX, not MAX + 1. Equality is reported as
    // conservatively partial because there may be another source beyond the page.
    let sources_partial = sources.len() >= MAX_KNOWLEDGE_SOURCES;
    let groups = store
        .list_source_groups(workspace.id.as_str(), MAX_KNOWLEDGE_GROUPS)
        .await
        .map_err(wiki_api_error)?;
    let mut grouped: BTreeMap<String, KnowledgeSourceGroupView> = groups
        .into_iter()
        .map(|group| {
            (
                group.group_name.clone(),
                KnowledgeSourceGroupView {
                    group,
                    sources: Vec::new(),
                },
            )
        })
        .collect();
    for source in sources {
        let group_name = source.group_name.clone();
        let view = source_view(source, &jobs);
        let Some(group) = grouped.get_mut(&group_name) else {
            return Err(ApiError::internal(
                "Knowledge source group projection is inconsistent",
            ));
        };
        group.sources.push(view);
    }
    let mut pages = store
        .list_pages(MAX_KNOWLEDGE_PAGE_LIMIT + 1)
        .await
        .map_err(wiki_api_error)?;
    let pages_partial = pages.len() > MAX_KNOWLEDGE_PAGE_LIMIT;
    pages.truncate(MAX_KNOWLEDGE_PAGE_LIMIT);
    let navigation = store
        .navigation(MAX_KNOWLEDGE_PAGE_LIMIT)
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(KnowledgeDashboardResponse {
        workspace_id,
        groups: grouped.into_values().collect(),
        pages: pages.iter().map(KnowledgePageDescriptor::from).collect(),
        navigation,
        jobs,
        settings,
        watch_directories,
        partial: jobs_partial || sources_partial || pages_partial,
    }))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/linked",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    request_body = LinkKnowledgeSourceRequest,
    responses(
        (status = 201, description = "Workspace file linked as a Knowledge source", body = KnowledgeSourceView),
        (status = 400, description = "Unsafe path, invalid metadata, or unsupported file", body = crate::ApiErrorResponse),
        (status = 404, description = "Workspace or file not found", body = crate::ApiErrorResponse),
        (status = 409, description = "Source path conflict", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn link_knowledge_source(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    body: Result<Json<LinkKnowledgeSourceRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<KnowledgeSourceView>), ApiError> {
    let request = json_body(
        body,
        KNOWLEDGE_INVALID_BODY,
        "invalid or unknown field in linked source request",
    )?;
    validate_source_path(&request.path)?;
    let group_name = normalized_group(request.group_name)?;
    let display_name = request
        .display_name
        .unwrap_or_else(|| source_display_name(&request.path));
    validate_display_name(&display_name)?;
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let bytes = read_workspace_source(&workspace, &request.path).await?;
    let fingerprint = fingerprint(&bytes);
    store
        .upsert_source_group(workspace.id.as_str(), &group_name, &group_name)
        .await
        .map_err(wiki_api_error)?;
    let source = store
        .link_source(WikiLinkedSourceImport {
            source: source_description(
                &workspace,
                group_name,
                display_name,
                request.path.clone(),
                &request.path,
            ),
            workspace_path: request.path,
            fingerprint,
        })
        .await
        .map_err(wiki_api_error)?;
    let jobs = Vec::new();
    Ok((StatusCode::CREATED, Json(source_view(source, &jobs))))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/import",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("filename" = String, Query, description = "Source filename used for local format detection"),
        ("group_name" = Option<String>, Query, description = "Source group; defaults to default"),
        ("display_name" = Option<String>, Query, description = "Optional display name"),
        ("path" = Option<String>, Query, description = "Optional logical workspace-relative path")
    ),
    request_body(content = String, description = "Raw source bytes; metadata travels in the bounded query string", content_type = "application/octet-stream"),
    responses(
        (status = 201, description = "Managed source imported", body = KnowledgeSourceView),
        (status = 400, description = "Invalid source metadata", body = crate::ApiErrorResponse),
        (status = 413, description = "Source exceeds 32 MiB", body = crate::ApiErrorResponse),
        (status = 409, description = "Source path conflict", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn import_knowledge_source(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    Query(query): Query<ImportKnowledgeSourceQuery>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<KnowledgeSourceView>), ApiError> {
    let bytes = knowledge_bytes(body)?;
    validate_filename(&query.filename)?;
    let group_name = normalized_group(query.group_name)?;
    let display_name = query.display_name.unwrap_or_else(|| query.filename.clone());
    validate_display_name(&display_name)?;
    let logical_path = query
        .path
        .unwrap_or_else(|| format!("imports/{}", query.filename));
    validate_source_path(&logical_path)?;
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    store
        .upsert_source_group(workspace.id.as_str(), &group_name, &group_name)
        .await
        .map_err(wiki_api_error)?;
    let source = store
        .import_source(WikiManagedSourceImport {
            source: source_description(
                &workspace,
                group_name,
                display_name,
                logical_path,
                &query.filename,
            ),
            bytes: bytes.to_vec(),
        })
        .await
        .map_err(wiki_api_error)?;
    Ok((StatusCode::CREATED, Json(source_view(source, &[]))))
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/{source_id}/content",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("source_id" = String, Path, description = "Knowledge source id")
    ),
    request_body(content = String, description = "Complete replacement source bytes", content_type = "application/octet-stream"),
    responses(
        (status = 200, description = "Managed source content replaced, or an identical-content no-op", body = KnowledgeSourceView),
        (status = 400, description = "Invalid source id", body = crate::ApiErrorResponse),
        (status = 404, description = "Source not found in this workspace", body = crate::ApiErrorResponse),
        (status = 409, description = "Linked or deleted source cannot be replaced", body = crate::ApiErrorResponse),
        (status = 413, description = "Source exceeds 32 MiB", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn replace_knowledge_source_content(
    State(state): State<ApiState>,
    AxumPath((workspace_id, source_id)): AxumPath<(ProductWorkspaceId, String)>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<KnowledgeSourceView>, ApiError> {
    let bytes = knowledge_bytes(body)?;
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    require_workspace_source(&store, &workspace, &source_id).await?;
    let source = store
        .replace_source(&source_id, bytes.to_vec())
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(source_view(source, &[])))
}

#[utoipa::path(
    patch,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/{source_id}",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("source_id" = String, Path, description = "Knowledge source id")
    ),
    request_body = UpdateKnowledgeSourceRequest,
    responses(
        (status = 200, description = "Source group/display/logical path updated", body = KnowledgeSourceView),
        (status = 400, description = "Invalid source update", body = crate::ApiErrorResponse),
        (status = 404, description = "Source not found in this workspace", body = crate::ApiErrorResponse),
        (status = 409, description = "Source update conflict", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn update_knowledge_source(
    State(state): State<ApiState>,
    AxumPath((workspace_id, source_id)): AxumPath<(ProductWorkspaceId, String)>,
    body: Result<Json<UpdateKnowledgeSourceRequest>, JsonRejection>,
) -> Result<Json<KnowledgeSourceView>, ApiError> {
    let request = json_body(
        body,
        KNOWLEDGE_INVALID_BODY,
        "invalid or unknown field in source update",
    )?;
    request.validate()?;
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    require_workspace_source(&store, &workspace, &source_id).await?;
    if let Some(group) = &request.group_name {
        store
            .upsert_source_group(workspace.id.as_str(), group, group)
            .await
            .map_err(wiki_api_error)?;
    }
    let source = store
        .update_source(
            &source_id,
            WikiSourceUpdate {
                group_name: request.group_name,
                display_name: request.display_name,
                path: request.path,
            },
        )
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(source_view(source, &[])))
}

#[utoipa::path(
    delete,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/{source_id}",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("source_id" = String, Path, description = "Knowledge source id")
    ),
    responses(
        (status = 200, description = "Source soft-deleted without deleting a linked workspace file", body = DeleteKnowledgeSourceResponse),
        (status = 404, description = "Source not found in this workspace", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn delete_knowledge_source(
    State(state): State<ApiState>,
    AxumPath((workspace_id, source_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<DeleteKnowledgeSourceResponse>, ApiError> {
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let source = require_workspace_source(&store, &workspace, &source_id).await?;
    let deleted = store
        .delete_source(&source_id)
        .await
        .map_err(wiki_api_error)?;
    if !deleted {
        return Err(ApiError::not_found_with_code(
            WIKI_SOURCE_NOT_FOUND,
            "knowledge source was not found in this workspace",
        ));
    }
    Ok(Json(DeleteKnowledgeSourceResponse {
        source_id,
        deleted,
        workspace_file_preserved: source.storage_kind == WikiSourceStorageKind::Linked,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/{source_id}",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("source_id" = String, Path, description = "Knowledge source id")
    ),
    responses(
        (status = 200, description = "Source metadata and explicitly requested extracted text", body = KnowledgeSourceDetailResponse),
        (status = 404, description = "Source not found in this workspace", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_source(
    State(state): State<ApiState>,
    AxumPath((workspace_id, source_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<KnowledgeSourceDetailResponse>, ApiError> {
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let source = require_workspace_source(&store, &workspace, &source_id).await?;
    let extraction = store
        .read_source_text(&source_id)
        .await
        .map_err(wiki_api_error)?
        .map(KnowledgeExtractionView::from);
    let jobs = store
        .list_processing_jobs(workspace.id.as_str(), MAX_KNOWLEDGE_JOB_LIMIT)
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(KnowledgeSourceDetailResponse {
        source: source_view(source, &jobs),
        extraction,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/sources/{source_id}/raw",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("source_id" = String, Path, description = "Knowledge source id")
    ),
    responses(
        (status = 200, description = "Original source bytes with a server-selected content type and attachment disposition"),
        (status = 404, description = "Source not found in this workspace", body = crate::ApiErrorResponse),
        (status = 410, description = "Managed source bytes are missing or corrupt", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn download_knowledge_source(
    State(state): State<ApiState>,
    AxumPath((workspace_id, source_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Response<Body>, ApiError> {
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let source = require_workspace_source(&store, &workspace, &source_id).await?;
    let bytes = read_source_bytes(&store, &workspace, &source).await?;
    raw_source_response(&source, bytes)
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/pages",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("limit" = Option<u32>, Query, description = "1..=200, default 50")
    ),
    responses(
        (status = 200, description = "Bounded page descriptors and both link directions, without page bodies", body = KnowledgePagesResponse),
        (status = 400, description = "Invalid page limit", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn list_knowledge_pages(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    Query(query): Query<ListKnowledgePagesQuery>,
) -> Result<Json<KnowledgePagesResponse>, ApiError> {
    let limit = bounded_limit(
        query.limit,
        DEFAULT_KNOWLEDGE_PAGE_LIMIT,
        MAX_KNOWLEDGE_PAGE_LIMIT,
    )?;
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let mut pages = store.list_pages(limit + 1).await.map_err(wiki_api_error)?;
    let has_more = pages.len() > limit;
    pages.truncate(limit);
    let mut entries = Vec::with_capacity(pages.len());
    for page in pages {
        let links = store
            .adjacency_page(rove_state::knowledge_store::WikiAdjacencyPageRequest::new(
                &page.key,
            ))
            .await
            .map_err(wiki_api_error)
            .map(KnowledgeLinkWindow::from)?;
        entries.push(KnowledgePageListEntry {
            page: KnowledgePageDescriptor::from(page),
            outgoing: links.outgoing.clone(),
            unresolved_outgoing: links.unresolved_outgoing.clone(),
            backlinks: links.backlinks.clone(),
            links,
        });
    }
    Ok(Json(KnowledgePagesResponse {
        pages: entries,
        has_more,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/pages/{page_id}",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("page_id" = String, Path, description = "Stable page id")
    ),
    responses(
        (status = 200, description = "Explicit page body read with outgoing links and backlinks", body = KnowledgePageResponse),
        (status = 404, description = "Page not found in this workspace", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_page(
    State(state): State<ApiState>,
    AxumPath((workspace_id, page_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<KnowledgePageResponse>, ApiError> {
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    page_response(&store, &page_id).await.map(Json)
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/pages/{page_id}/links",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("page_id" = String, Path, description = "Stable page id"),
        ("outgoing_after" = Option<String>, Query, description = "Last target key from the prior resolved-outgoing page"),
        ("unresolved_outgoing_after" = Option<String>, Query, description = "Last target key from the prior unresolved-outgoing page"),
        ("backlinks_after" = Option<String>, Query, description = "Last source key from the prior backlink page"),
        ("limit" = Option<u32>, Query, description = "1..=128 independently for each link direction")
    ),
    responses(
        (status = 200, description = "One bounded graph window with independent continuation cursors and partial flags", body = KnowledgeLinksResponse),
        (status = 400, description = "Invalid cursor or limit", body = crate::ApiErrorResponse),
        (status = 404, description = "Page not found in this workspace", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_page_links(
    State(state): State<ApiState>,
    AxumPath((workspace_id, page_id)): AxumPath<(ProductWorkspaceId, String)>,
    Query(query): Query<KnowledgeLinksQuery>,
) -> Result<Json<KnowledgeLinksResponse>, ApiError> {
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let page = store
        .get_page(&page_id)
        .await
        .map_err(wiki_api_error)?
        .ok_or_else(|| {
            ApiError::not_found_with_code(
                WIKI_PAGE_NOT_FOUND,
                "Wiki page was not found in this workspace",
            )
        })?;
    let limit = query.limit.unwrap_or(128) as usize;
    if limit == 0 || limit > 128 {
        return Err(invalid_knowledge("Knowledge link limit must be in 1..=128"));
    }
    let mut request = rove_state::knowledge_store::WikiAdjacencyPageRequest::new(&page.key);
    request.outgoing_after = query.outgoing_after;
    request.unresolved_outgoing_after = query.unresolved_outgoing_after;
    request.backlinks_after = query.backlinks_after;
    request.limit = limit;
    let links = store
        .adjacency_page(request)
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(KnowledgeLinksResponse {
        page_id: page.page_id,
        page_key: page.key,
        links: KnowledgeLinkWindow::from(links),
    }))
}

#[utoipa::path(
    patch,
    path = "/product/workspaces/{workspace_id}/knowledge/pages/{page_id}/path",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("page_id" = String, Path, description = "Stable page id")
    ),
    request_body = MoveKnowledgePageRequest,
    responses(
        (status = 200, description = "Logical path moved while stable id, key, links, and backlinks remain unchanged", body = KnowledgePageResponse),
        (status = 400, description = "Unsafe logical path", body = crate::ApiErrorResponse),
        (status = 404, description = "Page not found in this workspace", body = crate::ApiErrorResponse),
        (status = 409, description = "Path belongs to another page", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn move_knowledge_page(
    State(state): State<ApiState>,
    AxumPath((workspace_id, page_id)): AxumPath<(ProductWorkspaceId, String)>,
    body: Result<Json<MoveKnowledgePageRequest>, JsonRejection>,
) -> Result<Json<KnowledgePageResponse>, ApiError> {
    let request = json_body(
        body,
        KNOWLEDGE_INVALID_BODY,
        "invalid or unknown field in page move",
    )?;
    validate_workspace_relative_path(&request.path).map_err(wiki_api_error)?;
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let page = store
        .update_page_path(&page_id, &request.path)
        .await
        .map_err(wiki_api_error)?;
    let links = store
        .adjacency_page(rove_state::knowledge_store::WikiAdjacencyPageRequest::new(
            &page.key,
        ))
        .await
        .map_err(wiki_api_error)
        .map(KnowledgeLinkWindow::from)?;
    Ok(Json(KnowledgePageResponse {
        page,
        outgoing: links.outgoing.clone(),
        unresolved_outgoing: links.unresolved_outgoing.clone(),
        backlinks: links.backlinks.clone(),
        links,
    }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/navigation",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses((status = 200, description = "Bounded semantic navigation descriptors", body = KnowledgeNavigationResponse))
)]
pub(crate) async fn knowledge_navigation(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<KnowledgeNavigationResponse>, ApiError> {
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let sections = store
        .navigation(MAX_KNOWLEDGE_PAGE_LIMIT)
        .await
        .map_err(wiki_api_error)?;
    Ok(Json(KnowledgeNavigationResponse { sections }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/search",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("q" = Option<String>, Query, description = "Bounded full-text phrase"),
        ("tags_all" = Vec<String>, Query, description = "Repeated AND tag filters"),
        ("tags_any" = Vec<String>, Query, description = "Repeated OR tag filters"),
        ("source" = Vec<String>, Query, description = "Repeated source id OR filters"),
        ("group" = Vec<String>, Query, description = "Repeated source group OR filters"),
        ("limit" = Option<u32>, Query, description = "1..=100, default 20")
    ),
    responses(
        (status = 200, description = "Bounded search descriptors and snippets, without page bodies", body = KnowledgeSearchResponse),
        (status = 400, description = "Invalid query, filters, or limit", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn search_knowledge(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    Query(query): Query<SearchKnowledgeQuery>,
) -> Result<Json<KnowledgeSearchResponse>, ApiError> {
    let limit = query.limit.unwrap_or(DEFAULT_WIKI_SEARCH_LIMIT);
    let mut search = WikiSearchQuery::default();
    search.q = query.q;
    search.tags_any = expand_filters(query.tags_any);
    search.tags_all = expand_filters(query.tags_all);
    search.group_names = expand_filters(query.group);
    search.source_ids = expand_filters(query.source);
    search.limit = limit;
    let search = search.normalized().map_err(wiki_api_error)?;
    let (_workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let hits = store
        .search_pages(search)
        .await
        .map_err(wiki_api_error)?
        .into_iter()
        .map(|hit| KnowledgeSearchHit {
            page: KnowledgePageDescriptor::from(hit.page),
            snippet: hit.snippet,
        })
        .collect();
    Ok(Json(KnowledgeSearchResponse { hits, limit }))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/knowledge/process",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    request_body = ProcessKnowledgeRequest,
    responses(
        (status = 202, description = "Durable batch and visible Product Session accepted; an empty no-change batch has no session", body = KnowledgeProcessResponse),
        (status = 400, description = "Invalid source selection", body = crate::ApiErrorResponse),
        (status = 404, description = "Workspace or selected source not found", body = crate::ApiErrorResponse),
        (status = 409, description = "An active job already owns a selected source", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn process_knowledge(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    body: Result<Json<ProcessKnowledgeRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<KnowledgeProcessResponse>), ApiError> {
    let request = json_body(
        body,
        KNOWLEDGE_INVALID_BODY,
        "invalid or unknown field in Knowledge process request",
    )?;
    let response = process_knowledge_internal(&state, &workspace_id, request).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/jobs",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("limit" = Option<u32>, Query, description = "1..=50, default 20")
    ),
    responses((status = 200, description = "Bounded job details including source items and attempts", body = KnowledgeJobsResponse))
)]
pub(crate) async fn list_knowledge_jobs(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    Query(query): Query<ListKnowledgeJobsQuery>,
) -> Result<Json<KnowledgeJobsResponse>, ApiError> {
    let limit = bounded_limit(
        query.limit,
        DEFAULT_KNOWLEDGE_JOB_LIMIT,
        MAX_KNOWLEDGE_JOB_LIMIT,
    )?;
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let mut jobs = store
        .list_processing_jobs(workspace.id.as_str(), limit + 1)
        .await
        .map_err(wiki_api_error)?;
    let has_more = jobs.len() > limit;
    jobs.truncate(limit);
    Ok(Json(KnowledgeJobsResponse { jobs, has_more }))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/jobs/{job_id}",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("job_id" = String, Path, description = "Knowledge processing job id")
    ),
    responses(
        (status = 200, description = "Job, all source items, and all session/run attempts", body = WikiJobDetail),
        (status = 404, description = "Job not found in this workspace", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn get_knowledge_job(
    State(state): State<ApiState>,
    AxumPath((workspace_id, job_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<Json<WikiJobDetail>, ApiError> {
    let (workspace, store) = workspace_knowledge_store(&state, &workspace_id).await?;
    let job = require_workspace_job(&store, &workspace, &job_id).await?;
    Ok(Json(job))
}

#[utoipa::path(
    post,
    path = "/product/workspaces/{workspace_id}/knowledge/jobs/{job_id}/resume",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(
        ("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id"),
        ("job_id" = String, Path, description = "Interrupted, failed, cancelled, or not-yet-started job id")
    ),
    responses(
        (status = 202, description = "New Product Session and new batch attempt containing only non-done items", body = KnowledgeProcessResponse),
        (status = 404, description = "Job not found in this workspace", body = crate::ApiErrorResponse),
        (status = 409, description = "Job is active or complete", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn resume_knowledge_job(
    State(state): State<ApiState>,
    AxumPath((workspace_id, job_id)): AxumPath<(ProductWorkspaceId, String)>,
) -> Result<(StatusCode, Json<KnowledgeProcessResponse>), ApiError> {
    let response = resume_knowledge_job_internal(&state, &workspace_id, &job_id).await?;
    Ok((StatusCode::ACCEPTED, Json(response)))
}

#[utoipa::path(
    get,
    path = "/product/workspaces/{workspace_id}/knowledge/settings",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    responses((status = 200, description = "Workspace automatic processing settings", body = WorkspaceKnowledgeSettings))
)]
pub(crate) async fn get_knowledge_settings(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
) -> Result<Json<WorkspaceKnowledgeSettings>, ApiError> {
    state.product_store()?.get_workspace(&workspace_id).await?;
    let settings = workbench_control(&state)
        .get_knowledge_settings(&workspace_id)
        .await?;
    Ok(Json(settings))
}

#[utoipa::path(
    put,
    path = "/product/workspaces/{workspace_id}/knowledge/settings",
    tag = "Product",
    security(("BearerAuth" = [])),
    params(("workspace_id" = ProductWorkspaceId, Path, description = "Product workspace id")),
    request_body = SetKnowledgeSettingsRequest,
    responses(
        (status = 200, description = "Automatic processing settings updated", body = WorkspaceKnowledgeSettings),
        (status = 400, description = "Interval is outside 15..=86400 seconds", body = crate::ApiErrorResponse),
        (status = 404, description = "Workspace not found", body = crate::ApiErrorResponse)
    )
)]
pub(crate) async fn set_knowledge_settings(
    State(state): State<ApiState>,
    AxumPath(workspace_id): AxumPath<ProductWorkspaceId>,
    body: Result<Json<SetKnowledgeSettingsRequest>, JsonRejection>,
) -> Result<Json<WorkspaceKnowledgeSettings>, ApiError> {
    let request = json_body(
        body,
        KNOWLEDGE_INVALID_BODY,
        "invalid or unknown field in Knowledge settings",
    )?;
    state.product_store()?.get_workspace(&workspace_id).await?;
    let control = workbench_control(&state);
    let previous = control.get_knowledge_settings(&workspace_id).await?;
    let settings = control
        .set_knowledge_settings(WorkspaceKnowledgeSettings {
            workspace_id,
            auto_enabled: request.auto_enabled,
            interval_seconds: request.interval_seconds,
            last_scan_at: previous.last_scan_at,
        })
        .await?;
    Ok(Json(settings))
}

/// Shared manual/scheduler service. A no-change batch remains durable and done,
/// but deliberately creates no Product Session and therefore no model call.
pub(crate) async fn process_knowledge_internal(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
    request: ProcessKnowledgeRequest,
) -> Result<KnowledgeProcessResponse, ApiError> {
    validate_process_request(&request)?;
    let _launch_guard = KNOWLEDGE_PROCESS_LAUNCH_LOCK.lock().await;
    let (workspace, store) = workspace_knowledge_store(state, workspace_id).await?;
    let discovery =
        watch::discover_watched_sources(&workspace, &store, &state.shutdown_token()).await?;
    validate_selected_sources(&store, &workspace, &request.source_ids).await?;
    ensure_no_active_source_job(&store, &workspace, &request.source_ids).await?;
    let selected: BTreeSet<&str> = request.source_ids.iter().map(String::as_str).collect();
    let mut sources_to_refresh = store
        .list_sources(
            workspace.id.as_str(),
            request.group_name.as_deref(),
            false,
            MAX_KNOWLEDGE_SOURCES,
        )
        .await
        .map_err(wiki_api_error)?;
    sources_to_refresh
        .retain(|source| selected.is_empty() || selected.contains(source.source_id.as_str()));
    let scan_errors = scheduler::refresh_linked_sources(
        &workspace,
        &store,
        &sources_to_refresh,
        &state.shutdown_token(),
    )
    .await;
    let detail = store
        .create_processing_job(WikiProcessingJobRequest {
            workspace_id: workspace.id.to_string(),
            group_name: request.group_name,
            source_ids: request.source_ids,
            limit: request
                .limit
                .map(|value| value as usize)
                .unwrap_or(MAX_KNOWLEDGE_PROCESS_SOURCES),
        })
        .await
        .map_err(wiki_api_error)?;
    if detail.items.is_empty() {
        return Ok(empty_process_response(detail, scan_errors, discovery));
    }
    launch_knowledge_attempt(
        state,
        &workspace,
        &store,
        detail,
        false,
        scan_errors,
        discovery,
    )
    .await
}

pub(crate) async fn resume_knowledge_job_internal(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
    job_id: &str,
) -> Result<KnowledgeProcessResponse, ApiError> {
    let _launch_guard = KNOWLEDGE_PROCESS_LAUNCH_LOCK.lock().await;
    let (workspace, store) = workspace_knowledge_store(state, workspace_id).await?;
    let detail = require_workspace_job(&store, &workspace, job_id).await?;
    if detail.job.status == WikiJobStatus::Running {
        return Err(ApiError::conflict_with_code(
            KNOWLEDGE_JOB_ACTIVE,
            "knowledge job still has an active attempt",
        ));
    }
    if !matches!(
        detail.job.status,
        WikiJobStatus::Queued
            | WikiJobStatus::Interrupted
            | WikiJobStatus::Failed
            | WikiJobStatus::Cancelled
    ) {
        return Err(ApiError::conflict_with_code(
            WIKI_JOB_STATE_CONFLICT,
            "only a queued, interrupted, failed, or cancelled job can resume",
        ));
    }
    if !detail
        .items
        .iter()
        .any(|item| item.status != WikiJobStatus::Done)
    {
        return Err(ApiError::conflict_with_code(
            WIKI_JOB_STATE_CONFLICT,
            "knowledge job has no non-done source items",
        ));
    }
    launch_knowledge_attempt(
        state,
        &workspace,
        &store,
        detail,
        true,
        Vec::new(),
        watch::KnowledgeDiscoveryReport::default(),
    )
    .await
}

async fn launch_knowledge_attempt(
    state: &ApiState,
    workspace: &ProductWorkspace,
    store: &KnowledgeStore,
    detail: WikiJobDetail,
    resume: bool,
    scan_errors: Vec<KnowledgeScanIssue>,
    discovery: watch::KnowledgeDiscoveryReport,
) -> Result<KnowledgeProcessResponse, ApiError> {
    let claimed_resume = if resume && detail.job.status != WikiJobStatus::Queued {
        let attempt = store
            .begin_processing_job_resume(&detail.job.job_id)
            .await
            .map_err(wiki_api_error)?;
        if attempt.status == WikiJobStatus::Skipped {
            let current = store
                .get_processing_job(&detail.job.job_id)
                .await
                .map_err(wiki_api_error)?
                .ok_or_else(|| {
                    ApiError::internal("Knowledge job disappeared after resume claim")
                })?;
            let mut response = empty_process_response(current, scan_errors, discovery);
            response.attempt = Some(attempt);
            return Ok(response);
        }
        Some(attempt)
    } else {
        None
    };
    let next_attempt = detail
        .attempts
        .iter()
        .map(|attempt| attempt.attempt_number)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let title = format!(
        "Wiki 加工 · {} · #{next_attempt}",
        bounded_title_suffix(&workspace.display_name)
    );
    let session = match state
        .product_store()?
        .create_session(CreateProductSessionRequest {
            workspace_id: workspace.id.clone(),
            title: Some(title.clone()),
        })
        .await
    {
        Ok(session) => session,
        Err(error) => {
            if let Some(attempt) = claimed_resume.as_ref()
                && let Err(store_error) = store
                    .reconcile_attempt(&detail.job.job_id, &attempt.attempt_id)
                    .await
            {
                tracing::warn!(job_id = %detail.job.job_id, error = %store_error, "failed to interrupt an unallocated Knowledge resume claim");
            }
            return Err(error.into());
        }
    };
    state.notify_product_events();
    let attempt = match claimed_resume {
        Some(attempt) => attempt,
        None => store
            .start_processing_job(&detail.job.job_id, session.id.to_string(), None)
            .await
            .map_err(wiki_api_error)?,
    };
    let current = store
        .get_processing_job(&detail.job.job_id)
        .await
        .map_err(wiki_api_error)?
        .ok_or_else(|| ApiError::internal("knowledge job disappeared after attempt creation"))?;
    let manifest = knowledge_manifest(&current);
    if manifest.is_empty() {
        return Err(ApiError::conflict_with_code(
            WIKI_JOB_STATE_CONFLICT,
            "new knowledge attempt contains no pending items",
        ));
    }
    let prompt = knowledge_process_prompt(&current, &attempt, &manifest);
    let message = crate::product::routes::create_product_session_message(
        State(state.clone()),
        AxumPath(session.id.clone()),
        Ok(Json(CreateProductMessageRequest {
            content: prompt,
            idempotency_key: Some(format!(
                "knowledge-process:{}:{}",
                current.job.job_id, attempt.attempt_id
            )),
            attachments: Vec::new(),
            workbench: Some(ProductTurnWorkbenchRequest {
                skill_refs: Vec::new(),
                action: Some(ProductTurnWorkbenchAction::KnowledgeProcess {
                    job_id: current.job.job_id.clone(),
                }),
            }),
        })),
    )
    .await;
    let (_, message) = match message {
        Ok(value) => value,
        Err(error) => {
            // The session remains visible as the recovery surface. Interrupting the
            // just-created attempt preserves every done item and makes resume
            // explicit rather than silently starting a replacement.
            if let Err(store_error) = store
                .reconcile_attempt(&current.job.job_id, &attempt.attempt_id)
                .await
            {
                tracing::warn!(job_id = %current.job.job_id, error = %store_error, "failed to interrupt an undeliverable Knowledge attempt");
            }
            return Err(error);
        }
    };
    let latest = store
        .get_processing_job(&current.job.job_id)
        .await
        .map_err(wiki_api_error)?
        .unwrap_or(current);
    let manifest_sha256 = manifest_digest(&manifest);
    Ok(KnowledgeProcessResponse {
        job: latest,
        attempt: Some(attempt),
        session: Some(KnowledgeSessionLink {
            session_id: session.id.clone(),
            title,
            api_path: format!("/product/sessions/{}", session.id),
        }),
        message_id: Some(message.0.id),
        manifest,
        manifest_sha256,
        scan_errors,
        discovery,
    })
}

fn empty_process_response(
    detail: WikiJobDetail,
    scan_errors: Vec<KnowledgeScanIssue>,
    discovery: watch::KnowledgeDiscoveryReport,
) -> KnowledgeProcessResponse {
    let manifest = Vec::new();
    KnowledgeProcessResponse {
        job: detail,
        attempt: None,
        session: None,
        message_id: None,
        manifest_sha256: manifest_digest(&manifest),
        manifest,
        scan_errors,
        discovery,
    }
}

/// Sorted manifest is the only model-visible work list. Done items are excluded
/// even when an older prompt or source revision named them.
pub(crate) fn knowledge_manifest(detail: &WikiJobDetail) -> Vec<KnowledgeManifestItem> {
    let mut manifest: Vec<_> = detail
        .items
        .iter()
        .filter(|item| item.status != WikiJobStatus::Done)
        .map(|item| KnowledgeManifestItem {
            source_id: item.source_id.clone(),
            source_revision: item.source_revision,
            source_sha256: item.source_hash.clone(),
        })
        .collect();
    manifest.sort_by(|left, right| {
        left.source_id
            .cmp(&right.source_id)
            .then(left.source_revision.cmp(&right.source_revision))
            .then(left.source_sha256.cmp(&right.source_sha256))
    });
    manifest
}

pub(crate) fn manifest_digest(manifest: &[KnowledgeManifestItem]) -> String {
    let mut canonical = String::new();
    for item in manifest {
        canonical.push_str(&format!(
            "{}\0{}\0{}\n",
            item.source_id, item.source_revision, item.source_sha256
        ));
    }
    wiki_sha256(canonical.as_bytes())
}

pub(crate) fn knowledge_process_prompt(
    detail: &WikiJobDetail,
    attempt: &WikiJobAttempt,
    manifest: &[KnowledgeManifestItem],
) -> String {
    let source_ids = manifest
        .iter()
        .map(|item| item.source_id.clone())
        .collect::<Vec<_>>();
    let encoded_ids = serde_json::to_string(&source_ids).unwrap_or_else(|_| "[]".to_string());
    let mut prompt = format!(
        "{KNOWLEDGE_PROCESS_MARKER}\njob_id={}\nattempt_id={}\nsource_ids={encoded_ids}\nmanifest_sha256={}\n\nPending source manifest (authoritative and complete):\n",
        detail.job.job_id,
        attempt.attempt_id,
        manifest_digest(manifest)
    );
    for item in manifest {
        prompt.push_str(&format!(
            "source_id={} source_revision={} source_sha256={}\n",
            item.source_id, item.source_revision, item.source_sha256
        ));
    }
    prompt.push_str(concat!(
        "\nProcess each listed source independently, in manifest order. ",
        "Call knowledge_read_source with exactly job_id and source_id. ",
        "A result with ok:false or error is item-local: retain its stable diagnostic and continue with other sources; never call apply for it. ",
        "For ok:true, derive factual Wiki pages only from the returned actual text. ",
        "Use stable lower-case keys, logical safe paths, concise titles/summaries, flat tags, sections, and links as stable target key strings. ",
        "Then call knowledge_apply_source with job_id, source_id, the returned source_sha256, and pages. ",
        "Do not invent source IDs, filesystem paths, provenance, or hashes. Do not replay a successful apply to obtain identity; read the returned page IDs. ",
        "A changed revision is not permission to write another source. Finish with per-source applied/failed/skipped counts and diagnostics."
    ));
    prompt
}

fn validate_process_request(request: &ProcessKnowledgeRequest) -> Result<(), ApiError> {
    if request.source_ids.len() > MAX_WIKI_SEARCH_FILTERS {
        return Err(invalid_knowledge("too many selected Knowledge sources"));
    }
    let mut seen = BTreeSet::new();
    for source_id in &request.source_ids {
        validate_page_id(source_id).map_err(wiki_api_error)?;
        if !seen.insert(source_id) {
            return Err(invalid_knowledge(
                "selected Knowledge source IDs must be unique",
            ));
        }
    }
    if let Some(group) = &request.group_name {
        validate_group_name(group)?;
    }
    let limit = request
        .limit
        .unwrap_or(MAX_KNOWLEDGE_PROCESS_SOURCES as u32);
    if limit == 0 || limit as usize > MAX_KNOWLEDGE_PROCESS_SOURCES {
        return Err(invalid_knowledge(
            "Knowledge process limit must be in 1..=500",
        ));
    }
    Ok(())
}

async fn validate_selected_sources(
    store: &KnowledgeStore,
    workspace: &ProductWorkspace,
    selected: &[String],
) -> Result<(), ApiError> {
    if selected.is_empty() {
        return Ok(());
    }
    let sources = store
        .list_sources(workspace.id.as_str(), None, false, MAX_KNOWLEDGE_SOURCES)
        .await
        .map_err(wiki_api_error)?;
    let existing: BTreeSet<&str> = sources
        .iter()
        .map(|source| source.source_id.as_str())
        .collect();
    if let Some(missing) = selected.iter().find(|id| !existing.contains(id.as_str())) {
        return Err(ApiError::not_found_with_code(
            WIKI_SOURCE_NOT_FOUND,
            format!("selected Knowledge source was not found in this workspace: {missing}"),
        ));
    }
    Ok(())
}

async fn ensure_no_active_source_job(
    store: &KnowledgeStore,
    workspace: &ProductWorkspace,
    selected: &[String],
) -> Result<(), ApiError> {
    let jobs = store
        .list_processing_jobs(workspace.id.as_str(), MAX_KNOWLEDGE_JOB_LIMIT)
        .await
        .map_err(wiki_api_error)?;
    let selected: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
    for job in jobs {
        if !matches!(
            job.job.status,
            WikiJobStatus::Queued | WikiJobStatus::Running
        ) {
            continue;
        }
        if job.items.iter().any(|item| {
            matches!(item.status, WikiJobStatus::Queued | WikiJobStatus::Running)
                && (selected.is_empty() || selected.contains(item.source_id.as_str()))
        }) {
            return Err(ApiError::conflict_with_code(
                KNOWLEDGE_JOB_ACTIVE,
                format!(
                    "an active Knowledge job already owns a selected source: {}",
                    job.job.job_id
                ),
            ));
        }
    }
    Ok(())
}

/// Tools and system metadata for one ordinary product run. General read tools
/// are present for main agents and collaboration children. Processing tools are
/// added only for the exact session/action binding created above.
pub(crate) struct KnowledgeRunPreparation {
    pub(crate) tools: Vec<Box<dyn Tool>>,
    pub(crate) metadata_instructions: Vec<String>,
}

pub(crate) async fn prepare_knowledge_run(
    state: &ApiState,
    record: &JobRecord,
    session_id: &ProductSessionId,
    action: Option<&ProductTurnWorkbenchAction>,
) -> Result<KnowledgeRunPreparation, ApiError> {
    let product_store = record.product_store.as_ref().ok_or_else(|| {
        ApiError::service_unavailable_with_code(
            "knowledge_unavailable",
            "ProductStore is unavailable for Knowledge tools",
        )
    })?;
    let context = product_store.get_session_context(session_id).await?;
    ensure_knowledge_recovered(state, &context.workspace).await?;
    let state_store = crate::assembly::state_store_for_record(record);
    state_store
        .index
        .initialize()
        .map_err(|_| ApiError::internal("Knowledge workspace state could not be initialized"))?;
    let store = KnowledgeStore::from_state_index(&state_store.index)
        .with_lifetime_guard(record.ownership.clone());
    store
        .bind_workspace(
            context.workspace.id.as_str(),
            context.workspace.canonical_root.to_string_lossy().as_ref(),
        )
        .await
        .map_err(wiki_api_error)?;
    let process = match action {
        Some(ProductTurnWorkbenchAction::KnowledgeProcess { job_id }) => Some(
            tools::KnowledgeProcessBinding::resolve(
                store.clone(),
                record.workspace.root.clone(),
                context.workspace.id.clone(),
                session_id.clone(),
                record.run_id.to_string(),
                job_id,
            )
            .await?,
        ),
        _ => None,
    };
    let binding_metadata = process.clone();
    let tools = tools::build_knowledge_tools(
        store,
        context.workspace.id.clone(),
        record.workspace.root.clone(),
        process,
    );
    let mut metadata_instructions =
        vec![concat!(
        "Local workspace Knowledge tools are available through the canonical ToolRegistry. ",
        "knowledge_navigation and knowledge_search return bounded descriptors only; ",
        "call knowledge_read_page with exactly one page_id, key, or path for a body. ",
        "Use knowledge_read_source only for explicit raw source citation inspection. ",
        "Stable page IDs/keys, not logical paths, are citation and link identity."
    )
    .to_string()];
    if let Some(binding) = binding_metadata {
        // The planner is allowed to abbreviate the goal to KNOWLEDGE_PROCESS.
        // Preserve the complete authoritative manifest in every model request,
        // not only the initial user turn, or a later plan step would have no
        // source IDs to process even though the durable job is correct.
        metadata_instructions.push(knowledge_process_prompt(
            &binding.detail,
            &binding.attempt,
            &binding.manifest,
        ));
        metadata_instructions.push(format!(
            "This run is the only authorized processing attempt for Knowledge job {} (attempt {}, Product Session {}, run {}). Only source IDs in the KNOWLEDGE_PROCESS manifest are eligible. Extraction/apply results are item-local JSON; continue other sources after ok:false.",
            binding.job_id, binding.attempt_id, binding.session_id, binding.run_id
        ));
    }
    Ok(KnowledgeRunPreparation {
        tools,
        metadata_instructions,
    })
}

/// Reconcile only attempts owned by the stopped Product Session/run. Attempt
/// reconciliation leaves done/failed/skipped items unchanged and turns
/// queued/running items into interrupted work suitable for a new resume attempt.
pub(crate) async fn reconcile_knowledge_terminal(record: &JobRecord) -> Result<usize, ApiError> {
    let Some(session_id) = record.product_session_id.as_ref() else {
        return Ok(0);
    };
    let Some(product_store) = record.product_store.as_ref() else {
        return Ok(0);
    };
    let context = product_store.get_session_context(session_id).await?;
    let state_store = crate::assembly::state_store_for_record(record);
    let store = KnowledgeStore::from_state_index(&state_store.index)
        .with_lifetime_guard(record.ownership.clone());
    store
        .bind_workspace(
            context.workspace.id.as_str(),
            context.workspace.canonical_root.to_string_lossy().as_ref(),
        )
        .await
        .map_err(wiki_api_error)?;
    reconcile_knowledge_terminal_for_store(
        &store,
        context.workspace.id.as_str(),
        session_id.as_str(),
        record.run_id.to_string().as_str(),
    )
    .await
    .map_err(wiki_api_error)
}

/// Reconcile any unstarted Knowledge attempt belonging to an abandoned product
/// session turn (e.g., when background follow-up launch failed before a run
/// could start, leaving `attempt.run_id == None`).
pub(crate) async fn reconcile_knowledge_for_abandoned_session(
    state: &ApiState,
    session_id: &ProductSessionId,
) -> Result<usize, ApiError> {
    let product_store = state.product_store()?;
    let context = product_store.get_session_context(session_id).await?;
    let (_, store) = workspace_knowledge_store(state, &context.workspace.id).await?;
    reconcile_knowledge_terminal_for_store(
        &store,
        context.workspace.id.as_str(),
        session_id.as_str(),
        "",
    )
    .await
    .map_err(wiki_api_error)
}

pub(crate) async fn reconcile_knowledge_terminal_for_store(
    store: &KnowledgeStore,
    workspace_id: &str,
    session_id: &str,
    run_id: &str,
) -> Result<usize, WikiError> {
    let jobs = store
        .list_processing_jobs(workspace_id, MAX_KNOWLEDGE_SOURCES)
        .await?;
    let mut reconciled = 0;
    for job in jobs {
        for attempt in job.attempts.iter().filter(|attempt| {
            attempt.session_id.as_deref() == Some(session_id)
                && (attempt.run_id.is_none() || attempt.run_id.as_deref() == Some(run_id))
        }) {
            reconciled += store
                .reconcile_attempt(&job.job.job_id, &attempt.attempt_id)
                .await?;
        }
    }
    Ok(reconciled)
}

/// Validate Canvas evidence against the exact workspace/session authority.
/// References are raw opaque values: page ID or stable key, source ID,
/// workspace-relative file path, or subtask ID. No URL or host path is accepted.
pub(crate) async fn validate_canvas_evidence_references(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
    product_session_id: &ProductSessionId,
    evidence: &[CanvasEvidence],
) -> Result<(), WikiError> {
    if evidence.len() > rove_product_store::MAX_CANVAS_EVIDENCE {
        return Err(canvas_evidence_error(
            "canvas_evidence_invalid",
            "Canvas evidence exceeds the shared validation bound",
        ));
    }
    let (workspace, store) = workspace_knowledge_store(state, workspace_id)
        .await
        .map_err(|_| {
            canvas_evidence_error(
                "canvas_evidence_validation_unavailable",
                "Knowledge evidence store is unavailable",
            )
        })?;
    for item in evidence {
        match item.kind {
            CanvasEvidenceKind::WikiPage => {
                let mut page = if validate_page_id(&item.reference).is_ok() {
                    store
                        .get_page(&item.reference)
                        .await
                        .map_err(canvas_storage_error)?
                } else {
                    None
                };
                if page.is_none() && validate_page_key(&item.reference).is_ok() {
                    page = store
                        .page_by_key(&item.reference)
                        .await
                        .map_err(canvas_storage_error)?;
                }
                let Some(page) = page else {
                    return Err(canvas_evidence_error(
                        "canvas_evidence_not_found",
                        "Wiki page evidence does not exist in this workspace",
                    ));
                };
                if page.source_ids.is_empty() {
                    return Err(canvas_evidence_error(
                        "canvas_evidence_workspace_mismatch",
                        "Wiki page has no workspace-owned source provenance",
                    ));
                }
                for source_id in page.source_ids {
                    let owned = store
                        .get_source(&source_id)
                        .await
                        .map_err(canvas_storage_error)?
                        .is_some_and(|source| {
                            source.workspace_id == workspace.id.as_str()
                                && source.status != WikiSourceStatus::Deleted
                        });
                    if !owned {
                        return Err(canvas_evidence_error(
                            "canvas_evidence_workspace_mismatch",
                            "Wiki page evidence has provenance outside this workspace",
                        ));
                    }
                }
            }
            CanvasEvidenceKind::KnowledgeSource => {
                let source = store
                    .get_source(&item.reference)
                    .await
                    .map_err(canvas_storage_error)?
                    .filter(|source| source.workspace_id == workspace.id.as_str())
                    .filter(|source| source.status != WikiSourceStatus::Deleted);
                if source.is_none() {
                    return Err(canvas_evidence_error(
                        "canvas_evidence_workspace_mismatch",
                        "Knowledge source evidence does not exist in this workspace",
                    ));
                }
            }
            CanvasEvidenceKind::WorkspaceFile => {
                validate_workspace_relative_path(&item.reference).map_err(|_| {
                    canvas_evidence_error(
                        "canvas_evidence_invalid",
                        "workspace file evidence must be a safe relative path",
                    )
                })?;
                validate_workspace_file_metadata_at_root(
                    &workspace.canonical_root,
                    &item.reference,
                )
                .await
                .map_err(|_| {
                    canvas_evidence_error(
                        "canvas_evidence_not_found",
                        "workspace file evidence is absent, unsafe, or not a regular file",
                    )
                })?;
            }
            CanvasEvidenceKind::Subtask => {
                let collaboration = state.inner.collaboration.as_ref().ok_or_else(|| {
                    canvas_evidence_error(
                        "canvas_evidence_validation_unavailable",
                        "collaboration evidence store is unavailable",
                    )
                })?;
                let detail = collaboration
                    .task_detail(item.reference.clone())
                    .await
                    .map_err(canvas_storage_error)?
                    .ok_or_else(|| {
                        canvas_evidence_error(
                            "canvas_evidence_not_found",
                            "subtask evidence does not exist",
                        )
                    })?;
                if detail.parent_session_id != product_session_id.as_str() {
                    return Err(canvas_evidence_error(
                        "canvas_evidence_workspace_mismatch",
                        "subtask evidence belongs to a different parent Product Session",
                    ));
                }
            }
            _ => {
                return Err(canvas_evidence_error(
                    "canvas_evidence_invalid",
                    "Canvas evidence kind is not supported",
                ));
            }
        }
    }
    Ok(())
}

fn canvas_storage_error(error: impl std::fmt::Display) -> WikiError {
    let _ = error;
    canvas_evidence_error(
        "canvas_evidence_validation_unavailable",
        "evidence storage validation failed",
    )
}

fn canvas_evidence_error(code: &str, message: &str) -> WikiError {
    WikiError::new(code, message)
}

pub(crate) fn workbench_control(state: &ApiState) -> WorkbenchControlStore {
    WorkbenchControlStore::new(state.product_store_path())
        .with_lifetime_guard(state.inner._ownership.clone())
}

/// Recover only the requested workspace, once per API host/workspace/root. A
/// failure leaves that cell uninitialized for retry and never interrupts another
/// workspace's active jobs or prevents its ordinary turns.
pub(crate) async fn ensure_knowledge_recovered(
    state: &ApiState,
    workspace: &ProductWorkspace,
) -> Result<(), ApiError> {
    let cell = state.knowledge_recovery_cell(workspace).await;
    cell.get_or_try_init(|| async {
        let state_store = state.product_state_store_for_product_workspace(workspace)?;
        state_store.index.initialize().map_err(|_| {
            ApiError::internal("Knowledge workspace state could not be initialized")
        })?;
        let store = KnowledgeStore::from_state_index(&state_store.index)
            .with_lifetime_guard(state.inner._ownership.clone());
        store
            .bind_workspace(
                workspace.id.as_str(),
                workspace.canonical_root.to_string_lossy().as_ref(),
            )
            .await
            .map_err(wiki_api_error)?;
        store.recover_interrupted().await.map_err(wiki_api_error)?;
        Ok::<(), ApiError>(())
    })
    .await?;
    Ok(())
}

pub(crate) async fn workspace_knowledge_store(
    state: &ApiState,
    workspace_id: &ProductWorkspaceId,
) -> Result<(ProductWorkspace, KnowledgeStore), ApiError> {
    let workspace = state.product_store()?.get_workspace(workspace_id).await?;
    ensure_knowledge_recovered(state, &workspace).await?;
    let state_store = state.product_state_store_for_product_workspace(&workspace)?;
    state_store
        .index
        .initialize()
        .map_err(|_| ApiError::internal("Knowledge workspace state could not be initialized"))?;
    let store = KnowledgeStore::from_state_index(&state_store.index)
        .with_lifetime_guard(state.inner._ownership.clone());
    store
        .bind_workspace(
            workspace.id.as_str(),
            workspace.canonical_root.to_string_lossy().as_ref(),
        )
        .await
        .map_err(wiki_api_error)?;
    Ok((workspace, store))
}

pub(crate) async fn require_workspace_source(
    store: &KnowledgeStore,
    workspace: &ProductWorkspace,
    source_id: &str,
) -> Result<WikiSource, ApiError> {
    store
        .get_source(source_id)
        .await
        .map_err(wiki_api_error)?
        .filter(|source| source.workspace_id == workspace.id.as_str())
        .filter(|source| source.status != WikiSourceStatus::Deleted)
        .ok_or_else(|| {
            ApiError::not_found_with_code(
                WIKI_SOURCE_NOT_FOUND,
                "knowledge source was not found in this workspace",
            )
        })
}

pub(crate) async fn require_workspace_job(
    store: &KnowledgeStore,
    workspace: &ProductWorkspace,
    job_id: &str,
) -> Result<WikiJobDetail, ApiError> {
    store
        .get_processing_job(job_id)
        .await
        .map_err(wiki_api_error)?
        .filter(|job| job.job.workspace_id == workspace.id.as_str())
        .ok_or_else(|| {
            ApiError::not_found_with_code(
                WIKI_JOB_NOT_FOUND,
                "knowledge job was not found in this workspace",
            )
        })
}

pub(crate) async fn read_source_bytes(
    store: &KnowledgeStore,
    workspace: &ProductWorkspace,
    source: &WikiSource,
) -> Result<Vec<u8>, ApiError> {
    let bytes = match source.storage_kind {
        WikiSourceStorageKind::Managed => store
            .read_source_raw(&source.source_id)
            .await
            .map_err(wiki_api_error)?
            .ok_or_else(|| {
                ApiError::gone_with_code(
                    "knowledge_source_bytes_unavailable",
                    "managed Knowledge source bytes are unavailable",
                )
            })?,
        WikiSourceStorageKind::Linked => {
            let workspace_path = store
                .read_linked_source_path(&source.source_id)
                .await
                .map_err(wiki_api_error)?
                .ok_or_else(|| {
                    ApiError::not_found_with_code(
                        WIKI_SOURCE_NOT_FOUND,
                        "linked Knowledge source path is unavailable",
                    )
                })?;
            read_workspace_source(workspace, &workspace_path).await?
        }
        _ => {
            return Err(ApiError::internal(
                "Knowledge source storage kind is unsupported",
            ));
        }
    };
    let current = store
        .get_source(&source.source_id)
        .await
        .map_err(wiki_api_error)?
        .filter(|current| current.workspace_id == source.workspace_id)
        .filter(|current| current.status != WikiSourceStatus::Deleted)
        .ok_or_else(|| {
            ApiError::conflict_with_code(
                "wiki_revision_conflict",
                "Knowledge source disappeared or changed during the read; retry with current metadata",
            )
        })?;
    let actual_hash = wiki_sha256(&bytes);
    if current.current_revision != source.current_revision
        || current.current_hash != source.current_hash
        || current.sha256 != source.sha256
        || actual_hash != source.sha256
        || actual_hash != source.current_hash
    {
        return Err(ApiError::conflict_with_code(
            "wiki_revision_conflict",
            "Knowledge source bytes changed during the read; retry with the current revision and hash",
        ));
    }
    Ok(bytes)
}

struct OpenedKnowledgeFile {
    file: std::fs::File,
    metadata: std::fs::Metadata,
}

#[cfg(unix)]
fn open_workspace_file_descriptors(
    workspace_root: &Path,
    relative: &str,
    observer: Option<Arc<dyn Fn(usize) + Send + Sync>>,
) -> Result<OpenedKnowledgeFile, ApiError> {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    fn open_error(error: std::io::Error) -> ApiError {
        match error.kind() {
            std::io::ErrorKind::NotFound => ApiError::not_found("Knowledge workspace file"),
            std::io::ErrorKind::PermissionDenied => ApiError::forbidden_with_code(
                "wiki_path_access_denied",
                "Knowledge workspace file access was denied",
            ),
            _ => ApiError::bad_request_with_code(
                "wiki_invalid_path",
                "Knowledge path failed the descriptor-relative no-link boundary",
            ),
        }
    }

    fn open_one(
        parent: &OwnedFd,
        name: &std::ffi::CStr,
        directory: bool,
    ) -> Result<OwnedFd, ApiError> {
        use std::os::fd::AsRawFd;
        let mut flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        if directory {
            flags |= libc::O_DIRECTORY;
        }
        // SAFETY: parent remains an open descriptor, name is NUL-terminated, and
        // no pointer arguments remain borrowed after this call.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(open_error(std::io::Error::last_os_error()));
        }
        // SAFETY: a successful openat returns a new descriptor owned by OwnedFd.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    let root_name = std::ffi::CString::new(workspace_root.as_os_str().as_bytes())
        .map_err(|_| invalid_knowledge("workspace root contains NUL"))?;
    // SAFETY: root_name is NUL-terminated and the flags request a read-only,
    // no-follow directory descriptor with no additional arguments.
    let root_fd = unsafe {
        libc::open(
            root_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_fd < 0 {
        return Err(open_error(std::io::Error::last_os_error()));
    }
    // SAFETY: root_fd is freshly opened and uniquely owned.
    let mut current = unsafe { OwnedFd::from_raw_fd(root_fd) };
    if let Some(observer) = observer.as_ref() {
        observer(0);
    }
    let components: Vec<std::ffi::CString> = std::path::Path::new(relative)
        .components()
        .map(|component| match component {
            std::path::Component::Normal(value) => std::ffi::CString::new(value.as_bytes())
                .map_err(|_| invalid_knowledge("workspace path contains NUL")),
            _ => Err(invalid_knowledge("workspace path is not normalized")),
        })
        .collect::<Result<_, _>>()?;
    for (index, name) in components.iter().enumerate() {
        let final_component = index + 1 == components.len();
        current = open_one(&current, name, !final_component)?;
        if let Some(observer) = observer.as_ref() {
            observer(index + 1);
        }
    }
    let file = std::fs::File::from(current);
    let metadata = file
        .metadata()
        .map_err(|_| ApiError::internal("opened Knowledge file metadata failed"))?;
    if !metadata.is_file() {
        return Err(invalid_knowledge("Knowledge source is not a regular file"));
    }
    Ok(OpenedKnowledgeFile { file, metadata })
}

#[cfg(not(unix))]
fn open_workspace_file_descriptors(
    _workspace_root: &Path,
    _relative: &str,
    _observer: Option<Arc<dyn Fn(usize) + Send + Sync>>,
) -> Result<OpenedKnowledgeFile, ApiError> {
    Err(ApiError::bad_request_with_code(
        "knowledge_workspace_descriptor_unsupported",
        "safe linked-source reads are unavailable on this host; use a managed import",
    ))
}

async fn open_workspace_file_at_root(
    workspace_root: &Path,
    relative: &str,
    observer: Option<Arc<dyn Fn(usize) + Send + Sync>>,
) -> Result<OpenedKnowledgeFile, ApiError> {
    // Keep the canonical/sensitive-name validation, then repeat the actual open
    // descriptor-by-descriptor so a later parent/final-component replacement
    // cannot redirect this read through a symlink.
    resolve_knowledge_read_path(workspace_root, relative).await?;
    let root = workspace_root.to_path_buf();
    let relative = relative.to_string();
    tokio::task::spawn_blocking(move || open_workspace_file_descriptors(&root, &relative, observer))
        .await
        .map_err(|_| ApiError::internal("Knowledge descriptor open task failed"))?
}

/// Metadata-only Canvas evidence validation. It fstats the final opened handle
/// and never reads its content, even for a large or concurrently replaced path.
async fn validate_workspace_file_metadata_at_root(
    workspace_root: &Path,
    relative: &str,
) -> Result<(), ApiError> {
    let _opened = open_workspace_file_at_root(workspace_root, relative, None).await?;
    Ok(())
}

async fn resolve_knowledge_read_path(
    workspace_root: &Path,
    relative: &str,
) -> Result<PathBuf, ApiError> {
    validate_source_path(relative)?;
    let root = workspace_root.to_path_buf();
    let supplied = relative.to_string();
    let root_for_task = root.clone();
    let resolved = tokio::task::spawn_blocking(move || {
        rove_foundation::boundary::resolve_workspace_read_path_without_links(
            &root_for_task,
            &supplied,
        )
    })
    .await
    .map_err(|_| ApiError::internal("Knowledge path resolution task failed"))?
    .map_err(|_| {
        ApiError::bad_request_with_code(
            "wiki_invalid_path",
            "Knowledge path is missing, linked, or outside the workspace",
        )
    })?;
    let canonical_root = tokio::fs::canonicalize(&root)
        .await
        .map_err(|_| ApiError::not_found("workspace root"))?;
    let resolved_relative = resolved
        .strip_prefix(&canonical_root)
        .ok()
        .and_then(|path| path.to_str())
        .map(|path| path.replace('\\', "/"))
        .ok_or_else(|| {
            ApiError::bad_request_with_code(
                "wiki_invalid_path",
                "Knowledge path escaped the canonical workspace",
            )
        })?;
    // The resolved alias must not expose sensitive/internal content under an
    // innocuous supplied name. Matching is case-insensitive on every platform.
    validate_source_path(&resolved_relative)?;
    Ok(resolved)
}

/// Canonicalize both root and target, rejecting symlink escapes, secret-shaped
/// components, oversized files, directories, and incomplete reads. An error never
/// becomes evidence that a linked source was deleted.
pub(crate) async fn read_workspace_source(
    workspace: &ProductWorkspace,
    relative: &str,
) -> Result<Vec<u8>, ApiError> {
    read_workspace_bytes_at_root(&workspace.canonical_root, relative).await
}

pub(crate) async fn read_workspace_bytes_at_root(
    workspace_root: &Path,
    relative: &str,
) -> Result<Vec<u8>, ApiError> {
    let OpenedKnowledgeFile { file, metadata } =
        open_workspace_file_at_root(workspace_root, relative, None).await?;
    if metadata.len() > MAX_KNOWLEDGE_SOURCE_BYTES as u64 {
        return Err(source_too_large());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut limited = tokio::fs::File::from_std(file).take((MAX_KNOWLEDGE_SOURCE_BYTES + 1) as u64);
    limited
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ApiError::internal("Knowledge source file could not be read"))?;
    if bytes.len() > MAX_KNOWLEDGE_SOURCE_BYTES || bytes.len() as u64 != metadata.len() {
        return Err(ApiError::conflict_with_code(
            "wiki_source_read_changed",
            "Knowledge source changed or exceeded its limit while being read",
        ));
    }
    Ok(bytes)
}

pub(crate) fn fingerprint(bytes: &[u8]) -> WikiSourceFingerprint {
    let hash = wiki_sha256(bytes);
    WikiSourceFingerprint {
        sha256: hash.clone(),
        byte_size: bytes.len() as u64,
        current_hash: hash,
    }
}

fn source_view(source: WikiSource, jobs: &[WikiJobDetail]) -> KnowledgeSourceView {
    let dirty = source.status != WikiSourceStatus::Deleted
        && (source.processed_hash.as_deref() != Some(source.current_hash.as_str())
            || source.processed_revision != Some(source.current_revision));
    let failure = source.error_code.as_ref().map(|code| {
        let mut linkage = None;
        for job in jobs {
            let Some(item) = job
                .items
                .iter()
                .find(|item| item.source_id == source.source_id)
            else {
                continue;
            };
            let attempt = job
                .attempts
                .iter()
                .find(|attempt| attempt.attempt_number == item.attempt_count)
                .or_else(|| {
                    job.attempts
                        .iter()
                        .max_by_key(|attempt| attempt.attempt_number)
                });
            linkage = Some((job, item, attempt));
            break;
        }
        KnowledgeSourceFailure {
            code: code.clone(),
            reason: source
                .error_message
                .clone()
                .unwrap_or_else(|| "Knowledge source processing failed".to_string()),
            job_id: linkage.map(|value| value.0.job.job_id.clone()),
            item_id: linkage.map(|value| value.1.item_id.clone()),
            attempt_id: linkage.and_then(|value| value.2.map(|attempt| attempt.attempt_id.clone())),
            session_id: linkage
                .and_then(|value| value.2.and_then(|attempt| attempt.session_id.clone())),
            run_id: linkage.and_then(|value| value.2.and_then(|attempt| attempt.run_id.clone())),
        }
    });
    KnowledgeSourceView {
        source,
        dirty,
        failure,
    }
}

async fn page_response(
    store: &KnowledgeStore,
    page_id: &str,
) -> Result<KnowledgePageResponse, ApiError> {
    let page = store
        .get_page(page_id)
        .await
        .map_err(wiki_api_error)?
        .ok_or_else(|| {
            ApiError::not_found_with_code(
                WIKI_PAGE_NOT_FOUND,
                "Wiki page was not found in this workspace",
            )
        })?;
    let links = store
        .adjacency_page(rove_state::knowledge_store::WikiAdjacencyPageRequest::new(
            &page.key,
        ))
        .await
        .map_err(wiki_api_error)
        .map(KnowledgeLinkWindow::from)?;
    Ok(KnowledgePageResponse {
        page,
        outgoing: links.outgoing.clone(),
        unresolved_outgoing: links.unresolved_outgoing.clone(),
        backlinks: links.backlinks.clone(),
        links,
    })
}

fn raw_source_response(source: &WikiSource, bytes: Vec<u8>) -> Result<Response<Body>, ApiError> {
    let filename = Path::new(&source.path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("source.bin");
    let mime = source_content_type(source);
    let byte_length = bytes.len();
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .body(Body::from(bytes))
        .map_err(|_| ApiError::internal("Knowledge source response could not be built"))?;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(&mime)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            safe_download_name(filename)
        ))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=source.bin")),
    );
    headers.insert(CONTENT_LENGTH, HeaderValue::from(byte_length));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    Ok(response)
}

fn source_content_type(source: &WikiSource) -> String {
    match source.format {
        WikiSourceFormat::Markdown => "text/markdown; charset=utf-8".to_string(),
        WikiSourceFormat::PlainText => "text/plain; charset=utf-8".to_string(),
        WikiSourceFormat::Html => "text/html; charset=utf-8".to_string(),
        WikiSourceFormat::Json => "application/json".to_string(),
        WikiSourceFormat::Csv => "text/csv; charset=utf-8".to_string(),
        WikiSourceFormat::Tsv => "text/tab-separated-values; charset=utf-8".to_string(),
        WikiSourceFormat::Pdf => "application/pdf".to_string(),
        WikiSourceFormat::Binary => "application/octet-stream".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

fn safe_download_name(filename: &str) -> String {
    let name: String = filename
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .take(160)
        .collect();
    if name.is_empty() {
        "source.bin".to_string()
    } else {
        name
    }
}

fn source_description(
    workspace: &ProductWorkspace,
    group_name: String,
    display_name: String,
    path: String,
    filename: &str,
) -> WikiSourceDescription {
    WikiSourceDescription {
        workspace_id: workspace.id.to_string(),
        group_name,
        display_name,
        path,
        format: source_format(filename),
        media_kind: WikiSourceMediaKind::Document,
    }
}

fn source_format(filename: &str) -> WikiSourceFormat {
    match Path::new(filename)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" => WikiSourceFormat::Markdown,
        "json" => WikiSourceFormat::Json,
        "csv" => WikiSourceFormat::Csv,
        "tsv" | "tab" => WikiSourceFormat::Tsv,
        "html" | "htm" | "xhtml" => WikiSourceFormat::Html,
        "pdf" => WikiSourceFormat::Pdf,
        _ => WikiSourceFormat::PlainText,
    }
}

fn normalized_group(value: Option<String>) -> Result<String, ApiError> {
    let group = value.unwrap_or_else(|| DEFAULT_SOURCE_GROUP.to_string());
    validate_group_name(&group)?;
    Ok(group)
}

fn validate_group_name(group: &str) -> Result<(), ApiError> {
    if group.is_empty()
        || group.len() > 128
        || group != group.trim()
        || group.chars().any(char::is_control)
    {
        return Err(invalid_knowledge("Knowledge source group is invalid"));
    }
    Ok(())
}

fn validate_display_name(name: &str) -> Result<(), ApiError> {
    if name.is_empty()
        || name.len() > 256
        || name != name.trim()
        || name.chars().any(char::is_control)
    {
        return Err(invalid_knowledge(
            "Knowledge source display name is invalid",
        ));
    }
    Ok(())
}

fn validate_filename(filename: &str) -> Result<(), ApiError> {
    if filename.is_empty()
        || filename.len() > 256
        || filename.contains(['/', '\\', ':'])
        || filename.chars().any(char::is_control)
        || crate::product::files::is_secret_filename(filename)
    {
        return Err(invalid_knowledge(
            "Knowledge source filename is invalid or secret-shaped",
        ));
    }
    Ok(())
}

fn validate_source_path(path: &str) -> Result<(), ApiError> {
    validate_workspace_relative_path(path).map_err(wiki_api_error)?;
    for component in path.split('/') {
        if component.eq_ignore_ascii_case(".rove")
            || component.eq_ignore_ascii_case(".git")
            || crate::product::files::is_secret_filename(component)
        {
            return Err(ApiError::bad_request_with_code(
                "wiki_invalid_path",
                "Knowledge source path contains a secret or internal component",
            ));
        }
    }
    Ok(())
}

fn source_display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

fn knowledge_bytes(body: Result<Bytes, BytesRejection>) -> Result<Bytes, ApiError> {
    let bytes = match body {
        Ok(bytes) => bytes,
        Err(rejection) if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Err(source_too_large());
        }
        Err(_) => {
            return Err(invalid_knowledge("Knowledge source body could not be read"));
        }
    };
    if bytes.len() > MAX_KNOWLEDGE_SOURCE_BYTES {
        return Err(source_too_large());
    }
    Ok(bytes)
}

fn source_too_large() -> ApiError {
    ApiError::payload_too_large_with_code(
        KNOWLEDGE_BODY_TOO_LARGE,
        "Knowledge source exceeds the 32 MiB byte limit",
    )
}

fn bounded_limit(value: Option<u32>, default: usize, maximum: usize) -> Result<usize, ApiError> {
    let value = value.map(|value| value as usize).unwrap_or(default);
    if value == 0 || value > maximum {
        return Err(invalid_knowledge(format!(
            "Knowledge list limit must be in 1..={maximum}"
        )));
    }
    Ok(value)
}

fn expand_filters(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .flat_map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn invalid_knowledge(message: impl Into<String>) -> ApiError {
    ApiError::bad_request_with_code(KNOWLEDGE_INVALID_BODY, message)
}

fn bounded_title_suffix(value: &str) -> String {
    let suffix: String = value.chars().take(160).collect();
    if suffix.trim().is_empty() {
        "workspace".to_string()
    } else {
        suffix
    }
}

/// Stable store errors become stable HTTP codes without exposing database paths,
/// SQL, parser internals, or arbitrary rejected values in API error envelopes.
pub(crate) fn wiki_api_error(error: WikiError) -> ApiError {
    let code = error.code.as_str();
    match code {
        WIKI_SOURCE_NOT_FOUND | WIKI_PAGE_NOT_FOUND | WIKI_JOB_NOT_FOUND | WIKI_STORE_NOT_FOUND => {
            ApiError::not_found_with_code(
                match code {
                    WIKI_SOURCE_NOT_FOUND => WIKI_SOURCE_NOT_FOUND,
                    WIKI_PAGE_NOT_FOUND => WIKI_PAGE_NOT_FOUND,
                    WIKI_JOB_NOT_FOUND => WIKI_JOB_NOT_FOUND,
                    _ => WIKI_STORE_NOT_FOUND,
                },
                "requested Knowledge resource was not found",
            )
        }
        WIKI_REVISION_CONFLICT | WIKI_JOB_STATE_CONFLICT => ApiError::conflict_with_code(
            if code == WIKI_REVISION_CONFLICT {
                WIKI_REVISION_CONFLICT
            } else {
                WIKI_JOB_STATE_CONFLICT
            },
            "Knowledge resource state conflicts with this operation",
        ),
        WIKI_STORAGE_FAILURE | WIKI_CORRUPT_ROW => {
            tracing::warn!(error = %error, "Knowledge storage operation failed");
            ApiError::internal("Knowledge storage operation failed")
        }
        WIKI_INVALID_SOURCE | WIKI_INVALID_JOB_REQUEST => ApiError::bad_request_with_code(
            if code == WIKI_INVALID_SOURCE {
                WIKI_INVALID_SOURCE
            } else {
                WIKI_INVALID_JOB_REQUEST
            },
            "Knowledge request is invalid",
        ),
        _ => {
            // Domain validation codes are static constants owned by rove-state.
            // Match each one explicitly so ApiError never needs a borrowed code.
            match code {
                rove_state::knowledge::WIKI_INVALID_PAGE_KEY => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_PAGE_KEY,
                    "Wiki page key is invalid",
                ),
                rove_state::knowledge::WIKI_DUPLICATE_PAGE_KEY => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_DUPLICATE_PAGE_KEY,
                    "Wiki page key is duplicated",
                ),
                rove_state::knowledge::WIKI_INVALID_PAGE_ID => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_PAGE_ID,
                    "Wiki page or resource id is invalid",
                ),
                rove_state::knowledge::WIKI_INVALID_PATH => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_PATH,
                    "Knowledge path must be safe and workspace-relative",
                ),
                rove_state::knowledge::WIKI_INVALID_TAG => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_TAG,
                    "Knowledge tag is invalid",
                ),
                rove_state::knowledge::WIKI_COUNT_EXCEEDED => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_COUNT_EXCEEDED,
                    "Knowledge request exceeds a collection bound",
                ),
                rove_state::knowledge::WIKI_INVALID_LINK_TARGET => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_LINK_TARGET,
                    "Wiki link target is invalid",
                ),
                rove_state::knowledge::WIKI_INVALID_PAGE_FIELD => ApiError::bad_request_with_code(
                    rove_state::knowledge::WIKI_INVALID_PAGE_FIELD,
                    "Wiki page field is invalid",
                ),
                rove_state::knowledge::WIKI_INVALID_PAGE_METADATA => {
                    ApiError::bad_request_with_code(
                        rove_state::knowledge::WIKI_INVALID_PAGE_METADATA,
                        "Wiki page metadata is invalid",
                    )
                }
                rove_state::knowledge::WIKI_INVALID_SEARCH_LIMIT => {
                    ApiError::bad_request_with_code(
                        rove_state::knowledge::WIKI_INVALID_SEARCH_LIMIT,
                        "Knowledge search limit is invalid",
                    )
                }
                rove_state::knowledge::WIKI_INVALID_SEARCH_QUERY => {
                    ApiError::bad_request_with_code(
                        rove_state::knowledge::WIKI_INVALID_SEARCH_QUERY,
                        "Knowledge search query is invalid",
                    )
                }
                rove_state::knowledge::WIKI_INVALID_READ_REQUEST => {
                    ApiError::bad_request_with_code(
                        rove_state::knowledge::WIKI_INVALID_READ_REQUEST,
                        "Wiki read request must select exactly one identity",
                    )
                }
                rove_state::knowledge::WIKI_LINK_SOURCE_MISMATCH => {
                    ApiError::bad_request_with_code(
                        rove_state::knowledge::WIKI_LINK_SOURCE_MISMATCH,
                        "Wiki link source identity is inconsistent",
                    )
                }
                _ => {
                    tracing::warn!(code = code, "unmapped Knowledge domain error");
                    ApiError::internal("Knowledge operation failed")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job_detail(statuses: &[WikiJobStatus]) -> WikiJobDetail {
        let now = Utc::now().to_rfc3339();
        let items: Vec<_> = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| {
                serde_json::json!({
                    "item_id":format!("item-{index}"),
                    "job_id":"job-a",
                    "source_id":format!("source-{index}"),
                    "source_revision":index + 1,
                    "source_hash":format!("sha256:hash-{index}"),
                    "status":status,
                    "attempt_count":1,
                    "created_at":now,
                    "updated_at":now,
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "job": {
                "job_id":"job-a",
                "workspace_id":"workspace-a",
                "status":"running",
                "total_items":statuses.len(),
                "finished_items":0,
                "created_at":now,
                "updated_at":now,
            },
            "items":items,
            "attempts":[{
                "attempt_id":"attempt-a",
                "job_id":"job-a",
                "attempt_number":1,
                "status":"running",
                "session_id":"session-a",
                "created_at":now,
            }],
        }))
        .unwrap()
    }

    #[test]
    fn search_filters_accept_repeated_and_comma_separated_values() {
        let uri: axum::http::Uri = "http://localhost/product/workspaces/workspace/knowledge/search?q=Aurora&tags_all=energy&tags_all=local&tags_any=solar,storage&source=source-a&group=research&limit=10"
            .parse()
            .unwrap();
        let Query(query) = Query::<SearchKnowledgeQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(query.q.as_deref(), Some("Aurora"));
        assert_eq!(query.tags_all, vec!["energy", "local"]);
        assert_eq!(query.tags_any, vec!["solar,storage"]);
        assert_eq!(query.source, vec!["source-a"]);
        assert_eq!(query.group, vec!["research"]);
        assert_eq!(query.limit, Some(10));
    }

    #[test]
    fn process_prompt_is_deterministic_and_excludes_done_items() {
        let detail = job_detail(&[
            WikiJobStatus::Done,
            WikiJobStatus::Queued,
            WikiJobStatus::Interrupted,
        ]);
        let manifest = knowledge_manifest(&detail);
        assert_eq!(
            manifest
                .iter()
                .map(|item| item.source_id.as_str())
                .collect::<Vec<_>>(),
            vec!["source-1", "source-2"]
        );
        let prompt = knowledge_process_prompt(&detail, &detail.attempts[0], &manifest);
        assert_eq!(
            prompt,
            knowledge_process_prompt(&detail, &detail.attempts[0], &manifest)
        );
        assert!(prompt.contains("KNOWLEDGE_PROCESS\njob_id=job-a"));
        assert!(prompt.contains("source_ids=[\"source-1\",\"source-2\"]"));
        assert!(prompt.contains("source_revision=2"));
        assert!(!prompt.contains("source_id=source-0 "));
        assert!(prompt.contains("continue with other sources"));
    }

    #[test]
    fn source_filename_and_paths_do_not_expose_configuration() {
        for value in [".env", "id_rsa", "../secret", "a/b"] {
            assert!(validate_filename(value).is_err());
        }
        for value in ["../.env", ".rove/config.toml", "docs/id_rsa", "/tmp/a"] {
            assert!(validate_source_path(value).is_err());
        }
        assert!(validate_source_path("docs/public.pdf").is_ok());
    }

    #[tokio::test]
    async fn canvas_file_evidence_uses_metadata_and_rejects_symlink_escape() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        // A sparse 64 MiB file succeeds without reading or imposing the source
        // extraction byte cap. The old content-read path would reject it.
        std::fs::File::create(root.join("docs/large.bin"))
            .unwrap()
            .set_len(64 * 1024 * 1024)
            .unwrap();
        validate_workspace_file_metadata_at_root(&root, "docs/large.bin")
            .await
            .unwrap();
        for path in ["../outside", "docs", ".env"] {
            assert!(
                validate_workspace_file_metadata_at_root(&root, path)
                    .await
                    .is_err()
            );
        }
        #[cfg(unix)]
        {
            let outside = temp.path().join("outside.txt");
            std::fs::write(&outside, "outside").unwrap();
            std::os::unix::fs::symlink(&outside, root.join("docs/link.txt")).unwrap();
            assert!(
                validate_workspace_file_metadata_at_root(&root, "docs/link.txt")
                    .await
                    .is_err()
            );
        }
    }

    #[test]
    fn raw_managed_source_has_safe_transport_headers() {
        let now = Utc::now().to_rfc3339();
        let source: WikiSource = serde_json::from_value(serde_json::json!({
            "source_id":"source",
            "workspace_id":"workspace",
            "group_name":"default",
            "display_name":"Report",
            "storage_kind":"managed",
            "path":"imports/report.json",
            "format":"json",
            "media_kind":"document",
            "sha256":"sha256:abc",
            "byte_size":11,
            "current_revision":1,
            "current_hash":"sha256:abc",
            "status":"ready",
            "parser":"serde_json",
            "created_at":now,
            "updated_at":now,
        }))
        .unwrap();
        let response = raw_source_response(&source, br#"{"ok":true}"#.to_vec()).unwrap();
        assert_eq!(response.headers()[CONTENT_TYPE], "application/json");
        assert_eq!(
            response.headers()[CONTENT_DISPOSITION],
            "attachment; filename=\"report.json\""
        );
        assert_eq!(response.headers()[CONTENT_LENGTH], "11");
        assert_eq!(response.headers()[X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(response.headers()[CACHE_CONTROL], "private, no-store");
    }

    async fn raw_store_harness() -> (tempfile::TempDir, ProductWorkspace, KnowledgeStore) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        let index = rove_state::state::index::StateIndex::new(&temp.path().join("state"));
        index.initialize().unwrap();
        let store = KnowledgeStore::from_state_index(&index);
        let id = ProductWorkspaceId::new();
        let now = Utc::now().to_rfc3339();
        let workspace = ProductWorkspace {
            id,
            canonical_root: root,
            kind: rove_product_store::ProductWorkspaceKind::Folder,
            display_name: "Raw test".to_string(),
            pinned: false,
            last_opened_at: now.clone(),
            created_at: now.clone(),
            updated_at: now,
        };
        store
            .upsert_source_group(workspace.id.as_str(), "default", "Default")
            .await
            .unwrap();
        (temp, workspace, store)
    }

    #[tokio::test]
    async fn raw_managed_and_linked_reads_reject_replacement_races() {
        let (_temp, workspace, store) = raw_store_harness().await;
        assert!(
            store
                .list_sources(workspace.id.as_str(), None, false, MAX_KNOWLEDGE_SOURCES)
                .await
                .unwrap()
                .is_empty()
        );
        let managed = store
            .import_source(WikiManagedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: workspace.id.to_string(),
                    group_name: "default".to_string(),
                    display_name: "Managed".to_string(),
                    path: "imports/source.txt".to_string(),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                bytes: b"revision one".to_vec(),
            })
            .await
            .unwrap();
        assert_eq!(
            read_source_bytes(&store, &workspace, &managed)
                .await
                .unwrap(),
            b"revision one"
        );
        store
            .replace_source(&managed.source_id, b"revision two".to_vec())
            .await
            .unwrap();
        let error = read_source_bytes(&store, &workspace, &managed)
            .await
            .unwrap_err();
        assert_eq!(error.code(), "wiki_revision_conflict");

        std::fs::write(
            workspace.canonical_root.join("docs/linked.txt"),
            "linked one",
        )
        .unwrap();
        let linked_bytes = std::fs::read(workspace.canonical_root.join("docs/linked.txt")).unwrap();
        let linked = store
            .link_source(WikiLinkedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: workspace.id.to_string(),
                    group_name: "default".to_string(),
                    display_name: "Linked".to_string(),
                    path: "docs/linked.txt".to_string(),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                workspace_path: "docs/linked.txt".to_string(),
                fingerprint: fingerprint(&linked_bytes),
            })
            .await
            .unwrap();
        assert_eq!(
            read_source_bytes(&store, &workspace, &linked)
                .await
                .unwrap(),
            b"linked one"
        );
        std::fs::write(
            workspace.canonical_root.join("docs/linked.txt"),
            "linked two",
        )
        .unwrap();
        let error = read_source_bytes(&store, &workspace, &linked)
            .await
            .unwrap_err();
        assert_eq!(error.code(), "wiki_revision_conflict");
    }

    #[tokio::test]
    async fn linked_paths_reject_case_variants_and_symlink_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/normal.txt"), "normal").unwrap();
        assert_eq!(
            read_workspace_bytes_at_root(&root, "docs/normal.txt")
                .await
                .unwrap(),
            b"normal"
        );
        for path in [".RoVe/config.toml", ".GIT/config", "../outside.txt"] {
            assert!(read_workspace_bytes_at_root(&root, path).await.is_err());
        }
        #[cfg(unix)]
        {
            std::fs::write(root.join(".env"), "local-only").unwrap();
            std::os::unix::fs::symlink(root.join(".env"), root.join("docs/alias.txt")).unwrap();
            assert!(
                read_workspace_bytes_at_root(&root, "docs/alias.txt")
                    .await
                    .is_err()
            );
            let outside = temp.path().join("outside.txt");
            std::fs::write(&outside, "outside").unwrap();
            std::os::unix::fs::symlink(&outside, root.join("docs/outside.txt")).unwrap();
            assert!(
                read_workspace_bytes_at_root(&root, "docs/outside.txt")
                    .await
                    .is_err()
            );

            let outside_directory = temp.path().join("outside-directory");
            std::fs::create_dir_all(&outside_directory).unwrap();
            std::fs::write(outside_directory.join("file.txt"), "outside parent").unwrap();
            std::fs::create_dir_all(root.join("swap")).unwrap();
            std::fs::write(root.join("swap/file.txt"), "original parent").unwrap();
            let root_for_swap = root.clone();
            let outside_for_swap = outside_directory.clone();
            let observer = Arc::new(move |step| {
                if step == 0 {
                    std::fs::rename(root_for_swap.join("swap"), root_for_swap.join("swap-old"))
                        .unwrap();
                    std::os::unix::fs::symlink(&outside_for_swap, root_for_swap.join("swap"))
                        .unwrap();
                }
            });
            assert!(
                open_workspace_file_at_root(&root, "swap/file.txt", Some(observer))
                    .await
                    .is_err()
            );

            std::fs::write(root.join("final.txt"), "original final").unwrap();
            let root_for_final = root.clone();
            let outside_for_final = outside.clone();
            let observer = Arc::new(move |step| {
                if step == 0 {
                    std::fs::remove_file(root_for_final.join("final.txt")).unwrap();
                    std::os::unix::fs::symlink(
                        &outside_for_final,
                        root_for_final.join("final.txt"),
                    )
                    .unwrap();
                }
            });
            assert!(
                open_workspace_file_at_root(&root, "final.txt", Some(observer))
                    .await
                    .is_err()
            );

            std::fs::write(root.join("handle.txt"), "opened original").unwrap();
            let replacement = temp.path().join("replacement.txt");
            std::fs::write(&replacement, "replacement must not be read").unwrap();
            let root_for_handle = root.clone();
            let replacement_for_handle = replacement.clone();
            let observer = Arc::new(move |step| {
                if step == 1 {
                    std::fs::rename(&replacement_for_handle, root_for_handle.join("handle.txt"))
                        .unwrap();
                }
            });
            let mut opened = open_workspace_file_at_root(&root, "handle.txt", Some(observer))
                .await
                .unwrap();
            let mut content = String::new();
            std::io::Read::read_to_string(&mut opened.file, &mut content).unwrap();
            assert_eq!(content, "opened original");
        }
    }

    #[tokio::test]
    async fn graph_window_paginates_more_than_128_backlinks() {
        let (_temp, workspace, store) = raw_store_harness().await;
        let source = store
            .import_source(WikiManagedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: workspace.id.to_string(),
                    group_name: "default".to_string(),
                    display_name: "Graph".to_string(),
                    path: "imports/graph.txt".to_string(),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                bytes: b"graph".to_vec(),
            })
            .await
            .unwrap();
        let detail = store
            .create_processing_job(WikiProcessingJobRequest::new(workspace.id.to_string()))
            .await
            .unwrap();
        let attempt = store
            .start_processing_job(
                &detail.job.job_id,
                "session-graph".to_string(),
                Some("run-graph".to_string()),
            )
            .await
            .unwrap();
        assert!(
            store
                .mark_job_item_running(
                    &detail.job.job_id,
                    &detail.items[0].item_id,
                    &attempt.attempt_id,
                )
                .await
                .unwrap()
        );
        store
            .mark_source_text_ready(
                &source.source_id,
                &source.current_hash,
                source.current_revision,
                "graph".to_string(),
                "utf8_passthrough",
            )
            .await
            .unwrap();
        let make_page = |key: String, linked: bool| {
            serde_json::from_value::<rove_state::knowledge::WikiPageInput>(serde_json::json!({
                "key":key,
                "title":key,
                "summary":"",
                "path":format!("wiki/{key}.md"),
                "body":"graph",
                "tags":[],
                "section":"Graph",
                "outgoing_links":if linked { vec![serde_json::json!({"target_key":"target"})] } else { Vec::new() },
            }))
            .unwrap()
        };
        let mut pages = vec![make_page("target".to_string(), false)];
        for index in 0..129 {
            pages.push(make_page(format!("source-{index:03}"), true));
        }
        assert_eq!(
            store
                .apply_source_pages(
                    &detail.job.job_id,
                    &detail.items[0].item_id,
                    &attempt.attempt_id,
                    pages,
                )
                .await
                .unwrap(),
            rove_state::knowledge_store::WikiApplyOutcome::Applied
        );
        let mut first_request =
            rove_state::knowledge_store::WikiAdjacencyPageRequest::new("target");
        first_request.limit = 128;
        let first = store.adjacency_page(first_request).await.unwrap();
        assert_eq!(first.adjacency.backlinks.len(), 128);
        assert!(first.adjacency.backlinks_has_more);
        let cursor = first.next_backlink.clone().unwrap();
        let window = KnowledgeLinkWindow::from(first);
        assert!(window.partial);
        assert_eq!(window.next_backlink.as_deref(), Some(cursor.as_str()));

        let mut second_request =
            rove_state::knowledge_store::WikiAdjacencyPageRequest::new("target");
        second_request.backlinks_after = Some(cursor);
        second_request.limit = 128;
        let second = store.adjacency_page(second_request).await.unwrap();
        assert_eq!(second.adjacency.backlinks.len(), 1);
        assert!(!second.adjacency.backlinks_has_more);
        assert!(second.next_backlink.is_none());
        assert!(!KnowledgeLinkWindow::from(second).partial);
    }

    #[test]
    fn manifest_hash_depends_on_order_independent_sorted_identity() {
        let detail = job_detail(&[WikiJobStatus::Queued, WikiJobStatus::Queued]);
        let mut reversed = detail.clone();
        reversed.items.reverse();
        assert_eq!(
            manifest_digest(&knowledge_manifest(&detail)),
            manifest_digest(&knowledge_manifest(&reversed))
        );
    }
}
