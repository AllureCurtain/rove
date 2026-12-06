//! Canonical ToolRegistry adapters for local Knowledge reads and batch processing.
//!
//! General reads disclose descriptors before bodies. A processing run receives a
//! closure-bound job/session/run/attempt, so model arguments cannot select a
//! different workspace, attempt, source, or filesystem path.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use base64::Engine as _;
use rove_core::{Tool, ToolError, ToolOutput};
use rove_product_store::{ProductSessionId, ProductWorkspaceId};
use rove_state::knowledge::{
    DEFAULT_WIKI_SEARCH_LIMIT, MAX_WIKI_SEARCH_LIMIT, WikiError, WikiJobAttempt, WikiJobDetail,
    WikiJobItem, WikiJobStatus, WikiPage, WikiPageInput, WikiPageLinkInput, WikiSearchQuery,
    WikiSource, WikiSourceStatus, WikiSourceStorageKind, validate_page_id, validate_page_key,
    validate_page_path,
};
use rove_state::knowledge_store::{
    KnowledgeStore, MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE, WikiAdjacencyPageRequest, WikiApplyOutcome,
    WikiExtractionStatus, WikiSourceText,
};
use rove_tools::document_extraction::{ExtractionOptions, extract_document_with_options};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::super::workbench_tools::{ApiWorkbenchTool, descriptor, json_output, storage_error};
use super::{
    KNOWLEDGE_BINDING_CONFLICT, KnowledgeManifestItem, KnowledgePageDescriptor,
    MAX_KNOWLEDGE_APPLY_BODY_BYTES, MAX_KNOWLEDGE_APPLY_PAGES, MAX_KNOWLEDGE_PAGE_LIMIT,
    MAX_KNOWLEDGE_SOURCE_BYTES,
};
use crate::ApiError;

const MAX_RAW_SOURCE_TOOL_BYTES: usize = 64 * 1024;
const DEFAULT_RAW_SOURCE_TOOL_BYTES: usize = 32 * 1024;
const DEFAULT_PAGE_BODY_TOOL_BYTES: usize = 64 * 1024;
const MAX_PAGE_BODY_TOOL_BYTES: usize = 256 * 1024;
const DEFAULT_PAGE_BODY_TOOL_CHARS: usize = 64 * 1024;
const MAX_PAGE_BODY_TOOL_CHARS: usize = 256 * 1024;
const PROCESS_PARSER: &str = "rove-tools-text";

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RawSourceReadStage {
    BeforeBytes,
    AfterBytes,
}

#[cfg(test)]
type RawSourceReadHookFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
#[cfg(test)]
type RawSourceReadHook = dyn Fn(RawSourceReadStage) -> RawSourceReadHookFuture + Send + Sync;

#[derive(Clone)]
struct KnowledgeToolContext {
    store: KnowledgeStore,
    workspace_id: ProductWorkspaceId,
    workspace_root: PathBuf,
    #[cfg(test)]
    raw_source_read_hook: Option<Arc<RawSourceReadHook>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedSource {
    source_hash: String,
    source_revision: u64,
    source_sha256: String,
    extracted: bool,
}

/// Immutable run authority plus per-run item state. This state is shared only by
/// the tools in one prepared Engine registry and is never a durable second store.
#[derive(Clone)]
pub(crate) struct KnowledgeProcessBinding {
    pub(crate) job_id: String,
    pub(crate) attempt_id: String,
    pub(crate) session_id: ProductSessionId,
    pub(crate) run_id: String,
    pub(crate) detail: WikiJobDetail,
    pub(crate) attempt: WikiJobAttempt,
    pub(crate) manifest: Vec<KnowledgeManifestItem>,
    workspace_id: ProductWorkspaceId,
    workspace_root: PathBuf,
    items: Arc<Mutex<BTreeMap<String, PreparedSource>>>,
}

impl KnowledgeProcessBinding {
    pub(crate) async fn resolve(
        store: KnowledgeStore,
        workspace_root: PathBuf,
        workspace_id: ProductWorkspaceId,
        session_id: ProductSessionId,
        run_id: String,
        job_id: &str,
    ) -> Result<Self, ApiError> {
        let detail = store
            .get_processing_job(job_id)
            .await
            .map_err(super::wiki_api_error)?
            .filter(|job| job.job.workspace_id == workspace_id.as_str())
            .ok_or_else(|| {
                ApiError::not_found_with_code(
                    "wiki_job_not_found",
                    "Knowledge processing job was not found in this workspace",
                )
            })?;
        let attempt = detail
            .attempts
            .iter()
            .max_by_key(|attempt| attempt.attempt_number)
            .filter(|attempt| attempt.status == WikiJobStatus::Running)
            .ok_or_else(|| binding_error("Knowledge job has no running attempt"))?;
        if detail.job.status != WikiJobStatus::Running {
            return Err(binding_error("Knowledge job is not running"));
        }
        if attempt
            .session_id
            .as_deref()
            .is_some_and(|bound| bound != session_id.as_str())
        {
            return Err(binding_error(
                "Knowledge attempt belongs to a different session",
            ));
        }
        if attempt
            .run_id
            .as_deref()
            .is_some_and(|bound| bound != run_id)
        {
            return Err(binding_error(
                "Knowledge attempt belongs to a different run",
            ));
        }
        if attempt.session_id.is_none() && attempt.run_id.is_some() {
            return Err(binding_error(
                "Knowledge attempt has a run but no Product Session binding",
            ));
        }
        if attempt.session_id.is_none() || attempt.run_id.is_none() {
            store
                .bind_attempt_run(&attempt.attempt_id, session_id.as_str(), &run_id)
                .await
                .map_err(super::wiki_api_error)?;
        }
        let manifest = detail
            .items
            .iter()
            .map(|item| KnowledgeManifestItem {
                source_id: item.source_id.clone(),
                source_revision: item.source_revision,
                source_sha256: item.source_hash.clone(),
            })
            .collect();
        let attempt = attempt.clone();
        Ok(Self {
            job_id: job_id.to_string(),
            attempt_id: attempt.attempt_id.clone(),
            session_id,
            run_id,
            detail,
            attempt,
            manifest,
            workspace_id,
            workspace_root,
            items: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    async fn item(
        &self,
        store: &KnowledgeStore,
        source_id: &str,
    ) -> Result<(WikiJobDetail, WikiJobItem, WikiSource), Value> {
        let detail = store
            .get_processing_job(&self.job_id)
            .await
            .map_err(storage_failure_value)?
            .ok_or_else(|| failure_value("wiki_job_not_found", "Knowledge job was not found"))?;
        if detail.job.workspace_id != self.workspace_id.as_str()
            || detail.job.status != WikiJobStatus::Running
        {
            return Err(failure_value(
                KNOWLEDGE_BINDING_CONFLICT,
                "Knowledge job is not running in this workspace",
            ));
        }
        let attempt = detail
            .attempts
            .iter()
            .max_by_key(|attempt| attempt.attempt_number)
            .filter(|attempt| attempt.attempt_id == self.attempt_id)
            .filter(|attempt| {
                attempt.session_id.as_deref() == Some(self.session_id.as_str())
                    && attempt.run_id.as_deref() == Some(self.run_id.as_str())
                    && attempt.status == WikiJobStatus::Running
            })
            .ok_or_else(|| {
                failure_value(
                    KNOWLEDGE_BINDING_CONFLICT,
                    "Knowledge tool call does not belong to the current job/session/run attempt",
                )
            })?;
        let _ = attempt;
        let item = detail
            .items
            .iter()
            .find(|item| item.source_id == source_id)
            .cloned()
            .ok_or_else(|| {
                failure_value(
                    "knowledge_source_outside_job",
                    "source_id is not present in this processing job manifest",
                )
            })?;
        let source = store
            .get_source(source_id)
            .await
            .map_err(storage_failure_value)?
            .filter(|source| source.workspace_id == self.workspace_id.as_str())
            .ok_or_else(|| {
                failure_value(
                    "wiki_source_not_found",
                    "Knowledge source is not available in this workspace",
                )
            })?;
        Ok((detail, item, source))
    }

    fn linkage(&self, item: Option<&WikiJobItem>) -> Value {
        json!({
            "job_id": self.job_id,
            "attempt_id": self.attempt_id,
            "session_id": self.session_id,
            "run_id": self.run_id,
            "item_id": item.map(|item| item.item_id.clone()),
            "source_id": item.map(|item| item.source_id.clone()),
            "source_revision": item.map(|item| item.source_revision),
            "source_sha256": item.map(|item| item.source_hash.clone()),
        })
    }
}

pub(crate) fn build_knowledge_tools(
    store: KnowledgeStore,
    workspace_id: ProductWorkspaceId,
    workspace_root: PathBuf,
    process: Option<KnowledgeProcessBinding>,
) -> Vec<Box<dyn Tool>> {
    let context = Arc::new(KnowledgeToolContext {
        store,
        workspace_id,
        workspace_root,
        #[cfg(test)]
        raw_source_read_hook: None,
    });
    let mut tools: Vec<Box<dyn Tool>> = vec![
        Box::new(navigation_tool(context.clone())),
        Box::new(search_tool(context.clone())),
        Box::new(read_page_tool(context.clone())),
    ];
    if let Some(binding) = process {
        tools.push(Box::new(process_read_source_tool(
            context.clone(),
            binding.clone(),
        )));
        tools.push(Box::new(process_apply_source_tool(context, binding)));
    } else {
        tools.push(Box::new(read_source_tool(context)));
    }
    tools
}

fn navigation_tool(context: Arc<KnowledgeToolContext>) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_navigation",
            "List bounded semantic Wiki navigation descriptors (IDs, keys, titles, summaries, tags, paths) without page bodies.",
            json!({"type":"object", "properties":{}, "additionalProperties":false}),
            "knowledge.navigation",
            true,
        ),
        move |args, _call_id| {
            let context = context.clone();
            async move {
                require_empty_object(&args)?;
                let sections = context
                    .store
                    .navigation(MAX_KNOWLEDGE_PAGE_LIMIT)
                    .await
                    .map_err(storage_error)?;
                let mut authorized = Vec::with_capacity(sections.len());
                for section in sections {
                    let mut entries = Vec::with_capacity(section.entries.len());
                    for entry in &section.entries {
                        let page = context
                            .store
                            .get_page(&entry.page_id)
                            .await
                            .map_err(storage_error)?
                            .ok_or_else(|| storage_error("navigation page is missing"))?;
                        if page_allowed(&context, &page).await.map_err(storage_error)? {
                            entries.push(entry.clone());
                        }
                    }
                    if !entries.is_empty() {
                        let mut section = section;
                        section.entries = entries;
                        authorized.push(section);
                    }
                }
                json_output(&json!({"ok":true, "sections":&authorized, "navigation":&authorized}))
            }
        },
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    tags_all: Vec<String>,
    #[serde(default)]
    tags_any: Vec<String>,
    #[serde(default)]
    source_ids: Vec<String>,
    #[serde(default)]
    limit: Option<u32>,
}

fn search_tool(context: Arc<KnowledgeToolContext>) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_search",
            "Search local Wiki full text and AND/OR tags with optional source provenance filters. Returns bounded descriptors/snippets, never bodies.",
            json!({
                "type":"object",
                "properties":{
                    "query":{"type":"string", "maxLength":512},
                    "tags_all":string_array_schema(32),
                    "tags_any":string_array_schema(32),
                    "source_ids":string_array_schema(64),
                    "limit":{"type":"integer", "minimum":1, "maximum":MAX_WIKI_SEARCH_LIMIT, "default":DEFAULT_WIKI_SEARCH_LIMIT}
                },
                "additionalProperties":false
            }),
            "knowledge.search",
            true,
        ),
        move |args, _call_id| {
            let context = context.clone();
            async move {
                let args: SearchArgs = parse_args(args, "invalid Knowledge search arguments")?;
                let limit = args.limit.unwrap_or(DEFAULT_WIKI_SEARCH_LIMIT);
                let mut query = WikiSearchQuery::default();
                query.q = args.query;
                query.tags_all = args.tags_all;
                query.tags_any = args.tags_any;
                query.source_ids = args.source_ids;
                query.limit = limit;
                let query = query.normalized().map_err(storage_error)?;
                let hits = context
                    .store
                    .search_pages(query)
                    .await
                    .map_err(storage_error)?;
                let mut pages = Vec::with_capacity(hits.len());
                for hit in hits {
                    if !page_allowed(&context, &hit.page)
                        .await
                        .map_err(storage_error)?
                    {
                        continue;
                    }
                    pages.push(json!({
                        "page": KnowledgePageDescriptor::from(&hit.page),
                        "page_id": hit.page.page_id,
                        "key": hit.page.key,
                        "title": hit.page.title,
                        "summary": hit.page.summary,
                        "path": hit.page.path,
                        "tags": hit.page.tags,
                        "source_ids": hit.page.source_ids,
                        "snippet": hit.snippet,
                    }));
                }
                json_output(&json!({"ok":true, "hits":&pages, "pages":&pages, "limit":limit}))
            }
        },
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPageArgs {
    #[serde(default)]
    page_id: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    path: Option<String>,
    /// Zero-based UTF-8 byte offset. Mutually exclusive with character paging.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum UTF-8 bytes in the returned body window.
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    character_offset: Option<usize>,
    #[serde(default)]
    character_limit: Option<usize>,
    #[serde(default)]
    outgoing_after: Option<String>,
    #[serde(default)]
    unresolved_outgoing_after: Option<String>,
    #[serde(default)]
    backlinks_after: Option<String>,
    #[serde(default)]
    adjacency_limit: Option<usize>,
}

#[derive(serde::Serialize)]
struct ReadPageMetadata<'a> {
    #[serde(flatten)]
    descriptor: KnowledgePageDescriptor,
    metadata: &'a BTreeMap<String, String>,
    created_at: &'a chrono::DateTime<chrono::Utc>,
}

struct PageBodyWindow<'a> {
    body: &'a str,
    unit: &'static str,
    offset: usize,
    limit: usize,
    byte_offset: usize,
    byte_end: usize,
    character_offset: usize,
    character_end: usize,
    total_bytes: usize,
    total_characters: usize,
    truncated: bool,
    continuation_limit: usize,
}

fn read_page_tool(context: Arc<KnowledgeToolContext>) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_read_page",
            "Read exactly one Wiki page by stable page_id, stable key, or current logical path. The Markdown body appears once as a bounded byte/character window with explicit continuation; outgoing, pending, and backlink pages have independent cursors.",
            json!({
                "type":"object",
                "properties":{
                    "page_id":{"type":"string", "maxLength":128},
                    "key":{"type":"string", "maxLength":128},
                    "path":{"type":"string", "maxLength":1024},
                    "offset":{"type":"integer", "minimum":0, "maximum":1048576, "default":0, "description":"Zero-based UTF-8 byte offset; cannot be combined with character paging"},
                    "limit":{"type":"integer", "minimum":1, "maximum":MAX_PAGE_BODY_TOOL_BYTES, "default":DEFAULT_PAGE_BODY_TOOL_BYTES, "description":"Maximum UTF-8 body bytes"},
                    "character_offset":{"type":"integer", "minimum":0, "maximum":1048576, "default":0},
                    "character_limit":{"type":"integer", "minimum":1, "maximum":MAX_PAGE_BODY_TOOL_CHARS, "default":DEFAULT_PAGE_BODY_TOOL_CHARS},
                    "outgoing_after":{"type":"string", "maxLength":128},
                    "unresolved_outgoing_after":{"type":"string", "maxLength":128},
                    "backlinks_after":{"type":"string", "maxLength":128},
                    "adjacency_limit":{"type":"integer", "minimum":1, "maximum":MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE, "default":MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE}
                },
                "additionalProperties":false
            }),
            "knowledge.read",
            true,
        ),
        move |args, _call_id| {
            let context = context.clone();
            async move {
                let args: ReadPageArgs = parse_args(args, "invalid Wiki page read arguments")?;
                let selected = [
                    args.page_id.is_some(),
                    args.key.is_some(),
                    args.path.is_some(),
                ]
                .into_iter()
                .filter(|selected| *selected)
                .count();
                if selected != 1 {
                    return Err(ToolError::InvalidArgs {
                        reason: "provide exactly one of page_id, key, or path".to_string(),
                    });
                }
                let page = if let Some(page_id) = args.page_id.as_deref() {
                    validate_page_id(page_id).map_err(storage_error)?;
                    context
                        .store
                        .get_page(page_id)
                        .await
                        .map_err(storage_error)?
                } else if let Some(key) = args.key.as_deref() {
                    validate_page_key(key).map_err(storage_error)?;
                    context
                        .store
                        .page_by_key(key)
                        .await
                        .map_err(storage_error)?
                } else if let Some(path) = args.path.as_deref() {
                    validate_page_path(path).map_err(storage_error)?;
                    context
                        .store
                        .page_by_path(path)
                        .await
                        .map_err(storage_error)?
                } else {
                    None
                }
                .ok_or_else(|| ToolError::ExecutionFailed {
                    reason: "Wiki page was not found".to_string(),
                })?;
                if !page_allowed(&context, &page).await.map_err(storage_error)? {
                    return Err(ToolError::ExecutionFailed {
                        reason: "Wiki page was not found in this workspace".to_string(),
                    });
                }
                let window = page_body_window(&page.body_markdown, &args)?;
                let adjacency_limit = args
                    .adjacency_limit
                    .unwrap_or(MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE);
                if adjacency_limit == 0 || adjacency_limit > MAX_KNOWLEDGE_ADJACENCY_PAGE_SIZE {
                    return Err(ToolError::InvalidArgs {
                        reason: "adjacency_limit exceeds its page bound".to_string(),
                    });
                }
                let mut request = WikiAdjacencyPageRequest::new(page.key.clone());
                request.outgoing_after = args.outgoing_after;
                request.unresolved_outgoing_after = args.unresolved_outgoing_after;
                request.backlinks_after = args.backlinks_after;
                request.limit = adjacency_limit;
                let adjacency = context
                    .store
                    .adjacency_page(request)
                    .await
                    .map_err(storage_error)?;
                let page_metadata = ReadPageMetadata {
                    descriptor: KnowledgePageDescriptor::from(&page),
                    metadata: &page.metadata,
                    created_at: &page.created_at,
                };
                let continuation = window.truncated.then(|| {
                    json!({
                        "offset":window.byte_end,
                        "limit":window.continuation_limit,
                    })
                });
                json_output(&json!({
                    "ok":true,
                    "page":page_metadata,
                    "page_id":&page.page_id,
                    "key":&page.key,
                    "body_markdown":window.body,
                    "body_window":{
                        "unit":window.unit,
                        "offset":window.offset,
                        "limit":window.limit,
                        "byte_offset":window.byte_offset,
                        "byte_end":window.byte_end,
                        "character_offset":window.character_offset,
                        "character_end":window.character_end,
                        "returned_bytes":window.byte_end - window.byte_offset,
                        "returned_characters":window.character_end - window.character_offset,
                        "total_bytes":window.total_bytes,
                        "total_characters":window.total_characters,
                    },
                    "truncated":window.truncated,
                    "continuation":continuation,
                    "outgoing":adjacency.adjacency.outgoing,
                    "outgoing_has_more":adjacency.adjacency.outgoing_has_more,
                    "next_outgoing":adjacency.next_outgoing,
                    "unresolved_outgoing":adjacency.adjacency.unresolved_outgoing,
                    "unresolved_outgoing_has_more":adjacency.adjacency.unresolved_outgoing_has_more,
                    "next_unresolved_outgoing":adjacency.next_unresolved_outgoing,
                    "backlinks":adjacency.adjacency.backlinks,
                    "backlinks_has_more":adjacency.adjacency.backlinks_has_more,
                    "next_backlink":adjacency.next_backlink,
                    "adjacency_limit":adjacency_limit,
                }))
            }
        },
    )
}

fn page_body_window<'a>(
    body: &'a str,
    args: &ReadPageArgs,
) -> Result<PageBodyWindow<'a>, ToolError> {
    let character_mode = args.character_offset.is_some() || args.character_limit.is_some();
    if character_mode && (args.offset.is_some() || args.limit.is_some()) {
        return Err(ToolError::InvalidInput {
            reason: "byte and character page windows are mutually exclusive".to_string(),
        });
    }
    let total_characters = body.chars().count();
    if character_mode {
        let offset = args.character_offset.unwrap_or(0);
        let limit = args.character_limit.unwrap_or(DEFAULT_PAGE_BODY_TOOL_CHARS);
        if limit == 0 || limit > MAX_PAGE_BODY_TOOL_CHARS {
            return Err(ToolError::InvalidInput {
                reason: "character_limit exceeds the page body window bound".to_string(),
            });
        }
        if offset > total_characters {
            return Err(ToolError::InvalidInput {
                reason: "character_offset exceeds the page body length".to_string(),
            });
        }
        let boundaries = body
            .char_indices()
            .map(|(index, _)| index)
            .chain(std::iter::once(body.len()))
            .collect::<Vec<_>>();
        let character_end = offset.saturating_add(limit).min(total_characters);
        let byte_offset = boundaries[offset];
        let byte_end = boundaries[character_end];
        return Ok(PageBodyWindow {
            body: &body[byte_offset..byte_end],
            unit: "characters",
            offset,
            limit,
            byte_offset,
            byte_end,
            character_offset: offset,
            character_end,
            total_bytes: body.len(),
            total_characters,
            truncated: character_end < total_characters,
            continuation_limit: DEFAULT_PAGE_BODY_TOOL_BYTES,
        });
    }

    let offset = args.offset.unwrap_or(0);
    let limit = args.limit.unwrap_or(DEFAULT_PAGE_BODY_TOOL_BYTES);
    if limit == 0 || limit > MAX_PAGE_BODY_TOOL_BYTES {
        return Err(ToolError::InvalidInput {
            reason: "limit exceeds the page body window bound".to_string(),
        });
    }
    if offset > body.len() {
        return Err(ToolError::InvalidInput {
            reason: "offset exceeds the page body length".to_string(),
        });
    }
    if !body.is_char_boundary(offset) {
        return Err(ToolError::InvalidInput {
            reason: "offset must be on a UTF-8 character boundary".to_string(),
        });
    }
    let mut end = offset.saturating_add(limit).min(body.len());
    while end > offset && !body.is_char_boundary(end) {
        end -= 1;
    }
    if end == offset && offset < body.len() {
        return Err(ToolError::InvalidInput {
            reason: "limit is too small for the next UTF-8 character".to_string(),
        });
    }
    let character_offset = body[..offset].chars().count();
    let character_end = character_offset + body[offset..end].chars().count();
    Ok(PageBodyWindow {
        body: &body[offset..end],
        unit: "bytes",
        offset,
        limit,
        byte_offset: offset,
        byte_end: end,
        character_offset,
        character_end,
        total_bytes: body.len(),
        total_characters,
        truncated: end < body.len(),
        continuation_limit: limit,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadRawSourceArgs {
    source_id: String,
    #[serde(default)]
    max_bytes: Option<usize>,
}

fn read_source_tool(context: Arc<KnowledgeToolContext>) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_read_source",
            "Inspect a bounded raw byte window of one workspace-owned Knowledge source for citations. Bytes are base64; no path argument is accepted.",
            json!({
                "type":"object",
                "properties":{
                    "source_id":{"type":"string", "maxLength":128},
                    "max_bytes":{"type":"integer", "minimum":1, "maximum":MAX_RAW_SOURCE_TOOL_BYTES, "default":DEFAULT_RAW_SOURCE_TOOL_BYTES}
                },
                "required":["source_id"],
                "additionalProperties":false
            }),
            "knowledge.source.read",
            true,
        ),
        move |args, _call_id| {
            let context = context.clone();
            async move {
                let args: ReadRawSourceArgs =
                    parse_args(args, "invalid raw source read arguments")?;
                let source = authorized_source(&context, &args.source_id).await?;
                let max_bytes = args.max_bytes.unwrap_or(DEFAULT_RAW_SOURCE_TOOL_BYTES);
                if max_bytes == 0 || max_bytes > MAX_RAW_SOURCE_TOOL_BYTES {
                    return Err(ToolError::InvalidArgs {
                        reason: "max_bytes exceeds the raw source inspection bound".to_string(),
                    });
                }
                #[cfg(test)]
                if let Some(hook) = &context.raw_source_read_hook {
                    hook(RawSourceReadStage::BeforeBytes).await;
                }
                let bytes = match source.storage_kind {
                    WikiSourceStorageKind::Managed => context
                        .store
                        .read_source_raw(&source.source_id)
                        .await
                        .map_err(storage_error)?
                        .ok_or_else(|| storage_error("managed source bytes are unavailable"))?,
                    WikiSourceStorageKind::Linked => {
                        let path = context
                            .store
                            .read_linked_source_path(&source.source_id)
                            .await
                            .map_err(storage_error)?
                            .ok_or_else(|| storage_error("linked source path is unavailable"))?;
                        super::read_workspace_bytes_at_root(&context.workspace_root, &path)
                            .await
                            .map_err(|_| storage_error("linked source is unavailable or unsafe"))?
                    }
                    _ => {
                        return Err(storage_error("source storage kind is unsupported"));
                    }
                };
                #[cfg(test)]
                if let Some(hook) = &context.raw_source_read_hook {
                    hook(RawSourceReadStage::AfterBytes).await;
                }
                let actual_hash = rove_state::knowledge::wiki_sha256(&bytes);
                if actual_hash != source.current_hash
                    || actual_hash != source.sha256
                    || bytes.len() as u64 != source.byte_size
                {
                    return Err(raw_source_precondition(
                        "Knowledge source bytes do not match the pinned SHA-256; retry after the source is rescanned",
                    ));
                }
                // A managed replacement can commit between the blob read and this
                // check. A linked edit can likewise be fingerprinted while the file
                // is read. Never combine those new bytes/metadata with the original
                // revision. A later change cannot make this already-read byte window
                // falsely labelled: its digest and revision still agree here.
                let current = context
                    .store
                    .get_source(&source.source_id)
                    .await
                    .map_err(storage_error)?
                    .filter(|current| {
                        current.workspace_id == context.workspace_id.as_str()
                            && current.status != WikiSourceStatus::Deleted
                    })
                    .ok_or_else(|| {
                        raw_source_precondition(
                            "Knowledge source changed or was deleted while being read; retry the read",
                        )
                    })?;
                if !same_source_content_identity(&source, &current) {
                    return Err(raw_source_precondition(
                        "Knowledge source content identity changed while being read; retry the read",
                    ));
                }
                let returned = bytes.len().min(max_bytes);
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes[..returned]);
                json_output(&json!({
                    "ok":true,
                    "source":&current,
                    "source_id":&current.source_id,
                    "source_path":&current.path,
                    "source_revision":current.current_revision,
                    "source_sha256":actual_hash,
                    "current_hash":&current.current_hash,
                    "sha256":actual_hash,
                    "encoding":"base64",
                    "bytes_base64":encoded,
                    "returned_bytes":returned,
                    "total_bytes":bytes.len(),
                    "truncated":returned < bytes.len(),
                }))
            }
        },
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessReadArgs {
    job_id: String,
    source_id: String,
}

fn process_read_source_tool(
    context: Arc<KnowledgeToolContext>,
    binding: KnowledgeProcessBinding,
) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_read_source",
            "Extract one manifest-pinned source locally, cache its bounded text, and return actual text plus server hashes. Item errors are structured and do not abort other sources.",
            json!({
                "type":"object",
                "properties":{
                    "job_id":{"type":"string", "maxLength":128},
                    "source_id":{"type":"string", "maxLength":128}
                },
                "required":["job_id","source_id"],
                "additionalProperties":false
            }),
            "knowledge.source.read",
            false,
        ),
        move |args, _call_id| {
            let context = context.clone();
            let binding = binding.clone();
            async move { process_read_source(context, binding, args).await }
        },
    )
}

async fn process_read_source(
    context: Arc<KnowledgeToolContext>,
    binding: KnowledgeProcessBinding,
    args: Value,
) -> Result<ToolOutput, ToolError> {
    let args: ProcessReadArgs = match parse_args(args, "invalid processing source read arguments") {
        Ok(args) => args,
        Err(error) => return Err(error),
    };
    if args.job_id != binding.job_id {
        return json_output(&json!({
            "ok":false,
            "error":failure_value(KNOWLEDGE_BINDING_CONFLICT, "job_id does not match this run's bound Knowledge job"),
            "job_id":binding.job_id,
            "attempt_id":binding.attempt_id,
        }));
    }
    let (_detail, item, source) = match binding.item(&context.store, &args.source_id).await {
        Ok(value) => value,
        Err(error) => {
            return json_output(
                &json!({"ok":false,"error":error,"job_id":binding.job_id,"attempt_id":binding.attempt_id}),
            );
        }
    };
    if item.status == WikiJobStatus::Done {
        return process_failure(
            &binding,
            Some(&item),
            "knowledge_item_done",
            "source item is already done and must not be replayed",
        );
    }
    if matches!(
        item.status,
        WikiJobStatus::Failed | WikiJobStatus::Interrupted | WikiJobStatus::Skipped
    ) {
        return process_failure(
            &binding,
            Some(&item),
            item.error_code
                .as_deref()
                .unwrap_or("knowledge_item_not_pending"),
            item.error_message
                .as_deref()
                .unwrap_or("source item requires a new resume attempt"),
        );
    }
    if source.status == WikiSourceStatus::Deleted
        || source.current_revision != item.source_revision
        || source.current_hash != item.source_hash
    {
        return process_failure(
            &binding,
            Some(&item),
            "wiki_source_revision_changed",
            "source revision/hash differs from the manifest; resume after a new scan",
        );
    }
    let already_claimed = binding.items.lock().await.contains_key(&item.source_id);
    if !already_claimed {
        if item.status != WikiJobStatus::Queued {
            return process_failure(
                &binding,
                Some(&item),
                KNOWLEDGE_BINDING_CONFLICT,
                "source item is not queued to this exact attempt",
            );
        }
        match context
            .store
            .mark_job_item_running(&binding.job_id, &item.item_id, &binding.attempt_id)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                return process_failure(
                    &binding,
                    Some(&item),
                    "knowledge_item_done",
                    "source item is already done",
                );
            }
            Err(error) => return process_store_failure(&binding, &item, error),
        }
        binding.items.lock().await.insert(
            item.source_id.clone(),
            PreparedSource {
                source_hash: item.source_hash.clone(),
                source_revision: item.source_revision,
                source_sha256: item.source_hash.clone(),
                extracted: false,
            },
        );
    }
    let mut extraction_filename = source.path.clone();
    let bytes = match source.storage_kind {
        WikiSourceStorageKind::Managed => {
            match context.store.read_source_raw(&source.source_id).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    return process_failure(
                        &binding,
                        Some(&item),
                        "knowledge_source_bytes_unavailable",
                        "managed source bytes are unavailable",
                    );
                }
                Err(error) => return process_store_failure(&binding, &item, error),
            }
        }
        WikiSourceStorageKind::Linked => {
            let path = match context
                .store
                .read_linked_source_path(&source.source_id)
                .await
            {
                Ok(Some(path)) => path,
                Ok(None) => {
                    return process_failure(
                        &binding,
                        Some(&item),
                        "wiki_source_not_found",
                        "linked source path is unavailable",
                    );
                }
                Err(error) => return process_store_failure(&binding, &item, error),
            };
            extraction_filename = path.clone();
            match super::read_workspace_bytes_at_root(&binding.workspace_root, &path).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return record_source_failure(
                        &context,
                        &binding,
                        &item,
                        WikiError::new(
                            "read_failed",
                            "linked source could not be read safely from its validated workspace path",
                        ),
                    )
                    .await;
                }
            }
        }
        _ => {
            return process_failure(
                &binding,
                Some(&item),
                "wiki_invalid_source",
                "source storage kind is unsupported",
            );
        }
    };
    let actual_hash = rove_state::knowledge::wiki_sha256(&bytes);
    if actual_hash != item.source_hash || actual_hash != source.sha256 {
        return process_failure(
            &binding,
            Some(&item),
            "wiki_source_revision_changed",
            "actual source bytes no longer match the job's pinned SHA-256",
        );
    }
    let filename = extraction_filename;
    let extraction = {
        let bytes = bytes.clone();
        tokio::task::spawn_blocking(move || {
            extract_document_with_options(
                &filename,
                &bytes,
                &ExtractionOptions {
                    max_input_bytes: MAX_KNOWLEDGE_SOURCE_BYTES,
                    // JSON escaping can expand control bytes sixfold. This cap
                    // keeps the complete canonical tool result below its 2 MiB
                    // transport bound without silently truncating a page later.
                    max_output_bytes: 256 * 1024,
                },
            )
        })
        .await
    };
    let extracted = match extraction {
        Ok(Ok(extracted)) => extracted,
        Ok(Err(error)) => {
            return record_source_failure(
                &context,
                &binding,
                &item,
                WikiError::new(error.code(), error.to_string()),
            )
            .await;
        }
        Err(_) => {
            return record_source_failure(
                &context,
                &binding,
                &item,
                WikiError::new(
                    "extraction_failed",
                    "local extraction task did not complete",
                ),
            )
            .await;
        }
    };
    let parser = extracted.parser.as_str().to_string();
    let text = extracted.text.clone();
    match context
        .store
        .mark_source_text_ready(
            &source.source_id,
            &item.source_hash,
            item.source_revision,
            text,
            &parser,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            return process_failure(
                &binding,
                Some(&item),
                "wiki_source_revision_changed",
                "source changed before extracted text could be cached",
            );
        }
        Err(error) => return process_store_failure(&binding, &item, error),
    }
    if let Some(prepared) = binding.items.lock().await.get_mut(&item.source_id) {
        prepared.extracted = true;
        prepared.source_sha256 = actual_hash.clone();
    }
    let refreshed = context
        .store
        .get_source(&source.source_id)
        .await
        .map_err(storage_error)?
        .unwrap_or(source);
    json_output(&json!({
        "ok":true,
        "job_id":binding.job_id,
        "item_id":item.item_id,
        "attempt_id":binding.attempt_id,
        "session_id":binding.session_id,
        "run_id":binding.run_id,
        "source":refreshed,
        "source_id":item.source_id,
        "source_path":refreshed.path,
        "source_revision":item.source_revision,
        "source_sha256":actual_hash,
        "current_hash":item.source_hash,
        "sha256":actual_hash,
        "text":extracted.text,
        "format":extracted.format.as_str(),
        "parser":extracted.parser.as_str(),
        "warnings":extracted.warnings,
        "truncation":extracted.truncation,
        "extracted_bytes":extracted.extracted_bytes,
        "returned_bytes":extracted.returned_bytes,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessApplyArgs {
    job_id: String,
    source_id: String,
    source_sha256: String,
    pages: Vec<KnowledgePageToolInput>,
}

/// Exact model-facing page contract. `links` contains stable target keys only;
/// provenance source IDs are supplied by the server-side job item.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnowledgePageToolInput {
    key: String,
    title: String,
    #[serde(default)]
    summary: String,
    path: String,
    body: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    section: String,
    #[serde(default)]
    links: Vec<String>,
}

impl KnowledgePageToolInput {
    fn into_wiki(self) -> Result<WikiPageInput, WikiError> {
        let links = self
            .links
            .into_iter()
            .map(WikiPageLinkInput::new)
            .collect::<Result<Vec<_>, _>>()?;
        let input: WikiPageInput = serde_json::from_value(json!({
            "key": self.key,
            "title": self.title,
            "summary": self.summary,
            "path": self.path,
            "body": self.body,
            "tags": self.tags,
            "section": self.section,
            "outgoing_links": links,
        }))
        .map_err(|_| {
            WikiError::new(
                rove_state::knowledge::WIKI_INVALID_PAGE_FIELD,
                "page input could not be normalized",
            )
        })?;
        input.validate()?;
        Ok(input)
    }
}

fn process_apply_source_tool(
    context: Arc<KnowledgeToolContext>,
    binding: KnowledgeProcessBinding,
) -> ApiWorkbenchTool {
    ApiWorkbenchTool::new(
        descriptor(
            "knowledge_apply_source",
            "Atomically apply complete Wiki pages/stable-key links for one previously extracted manifest source. Source provenance is server-owned.",
            json!({
                "type":"object",
                "properties":{
                    "job_id":{"type":"string", "maxLength":128},
                    "source_id":{"type":"string", "maxLength":128},
                    "source_sha256":{"type":"string", "maxLength":256},
                    "pages":{
                        "type":"array",
                        "maxItems":MAX_KNOWLEDGE_APPLY_PAGES,
                        "items":{
                            "type":"object",
                            "properties":{
                                "key":{"type":"string", "maxLength":128},
                                "title":{"type":"string", "maxLength":256},
                                "summary":{"type":"string", "maxLength":2048},
                                "path":{"type":"string", "maxLength":1024},
                                "body":{"type":"string", "maxLength":1048576},
                                "tags":string_array_schema(32),
                                "section":{"type":"string", "maxLength":128},
                                "links":string_array_schema(128)
                            },
                            "required":["key","title","path","body"],
                            "additionalProperties":false
                        }
                    }
                },
                "required":["job_id","source_id","source_sha256","pages"],
                "additionalProperties":false
            }),
            "knowledge.source.process",
            false,
        ),
        move |args, _call_id| {
            let context = context.clone();
            let binding = binding.clone();
            async move { process_apply_source(context, binding, args).await }
        },
    )
}

async fn process_apply_source(
    context: Arc<KnowledgeToolContext>,
    binding: KnowledgeProcessBinding,
    args: Value,
) -> Result<ToolOutput, ToolError> {
    let args: ProcessApplyArgs = parse_args(args, "invalid Knowledge apply arguments")?;
    if args.job_id != binding.job_id {
        return json_output(&json!({
            "ok":false,
            "error":failure_value(KNOWLEDGE_BINDING_CONFLICT, "job_id does not match this run's bound Knowledge job"),
            "job_id":binding.job_id,
            "attempt_id":binding.attempt_id,
        }));
    }
    let (_detail, item, source) = match binding.item(&context.store, &args.source_id).await {
        Ok(value) => value,
        Err(error) => {
            return json_output(
                &json!({"ok":false,"error":error,"job_id":binding.job_id,"attempt_id":binding.attempt_id}),
            );
        }
    };
    if item.status == WikiJobStatus::Done {
        let (pages, page_identities_partial, page_identity_error) =
            applied_page_identities(&context.store, &item).await;
        return json_output(&json!({
            "ok":true,
            "outcome":"already_done",
            "applied":false,
            "job_id":binding.job_id,
            "attempt_id":binding.attempt_id,
            "item_id":item.item_id,
            "source_id":item.source_id,
            "pages":pages,
            "page_identities_partial":page_identities_partial,
            "page_identity_error":page_identity_error,
            "message":"done item was not replayed"
        }));
    }
    if args.source_sha256 != item.source_hash || source.current_hash != item.source_hash {
        return process_failure(
            &binding,
            Some(&item),
            "wiki_revision_conflict",
            "source_sha256 does not match the server-pinned current source hash",
        );
    }
    let prepared = binding
        .items
        .lock()
        .await
        .get(&item.source_id)
        .cloned()
        .filter(|prepared| {
            prepared.extracted
                && prepared.source_hash == item.source_hash
                && prepared.source_revision == item.source_revision
                && prepared.source_sha256 == args.source_sha256
        });
    if prepared.is_none() {
        return process_failure(
            &binding,
            Some(&item),
            "knowledge_source_not_extracted",
            "call knowledge_read_source successfully for this exact source revision before apply",
        );
    }
    match context.store.read_source_text(&item.source_id).await {
        Ok(Some(WikiSourceText {
            status: WikiExtractionStatus::Ready,
            source_hash,
            source_revision,
            text: Some(text),
            ..
        })) if source_hash == item.source_hash
            && source_revision == item.source_revision
            && !text.trim().is_empty() => {}
        Ok(_) => {
            return process_failure(
                &binding,
                Some(&item),
                "knowledge_source_not_extracted",
                "cached source text is absent, stale, failed, or empty",
            );
        }
        Err(error) => return process_store_failure(&binding, &item, error),
    }
    let mut pages = Vec::with_capacity(args.pages.len());
    let mut body_bytes = 0usize;
    for page in args.pages {
        body_bytes = body_bytes.saturating_add(page.body.len());
        if body_bytes > MAX_KNOWLEDGE_APPLY_BODY_BYTES {
            return process_failure(
                &binding,
                Some(&item),
                "wiki_count_exceeded",
                "page bodies exceed the 4 MiB per-source apply bound",
            );
        }
        match page.into_wiki() {
            Ok(page) => pages.push(page),
            Err(error) => {
                return record_source_failure(&context, &binding, &item, error).await;
            }
        }
    }
    if pages.len() > MAX_KNOWLEDGE_APPLY_PAGES {
        return process_failure(
            &binding,
            Some(&item),
            "wiki_count_exceeded",
            "too many pages for one source",
        );
    }
    let outcome = match context
        .store
        .apply_source_pages(
            &binding.job_id,
            &item.item_id,
            &binding.attempt_id,
            pages.clone(),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => return record_source_failure(&context, &binding, &item, error).await,
    };
    match outcome {
        WikiApplyOutcome::Applied | WikiApplyOutcome::AlreadyDone => {
            let (applied, page_identities_partial, page_identity_error) =
                applied_page_identities(&context.store, &item).await;
            let job = context
                .store
                .get_processing_job(&binding.job_id)
                .await
                .map_err(storage_error)?
                .ok_or_else(|| storage_error("applied Knowledge job is missing"))?;
            json_output(&json!({
                "ok":true,
                "outcome":if outcome == WikiApplyOutcome::Applied { "applied" } else { "already_done" },
                "applied":outcome == WikiApplyOutcome::Applied,
                "job_id":binding.job_id,
                "attempt_id":binding.attempt_id,
                "session_id":binding.session_id,
                "run_id":binding.run_id,
                "item_id":item.item_id,
                "source_id":item.source_id,
                "source_revision":item.source_revision,
                "source_sha256":item.source_hash,
                "pages":applied,
                "page_identities_partial":page_identities_partial,
                "page_identity_error":page_identity_error,
                "job_status":job.job.status,
            }))
        }
        WikiApplyOutcome::Stale => process_failure(
            &binding,
            Some(&item),
            "wiki_source_revision_changed",
            "source changed after the job was created; no derived pages were applied",
        ),
        WikiApplyOutcome::Superseded => process_failure(
            &binding,
            Some(&item),
            "wiki_job_state_conflict",
            "another active job completed or owns this exact source fingerprint; no replay occurred",
        ),
    }
}

async fn applied_page_identities(
    store: &KnowledgeStore,
    item: &WikiJobItem,
) -> (Vec<KnowledgePageDescriptor>, bool, Option<Value>) {
    match store
        .list_source_pages(&item.source_id, MAX_KNOWLEDGE_APPLY_PAGES + 1)
        .await
    {
        Ok(mut pages) => {
            let partial = pages.len() > MAX_KNOWLEDGE_APPLY_PAGES;
            pages.truncate(MAX_KNOWLEDGE_APPLY_PAGES);
            (
                pages.iter().map(KnowledgePageDescriptor::from).collect(),
                partial,
                None,
            )
        }
        Err(error) => {
            tracing::warn!(source_id = %item.source_id, code = %error.code, "Knowledge apply committed but page identities could not be read");
            (
                Vec::new(),
                true,
                Some(json!({
                    "code":error.code,
                    "reason":"page identities could not be read after the committed apply; do not replay the mutation",
                })),
            )
        }
    }
}

async fn record_source_failure(
    context: &KnowledgeToolContext,
    binding: &KnowledgeProcessBinding,
    item: &WikiJobItem,
    error: WikiError,
) -> Result<ToolOutput, ToolError> {
    let stable = WikiError::new(
        bounded_diagnostic(&error.code, 128),
        bounded_diagnostic(&error.message, 8_192),
    );
    let cache_result = context
        .store
        .mark_source_text_error(
            &item.source_id,
            &item.source_hash,
            item.source_revision,
            PROCESS_PARSER,
            stable.clone(),
        )
        .await;
    let item_result = context
        .store
        .mark_job_item_failed(
            &binding.job_id,
            &item.item_id,
            &binding.attempt_id,
            stable.clone(),
        )
        .await;
    if let Err(storage) = &cache_result {
        tracing::warn!(source_id = %item.source_id, error = %storage, "failed to cache Knowledge source diagnostic");
    }
    if let Err(storage) = &item_result {
        tracing::warn!(source_id = %item.source_id, error = %storage, "failed to record Knowledge item diagnostic");
    }
    let mut value = failure_value(&stable.code, &stable.message);
    value["recorded"] = Value::from(matches!(item_result, Ok(true)));
    value["cache_recorded"] = Value::from(matches!(cache_result, Ok(true)));
    value["linkage"] = binding.linkage(Some(item));
    json_output(&json!({
        "ok":false,
        "error":value,
        "error_code":stable.code,
        "error_message":stable.message,
        "job_id":binding.job_id,
        "item_id":item.item_id,
        "attempt_id":binding.attempt_id,
        "session_id":binding.session_id,
        "run_id":binding.run_id,
        "source_id":item.source_id,
        "source_revision":item.source_revision,
        "source_sha256":item.source_hash,
        "continue_other_sources":true,
    }))
}

fn process_store_failure(
    binding: &KnowledgeProcessBinding,
    item: &WikiJobItem,
    error: WikiError,
) -> Result<ToolOutput, ToolError> {
    tracing::warn!(source_id = %item.source_id, error = %error, "Knowledge processing store operation failed");
    process_failure(
        binding,
        Some(item),
        "wiki_storage_failure",
        "Knowledge storage operation failed; this source was not applied",
    )
}

fn process_failure(
    binding: &KnowledgeProcessBinding,
    item: Option<&WikiJobItem>,
    code: &str,
    reason: &str,
) -> Result<ToolOutput, ToolError> {
    let mut error = failure_value(code, reason);
    error["linkage"] = binding.linkage(item);
    json_output(&json!({
        "ok":false,
        "error":error,
        "error_code":code,
        "error_message":reason,
        "job_id":binding.job_id,
        "attempt_id":binding.attempt_id,
        "session_id":binding.session_id,
        "run_id":binding.run_id,
        "item_id":item.map(|item| item.item_id.clone()),
        "source_id":item.map(|item| item.source_id.clone()),
        "source_revision":item.map(|item| item.source_revision),
        "source_sha256":item.map(|item| item.source_hash.clone()),
        "continue_other_sources":true,
    }))
}

fn failure_value(code: &str, reason: &str) -> Value {
    json!({"code":code, "reason":reason})
}

fn storage_failure_value(error: WikiError) -> Value {
    tracing::warn!(error = %error, "Knowledge tool storage read failed");
    failure_value("wiki_storage_failure", "Knowledge storage read failed")
}

fn bounded_diagnostic(value: &str, maximum: usize) -> String {
    value.chars().take(maximum).collect()
}

fn raw_source_precondition(reason: &str) -> ToolError {
    ToolError::PreconditionRequired {
        reason: reason.to_string(),
    }
}

fn same_source_content_identity(left: &WikiSource, right: &WikiSource) -> bool {
    left.source_id == right.source_id
        && left.workspace_id == right.workspace_id
        && left.storage_kind == right.storage_kind
        && left.current_revision == right.current_revision
        && left.current_hash == right.current_hash
        && left.sha256 == right.sha256
        && left.byte_size == right.byte_size
}

async fn authorized_source(
    context: &KnowledgeToolContext,
    source_id: &str,
) -> Result<WikiSource, ToolError> {
    validate_page_id(source_id).map_err(storage_error)?;
    context
        .store
        .get_source(source_id)
        .await
        .map_err(storage_error)?
        .filter(|source| source.workspace_id == context.workspace_id.as_str())
        .filter(|source| source.status != WikiSourceStatus::Deleted)
        .ok_or_else(|| ToolError::ExecutionFailed {
            reason: "Knowledge source was not found in this workspace".to_string(),
        })
}

/// A page is visible only when every provenance source resolves to this same
/// workspace. This protects installations that deliberately share a StateIndex
/// path between catalog entries as well as the ordinary per-workspace layout.
async fn page_allowed(context: &KnowledgeToolContext, page: &WikiPage) -> Result<bool, WikiError> {
    if page.source_ids.is_empty() {
        return Ok(false);
    }
    for source_id in &page.source_ids {
        let source = context.store.get_source(source_id).await?;
        if !source.is_some_and(|source| {
            source.workspace_id == context.workspace_id.as_str()
                && source.status != WikiSourceStatus::Deleted
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn string_array_schema(max_items: usize) -> Value {
    json!({
        "type":"array",
        "items":{"type":"string"},
        "maxItems":max_items
    })
}

fn require_empty_object(args: &Value) -> Result<(), ToolError> {
    if args.as_object().is_some_and(|object| object.is_empty()) {
        Ok(())
    } else {
        Err(ToolError::InvalidArgs {
            reason: "knowledge_navigation takes no arguments".to_string(),
        })
    }
}

fn parse_args<T: for<'de> Deserialize<'de>>(args: Value, reason: &str) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|_| ToolError::InvalidArgs {
        reason: reason.to_string(),
    })
}

fn binding_error(reason: &str) -> ApiError {
    ApiError::conflict_with_code(KNOWLEDGE_BINDING_CONFLICT, reason)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rove_core::{CallId, ToolContext, ToolRegistry};
    use rove_state::knowledge::{WikiSourceFormat, WikiSourceMediaKind};
    use rove_state::knowledge_store::{
        WikiLinkedSourceImport, WikiManagedSourceImport, WikiSourceDescription,
    };
    use rove_state::state::index::StateIndex;
    use tempfile::TempDir;
    use tokio_util::sync::CancellationToken;

    use super::*;

    struct Harness {
        _temp: TempDir,
        store: KnowledgeStore,
        root: PathBuf,
        workspace_id: ProductWorkspaceId,
    }

    async fn harness() -> Harness {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let state = temp.path().join("state");
        let index = StateIndex::new(&state);
        index.initialize().unwrap();
        let store = KnowledgeStore::from_state_index(&index);
        store.initialize().await.unwrap();
        let workspace_id = ProductWorkspaceId::new();
        store
            .upsert_source_group(workspace_id.as_str(), "default", "Default")
            .await
            .unwrap();
        Harness {
            _temp: temp,
            store,
            root,
            workspace_id,
        }
    }

    async fn import(harness: &Harness, name: &str, bytes: Vec<u8>) -> WikiSource {
        harness
            .store
            .import_source(WikiManagedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: harness.workspace_id.to_string(),
                    group_name: "default".to_string(),
                    display_name: name.to_string(),
                    path: format!("imports/{name}"),
                    format: match Path::new(name).extension().and_then(|value| value.to_str()) {
                        Some("json") => WikiSourceFormat::Json,
                        Some("csv") => WikiSourceFormat::Csv,
                        Some("pdf") => WikiSourceFormat::Pdf,
                        _ => WikiSourceFormat::PlainText,
                    },
                    media_kind: WikiSourceMediaKind::Document,
                },
                bytes,
            })
            .await
            .unwrap()
    }

    async fn link(harness: &Harness, name: &str, bytes: &[u8]) -> WikiSource {
        std::fs::write(harness.root.join(name), bytes).unwrap();
        harness
            .store
            .link_source(WikiLinkedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: harness.workspace_id.to_string(),
                    group_name: "default".to_string(),
                    display_name: name.to_string(),
                    path: format!("imports/{name}"),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                workspace_path: name.to_string(),
                fingerprint: super::super::fingerprint(bytes),
            })
            .await
            .unwrap()
    }

    fn raw_registry_with_hook(
        harness: &Harness,
        hook: impl Fn(RawSourceReadStage) -> RawSourceReadHookFuture + Send + Sync + 'static,
    ) -> ToolRegistry {
        let context = Arc::new(KnowledgeToolContext {
            store: harness.store.clone(),
            workspace_id: harness.workspace_id.clone(),
            workspace_root: harness.root.clone(),
            raw_source_read_hook: Some(Arc::new(hook)),
        });
        let mut registry = ToolRegistry::new();
        registry.register(Box::new(read_source_tool(context)));
        registry
    }

    async fn process_registry(
        harness: &Harness,
        sources: &[WikiSource],
        session_id: ProductSessionId,
        run_id: &str,
    ) -> (ToolRegistry, WikiJobDetail, KnowledgeProcessBinding) {
        let detail = harness
            .store
            .create_processing_job(rove_state::knowledge_store::WikiProcessingJobRequest {
                workspace_id: harness.workspace_id.to_string(),
                group_name: None,
                source_ids: sources
                    .iter()
                    .map(|source| source.source_id.clone())
                    .collect(),
                limit: 100,
            })
            .await
            .unwrap();
        let attempt = harness
            .store
            .start_processing_job(
                &detail.job.job_id,
                session_id.to_string(),
                Some(run_id.to_string()),
            )
            .await
            .unwrap();
        let binding = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            session_id,
            run_id.to_string(),
            &detail.job.job_id,
        )
        .await
        .unwrap();
        let mut registry = ToolRegistry::new();
        for tool in build_knowledge_tools(
            harness.store.clone(),
            harness.workspace_id.clone(),
            harness.root.clone(),
            Some(binding.clone()),
        ) {
            registry.register(tool);
        }
        let detail = harness
            .store
            .get_processing_job(&detail.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(attempt.attempt_id, binding.attempt_id);
        (registry, detail, binding)
    }

    async fn execute(
        registry: &ToolRegistry,
        name: &str,
        args: Value,
    ) -> Result<ToolOutput, ToolError> {
        registry
            .execute(
                name,
                args,
                &ToolContext::new(CallId::new(), CancellationToken::new()),
            )
            .await
    }

    fn payload(output: &ToolOutput) -> Value {
        serde_json::from_str(&output.content).unwrap()
    }

    fn page(key: &str) -> Value {
        json!({
            "key":key,
            "title":format!("Page {key}"),
            "summary":"Synthetic page",
            "path":format!("wiki/{key}.md"),
            "body":format!("# {key}\n\nActual extracted evidence."),
            "tags":["energy"],
            "section":"Evidence",
            "links":[]
        })
    }

    #[tokio::test]
    async fn synthetic_pdf_corrupt_and_no_text_are_item_local_results() {
        let harness = harness().await;
        let valid = import(
            &harness,
            "valid.pdf",
            synthetic_pdf(Some("BT /F1 12 Tf 72 720 Td (Hello, PDF!) Tj ET")),
        )
        .await;
        let corrupt = import(&harness, "corrupt.pdf", b"%PDF-1.7\nnot a PDF".to_vec()).await;
        let no_text = import(&harness, "image.pdf", synthetic_pdf(None)).await;
        let session = ProductSessionId::new();
        let (registry, _detail, binding) = process_registry(
            &harness,
            &[valid.clone(), corrupt.clone(), no_text.clone()],
            session,
            "run-a",
        )
        .await;

        let valid_result = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":valid.source_id}),
        )
        .await
        .unwrap();
        let valid_payload = payload(&valid_result);
        assert_eq!(valid_payload["ok"], true);
        assert!(
            valid_payload["text"]
                .as_str()
                .unwrap()
                .contains("Hello, PDF!")
        );
        assert_eq!(valid_payload["source_sha256"], valid.current_hash);
        assert_eq!(valid_payload["current_hash"], valid.current_hash);

        let corrupt_result = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":corrupt.source_id}),
        )
        .await
        .unwrap();
        let corrupt_payload = payload(&corrupt_result);
        assert_eq!(corrupt_payload["ok"], false);
        assert_eq!(corrupt_payload["error"]["code"], "corrupt_pdf");
        assert_eq!(corrupt_payload["job_id"], binding.job_id);
        assert_eq!(corrupt_payload["run_id"], "run-a");

        let no_text_result = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":no_text.source_id}),
        )
        .await
        .unwrap();
        let no_text_payload = payload(&no_text_result);
        assert_eq!(no_text_payload["ok"], false);
        assert_eq!(no_text_payload["error"]["code"], "no_extractable_text");
        let job = harness
            .store
            .get_processing_job(&binding.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.job.status, WikiJobStatus::Running);
        assert_eq!(
            job.items
                .iter()
                .filter(|item| item.status == WikiJobStatus::Failed)
                .count(),
            2
        );
        assert_eq!(
            job.items
                .iter()
                .find(|item| item.source_id == valid.source_id)
                .unwrap()
                .status,
            WikiJobStatus::Running
        );
        let failed_source = harness
            .store
            .get_source(&corrupt.source_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed_source.status, WikiSourceStatus::Failed);
        let view = super::super::source_view(failed_source, std::slice::from_ref(&job));
        let failure = view.failure.unwrap();
        assert_eq!(failure.code, "corrupt_pdf");
        assert!(!failure.reason.is_empty());
        assert_eq!(failure.job_id.as_deref(), Some(binding.job_id.as_str()));
        assert_eq!(
            failure.attempt_id.as_deref(),
            Some(binding.attempt_id.as_str())
        );
        assert_eq!(failure.run_id.as_deref(), Some("run-a"));
        assert!(failure.session_id.is_some());
    }

    #[tokio::test]
    async fn malformed_json_does_not_prevent_later_source_apply() {
        let harness = harness().await;
        let bad = import(&harness, "bad.json", b"{not json".to_vec()).await;
        let good = import(&harness, "good.json", br#"{"answer":42}"#.to_vec()).await;
        let (registry, _detail, binding) = process_registry(
            &harness,
            &[bad.clone(), good.clone()],
            ProductSessionId::new(),
            "run-json",
        )
        .await;
        let bad_result = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":bad.source_id}),
        )
        .await
        .unwrap();
        assert_eq!(
            payload(&bad_result)["error"]["code"],
            "malformed_structured_text"
        );
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":good.source_id}),
        )
        .await
        .unwrap();
        let read_payload = payload(&read);
        assert!(read_payload["text"].as_str().unwrap().contains("42"));
        let applied = execute(
            &registry,
            "knowledge_apply_source",
            json!({
                "job_id":binding.job_id,
                "source_id":good.source_id,
                "source_sha256":read_payload["source_sha256"],
                "pages":[page("good-source")]
            }),
        )
        .await
        .unwrap();
        let applied_payload = payload(&applied);
        assert_eq!(applied_payload["ok"], true);
        assert!(applied_payload["pages"][0]["page_id"].as_str().is_some());
        let job = harness
            .store
            .get_processing_job(&binding.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(job.job.status, WikiJobStatus::Failed);
        assert_eq!(
            job.items
                .iter()
                .find(|item| item.source_id == good.source_id)
                .unwrap()
                .status,
            WikiJobStatus::Done
        );
    }

    #[tokio::test]
    async fn resume_excludes_done_and_no_change_creates_no_items() {
        let harness = harness().await;
        let first = import(&harness, "first.txt", b"first actual text".to_vec()).await;
        let second = import(&harness, "second.txt", b"second actual text".to_vec()).await;
        let (registry, detail, binding) = process_registry(
            &harness,
            &[first.clone(), second.clone()],
            ProductSessionId::new(),
            "run-resume-1",
        )
        .await;
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":first.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let apply = execute(
            &registry,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":first.source_id,"source_sha256":hash,"pages":[page("first")]})
        )
        .await
        .unwrap();
        let first_page_id = payload(&apply)["pages"][0]["page_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            harness
                .store
                .reconcile_attempt(&detail.job.job_id, &detail.attempts[0].attempt_id)
                .await
                .unwrap(),
            1
        );
        let interrupted = harness
            .store
            .get_processing_job(&detail.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            interrupted
                .items
                .iter()
                .find(|item| item.source_id == first.source_id)
                .unwrap()
                .status,
            WikiJobStatus::Done
        );
        let second_session = ProductSessionId::new();
        harness
            .store
            .resume_processing_job(
                &detail.job.job_id,
                second_session.to_string(),
                Some("run-resume-2".to_string()),
            )
            .await
            .unwrap();
        let resumed = harness
            .store
            .get_processing_job(&detail.job.job_id)
            .await
            .unwrap()
            .unwrap();
        let manifest = super::super::knowledge_manifest(&resumed);
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].source_id, second.source_id);
        assert_eq!(resumed.attempts.len(), 2);

        let resumed_binding = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            second_session,
            "run-resume-2".to_string(),
            &detail.job.job_id,
        )
        .await
        .unwrap();
        let mut resumed_registry = ToolRegistry::new();
        for tool in build_knowledge_tools(
            harness.store.clone(),
            harness.workspace_id.clone(),
            harness.root.clone(),
            Some(resumed_binding.clone()),
        ) {
            resumed_registry.register(tool);
        }
        let read_second = execute(
            &resumed_registry,
            "knowledge_read_source",
            json!({"job_id":resumed_binding.job_id,"source_id":second.source_id}),
        )
        .await
        .unwrap();
        let second_hash = payload(&read_second)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        execute(
            &resumed_registry,
            "knowledge_apply_source",
            json!({"job_id":resumed_binding.job_id,"source_id":second.source_id,"source_sha256":second_hash,"pages":[page("second")]}),
        )
        .await
        .unwrap();
        let completed = harness
            .store
            .get_processing_job(&detail.job.job_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(completed.job.status, WikiJobStatus::Done);
        assert_eq!(
            completed
                .items
                .iter()
                .find(|item| item.source_id == first.source_id)
                .unwrap()
                .attempt_count,
            1
        );

        let no_change = harness
            .store
            .create_processing_job(rove_state::knowledge_store::WikiProcessingJobRequest::new(
                harness.workspace_id.to_string(),
            ))
            .await
            .unwrap();
        assert!(no_change.items.is_empty());
        assert_eq!(no_change.job.status, WikiJobStatus::Done);
        let page = harness
            .store
            .get_page(&first_page_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(page.key, "first");
    }

    #[tokio::test]
    async fn move_preserves_stable_links_and_backlinks() {
        let harness = harness().await;
        let first = import(&harness, "graph-first.txt", b"graph first".to_vec()).await;
        let second = import(&harness, "graph-second.txt", b"graph second".to_vec()).await;
        let (registry, _detail, binding) = process_registry(
            &harness,
            &[first.clone(), second.clone()],
            ProductSessionId::new(),
            "run-graph",
        )
        .await;
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":first.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let mut alpha = page("alpha");
        alpha["links"] = json!(["beta"]);
        let applied = execute(
            &registry,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":first.source_id,"source_sha256":hash,"pages":[alpha]})
        )
        .await
        .unwrap();
        let applied = payload(&applied);
        assert_eq!(applied["ok"], true);
        let alpha_id = applied["pages"][0]["page_id"].as_str().unwrap().to_string();
        let pending = harness.store.adjacency("alpha").await.unwrap();
        assert!(pending.outgoing.is_empty());
        assert_eq!(pending.unresolved_outgoing[0].target_key, "beta");
        let page_read = execute(
            &registry,
            "knowledge_read_page",
            json!({"page_id":alpha_id}),
        )
        .await
        .unwrap();
        assert_eq!(
            payload(&page_read)["unresolved_outgoing"][0]["target_key"],
            "beta"
        );

        let read_second = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":second.source_id}),
        )
        .await
        .unwrap();
        let second_hash = payload(&read_second)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        execute(
            &registry,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":second.source_id,"source_sha256":second_hash,"pages":[page("beta")]})
        )
        .await
        .unwrap();
        let before = harness.store.adjacency("beta").await.unwrap();
        assert_eq!(before.backlinks[0].source_key, "alpha");
        assert!(
            harness
                .store
                .adjacency("alpha")
                .await
                .unwrap()
                .unresolved_outgoing
                .is_empty()
        );
        let moved = harness
            .store
            .update_page_path(&alpha_id, "archive/alpha.md")
            .await
            .unwrap();
        assert_eq!(moved.page_id, alpha_id);
        assert_eq!(moved.key, "alpha");
        let after = harness.store.adjacency("beta").await.unwrap();
        assert_eq!(before.backlinks, after.backlinks);
        assert_eq!(
            harness.store.adjacency("alpha").await.unwrap().outgoing[0].target_key,
            "beta"
        );
    }

    #[tokio::test]
    async fn binding_rejects_other_job_source_and_arbitrary_paths() {
        let harness = harness().await;
        let inside = import(&harness, "inside.txt", b"inside".to_vec()).await;
        let outside = import(&harness, "outside.txt", b"outside".to_vec()).await;
        let (registry, _detail, binding) = process_registry(
            &harness,
            &[inside],
            ProductSessionId::new(),
            "run-isolation",
        )
        .await;
        let output = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":outside.source_id}),
        )
        .await
        .unwrap();
        assert_eq!(
            payload(&output)["error"]["code"],
            "knowledge_source_outside_job"
        );
        let schema = registry.descriptor("knowledge_read_source").unwrap();
        assert!(schema.parameters["additionalProperties"] == false);
        assert!(schema.parameters["properties"].get("path").is_none());
        let apply_schema = registry.descriptor("knowledge_apply_source").unwrap();
        assert!(
            apply_schema.parameters["properties"]["pages"]["items"]["properties"]
                .get("source_ids")
                .is_none()
        );
        assert!(
            apply_schema.parameters["properties"]["pages"]["items"]["properties"]["links"]
                .is_object()
        );
        let wrong_run = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            binding.session_id.clone(),
            "run-other".to_string(),
            &binding.job_id,
        )
        .await;
        assert!(wrong_run.is_err());
    }

    #[tokio::test]
    async fn raw_source_read_enforces_workspace_ownership() {
        let harness = harness().await;
        let other_workspace = ProductWorkspaceId::new();
        harness
            .store
            .upsert_source_group(other_workspace.as_str(), "default", "Default")
            .await
            .unwrap();
        let other = harness
            .store
            .import_source(WikiManagedSourceImport {
                source: WikiSourceDescription {
                    workspace_id: other_workspace.to_string(),
                    group_name: "default".to_string(),
                    display_name: "Other".to_string(),
                    path: "imports/other.txt".to_string(),
                    format: WikiSourceFormat::PlainText,
                    media_kind: WikiSourceMediaKind::Document,
                },
                bytes: b"other workspace".to_vec(),
            })
            .await
            .unwrap();
        let mut registry = ToolRegistry::new();
        for tool in build_knowledge_tools(
            harness.store.clone(),
            harness.workspace_id.clone(),
            harness.root.clone(),
            None,
        ) {
            registry.register(tool);
        }
        let result = execute(
            &registry,
            "knowledge_read_source",
            json!({"source_id":other.source_id}),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn general_tools_are_parallel_safe_and_disclose_body_only_on_read() {
        let harness = harness().await;
        let source = import(&harness, "general.txt", b"Aurora actual evidence".to_vec()).await;
        let (process, _detail, binding) = process_registry(
            &harness,
            std::slice::from_ref(&source),
            ProductSessionId::new(),
            "run-general",
        )
        .await;
        let read = execute(
            &process,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":source.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        execute(
            &process,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":source.source_id,"source_sha256":hash,"pages":[page("general-page")]})
        ).await.unwrap();

        let mut registry = ToolRegistry::new();
        for tool in build_knowledge_tools(
            harness.store.clone(),
            harness.workspace_id.clone(),
            harness.root.clone(),
            None,
        ) {
            registry.register(tool);
        }
        for descriptor in registry.descriptors() {
            assert!(descriptor.parallel_safe);
        }
        let search = execute(
            &registry,
            "knowledge_search",
            json!({"query":"Actual","tags_any":["energy"],"limit":10}),
        )
        .await
        .unwrap();
        let search_payload = payload(&search);
        assert_eq!(search_payload["hits"].as_array().unwrap().len(), 1);
        assert!(search_payload["hits"][0].get("body_markdown").is_none());
        let page_id = search_payload["hits"][0]["page_id"].as_str().unwrap();
        let read_page = execute(&registry, "knowledge_read_page", json!({"page_id":page_id}))
            .await
            .unwrap();
        assert!(
            payload(&read_page)["body_markdown"]
                .as_str()
                .unwrap()
                .contains("Actual extracted evidence")
        );
    }

    #[tokio::test]
    async fn raw_source_read_verifies_digest_and_managed_replacement_races() {
        let harness = harness().await;
        let stable = import(&harness, "stable.txt", b"stable source bytes".to_vec()).await;
        let registry = raw_registry_with_hook(&harness, |_| Box::pin(async {}));
        let output = execute(
            &registry,
            "knowledge_read_source",
            json!({"source_id":stable.source_id,"max_bytes":6}),
        )
        .await
        .unwrap();
        let output = payload(&output);
        assert_eq!(output["source_revision"], stable.current_revision);
        assert_eq!(
            output["source_sha256"],
            rove_state::knowledge::wiki_sha256(b"stable source bytes")
        );
        assert_eq!(output["returned_bytes"], 6);
        assert_eq!(output["total_bytes"], 19);
        assert_eq!(output["truncated"], true);
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(output["bytes_base64"].as_str().unwrap())
                .unwrap(),
            b"stable"
        );

        for (index, stage) in [
            RawSourceReadStage::BeforeBytes,
            RawSourceReadStage::AfterBytes,
        ]
        .into_iter()
        .enumerate()
        {
            let source = import(
                &harness,
                &format!("managed-race-{index}.txt"),
                format!("managed revision one {index}").into_bytes(),
            )
            .await;
            let store = harness.store.clone();
            let source_id = source.source_id.clone();
            let replacement = format!("managed revision two {index}").into_bytes();
            let registry = raw_registry_with_hook(&harness, move |actual_stage| {
                let store = store.clone();
                let source_id = source_id.clone();
                let replacement = replacement.clone();
                Box::pin(async move {
                    if actual_stage == stage {
                        store.replace_source(&source_id, replacement).await.unwrap();
                    }
                })
            });
            let error = execute(
                &registry,
                "knowledge_read_source",
                json!({"source_id":source.source_id}),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(error, ToolError::PreconditionRequired { reason } if reason.contains("retry") || reason.contains("rescanned"))
            );
            let current = harness
                .store
                .get_source(&source.source_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(current.current_revision, 2);
        }
    }

    #[tokio::test]
    async fn raw_source_read_rejects_linked_edit_and_fingerprint_races() {
        let harness = harness().await;
        for (index, stage) in [
            RawSourceReadStage::BeforeBytes,
            RawSourceReadStage::AfterBytes,
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("linked-race-{index}.txt");
            let source = link(&harness, &name, b"linked revision one").await;
            let store = harness.store.clone();
            let source_id = source.source_id.clone();
            let path = harness.root.join(&name);
            let replacement = b"linked revision two".to_vec();
            let fingerprint = super::super::fingerprint(&replacement);
            let registry = raw_registry_with_hook(&harness, move |actual_stage| {
                let store = store.clone();
                let source_id = source_id.clone();
                let path = path.clone();
                let replacement = replacement.clone();
                let fingerprint = fingerprint.clone();
                Box::pin(async move {
                    if actual_stage == stage {
                        std::fs::write(path, replacement).unwrap();
                        store
                            .mark_source_fingerprint(&source_id, fingerprint)
                            .await
                            .unwrap();
                    }
                })
            });
            let error = execute(
                &registry,
                "knowledge_read_source",
                json!({"source_id":source.source_id}),
            )
            .await
            .unwrap_err();
            assert!(matches!(error, ToolError::PreconditionRequired { .. }));
        }

        // Even if the watcher has not observed the edit yet, the bytes themselves
        // must fail the original digest rather than being returned as revision one.
        let source = link(&harness, "linked-unrecorded.txt", b"before edit").await;
        let path = harness.root.join("linked-unrecorded.txt");
        let registry = raw_registry_with_hook(&harness, move |stage| {
            let path = path.clone();
            Box::pin(async move {
                if stage == RawSourceReadStage::BeforeBytes {
                    std::fs::write(path, b"after edit").unwrap();
                }
            })
        });
        let error = execute(
            &registry,
            "knowledge_read_source",
            json!({"source_id":source.source_id}),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, ToolError::PreconditionRequired { reason } if reason.contains("SHA-256"))
        );
    }

    #[tokio::test]
    async fn page_body_is_serialized_once_and_fully_readable_in_bounded_chunks() {
        let harness = harness().await;
        let source = import(&harness, "paged-body.txt", b"paged body".to_vec()).await;
        let (registry, _detail, binding) = process_registry(
            &harness,
            std::slice::from_ref(&source),
            ProductSessionId::new(),
            "run-paged-body",
        )
        .await;
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":source.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let original = format!("{}界\n{}", "a".repeat(65_535), "b".repeat(1_000));
        let mut input = page("paged-body");
        input["body"] = json!(original);
        let applied = execute(
            &registry,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":source.source_id,"source_sha256":hash,"pages":[input]}),
        )
        .await
        .unwrap();
        let page_id = payload(&applied)["pages"][0]["page_id"]
            .as_str()
            .unwrap()
            .to_string();

        let mut reconstructed = String::new();
        let mut continuation: Option<Value> = None;
        let mut reads = 0;
        loop {
            reads += 1;
            assert!(reads <= 3, "body continuation did not make progress");
            let args = if let Some(continuation) = continuation {
                json!({"page_id":page_id,"offset":continuation["offset"],"limit":continuation["limit"]})
            } else {
                json!({"page_id":page_id})
            };
            let output = execute(&registry, "knowledge_read_page", args)
                .await
                .unwrap();
            assert!(output.content.len() <= 2 * 1024 * 1024);
            let value = payload(&output);
            assert!(value["page"].get("body_markdown").is_none());
            assert!(value["page"].get("metadata").is_some());
            reconstructed.push_str(value["body_markdown"].as_str().unwrap());
            if value["truncated"] == false {
                assert!(value["continuation"].is_null());
                assert_eq!(value["body_window"]["byte_end"], original.len());
                break;
            }
            continuation = Some(value["continuation"].clone());
            assert!(continuation.as_ref().unwrap().is_object());
        }
        assert_eq!(reads, 2, "the multibyte boundary must be explicit");
        assert_eq!(reconstructed, original);

        let character = execute(
            &registry,
            "knowledge_read_page",
            json!({"page_id":page_id,"character_offset":65_535,"character_limit":1}),
        )
        .await
        .unwrap();
        let character = payload(&character);
        assert_eq!(character["body_markdown"], "界");
        assert_eq!(character["body_window"]["byte_offset"], 65_535);
        assert_eq!(character["body_window"]["byte_end"], 65_538);
        assert_eq!(character["truncated"], true);

        let split_character = execute(
            &registry,
            "knowledge_read_page",
            json!({"page_id":page_id,"offset":65_536,"limit":10}),
        )
        .await;
        assert!(matches!(
            split_character,
            Err(ToolError::InvalidInput { .. })
        ));
    }

    #[tokio::test]
    async fn apply_lineage_and_adjacency_do_not_depend_on_global_page_limits() {
        let harness = harness().await;
        let unrelated = import(&harness, "unrelated.txt", b"unrelated".to_vec()).await;
        let (unrelated_registry, _detail, unrelated_binding) = process_registry(
            &harness,
            std::slice::from_ref(&unrelated),
            ProductSessionId::new(),
            "run-unrelated-pages",
        )
        .await;
        let read = execute(
            &unrelated_registry,
            "knowledge_read_source",
            json!({"job_id":unrelated_binding.job_id,"source_id":unrelated.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let unrelated_pages = (0..201)
            .map(|index| {
                let mut page = page(&format!("aaa-unrelated-{index:03}"));
                page["links"] = json!(["target-page"]);
                page
            })
            .collect::<Vec<_>>();
        let applied = execute(
            &unrelated_registry,
            "knowledge_apply_source",
            json!({"job_id":unrelated_binding.job_id,"source_id":unrelated.source_id,"source_sha256":hash,"pages":unrelated_pages}),
        )
        .await
        .unwrap();
        assert_eq!(payload(&applied)["pages"].as_array().unwrap().len(), 201);
        assert_eq!(harness.store.list_pages(201).await.unwrap().len(), 201);
        assert_eq!(
            harness
                .store
                .adjacency("aaa-unrelated-000")
                .await
                .unwrap()
                .unresolved_outgoing[0]
                .target_key,
            "target-page"
        );

        let target = import(&harness, "target.txt", b"target".to_vec()).await;
        let (registry, _detail, binding) = process_registry(
            &harness,
            std::slice::from_ref(&target),
            ProductSessionId::new(),
            "run-target-page",
        )
        .await;
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":binding.job_id,"source_id":target.source_id}),
        )
        .await
        .unwrap();
        let hash = payload(&read)["source_sha256"]
            .as_str()
            .unwrap()
            .to_string();
        let applied = execute(
            &registry,
            "knowledge_apply_source",
            json!({"job_id":binding.job_id,"source_id":target.source_id,"source_sha256":hash,"pages":[page("target-page")]}),
        )
        .await
        .unwrap();
        let applied = payload(&applied);
        assert_eq!(applied["ok"], true);
        assert_eq!(applied["pages"].as_array().unwrap().len(), 1);
        assert_eq!(applied["pages"][0]["key"], "target-page");
        assert_eq!(applied["page_identities_partial"], false);
        assert!(applied["page_identity_error"].is_null());
        let lineage = harness
            .store
            .list_source_pages(&target.source_id, MAX_KNOWLEDGE_APPLY_PAGES + 1)
            .await
            .unwrap();
        assert_eq!(lineage.len(), 1);
        assert_eq!(applied["pages"][0]["page_id"], lineage[0].page_id);

        let first = execute(
            &registry,
            "knowledge_read_page",
            json!({"page_id":lineage[0].page_id}),
        )
        .await
        .unwrap();
        let first = payload(&first);
        assert_eq!(first["ok"], true);
        assert_eq!(first["backlinks"].as_array().unwrap().len(), 128);
        assert_eq!(first["backlinks_has_more"], true);
        let cursor = first["next_backlink"].as_str().unwrap().to_string();
        let second = execute(
            &registry,
            "knowledge_read_page",
            json!({"page_id":lineage[0].page_id,"backlinks_after":cursor}),
        )
        .await
        .unwrap();
        let second = payload(&second);
        assert_eq!(second["backlinks"].as_array().unwrap().len(), 73);
        assert_eq!(second["backlinks_has_more"], false);
        assert!(second["next_backlink"].is_null());
        let mut sources = first["backlinks"]
            .as_array()
            .unwrap()
            .iter()
            .chain(second["backlinks"].as_array().unwrap())
            .map(|link| link["source_key"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        sources.sort();
        sources.dedup();
        assert_eq!(sources.len(), 201);
    }

    #[tokio::test]
    async fn resolve_binds_an_unbound_resume_claim_without_rebinding_provenance() {
        let harness = harness().await;
        let source = import(&harness, "resume-binding.txt", b"resume binding".to_vec()).await;
        let (_registry, detail, binding) = process_registry(
            &harness,
            std::slice::from_ref(&source),
            ProductSessionId::new(),
            "run-before-resume",
        )
        .await;
        assert_eq!(
            harness
                .store
                .reconcile_attempt(&binding.job_id, &binding.attempt_id)
                .await
                .unwrap(),
            1
        );
        let claimed = harness
            .store
            .begin_processing_job_resume(&detail.job.job_id)
            .await
            .unwrap();
        assert_eq!(claimed.session_id, None);
        assert_eq!(claimed.run_id, None);

        let session = ProductSessionId::new();
        let resumed = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            session.clone(),
            "run-after-resume".to_string(),
            &detail.job.job_id,
        )
        .await
        .unwrap();
        assert_eq!(resumed.attempt_id, claimed.attempt_id);
        assert_eq!(resumed.manifest.len(), 1);
        assert_eq!(resumed.manifest[0].source_id, source.source_id);
        assert_eq!(resumed.manifest[0].source_revision, 1);
        assert_eq!(resumed.detail.job.job_id, detail.job.job_id);
        let persisted = harness
            .store
            .get_processing_job(&detail.job.job_id)
            .await
            .unwrap()
            .unwrap()
            .attempts
            .into_iter()
            .find(|attempt| attempt.attempt_id == claimed.attempt_id)
            .unwrap();
        assert_eq!(persisted.session_id.as_deref(), Some(session.as_str()));
        assert_eq!(persisted.run_id.as_deref(), Some("run-after-resume"));

        let wrong_session = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            ProductSessionId::new(),
            "run-after-resume".to_string(),
            &detail.job.job_id,
        )
        .await;
        assert!(wrong_session.is_err());
        let wrong_run = KnowledgeProcessBinding::resolve(
            harness.store.clone(),
            harness.root.clone(),
            harness.workspace_id.clone(),
            session,
            "different-run".to_string(),
            &detail.job.job_id,
        )
        .await;
        assert!(wrong_run.is_err());

        let mut registry = ToolRegistry::new();
        for tool in build_knowledge_tools(
            harness.store.clone(),
            harness.workspace_id.clone(),
            harness.root.clone(),
            Some(resumed.clone()),
        ) {
            registry.register(tool);
        }
        let read = execute(
            &registry,
            "knowledge_read_source",
            json!({"job_id":resumed.job_id,"source_id":source.source_id}),
        )
        .await
        .unwrap();
        assert_eq!(payload(&read)["ok"], true);
    }

    fn synthetic_pdf(content: Option<&str>) -> Vec<u8> {
        let content = content.unwrap_or("0.2 0.4 0.7 rg 72 650 300 100 re f");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>".to_string(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
        ];
        let mut pdf = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", index + 1, object).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f \n");
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        pdf
    }
}
