//! Local Wiki domain contracts and deterministic Markdown helpers.
//!
//! This module deliberately contains no storage or HTTP implementation. Page
//! identity is carried by `page_id` and `key`, never by a workspace path. Wiki
//! links contain only the target's stable key, so moving a page cannot rewrite
//! or change the identity of a link.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ulid::Ulid;
use utoipa::ToSchema;

/// Maximum UTF-8 bytes in a stable page key.
pub const MAX_WIKI_PAGE_KEY_BYTES: usize = 128;
/// Maximum UTF-8 bytes in a workspace-relative page or source path.
pub const MAX_WIKI_PATH_BYTES: usize = 1_024;
/// Maximum UTF-8 bytes in a normalized flat tag.
pub const MAX_WIKI_TAG_BYTES: usize = 64;
/// Maximum number of tags supplied for one page or one tag filter.
pub const MAX_WIKI_TAGS: usize = 32;
/// Maximum number of source IDs attached to one page.
pub const MAX_WIKI_PAGE_SOURCES: usize = 64;
/// Maximum number of outgoing links supplied by the Agent tool.
pub const MAX_WIKI_PAGE_LINKS: usize = 128;
/// Maximum number of flat metadata entries on a page.
pub const MAX_WIKI_PAGE_METADATA_KEYS: usize = 64;
/// Maximum UTF-8 bytes in a page title.
pub const MAX_WIKI_PAGE_TITLE_BYTES: usize = 256;
/// Maximum UTF-8 bytes in a page summary.
pub const MAX_WIKI_PAGE_SUMMARY_BYTES: usize = 2_048;
/// Maximum UTF-8 bytes in a semantic section name.
pub const MAX_WIKI_SECTION_BYTES: usize = 128;
/// Maximum UTF-8 bytes in a Markdown page body.
pub const MAX_WIKI_PAGE_BODY_BYTES: usize = 1_048_576;
/// Maximum UTF-8 bytes in a full-text search string.
pub const MAX_WIKI_SEARCH_QUERY_BYTES: usize = 512;
/// Maximum number of group or source filters in one search.
pub const MAX_WIKI_SEARCH_FILTERS: usize = 64;
/// Default search page size.
pub const DEFAULT_WIKI_SEARCH_LIMIT: u32 = 20;
/// Largest accepted search page size.
pub const MAX_WIKI_SEARCH_LIMIT: u32 = 100;

/// Stable error code for an invalid page key.
pub const WIKI_INVALID_PAGE_KEY: &str = "wiki_invalid_page_key";
/// Stable error code for a duplicate page key.
pub const WIKI_DUPLICATE_PAGE_KEY: &str = "wiki_duplicate_page_key";
/// Stable error code for an invalid page ID.
pub const WIKI_INVALID_PAGE_ID: &str = "wiki_invalid_page_id";
/// Stable error code for an unsafe or non-relative path.
pub const WIKI_INVALID_PATH: &str = "wiki_invalid_path";
/// Stable error code for an invalid flat tag.
pub const WIKI_INVALID_TAG: &str = "wiki_invalid_tag";
/// Stable error code for a collection exceeding its bound.
pub const WIKI_COUNT_EXCEEDED: &str = "wiki_count_exceeded";
/// Stable error code for an invalid Wiki link target.
pub const WIKI_INVALID_LINK_TARGET: &str = "wiki_invalid_link_target";
/// Stable error code for an invalid page text field.
pub const WIKI_INVALID_PAGE_FIELD: &str = "wiki_invalid_page_field";
/// Stable error code for invalid page metadata or provenance.
pub const WIKI_INVALID_PAGE_METADATA: &str = "wiki_invalid_page_metadata";
/// Stable error code for an invalid bounded search limit.
pub const WIKI_INVALID_SEARCH_LIMIT: &str = "wiki_invalid_search_limit";
/// Stable error code for an invalid search query.
pub const WIKI_INVALID_SEARCH_QUERY: &str = "wiki_invalid_search_query";
/// Stable error code for an invalid read-by-ID-or-path request.
pub const WIKI_INVALID_READ_REQUEST: &str = "wiki_invalid_read_request";
/// Stable error code for a link whose source ID and key name different pages.
pub const WIKI_LINK_SOURCE_MISMATCH: &str = "wiki_link_source_mismatch";

/// A stable machine-readable error code and a human-readable explanation.
///
/// The same shape can record extraction failures on source and job records.
/// Validation helpers return this type directly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiError {
    pub code: String,
    pub message: String,
}

impl WikiError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for WikiError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for WikiError {}

/// A named collection of sources in one workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiSourceGroup {
    pub workspace_id: String,
    pub group_name: String,
    pub display_name: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Where the source's authoritative bytes live.
///
/// Managed sources are backed by workspace-state storage; linked sources refer
/// to an external file under the workspace boundary. Raw-read behavior must not
/// treat a linked source's path as proof that managed bytes exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiSourceStorageKind {
    Managed,
    Linked,
}

/// The source's extracted representation, independent of its media container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiSourceFormat {
    Markdown,
    PlainText,
    Html,
    Json,
    Csv,
    Tsv,
    Pdf,
    Binary,
}

/// Broad source media kind used for extraction and presentation decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiSourceMediaKind {
    Document,
    Image,
    Audio,
    Video,
    Archive,
    Binary,
}

/// Lifecycle of a source and its extracted Wiki content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiSourceStatus {
    Pending,
    Extracting,
    Ready,
    NeedsAttention,
    Failed,
    Interrupted,
    Deleted,
}

/// Metadata and extraction progress for one workspace-local source.
///
/// `path` is workspace-relative and is display/provenance metadata, not page
/// identity. `current_*` describes the latest observed source revision;
/// `processed_*` describes the revision successfully or unsuccessfully handled
/// by the recorded parser. Neither is inferred from a page path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiSource {
    pub source_id: String,
    pub workspace_id: String,
    pub group_name: String,
    pub display_name: String,
    pub storage_kind: WikiSourceStorageKind,
    pub path: String,
    pub format: WikiSourceFormat,
    pub media_kind: WikiSourceMediaKind,
    /// Server-observed SHA-256, conventionally `sha256:` followed by hex.
    pub sha256: String,
    pub byte_size: u64,
    pub current_revision: u64,
    pub current_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_hash: Option<String>,
    pub status: WikiSourceStatus,
    pub parser: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_at: Option<DateTime<Utc>>,
}

/// Shared lifecycle for batch extraction jobs, their items, and their attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WikiJobStatus {
    Queued,
    Running,
    Done,
    Failed,
    Interrupted,
    Cancelled,
    Skipped,
}

impl WikiJobStatus {
    /// Whether no further work is expected for this state.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Interrupted | Self::Cancelled | Self::Skipped
        )
    }
}

/// One batch of source-extraction work in a workspace.
///
/// Runtime session/run provenance belongs to individual batch attempts, not to
/// the batch as a whole, because a resumed batch can have several attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiJob {
    pub job_id: String,
    pub workspace_id: String,
    pub status: WikiJobStatus,
    pub total_items: u64,
    pub finished_items: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// One source fingerprint pinned to a batch job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiJobItem {
    pub item_id: String,
    pub job_id: String,
    pub source_id: String,
    pub source_revision: u64,
    pub source_hash: String,
    pub status: WikiJobStatus,
    pub attempt_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// One execution or resume attempt for an entire batch job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiJobAttempt {
    pub attempt_id: String,
    pub job_id: String,
    pub attempt_number: u32,
    pub status: WikiJobStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
}

/// A batch job with all source items and batch-level execution attempts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiJobDetail {
    pub job: WikiJob,
    pub items: Vec<WikiJobItem>,
    pub attempts: Vec<WikiJobAttempt>,
}

/// A durable Wiki page.
///
/// Both `page_id` and `key` are stable across path moves. `key` is the public,
/// linkable identity; `page_id` is the opaque catalog identity. Tags are flat
/// strings, and `metadata` is deliberately string-valued so persistence and
/// rendering remain deterministic without a schema-specific JSON convention.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiPage {
    pub page_id: String,
    pub key: String,
    pub title: String,
    pub summary: String,
    pub path: String,
    pub body_markdown: String,
    pub tags: Vec<String>,
    pub source_ids: Vec<String>,
    pub metadata: BTreeMap<String, String>,
    pub section: String,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl WikiPage {
    /// Create a new page from validated Agent-tool content.
    ///
    /// Source IDs are supplied separately because provenance is server-owned,
    /// not asserted by the model. The opaque page ID is generated here and is
    /// never derived from the key or path.
    pub fn from_input(
        input: WikiPageInput,
        source_ids: Vec<String>,
        now: DateTime<Utc>,
    ) -> Result<Self, WikiError> {
        let input = input.normalized()?;
        let page = Self {
            page_id: new_wiki_page_id(),
            key: input.key,
            title: input.title,
            summary: input.summary,
            path: input.path,
            body_markdown: input.body,
            tags: input.tags,
            source_ids: normalize_page_sources(&source_ids)?,
            metadata: BTreeMap::new(),
            section: input.section,
            revision: 1,
            created_at: now,
            updated_at: now,
        };
        page.validate()?;
        Ok(page)
    }

    /// Validate page identity, path, content bounds, tags, and provenance.
    pub fn validate(&self) -> Result<(), WikiError> {
        validate_page_id(&self.page_id)?;
        validate_page_key(&self.key)?;
        validate_page_path(&self.path)?;
        validate_page_text("title", &self.title, MAX_WIKI_PAGE_TITLE_BYTES, false)?;
        validate_page_text("summary", &self.summary, MAX_WIKI_PAGE_SUMMARY_BYTES, true)?;
        validate_page_text("section", &self.section, MAX_WIKI_SECTION_BYTES, true)?;
        if self.body_markdown.len() > MAX_WIKI_PAGE_BODY_BYTES {
            return Err(WikiError::new(
                WIKI_INVALID_PAGE_FIELD,
                "page body exceeds its byte limit",
            ));
        }
        normalize_page_tags(&self.tags)?;
        normalize_page_sources(&self.source_ids)?;
        validate_bounded_count(
            "page metadata",
            self.metadata.len(),
            MAX_WIKI_PAGE_METADATA_KEYS,
        )?;
        for (key, value) in &self.metadata {
            if key.trim().is_empty()
                || key.len() > MAX_WIKI_PAGE_KEY_BYTES
                || key.chars().any(char::is_control)
                || value.len() > MAX_WIKI_PAGE_SUMMARY_BYTES
            {
                return Err(WikiError::new(
                    WIKI_INVALID_PAGE_METADATA,
                    "page metadata contains an invalid key or value",
                ));
            }
        }
        Ok(())
    }

    /// Move a page without changing either stable identity or any link target.
    pub fn move_to(
        &mut self,
        new_path: impl Into<String>,
        now: DateTime<Utc>,
    ) -> Result<(), WikiError> {
        let new_path = new_path.into();
        validate_page_path(&new_path)?;
        if self.path != new_path {
            self.path = new_path;
            self.revision = self.revision.saturating_add(1);
            self.updated_at = now;
        }
        Ok(())
    }
}

/// An outgoing link supplied by the Agent tool.
///
/// There is intentionally no target path field. Paths cannot become link
/// identity through this input contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WikiPageLinkInput {
    pub target_key: String,
}

impl WikiPageLinkInput {
    pub fn new(target_key: impl Into<String>) -> Result<Self, WikiError> {
        let target_key = target_key.into();
        validate_page_key(&target_key)
            .map_err(|error| WikiError::new(WIKI_INVALID_LINK_TARGET, error.message))?;
        Ok(Self { target_key })
    }
}

/// Agent-tool input for creating or replacing Wiki page content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WikiPageInput {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    pub path: String,
    pub body: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub outgoing_links: Vec<WikiPageLinkInput>,
}

impl WikiPageInput {
    /// Validate and canonicalize tags and outgoing links without changing the
    /// Markdown body. Tags and links are deduplicated and sorted.
    pub fn normalized(mut self) -> Result<Self, WikiError> {
        self.validate()?;
        self.title = self.title.trim().to_string();
        self.summary = self.summary.trim().to_string();
        self.section = self.section.trim().to_string();
        self.tags = normalize_page_tags(&self.tags)?;
        self.outgoing_links = normalize_outgoing_inputs(&self.outgoing_links)?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), WikiError> {
        validate_page_key(&self.key)?;
        validate_page_path(&self.path)?;
        validate_page_text("title", &self.title, MAX_WIKI_PAGE_TITLE_BYTES, false)?;
        validate_page_text("summary", &self.summary, MAX_WIKI_PAGE_SUMMARY_BYTES, true)?;
        validate_page_text("section", &self.section, MAX_WIKI_SECTION_BYTES, true)?;
        if self.body.len() > MAX_WIKI_PAGE_BODY_BYTES {
            return Err(WikiError::new(
                WIKI_INVALID_PAGE_FIELD,
                "page body exceeds its byte limit",
            ));
        }
        normalize_page_tags(&self.tags)?;
        normalize_outgoing_inputs(&self.outgoing_links)?;
        Ok(())
    }
}

/// A directed Wiki edge. Identity is `(source_key, target_key)`; `source_page_id`
/// is carried for catalog checks and backlink projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiLink {
    pub source_page_id: String,
    pub source_key: String,
    pub target_key: String,
}

impl WikiLink {
    pub fn try_new(source: &WikiPage, target_key: impl Into<String>) -> Result<Self, WikiError> {
        let link = Self {
            source_page_id: source.page_id.clone(),
            source_key: source.key.clone(),
            target_key: target_key.into(),
        };
        link.validate()?;
        Ok(link)
    }

    pub fn validate(&self) -> Result<(), WikiError> {
        validate_page_id(&self.source_page_id)?;
        validate_page_key(&self.source_key)?;
        validate_page_key(&self.target_key)
            .map_err(|error| WikiError::new(WIKI_INVALID_LINK_TARGET, error.message))?;
        Ok(())
    }
}

/// The incoming view of a [`WikiLink`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiBacklink {
    pub target_key: String,
    pub source_page_id: String,
    pub source_key: String,
}

/// Both directions of the local graph around one stable page key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiAdjacency {
    pub page_key: String,
    /// Resolved forward edges whose target pages exist.
    pub outgoing: Vec<WikiLink>,
    /// Whether resolved forward edges continue beyond this bounded page.
    #[serde(default)]
    pub outgoing_has_more: bool,
    /// Durable forward references whose target key has not arrived yet.
    #[serde(default)]
    pub unresolved_outgoing: Vec<WikiLink>,
    /// Whether unresolved forward references continue beyond this bounded page.
    #[serde(default)]
    pub unresolved_outgoing_has_more: bool,
    pub backlinks: Vec<WikiBacklink>,
    /// Whether incoming edges continue beyond this bounded page.
    #[serde(default)]
    pub backlinks_has_more: bool,
}

/// One page in semantic navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiNavigationEntry {
    pub page_id: String,
    pub key: String,
    pub title: String,
    pub summary: String,
    /// Current display location only; never used as navigation identity.
    pub path: String,
    pub tags: Vec<String>,
    pub section: String,
}

/// A deterministic semantic section containing page entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[non_exhaustive]
pub struct WikiNavigationSection {
    pub name: String,
    pub entries: Vec<WikiNavigationEntry>,
}

/// Bounded Wiki search parameters.
///
/// `tags_any` is an OR filter and `tags_all` is an AND filter. When both are
/// present both conditions must hold. Values within `group_names` and within
/// `source_ids` are OR filters; the group and source dimensions are ANDed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WikiSearchQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default)]
    pub tags_any: Vec<String>,
    #[serde(default)]
    pub tags_all: Vec<String>,
    #[serde(default)]
    pub group_names: Vec<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default = "default_wiki_search_limit")]
    pub limit: u32,
}

impl WikiSearchQuery {
    /// Validate the limit and canonicalize all flat filters.
    pub fn normalized(mut self) -> Result<Self, WikiError> {
        self.validate_limit()?;
        self.q = self
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_string);
        if let Some(q) = &self.q
            && (q.len() > MAX_WIKI_SEARCH_QUERY_BYTES || q.chars().any(char::is_control))
        {
            return Err(WikiError::new(
                WIKI_INVALID_SEARCH_QUERY,
                "full-text query is too long or contains control characters",
            ));
        }
        self.tags_any = normalize_page_tags(&self.tags_any)?;
        self.tags_all = normalize_page_tags(&self.tags_all)?;
        self.group_names = normalize_filter_values(
            "group filters",
            &self.group_names,
            MAX_WIKI_SEARCH_FILTERS,
            MAX_WIKI_PAGE_KEY_BYTES,
        )?;
        self.source_ids = normalize_filter_values(
            "source filters",
            &self.source_ids,
            MAX_WIKI_SEARCH_FILTERS,
            MAX_WIKI_PAGE_KEY_BYTES,
        )?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), WikiError> {
        self.clone().normalized().map(|_| ())
    }

    fn validate_limit(&self) -> Result<(), WikiError> {
        if self.limit == 0 || self.limit > MAX_WIKI_SEARCH_LIMIT {
            return Err(WikiError::new(
                WIKI_INVALID_SEARCH_LIMIT,
                format!("search limit must be in 1..={MAX_WIKI_SEARCH_LIMIT}"),
            ));
        }
        Ok(())
    }
}

impl Default for WikiSearchQuery {
    fn default() -> Self {
        Self {
            q: None,
            tags_any: Vec::new(),
            tags_all: Vec::new(),
            group_names: Vec::new(),
            source_ids: Vec::new(),
            limit: DEFAULT_WIKI_SEARCH_LIMIT,
        }
    }
}

/// Read exactly one page by opaque ID or by its current workspace-relative path.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct WikiReadRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl WikiReadRequest {
    pub fn validate(&self) -> Result<(), WikiError> {
        match (&self.page_id, &self.path) {
            (Some(page_id), None) => validate_page_id(page_id),
            (None, Some(path)) => validate_page_path(path),
            (Some(_), Some(_)) => Err(WikiError::new(
                WIKI_INVALID_READ_REQUEST,
                "provide exactly one of page_id or path, not both",
            )),
            (None, None) => Err(WikiError::new(
                WIKI_INVALID_READ_REQUEST,
                "provide exactly one of page_id or path",
            )),
        }
    }
}

/// Generate an opaque page ID. The page key remains the stable link identity.
pub fn new_wiki_page_id() -> String {
    Ulid::new().to_string()
}

/// Compute the repository-standard SHA-256 text form for source metadata.
pub fn wiki_sha256(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// Reject counts above an explicit domain bound.
pub fn validate_bounded_count(
    field: &'static str,
    actual: usize,
    maximum: usize,
) -> Result<(), WikiError> {
    if actual > maximum {
        return Err(WikiError::new(
            WIKI_COUNT_EXCEEDED,
            format!("{field} count {actual} exceeds maximum {maximum}"),
        ));
    }
    Ok(())
}

/// Validate a stable, lower-case page key.
///
/// Keys are slash-separated slug segments. Each segment starts and ends with an
/// ASCII letter or digit and may contain `-`, `_`, or `.` internally. This keeps
/// keys readable while excluding traversal, link delimiters, whitespace, and
/// ambiguous case variants.
pub fn validate_page_key(key: &str) -> Result<(), WikiError> {
    if key.is_empty() || key.len() > MAX_WIKI_PAGE_KEY_BYTES || key != key.trim() {
        return Err(invalid_page_key());
    }
    for segment in key.split('/') {
        let bytes = segment.as_bytes();
        let valid_edges = bytes.first().is_some_and(u8::is_ascii_alphanumeric)
            && bytes.last().is_some_and(u8::is_ascii_alphanumeric);
        if !valid_edges
            || !bytes.iter().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(*byte, b'-' | b'_' | b'.')
            })
        {
            return Err(invalid_page_key());
        }
    }
    Ok(())
}

/// Reject duplicate or invalid keys before inserting a page set.
pub fn validate_unique_page_keys<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), WikiError> {
    let mut seen = BTreeSet::new();
    for key in keys {
        validate_page_key(key)?;
        if !seen.insert(key) {
            return Err(WikiError::new(
                WIKI_DUPLICATE_PAGE_KEY,
                format!("duplicate page key: {key}"),
            ));
        }
    }
    Ok(())
}

/// Validate an opaque page ID without deriving any meaning from it.
pub fn validate_page_id(page_id: &str) -> Result<(), WikiError> {
    if page_id.is_empty()
        || page_id.len() > MAX_WIKI_PAGE_KEY_BYTES
        || !page_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(WikiError::new(
            WIKI_INVALID_PAGE_ID,
            "page ID must contain only ASCII letters, digits, '-' or '_'",
        ));
    }
    Ok(())
}

/// Validate a portable, workspace-relative page path.
pub fn validate_page_path(path: &str) -> Result<(), WikiError> {
    validate_workspace_relative_path(path)
}

/// Validate a portable, workspace-relative source or page path.
///
/// Backslashes and colons are rejected on every platform so a value accepted on
/// Unix cannot become an absolute path, traversal, drive path, or alternate
/// data stream when the same workspace is opened on Windows.
pub fn validate_workspace_relative_path(path: &str) -> Result<(), WikiError> {
    let windows_drive = path.as_bytes().get(1).is_some_and(|byte| *byte == b':')
        && path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    if path.is_empty()
        || path.len() > MAX_WIKI_PATH_BYTES
        || path != path.trim()
        || path.chars().any(char::is_control)
        || path.contains(['\\', ':'])
        || path.starts_with('/')
        || windows_drive
        || Path::new(path).is_absolute()
    {
        return Err(invalid_path());
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(invalid_path());
    }
    Ok(())
}

/// Normalize flat tags as trimmed lowercase labels, deduplicated and sorted.
pub fn normalize_page_tags(tags: &[String]) -> Result<Vec<String>, WikiError> {
    validate_bounded_count("page tags", tags.len(), MAX_WIKI_TAGS)?;
    let mut normalized = BTreeSet::new();
    for raw in tags {
        if raw.chars().any(char::is_control) {
            return Err(WikiError::new(
                WIKI_INVALID_TAG,
                "tag contains a control character",
            ));
        }
        let tag = raw.trim().to_lowercase();
        if tag.is_empty() || tag.len() > MAX_WIKI_TAG_BYTES {
            return Err(WikiError::new(
                WIKI_INVALID_TAG,
                "tag is empty or exceeds its byte limit",
            ));
        }
        normalized.insert(tag);
    }
    Ok(normalized.into_iter().collect())
}

/// Parse exactly `[[wiki:<key>]]` and return its stable target key.
///
/// Aliases, paths, surrounding text, and malformed delimiters are not silently
/// repaired. Renderers and parsers therefore agree on one unambiguous syntax.
pub fn parse_wiki_link_target(target: &str) -> Result<String, WikiError> {
    let Some(key) = target
        .strip_prefix("[[wiki:")
        .and_then(|value| value.strip_suffix("]]"))
    else {
        return Err(invalid_link_target());
    };
    validate_page_key(key).map_err(|_| invalid_link_target())?;
    Ok(key.to_string())
}

/// Render a Wiki link using only a stable target key.
pub fn render_wiki_link(target_key: &str) -> Result<String, WikiError> {
    validate_page_key(target_key).map_err(|_| invalid_link_target())?;
    Ok(format!("[[wiki:{target_key}]]"))
}

/// Build deterministic outgoing and incoming adjacency over supplied links.
///
/// All supplied links are validated, including links not incident to `page_key`.
/// Repeated edges collapse in the adjacency view; the original slice is not
/// mutated. Sorting is stable by stable IDs and keys, never by page paths.
pub fn build_wiki_adjacency(
    page_key: &str,
    links: &[WikiLink],
) -> Result<WikiAdjacency, WikiError> {
    validate_page_key(page_key)?;
    for link in links {
        link.validate()?;
    }
    let mut outgoing: Vec<WikiLink> = links
        .iter()
        .filter(|link| link.source_key == page_key)
        .cloned()
        .collect();
    outgoing.sort_by(|left, right| {
        left.target_key
            .cmp(&right.target_key)
            .then(left.source_page_id.cmp(&right.source_page_id))
    });
    outgoing.dedup();

    let mut backlinks: Vec<WikiBacklink> = links
        .iter()
        .filter(|link| link.target_key == page_key)
        .map(|link| WikiBacklink {
            target_key: link.target_key.clone(),
            source_page_id: link.source_page_id.clone(),
            source_key: link.source_key.clone(),
        })
        .collect();
    backlinks.sort_by(|left, right| {
        left.source_key
            .cmp(&right.source_key)
            .then(left.source_page_id.cmp(&right.source_page_id))
    });
    backlinks.dedup();

    Ok(WikiAdjacency {
        page_key: page_key.to_string(),
        outgoing,
        outgoing_has_more: false,
        // This pure helper has no page catalog; the store separates unresolved
        // forward references when it can check target existence.
        unresolved_outgoing: Vec::new(),
        unresolved_outgoing_has_more: false,
        backlinks,
        backlinks_has_more: false,
    })
}

/// Build path-independent semantic navigation, sorted by section and title.
pub fn build_wiki_navigation(pages: &[WikiPage]) -> Result<Vec<WikiNavigationSection>, WikiError> {
    for page in pages {
        page.validate()?;
    }
    validate_unique_page_keys(pages.iter().map(|page| page.key.as_str()))?;

    let mut entries = pages
        .iter()
        .map(|page| {
            Ok(WikiNavigationEntry {
                page_id: page.page_id.clone(),
                key: page.key.clone(),
                title: page.title.clone(),
                summary: page.summary.clone(),
                path: page.path.clone(),
                tags: normalize_page_tags(&page.tags)?,
                section: section_name(&page.section).to_string(),
            })
        })
        .collect::<Result<Vec<_>, WikiError>>()?;
    entries.sort_by(|left, right| {
        left.section
            .cmp(&right.section)
            .then(left.title.to_lowercase().cmp(&right.title.to_lowercase()))
            .then(left.key.cmp(&right.key))
    });

    let mut grouped: BTreeMap<String, Vec<WikiNavigationEntry>> = BTreeMap::new();
    for entry in entries {
        grouped
            .entry(entry.section.clone())
            .or_default()
            .push(entry);
    }
    Ok(grouped
        .into_iter()
        .map(|(name, entries)| WikiNavigationSection { name, entries })
        .collect())
}

/// Render a transparent Markdown document with YAML-compatible frontmatter.
///
/// Frontmatter scalar values and arrays are JSON-encoded, which is valid YAML
/// 1.2 and prevents quotes, newlines, or a `---` line in metadata from opening
/// a new field or document. The body is copied verbatim. Outgoing links are
/// projected into a deterministic `## Links` section using stable keys only.
pub fn render_wiki_page(page: &WikiPage, links: &[WikiLink]) -> Result<String, WikiError> {
    page.validate()?;
    for link in links {
        link.validate()?;
    }

    let tags = normalize_page_tags(&page.tags)?;
    let sources = normalize_page_sources(&page.source_ids)?;
    let mut output = String::new();
    output.push_str("---\n");
    push_frontmatter_field(&mut output, "id", &page.page_id);
    push_frontmatter_field(&mut output, "key", &page.key);
    push_frontmatter_field(&mut output, "title", &page.title);
    push_frontmatter_field(&mut output, "summary", &page.summary);
    push_frontmatter_field(&mut output, "path", &page.path);
    push_frontmatter_field(&mut output, "section", &page.section);
    output.push_str("tags: ");
    output.push_str(&frontmatter_json(&tags));
    output.push('\n');
    output.push_str("sources: ");
    output.push_str(&frontmatter_json(&sources));
    output.push_str("\n---\n\n");
    output.push_str(&page.body_markdown);

    let mut outgoing: Vec<&WikiLink> = links
        .iter()
        .filter(|link| link.source_key == page.key)
        .collect();
    outgoing.sort_by(|left, right| left.target_key.cmp(&right.target_key));
    outgoing.dedup_by(|left, right| left.target_key == right.target_key);
    if !outgoing.is_empty() {
        if !page.body_markdown.ends_with('\n') {
            output.push('\n');
        }
        output.push_str("\n## Links\n\n");
        for link in outgoing {
            if link.source_page_id != page.page_id {
                return Err(WikiError::new(
                    WIKI_LINK_SOURCE_MISMATCH,
                    "link source page ID does not match its source key",
                ));
            }
            output.push_str("- ");
            output.push_str(&render_wiki_link(&link.target_key)?);
            output.push('\n');
        }
    }
    Ok(output)
}

/// Render a stable semantic `INDEX.md` grouped by section and then flat tag.
///
/// A multi-tag page appears once under each of its tags. Entries link by stable
/// key and include title, opaque page ID, and summary. Current paths are omitted
/// from the rendered index, so moving a page leaves the index unchanged.
pub fn render_wiki_index(pages: &[WikiPage]) -> Result<String, WikiError> {
    let sections = build_wiki_navigation(pages)?;
    let mut output = String::from("# Wiki Index\n");
    for section in sections {
        output.push_str("\n## ");
        output.push_str(&markdown_inline(&section.name));
        output.push('\n');

        let mut by_tag: BTreeMap<String, Vec<&WikiNavigationEntry>> = BTreeMap::new();
        for entry in &section.entries {
            if entry.tags.is_empty() {
                by_tag
                    .entry("Untagged".to_string())
                    .or_default()
                    .push(entry);
            } else {
                for tag in &entry.tags {
                    by_tag.entry(tag.clone()).or_default().push(entry);
                }
            }
        }
        for (tag, entries) in by_tag {
            output.push_str("\n### ");
            output.push_str(&markdown_inline(&tag));
            output.push_str("\n\n");
            for entry in entries {
                output.push_str("- ");
                output.push_str(&render_wiki_link(&entry.key)?);
                output.push_str(" — ");
                output.push_str(&markdown_inline(&entry.title));
                output.push_str(" (page ID: `");
                output.push_str(&entry.page_id);
                output.push_str("`)");
                if !entry.summary.is_empty() {
                    output.push_str(" — ");
                    output.push_str(&markdown_inline(&entry.summary));
                }
                output.push('\n');
            }
        }
    }
    Ok(output)
}

fn default_wiki_search_limit() -> u32 {
    DEFAULT_WIKI_SEARCH_LIMIT
}

fn invalid_page_key() -> WikiError {
    WikiError::new(
        WIKI_INVALID_PAGE_KEY,
        "page key must be lower-case slash-separated slug segments",
    )
}

fn invalid_path() -> WikiError {
    WikiError::new(
        WIKI_INVALID_PATH,
        "path must be a normalized, portable workspace-relative path",
    )
}

fn invalid_link_target() -> WikiError {
    WikiError::new(
        WIKI_INVALID_LINK_TARGET,
        "Wiki link target must have the exact form [[wiki:<key>]]",
    )
}

fn validate_page_text(
    field: &'static str,
    value: &str,
    maximum: usize,
    allow_empty: bool,
) -> Result<(), WikiError> {
    if (!allow_empty && value.trim().is_empty())
        || value.len() > maximum
        || value.chars().any(char::is_control)
    {
        return Err(WikiError::new(
            WIKI_INVALID_PAGE_FIELD,
            format!("page {field} is empty, too long, or contains control characters"),
        ));
    }
    Ok(())
}

fn normalize_page_sources(source_ids: &[String]) -> Result<Vec<String>, WikiError> {
    validate_bounded_count("page sources", source_ids.len(), MAX_WIKI_PAGE_SOURCES)?;
    normalize_filter_values(
        "page sources",
        source_ids,
        MAX_WIKI_PAGE_SOURCES,
        MAX_WIKI_PAGE_KEY_BYTES,
    )
    .map_err(|error| WikiError::new(WIKI_INVALID_PAGE_METADATA, error.message))
}

fn normalize_filter_values(
    field: &'static str,
    values: &[String],
    maximum_count: usize,
    maximum_bytes: usize,
) -> Result<Vec<String>, WikiError> {
    validate_bounded_count(field, values.len(), maximum_count)?;
    let mut normalized = BTreeSet::new();
    for raw in values {
        let value = raw.trim();
        if value.is_empty() || value.len() > maximum_bytes || value.chars().any(char::is_control) {
            return Err(WikiError::new(
                WIKI_INVALID_PAGE_METADATA,
                format!("{field} contains an empty, oversized, or invalid value"),
            ));
        }
        normalized.insert(value.to_string());
    }
    Ok(normalized.into_iter().collect())
}

fn normalize_outgoing_inputs(
    links: &[WikiPageLinkInput],
) -> Result<Vec<WikiPageLinkInput>, WikiError> {
    validate_bounded_count("outgoing links", links.len(), MAX_WIKI_PAGE_LINKS)?;
    let mut targets = BTreeSet::new();
    for link in links {
        validate_page_key(&link.target_key)
            .map_err(|error| WikiError::new(WIKI_INVALID_LINK_TARGET, error.message))?;
        targets.insert(link.target_key.clone());
    }
    Ok(targets
        .into_iter()
        .map(|target_key| WikiPageLinkInput { target_key })
        .collect())
}

fn section_name(section: &str) -> &str {
    let section = section.trim();
    if section.is_empty() {
        "General"
    } else {
        section
    }
}

fn push_frontmatter_field(output: &mut String, name: &str, value: &str) {
    output.push_str(name);
    output.push_str(": ");
    output.push_str(&frontmatter_json(value));
    output.push('\n');
}

fn frontmatter_json<T: Serialize + ?Sized>(value: &T) -> String {
    // Serializing strings and string arrays to JSON is infallible. Keep the
    // fallback explicit rather than exposing an unwrap in production code.
    let encoded = serde_json::to_string(value)
        .expect("serializing frontmatter strings and string arrays cannot fail");
    encoded
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn markdown_inline(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '\n' | '\r' | '\u{2028}' | '\u{2029}' => output.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|' => {
                output.push('\\');
                output.push(character);
            }
            _ => output.push(character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timestamp() -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000, 0).expect("the fixed test timestamp is valid")
    }

    fn page(key: &str, title: &str, section: &str, tags: &[&str]) -> WikiPage {
        WikiPage {
            page_id: format!("{key}-id"),
            key: key.to_string(),
            title: title.to_string(),
            summary: format!("{title} summary"),
            path: format!("{key}.md"),
            body_markdown: format!("# {title}\n\nBody for {key}.\n"),
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            source_ids: vec!["source-a".to_string()],
            metadata: BTreeMap::new(),
            section: section.to_string(),
            revision: 1,
            created_at: timestamp(),
            updated_at: timestamp(),
        }
    }

    #[test]
    fn jobs_are_batches_with_fingerprinted_items_and_batch_attempts() {
        let detail: WikiJobDetail = serde_json::from_value(serde_json::json!({
            "job": {
                "job_id": "job-1",
                "workspace_id": "workspace-1",
                "status": "cancelled",
                "total_items": 1,
                "finished_items": 0,
                "created_at": "2023-11-14T22:13:20Z",
                "updated_at": "2023-11-14T22:13:20Z"
            },
            "items": [{
                "item_id": "item-1",
                "job_id": "job-1",
                "source_id": "source-1",
                "source_revision": 7,
                "source_hash": "sha256:abc",
                "status": "interrupted",
                "attempt_count": 1,
                "created_at": "2023-11-14T22:13:20Z",
                "updated_at": "2023-11-14T22:13:20Z"
            }],
            "attempts": [{
                "attempt_id": "attempt-1",
                "job_id": "job-1",
                "attempt_number": 1,
                "status": "cancelled",
                "session_id": "session-1",
                "run_id": "run-1",
                "created_at": "2023-11-14T22:13:20Z"
            }]
        }))
        .expect("valid batch detail");

        assert!(detail.job.status.is_terminal());
        assert!(WikiJobStatus::Cancelled.is_terminal());
        assert!(!WikiJobStatus::Running.is_terminal());
        assert_eq!(detail.items[0].source_revision, 7);
        assert_eq!(detail.items[0].source_hash, "sha256:abc");
        assert_eq!(detail.attempts[0].session_id.as_deref(), Some("session-1"));
        assert_eq!(detail.attempts[0].run_id.as_deref(), Some("run-1"));

        let value = serde_json::to_value(&detail).expect("serialize batch detail");
        assert!(value["job"].get("source_id").is_none());
        assert!(value["job"].get("session_id").is_none());
        assert!(value["items"][0].get("session_id").is_none());
        assert!(value["attempts"][0].get("item_id").is_none());
        assert!(value["attempts"][0].get("source_id").is_none());
        assert!(value["attempts"][0].get("parser").is_none());
    }

    #[test]
    fn move_preserves_page_identity_links_and_index() {
        let alpha = page("alpha", "Alpha", "Guide", &["rust"]);
        let beta = page("beta", "Beta", "Guide", &["rust"]);
        let link = WikiLink::try_new(&alpha, "beta").expect("valid stable link");
        let before =
            render_wiki_page(&alpha, std::slice::from_ref(&link)).expect("render before move");
        let index_before = render_wiki_index(&[alpha.clone(), beta.clone()]).expect("index");

        let mut moved = alpha.clone();
        moved
            .move_to("archive/alpha.md", timestamp())
            .expect("safe move");
        assert_eq!(moved.page_id, alpha.page_id);
        assert_eq!(moved.key, alpha.key);
        assert_eq!(moved.revision, alpha.revision + 1);
        assert_eq!(link.target_key, "beta");

        let after =
            render_wiki_page(&moved, std::slice::from_ref(&link)).expect("render after move");
        let links_before: Vec<&str> = before
            .lines()
            .filter(|line| line.starts_with("- [[wiki:"))
            .collect();
        let links_after: Vec<&str> = after
            .lines()
            .filter(|line| line.starts_with("- [[wiki:"))
            .collect();
        assert_eq!(links_after, links_before);
        assert_eq!(
            render_wiki_index(&[moved.clone(), beta.clone()]).expect("index after move"),
            index_before
        );

        let outgoing =
            build_wiki_adjacency("alpha", std::slice::from_ref(&link)).expect("outgoing");
        assert_eq!(outgoing.outgoing, vec![link.clone()]);
        assert!(!outgoing.outgoing_has_more);
        assert!(outgoing.unresolved_outgoing.is_empty());
        assert!(!outgoing.unresolved_outgoing_has_more);
        assert!(outgoing.backlinks.is_empty());
        assert!(!outgoing.backlinks_has_more);
        let incoming = build_wiki_adjacency("beta", &[link]).expect("backlink");
        assert!(incoming.outgoing.is_empty());
        assert!(!incoming.backlinks_has_more);
        assert_eq!(incoming.backlinks[0].source_key, "alpha");
        assert_eq!(incoming.backlinks[0].source_page_id, alpha.page_id);
    }

    #[test]
    fn duplicate_and_invalid_keys_are_rejected() {
        let duplicate = validate_unique_page_keys(["alpha", "guide/beta", "alpha"])
            .expect_err("duplicate key must fail");
        assert_eq!(duplicate.code, WIKI_DUPLICATE_PAGE_KEY);

        for key in [
            "",
            "Alpha",
            "bad key",
            "../alpha",
            "alpha//beta",
            "alpha/",
            "/alpha",
            "alpha/.",
            "alpha/beta-",
            "alpha]",
        ] {
            assert!(
                validate_page_key(key).is_err(),
                "invalid key was accepted: {key:?}"
            );
        }
        assert!(validate_page_key("guide/getting-started.v2").is_ok());

        let pages = vec![
            page("same", "One", "Guide", &[]),
            page("same", "Two", "Guide", &[]),
        ];
        assert_eq!(
            build_wiki_navigation(&pages)
                .expect_err("duplicate pages must fail")
                .code,
            WIKI_DUPLICATE_PAGE_KEY
        );
    }

    #[test]
    fn paths_reject_traversal_absolute_and_platform_specific_forms() {
        for path in [
            "",
            "../secret.md",
            "docs/../../secret.md",
            "docs/./page.md",
            "docs//page.md",
            "/absolute/page.md",
            "C:/absolute/page.md",
            "C:relative/page.md",
            "C:\\absolute\\page.md",
            "\\\\server\\share\\page.md",
            "docs\\..\\secret.md",
            "docs/page.md:stream",
            " docs/page.md",
            "docs/page.md\n",
        ] {
            assert!(
                validate_page_path(path).is_err(),
                "unsafe path was accepted: {path:?}"
            );
        }
        assert!(validate_page_path("docs/getting-started.md").is_ok());

        assert!(
            WikiReadRequest {
                page_id: Some("page-id".to_string()),
                path: None,
            }
            .validate()
            .is_ok()
        );
        assert!(
            WikiReadRequest {
                page_id: Some("page-id".to_string()),
                path: Some("docs/page.md".to_string()),
            }
            .validate()
            .is_err()
        );
        assert_eq!(
            WikiReadRequest::default()
                .validate()
                .expect_err("empty read")
                .code,
            WIKI_INVALID_READ_REQUEST
        );
    }

    #[test]
    fn tags_are_trimmed_lowercased_deduplicated_and_sorted() {
        let tags = vec![
            " Rust ".to_string(),
            "alpha".to_string(),
            "RUST".to_string(),
            "Two Words".to_string(),
            "alpha".to_string(),
        ];
        assert_eq!(
            normalize_page_tags(&tags).expect("valid tags"),
            vec!["alpha", "rust", "two words"]
        );
        assert!(normalize_page_tags(&[" ".to_string()]).is_err());
        assert!(normalize_page_tags(&["bad\ntag".to_string()]).is_err());
        assert!(normalize_page_tags(&["x".repeat(MAX_WIKI_TAG_BYTES + 1)]).is_err());
        assert_eq!(
            normalize_page_tags(&vec!["tag".to_string(); MAX_WIKI_TAGS + 1])
                .expect_err("too many raw tags")
                .code,
            WIKI_COUNT_EXCEEDED
        );
    }

    #[test]
    fn malformed_link_targets_are_rejected() {
        for target in [
            "",
            "beta",
            "[[wiki:]]",
            "[[wiki:../secret]]",
            "[[wiki:docs//page]]",
            "[[wiki:beta|Beta]]",
            "[[wiki:Beta]]",
            "[[wiki:beta]] trailing",
            " [[wiki:beta]]",
            "[[wiki:beta]",
            "[[wiki:beta\n]]",
        ] {
            assert!(
                parse_wiki_link_target(target).is_err(),
                "malformed target was accepted: {target:?}"
            );
        }
        let rendered = render_wiki_link("guide/beta").expect("valid target");
        assert_eq!(rendered, "[[wiki:guide/beta]]");
        assert_eq!(
            parse_wiki_link_target(&rendered).expect("round trip"),
            "guide/beta"
        );
        assert!(WikiPageLinkInput::new("../beta").is_err());
    }

    #[test]
    fn search_is_bounded_and_filters_are_canonical() {
        let query = WikiSearchQuery {
            q: Some("  Rust wiki  ".to_string()),
            tags_any: vec![" Rust ".to_string(), "RUST".to_string()],
            tags_all: vec!["Local".to_string()],
            group_names: vec![" docs ".to_string(), "docs".to_string()],
            source_ids: vec!["source-b".to_string(), "source-a".to_string()],
            limit: MAX_WIKI_SEARCH_LIMIT,
        }
        .normalized()
        .expect("valid bounded search");
        assert_eq!(query.q.as_deref(), Some("Rust wiki"));
        assert_eq!(query.tags_any, vec!["rust"]);
        assert_eq!(query.tags_all, vec!["local"]);
        assert_eq!(query.group_names, vec!["docs"]);
        assert_eq!(query.source_ids, vec!["source-a", "source-b"]);
        assert_eq!(query.limit, MAX_WIKI_SEARCH_LIMIT);
        assert_eq!(WikiSearchQuery::default().limit, DEFAULT_WIKI_SEARCH_LIMIT);

        for limit in [0, MAX_WIKI_SEARCH_LIMIT + 1, u32::MAX] {
            assert_eq!(
                WikiSearchQuery {
                    limit,
                    ..WikiSearchQuery::default()
                }
                .validate()
                .expect_err("unbounded search")
                .code,
                WIKI_INVALID_SEARCH_LIMIT
            );
        }
        assert_eq!(
            WikiSearchQuery {
                source_ids: vec!["source".to_string(); MAX_WIKI_SEARCH_FILTERS + 1],
                ..WikiSearchQuery::default()
            }
            .validate()
            .expect_err("too many filters")
            .code,
            WIKI_COUNT_EXCEEDED
        );
    }

    #[test]
    fn frontmatter_cannot_be_injected_by_metadata() {
        let mut page = page("alpha", "Alpha", "Guide", &["rust"]);
        page.title = "A \"quoted\" title \u{2028}---\u{2029}injected: yes".to_string();
        page.source_ids = vec!["source-\"-1".to_string()];
        let rendered = render_wiki_page(&page, &[]).expect("safe frontmatter encoding");
        let frontmatter = rendered.split("---\n\n").next().expect("frontmatter");
        assert_eq!(frontmatter.lines().filter(|line| *line == "---").count(), 1);
        assert!(!rendered.contains('\u{2028}'));
        assert!(!rendered.contains('\u{2029}'));
        assert!(rendered.contains("\\u2028---\\u2029injected: yes"));
        assert!(rendered.contains("title: \"A \\\"quoted\\\" title"));
        assert!(rendered.contains("sources: [\"source-\\\"-1\"]"));

        page.title = "good\n---\nowned: true".to_string();
        assert_eq!(
            render_wiki_page(&page, &[])
                .expect_err("multiline title must be refused")
                .code,
            WIKI_INVALID_PAGE_FIELD
        );
        page.title = "Safe".to_string();
        page.source_ids = vec!["source\n---\nowned: true".to_string()];
        assert_eq!(
            render_wiki_page(&page, &[])
                .expect_err("multiline source ID must be refused")
                .code,
            WIKI_INVALID_PAGE_METADATA
        );
    }

    #[test]
    fn index_output_is_stable_and_semantic() {
        let alpha = page("alpha", "Alpha", "Guide", &["alpha"]);
        let beta = page("beta", "Beta", "Guide", &["zeta", "alpha"]);
        let gamma = page("gamma", "Gamma", "Reference", &[]);
        let expected = concat!(
            "# Wiki Index\n",
            "\n## Guide\n",
            "\n### alpha\n",
            "\n",
            "- [[wiki:alpha]] — Alpha (page ID: `alpha-id`) — Alpha summary\n",
            "- [[wiki:beta]] — Beta (page ID: `beta-id`) — Beta summary\n",
            "\n### zeta\n",
            "\n",
            "- [[wiki:beta]] — Beta (page ID: `beta-id`) — Beta summary\n",
            "\n## Reference\n",
            "\n### Untagged\n",
            "\n",
            "- [[wiki:gamma]] — Gamma (page ID: `gamma-id`) — Gamma summary\n",
        );
        let forward =
            render_wiki_index(&[alpha.clone(), beta.clone(), gamma.clone()]).expect("stable index");
        let reverse = render_wiki_index(&[gamma, beta, alpha]).expect("stable reversed index");
        assert_eq!(forward, expected);
        assert_eq!(reverse, expected);
    }

    #[test]
    fn tool_input_normalizes_and_links_only_by_key() {
        let input = WikiPageInput {
            key: "alpha".to_string(),
            title: "  Alpha  ".to_string(),
            summary: "  A local page.  ".to_string(),
            path: "docs/alpha.md".to_string(),
            body: "Body\n".to_string(),
            tags: vec![" Rust ".to_string(), "RUST".to_string()],
            section: " Guide ".to_string(),
            outgoing_links: vec![
                WikiPageLinkInput::new("beta").expect("beta link"),
                WikiPageLinkInput::new("beta").expect("duplicate beta link"),
            ],
        };
        let normalized = input.clone().normalized().expect("valid tool input");
        assert_eq!(normalized.title, "Alpha");
        assert_eq!(normalized.summary, "A local page.");
        assert_eq!(normalized.section, "Guide");
        assert_eq!(normalized.tags, vec!["rust"]);
        assert_eq!(normalized.outgoing_links.len(), 1);

        let page = WikiPage::from_input(normalized, vec!["source-a".to_string()], timestamp())
            .expect("page from tool input");
        assert!(Ulid::from_string(&page.page_id).is_ok());
        let link = WikiLink::try_new(&page, "beta").expect("stable link");
        let rendered = render_wiki_page(&page, &[link]).expect("render tool page");
        assert!(rendered.contains("Body\n"));
        assert!(rendered.contains("- [[wiki:beta]]\n"));

        let path_link = serde_json::json!({"target_path": "docs/beta.md"});
        assert!(serde_json::from_value::<WikiPageLinkInput>(path_link).is_err());
        let serialized = serde_json::to_value(&input.outgoing_links[0]).expect("link JSON");
        assert_eq!(serialized, serde_json::json!({"target_key": "beta"}));
    }

    #[test]
    fn adjacency_defaults_unresolved_forward_references() {
        let adjacency: WikiAdjacency = serde_json::from_value(serde_json::json!({
            "page_key": "alpha",
            "outgoing": [],
            "backlinks": []
        }))
        .expect("legacy adjacency without unresolved edges or truncation markers");
        assert!(adjacency.unresolved_outgoing.is_empty());
        assert!(!adjacency.outgoing_has_more);
        assert!(!adjacency.unresolved_outgoing_has_more);
        assert!(!adjacency.backlinks_has_more);
    }

    #[test]
    fn source_storage_and_tabular_formats_have_stable_names() {
        assert_eq!(
            serde_json::to_value(WikiSourceStorageKind::Managed).expect("managed JSON"),
            serde_json::json!("managed")
        );
        assert_eq!(
            serde_json::to_value(WikiSourceStorageKind::Linked).expect("linked JSON"),
            serde_json::json!("linked")
        );
        assert_eq!(
            serde_json::to_value(WikiSourceFormat::Csv).expect("CSV JSON"),
            serde_json::json!("csv")
        );
        assert_eq!(
            serde_json::to_value(WikiSourceFormat::Tsv).expect("TSV JSON"),
            serde_json::json!("tsv")
        );
    }

    #[test]
    fn source_digest_uses_the_standard_prefixed_form() {
        assert_eq!(
            wiki_sha256(b"wiki"),
            "sha256:12a435ec8454c6d1c90a1d92812b09af11bee711fbe524d56a8f26ea7c5ccee8"
        );
    }
}
