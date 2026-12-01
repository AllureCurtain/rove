//! Memory tools routed through runtime-owned workspace and admission boundaries.

use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;

use crate::runtime_context::runtime_tool_services;
use rove_core::ToolDescriptor;
use rove_core::{Tool, ToolContext, ToolError, ToolOutput};
use rove_state::memory::admission::{MemorySourceKind, MemoryStatus};
use rove_state::memory::durable::{
    MemoryScope, MemoryType, RecallOptions, ScopeVisibility, parse_frontmatter,
    recall_with_candidates_from_dir_sync,
};
use rove_state::memory::evidence::{MAX_EVIDENCE_LINKS, MemoryEvidenceInput};
use rove_state::memory::management::ManagedMemoryTopicWrite;
use rove_state::memory::management::{
    PRODUCT_MEMORY_CONTENT_LIMIT_BYTES, checked_topic_file, is_valid_memory_topic_slug,
    management_guard, persist_topic_document, recover_interrupted_index_replacement,
    recover_interrupted_topic_replacements, write_memory_index_unlocked,
};
use rove_state::memory::store::{self, MemoryStore};
use rove_state::state::session_evidence::SessionEvidenceSource;

const MAX_MEMORY_INDEX_LINES: usize = 200;
const MAX_MEMORY_INDEX_BYTES: usize = 25_000;
const MAX_TOPIC_METADATA_BYTES: usize = 8 * 1_024;
const MAX_MEMORY_DIRECTORY_ENTRIES: usize = 4_096;
const MAX_INDEX_METADATA_BYTES: usize = 512;

/// Save a durable memory topic under the workspace state directory.
pub struct SaveMemoryTool;

impl SaveMemoryTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SaveMemoryTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for SaveMemoryTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "save_memory".to_string(),
            description: "Propose a durable memory entry for user confirmation in Settings > Memory. Proposals are candidates and do not enter automatic prompt recall. Optional evidence links select exact UTF-8 byte fragments from current-session search/read results; both session retrieval and proposals must be authorized. Links establish source identity, not truth or user confirmation. Existing confirmed, disputed, or deleted topics cannot be overwritten."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "description": "Short topic name, such as project conventions"
                    },
                    "content": {
                        "type": "string",
                        "description": "Durable fact, preference, feedback, or reference text"
                    },
                    "type": {
                        "type": "string",
                        "enum": ["user", "feedback", "project", "reference"],
                        "description": "Memory category"
                    },
                    "scope": {
                        "type": "string",
                        "enum": ["global", "project", "session", "agent"],
                        "default": "project",
                        "description": "Scope of the memory: project (current project, the default), session (this conversation only, bound automatically), agent (this agent profile only, bound automatically), global (all projects)"
                    },
                    "confidence": {
                        "type": "number",
                        "minimum": 0.0,
                        "maximum": 1.0,
                        "default": 0.7,
                        "description": "Confidence score 0.0-1.0 for this memory entry"
                    },
                    "valid_from": {
                        "type": "string",
                        "description": "Optional RFC3339 instant when the fact starts being true, such as 2026-01-01T00:00:00Z. A proposal the operator confirms in Settings, never a silent rewrite; current-fact recall applies it only after confirmation."
                    },
                    "valid_until": {
                        "type": "string",
                        "description": "Optional RFC3339 instant when the fact stops being true. Must be later than valid_from when both are given."
                    },
                    "supersedes": {
                        "type": "string",
                        "description": "Optional topic name of the existing memory this fact replaces. The supersession applies only when an operator confirms this proposal."
                    },
                    "evidence": {
                        "type": "array", "minItems": 1, "maxItems": 8,
                        "description": "Optional current-session provenance. Up to 16 KiB in total; no source text is copied. Copy source_ref, offset, text_sha256 and length (end minus offset) from an exact session_search/session_read window of up to 4096 bytes.",
                        "items": {
                            "type": "object", "additionalProperties": false,
                            "properties": {
                                "source_ref": {"type":"string", "minLength":1, "maxLength":120},
                                "offset": {"type":"integer", "minimum":0, "maximum":65536, "default":0},
                                "length": {"type":"integer", "minimum":1, "maximum":4096},
                                "text_sha256": {"type":"string", "minLength":64, "maxLength":64, "description":"Lowercase SHA-256 copied from the exact redacted window"}
                            },
                            "required": ["source_ref", "length", "text_sha256"]
                        }
                    }
                },
                "required": ["topic", "content", "type"]
            }),
            destructive: false,
            parallel_safe: false,
            capability_id: Some("memory.entry.save".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let raw_topic = required_string(&args, "topic")?;
        let raw_content = required_string(&args, "content")?;
        let raw_type = required_string(&args, "type")?;
        let slug = normalize_topic(raw_topic)?;
        let memory_type = parse_memory_type(raw_type)?;
        let content = validate_content(raw_content)?;
        validate_promotion_policy(raw_topic, &content)?;
        let title = display_title(raw_topic);

        // Input scope parsing is strict: a typo must fail loudly rather than
        // silently widen a memory the model meant to confine into the whole
        // workspace — fail-open on a confinement field is the wrong direction.
        let scope = match args.get("scope").and_then(|v| v.as_str()) {
            None => MemoryScope::default(),
            Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
                "global" => MemoryScope::Global,
                "project" => MemoryScope::Project,
                "session" => MemoryScope::Session,
                "agent" => MemoryScope::Agent,
                _ => {
                    return Err(ToolError::InvalidInput {
                        reason: format!(
                            "unknown memory scope '{raw}': expected global, project, session or agent"
                        ),
                    });
                }
            },
        };
        let confidence = args
            .get("confidence")
            .and_then(|v| v.as_f64())
            .map(|v| v as f32)
            .unwrap_or(0.7)
            .clamp(0.0, 1.0);
        let valid_from = optional_valid_time(&args, "valid_from")?;
        let valid_until = optional_valid_time(&args, "valid_until")?;
        if let (Some(from), Some(until)) = (&valid_from, &valid_until)
            && from >= until
        {
            return Err(ToolError::InvalidInput {
                reason: "memory valid_until must be later than valid_from".to_string(),
            });
        }
        let supersedes = match args.get("supersedes").and_then(|value| value.as_str()) {
            None => None,
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => Some(normalize_topic(raw)?),
        };
        if supersedes.as_deref() == Some(slug.as_str()) {
            return Err(ToolError::InvalidInput {
                reason: "a memory cannot supersede itself".to_string(),
            });
        }
        // Scope bindings are runtime facts: the model chooses the scope but
        // never supplies the identity it binds to — the same authority
        // posture as session evidence. A bound scope with no binding
        // available is refused: writing it unbound would make it fail-closed
        // invisible everywhere, and the operator cannot remediate a record
        // that was never written.
        let visibility = memory_visibility(ctx);
        let scope_session = if scope == MemoryScope::Session {
            Some(
                visibility
                    .session_id
                    .clone()
                    .ok_or_else(|| ToolError::InvalidInput {
                        reason: "session-scoped memory requires an active session identity"
                            .to_string(),
                    })?,
            )
        } else {
            None
        };
        let scope_agent = if scope == MemoryScope::Agent {
            Some(
                visibility
                    .agent
                    .clone()
                    .ok_or_else(|| ToolError::InvalidInput {
                        reason: "agent-scoped memory requires a resolved agent identity"
                            .to_string(),
                    })?,
            )
        } else {
            None
        };

        let services = runtime_tool_services(ctx)?;
        let memory_dir = if scope == MemoryScope::Global {
            services
                .memory_paths
                .user_durable_dir
                .clone()
                .ok_or_else(|| ToolError::InvalidInput {
                    reason: "global-scoped memory requires a resolved user data root".to_string(),
                })?
        } else {
            services.memory_paths.durable_dir.clone()
        };
        let evidence = match args.get("evidence") {
            None => None,
            Some(value) => {
                if !value
                    .as_array()
                    .is_some_and(|items| (1..=MAX_EVIDENCE_LINKS).contains(&items.len()))
                {
                    return Err(invalid_evidence());
                }
                let fragments: Vec<MemoryEvidenceInput> =
                    serde_json::from_value(value.clone()).map_err(|_| invalid_evidence())?;
                if fragments.is_empty() || fragments.len() > MAX_EVIDENCE_LINKS {
                    return Err(invalid_evidence());
                }
                Some((crate::session_evidence::source(ctx)?, fragments))
            }
        };
        let has_evidence = evidence.is_some();
        let now = Utc::now().to_rfc3339();
        let saved_slug = slug.clone();
        let source_ref = format!("tool_call:{}", ctx.call_id);
        let initialize_user_store = scope == MemoryScope::Global;
        tokio::task::spawn_blocking(move || {
            if initialize_user_store && !store::sqlite_memory_enabled(&memory_dir)? {
                rove_state::memory::store::migrate_memory(&memory_dir, true)?;
            }
            save_memory_topic_sync(
                &memory_dir,
                MemoryTopicWrite {
                    slug: &saved_slug,
                    title: &title,
                    memory_type,
                    scope,
                    confidence,
                    now: &now,
                    source_ref: &source_ref,
                    content: &content,
                    supersedes: supersedes.as_deref(),
                    valid_from: valid_from.as_deref(),
                    valid_until: valid_until.as_deref(),
                    scope_session: scope_session.as_deref(),
                    scope_agent: scope_agent.as_deref(),
                    evidence,
                },
            )
        })
        .await
        .map_err(memory_task_failed)?
        .map_err(|error| {
            if has_evidence {
                crate::session_evidence::map_error(error)
            } else {
                execution_failed(error)
            }
        })?;

        Ok(ToolOutput::text(format!("saved memory: {slug}")))
    }
}

/// Rebuild the workspace memory index from existing topic files.
pub struct UpdateMemoryIndexTool;

impl UpdateMemoryIndexTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for UpdateMemoryIndexTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for UpdateMemoryIndexTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "reindex_memory".to_string(),
            description: "Repair durable memory navigation and derived topic views from the current authoritative store.".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {}
            }),
            destructive: false,
            parallel_safe: false,
            capability_id: Some("memory.index.rebuild".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let memory_dir = memory_dir(ctx)?;
        tokio::fs::create_dir_all(&memory_dir)
            .await
            .map_err(execution_failed)?;
        rebuild_memory_index(&memory_dir).await?;

        Ok(ToolOutput::text("updated memory index"))
    }
}

/// Read a durable memory topic from the workspace state directory.
pub struct ReadMemoryTopicTool;

impl ReadMemoryTopicTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ReadMemoryTopicTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for ReadMemoryTopicTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "read_memory".to_string(),
            description: "Read a durable memory topic by name from the memory topics directory."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "Topic name to read"
                    }
                },
                "required": ["name"]
            }),
            destructive: false,
            parallel_safe: true,
            capability_id: Some("memory.topic.read".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let raw_name = required_string(&args, "name")?;
        let slug = normalize_topic(raw_name)?;
        let services = runtime_tool_services(ctx)?;
        let memory_dir = services.memory_paths.durable_dir.clone();
        let user_dir = services.memory_paths.user_durable_dir.clone();
        let visibility = memory_visibility(ctx);
        let requested_slug = slug.clone();
        let content = tokio::task::spawn_blocking(move || {
            rove_state::memory::durable::read_topic_with_user_fallback_sync(
                &memory_dir,
                &requested_slug,
                &visibility,
                user_dir.as_deref(),
            )
        })
        .await
        .map_err(memory_task_failed)?
        .map_err(execution_failed)?
        .ok_or_else(|| ToolError::InvalidInput {
            reason: format!("memory topic not found: {slug}"),
        })?;

        Ok(ToolOutput::text(content))
    }
}

/// Search memory topics while preserving their admission state in the result.
pub struct SearchMemoryTool;

impl SearchMemoryTool {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SearchMemoryTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for SearchMemoryTool {
    fn schema(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "memory_search".to_string(),
            description: "Search durable memory. Results include admission status; use read_memory to inspect a result before relying on it."
                .to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Short query describing the memory to find"
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 20,
                        "default": 8
                    }
                },
                "required": ["query"]
            }),
            destructive: false,
            parallel_safe: true,
            capability_id: Some("memory.search".to_string()),
            capability: None,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext<'_>) -> Result<ToolOutput, ToolError> {
        let query = required_string(&args, "query")?.trim().to_string();
        if query.is_empty() || query.len() > 4_096 || query.chars().any(char::is_control) {
            return Err(ToolError::InvalidInput {
                reason: "memory search query must be non-empty and at most 4096 bytes".to_string(),
            });
        }
        let limit = match args.get("limit") {
            None => 8,
            Some(value) => value
                .as_u64()
                .filter(|value| (1..=20).contains(value))
                .map(|value| value as usize)
                .ok_or_else(|| ToolError::InvalidInput {
                    reason: "memory search limit must be an integer from 1 to 20".to_string(),
                })?,
        };
        let services = runtime_tool_services(ctx)?;
        let memory_dir = services.memory_paths.durable_dir.clone();
        let user_dir = services.memory_paths.user_durable_dir.clone();
        let visibility = memory_visibility(ctx);
        let hits = tokio::task::spawn_blocking(move || {
            recall_with_candidates_from_dir_sync(
                &memory_dir,
                &query,
                RecallOptions {
                    type_filter: None,
                    limit,
                    visibility,
                    user_memory_dir: user_dir,
                },
            )
        })
        .await
        .map_err(memory_task_failed)?
        .map_err(execution_failed)?;

        if hits.is_empty() {
            return Ok(ToolOutput::text("No matching durable memory topics."));
        }
        let mut output =
            String::from("Memory search results (inspect status before relying on a result):\n");
        for hit in hits {
            output.push_str(&format!(
                "- [{}] {} — {} {} memory; status={}, source={} (confidence {:.0}%)",
                hit.slug,
                hit.title,
                hit.scope.as_str(),
                hit.memory_type.as_str(),
                hit.status.as_str(),
                hit.source_kind.as_str(),
                hit.confidence * 100.0,
            ));
            if let Some(snippet) = hit.snippet {
                output.push_str(&format!("; snippet: {snippet}"));
            }
            output.push('\n');
        }
        Ok(ToolOutput::text(output))
    }
}

struct IndexEntry {
    slug: String,
    title: String,
    memory_type: String,
    scope: String,
}

fn memory_dir(ctx: &ToolContext<'_>) -> Result<PathBuf, ToolError> {
    Ok(runtime_tool_services(ctx)?.memory_paths.durable_dir.clone())
}

/// The run's scope visibility, attached by the engine per run. A host that
/// never attaches one is an identityless caller: project/global only — the
/// fail-closed direction, since widened visibility can never be a default.
fn memory_visibility(ctx: &ToolContext<'_>) -> ScopeVisibility {
    ctx.extension::<ScopeVisibility>()
        .map(|visibility| (*visibility).clone())
        .unwrap_or_default()
}

async fn rebuild_memory_index(memory_dir: &Path) -> Result<(), ToolError> {
    let memory_dir = memory_dir.to_path_buf();
    tokio::task::spawn_blocking(move || rebuild_memory_index_sync(&memory_dir))
        .await
        .map_err(memory_task_failed)?
        .map_err(execution_failed)
}

struct MemoryTopicWrite<'a> {
    slug: &'a str,
    title: &'a str,
    memory_type: MemoryType,
    scope: MemoryScope,
    confidence: f32,
    now: &'a str,
    source_ref: &'a str,
    content: &'a str,
    supersedes: Option<&'a str>,
    valid_from: Option<&'a str>,
    valid_until: Option<&'a str>,
    scope_session: Option<&'a str>,
    scope_agent: Option<&'a str>,
    evidence: Option<(SessionEvidenceSource, Vec<MemoryEvidenceInput>)>,
}

fn save_memory_topic_sync(memory_dir: &Path, topic: MemoryTopicWrite<'_>) -> std::io::Result<()> {
    if let Some((source, fragments)) = &topic.evidence {
        if !source.matches_memory_directory(memory_dir) {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "memory evidence authority mismatch",
            ));
        }
        source.propose_memory(
            ManagedMemoryTopicWrite {
                slug: topic.slug.into(),
                title: topic.title.into(),
                memory_type: topic.memory_type,
                scope: topic.scope,
                confidence: topic.confidence,
                description: String::new(),
                content: topic.content.into(),
                supersedes: topic.supersedes.map(str::to_string),
                valid_from: topic.valid_from.map(str::to_string),
                valid_until: topic.valid_until.map(str::to_string),
                scope_session: topic.scope_session.map(str::to_string),
                scope_agent: topic.scope_agent.map(str::to_string),
            },
            topic.source_ref.into(),
            fragments,
        )?;
        return Ok(());
    }
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        MemoryStore::open(memory_dir)?.propose(
            ManagedMemoryTopicWrite {
                slug: topic.slug.into(),
                title: topic.title.into(),
                memory_type: topic.memory_type,
                scope: topic.scope,
                confidence: topic.confidence,
                description: String::new(),
                content: topic.content.into(),
                supersedes: topic.supersedes.map(str::to_string),
                valid_from: topic.valid_from.map(str::to_string),
                valid_until: topic.valid_until.map(str::to_string),
                scope_session: topic.scope_session.map(str::to_string),
                scope_agent: topic.scope_agent.map(str::to_string),
            },
            topic.source_ref.into(),
        )?;
        return Ok(());
    }
    let topics_dir = memory_dir.join("topics");
    fs::create_dir_all(&topics_dir)?;
    recover_interrupted_index_replacement(memory_dir)?;
    recover_interrupted_topic_replacements(memory_dir)?;

    let topics_metadata = fs::symlink_metadata(&topics_dir)?;
    if topics_metadata.file_type().is_symlink() || !topics_metadata.is_dir() {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "memory topics location must be a regular directory",
        ));
    }
    let canonical_memory = fs::canonicalize(memory_dir)?;
    let canonical_topics = fs::canonicalize(&topics_dir)?;
    if canonical_topics.parent() != Some(canonical_memory.as_path()) {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "memory topics directory escapes the configured memory directory",
        ));
    }

    let existing_topic = checked_topic_file(memory_dir, topic.slug)?;
    let existing_document = existing_topic
        .as_deref()
        .map(|path| {
            let mut document = Vec::new();
            File::open(path)?
                .take((PRODUCT_MEMORY_CONTENT_LIMIT_BYTES + MAX_TOPIC_METADATA_BYTES + 1) as u64)
                .read_to_end(&mut document)?;
            if document.len() > PRODUCT_MEMORY_CONTENT_LIMIT_BYTES + MAX_TOPIC_METADATA_BYTES {
                return Err(std::io::Error::new(
                    ErrorKind::InvalidData,
                    "memory topic exceeds its supported size",
                ));
            }
            Ok(document)
        })
        .transpose()?;
    let existing_metadata = existing_document
        .as_ref()
        .map(|document| String::from_utf8_lossy(document))
        .map(|document| parse_frontmatter(&document))
        .unwrap_or_default();
    if existing_topic.is_some()
        && existing_metadata
            .get("status")
            .and_then(|value| MemoryStatus::parse(value))
            != Some(MemoryStatus::Candidate)
    {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "only candidate memory topics may be updated by a model; confirmed and deleted topics are protected",
        ));
    }
    let created_at = existing_metadata
        .get("created_at")
        .cloned()
        .unwrap_or_else(|| topic.now.to_string());
    let temporal = [
        ("supersedes", topic.supersedes),
        ("valid_from", topic.valid_from),
        ("valid_until", topic.valid_until),
        ("scope_session", topic.scope_session),
        ("scope_agent", topic.scope_agent),
    ]
    .iter()
    .filter_map(|(key, value)| value.map(|value| format!("{key}: {value}\n")))
    .collect::<String>();
    let topic_document = format!(
        "---\ntitle: {}\ntype: {}\nscope: {}\nsource: llm_tool\nsource_kind: {}\nsource_ref: {}\nstatus: {}\nconfidence: {:.2}\n{temporal}created_at: {created_at}\nupdated_at: {}\n---\n\n{}\n",
        topic.title,
        topic.memory_type.as_str(),
        topic.scope.as_str(),
        MemorySourceKind::ModelInference.as_str(),
        topic.source_ref,
        MemoryStatus::Candidate.as_str(),
        topic.confidence,
        topic.now,
        topic.content,
    );

    persist_topic_document(
        memory_dir,
        topic.slug,
        topic_document.as_bytes(),
        existing_document.as_deref(),
    )?;

    rebuild_memory_index_unlocked(memory_dir)
}

fn invalid_evidence() -> ToolError {
    ToolError::InvalidInput {
        reason: "invalid memory evidence fragments or budget".into(),
    }
}

fn rebuild_memory_index_sync(memory_dir: &Path) -> std::io::Result<()> {
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        MemoryStore::open(memory_dir)?.rebuild_views()?;
        return Ok(());
    }
    fs::create_dir_all(memory_dir)?;
    recover_interrupted_index_replacement(memory_dir)?;
    recover_interrupted_topic_replacements(memory_dir)?;
    rebuild_memory_index_unlocked(memory_dir)
}

fn rebuild_memory_index_unlocked(memory_dir: &Path) -> std::io::Result<()> {
    let topics_dir = memory_dir.join("topics");
    let mut topic_paths = Vec::new();
    let entries = match fs::read_dir(&topics_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return write_memory_index_unlocked(memory_dir, b"# rove Memory\n\n".to_vec());
        }
        Err(err) => return Err(err),
    };
    let topics_metadata = fs::symlink_metadata(&topics_dir)?;
    if topics_metadata.file_type().is_symlink() || !topics_metadata.is_dir() {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "memory topics location must be a regular directory",
        ));
    }
    let canonical_memory = fs::canonicalize(memory_dir)?;
    let canonical_topics = fs::canonicalize(&topics_dir)?;
    if canonical_topics.parent() != Some(canonical_memory.as_path()) {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "memory topics directory escapes the configured memory directory",
        ));
    }

    for (entry_index, entry) in entries.enumerate() {
        if entry_index >= MAX_MEMORY_DIRECTORY_ENTRIES {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "memory topics directory exceeds its supported size",
            ));
        }
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
            let file_type = entry.file_type()?;
            if file_type.is_symlink() || !file_type.is_file() {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "memory topic must be a regular file",
                ));
            }
            let canonical_path = fs::canonicalize(path)?;
            if canonical_path.parent() != Some(canonical_topics.as_path()) {
                return Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "memory topic escapes the configured topics directory",
                ));
            }
            topic_paths.push(canonical_path);
        }
    }
    topic_paths.sort();

    let mut index_entries = Vec::new();
    for path in topic_paths {
        let content = read_topic_metadata_prefix(&path)?;
        let Some(slug) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !is_valid_memory_topic_slug(slug) {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                "memory topic filename is unsafe",
            ));
        }
        let fm = parse_frontmatter(&content);
        if fm
            .get("status")
            .and_then(|value| MemoryStatus::parse(value))
            == Some(MemoryStatus::Tombstone)
        {
            continue;
        }
        let title = bounded_index_metadata(
            &fm.get("title")
                .cloned()
                .unwrap_or_else(|| slug.replace('-', " ")),
        );
        let memory_type = fm
            .get("type")
            .and_then(|value| MemoryType::parse(value))
            .unwrap_or(MemoryType::Reference)
            .as_str()
            .to_string();
        let scope = fm
            .get("scope")
            .map(|value| MemoryScope::parse(value))
            .unwrap_or_default()
            .as_str()
            .to_string();
        index_entries.push(IndexEntry {
            slug: slug.to_string(),
            title,
            memory_type,
            scope,
        });
    }

    let index = build_memory_index(index_entries);
    write_memory_index_unlocked(memory_dir, index.into_bytes())
}

fn build_memory_index(entries: Vec<IndexEntry>) -> String {
    let mut index = "# rove Memory\n\n".to_string();
    for entry in entries {
        let line = format!(
            "- [{}](topics/{}.md) \u{2014} {} {} memory\n",
            entry.title, entry.slug, entry.scope, entry.memory_type
        );
        if index.lines().count() + line.lines().count() > MAX_MEMORY_INDEX_LINES {
            break;
        }
        if index.len() + line.len() > MAX_MEMORY_INDEX_BYTES {
            break;
        }
        index.push_str(&line);
    }
    index
}

fn read_topic_metadata_prefix(path: &Path) -> std::io::Result<String> {
    let read_limit = MAX_TOPIC_METADATA_BYTES.saturating_add(4);
    let mut bytes = Vec::with_capacity(MAX_TOPIC_METADATA_BYTES);
    File::open(path)?
        .take(u64::try_from(read_limit).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_TOPIC_METADATA_BYTES;
    if truncated {
        bytes.truncate(MAX_TOPIC_METADATA_BYTES);
    }
    match String::from_utf8(bytes) {
        Ok(content) => Ok(content),
        Err(error) if truncated && error.utf8_error().error_len().is_none() => {
            let valid_up_to = error.utf8_error().valid_up_to();
            String::from_utf8(error.into_bytes()[..valid_up_to].to_vec()).map_err(|_| {
                std::io::Error::new(ErrorKind::InvalidData, "memory topic is not valid UTF-8")
            })
        }
        Err(_) => Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "memory topic is not valid UTF-8",
        )),
    }
}

fn bounded_index_metadata(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '[' | ']') {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    if sanitized.len() <= MAX_INDEX_METADATA_BYTES {
        return sanitized;
    }
    let mut end = 0;
    for (index, character) in sanitized.char_indices() {
        let next = index + character.len_utf8();
        if next > MAX_INDEX_METADATA_BYTES {
            break;
        }
        end = next;
    }
    sanitized[..end].to_string()
}

fn required_string<'a>(args: &'a Value, field: &str) -> Result<&'a str, ToolError> {
    args.get(field)
        .and_then(|value| value.as_str())
        .ok_or_else(|| ToolError::InvalidArgs {
            reason: format!("Missing required argument: {field}"),
        })
}

/// Normalize a topic name to a filesystem-safe slug through the single shared
/// definition in the state crate. The active-context invalidation projection
/// links `read_memory` call arguments back to slugs through the same mapping,
/// so the two must never drift.
fn normalize_topic(raw: &str) -> Result<String, ToolError> {
    rove_state::memory::management::normalize_memory_topic_name(raw).ok_or_else(unsafe_topic_error)
}

/// Parse an optional RFC3339 valid-time argument into the canonical UTC
/// micros form the store's lexicographic comparisons require. Absent and
/// empty mean unbounded; present-but-unparseable is rejected rather than
/// silently dropped, because a dropped bound would recall a time-limited
/// fact forever.
fn optional_valid_time(args: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match args.get(key).and_then(|value| value.as_str()) {
        None => Ok(None),
        Some(raw) if raw.trim().is_empty() => Ok(None),
        Some(raw) => rove_state::memory::record::canonical_valid_time(raw)
            .map(Some)
            .ok_or_else(|| ToolError::InvalidInput {
                reason: format!("memory {key} must be an RFC3339 timestamp; got {raw}"),
            }),
    }
}

fn validate_content(raw: &str) -> Result<String, ToolError> {
    if raw.trim().is_empty() {
        return Err(ToolError::InvalidInput {
            reason: "memory content must not be empty".to_string(),
        });
    }
    if raw.contains('\0') {
        return Err(ToolError::InvalidInput {
            reason: "memory content may not contain NUL bytes".to_string(),
        });
    }
    if raw.len() > PRODUCT_MEMORY_CONTENT_LIMIT_BYTES {
        return Err(ToolError::InvalidInput {
            reason: "memory content must be at most 65536 bytes".to_string(),
        });
    }
    Ok(raw.trim_end().to_string())
}

fn validate_promotion_policy(topic: &str, content: &str) -> Result<(), ToolError> {
    let lower = format!("{} {}", topic, content).to_ascii_lowercase();
    if contains_secret_signal(&lower) {
        return Err(ToolError::InvalidInput {
            reason: "durable memory must not contain secrets, tokens, passwords, cookies, or private keys"
                .to_string(),
        });
    }
    if contains_transient_signal(&lower) {
        return Err(ToolError::InvalidInput {
            reason:
                "durable memory must describe stable long-term facts, preferences, or decisions"
                    .to_string(),
        });
    }
    Ok(())
}

fn contains_secret_signal(lower: &str) -> bool {
    [
        "api key",
        "apikey",
        "auth token",
        "bearer ",
        "cookie",
        "password",
        "private key",
        "secret",
        "token:",
        "sk-",
        "ghp_",
        "xoxb-",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn contains_transient_signal(lower: &str) -> bool {
    [
        "/tmp/",
        "debug output",
        "log output",
        "one-time",
        "one off",
        "scratch",
        "short-term",
        "temporary",
        "transient",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn display_title(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Bridge durable memory [`MemoryType::parse`] (which returns `Option`) into a
/// typed [`ToolError`] for the tool's argument validation.
fn parse_memory_type(raw: &str) -> Result<MemoryType, ToolError> {
    MemoryType::parse(raw).ok_or_else(|| ToolError::InvalidInput {
        reason: format!("memory type must be one of user, feedback, project, reference; got {raw}"),
    })
}

fn unsafe_topic_error() -> ToolError {
    ToolError::InvalidInput {
        reason: "topic must be a safe topic name using letters (including Unicode), numbers, spaces, hyphens, or underscores".to_string(),
    }
}

fn execution_failed(err: std::io::Error) -> ToolError {
    if err.kind() == ErrorKind::PermissionDenied
        && err.to_string()
            == "memory purpose is not authorized; an operator can update Memory permissions"
    {
        return ToolError::PermissionDenied {
            reason: "this memory purpose is not authorized".to_string(),
        };
    }
    ToolError::ExecutionFailed {
        reason: err.to_string(),
    }
}

fn memory_task_failed(_error: tokio::task::JoinError) -> ToolError {
    execution_failed(std::io::Error::other(
        "memory filesystem task did not complete",
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use rove_state::memory::management::delete_memory_topic_for_product_sync;

    #[test]
    fn normalized_topic_stays_valid_after_unicode_lowercase_expansion() {
        let slug = normalize_topic("\u{130}").unwrap();

        assert_eq!(slug, "i");
        assert!(is_valid_memory_topic_slug(&slug));
    }

    #[test]
    fn bounded_index_metadata_cannot_forge_a_topic_link() {
        let title = bounded_index_metadata("Visible](topics/forged.md)");

        assert!(!title.contains("](topics/"));
    }

    #[test]
    fn save_reindex_and_product_delete_share_the_mutation_guard() {
        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        let guard = management_guard().unwrap();
        let (started_tx, started_rx) = mpsc::channel();

        let save_dir = memory_dir.clone();
        let save_started = started_tx.clone();
        let save = std::thread::spawn(move || {
            save_started.send(()).unwrap();
            save_memory_topic_sync(
                &save_dir,
                MemoryTopicWrite {
                    slug: "shared-guard",
                    title: "Shared Guard",
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.7,
                    now: "2026-07-27T00:00:00Z",
                    source_ref: "tool_call:test",
                    content: "writers serialize through one guard",
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                    evidence: None,
                },
            )
        });

        let reindex_dir = memory_dir.clone();
        let reindex_started = started_tx.clone();
        let reindex = std::thread::spawn(move || {
            reindex_started.send(()).unwrap();
            rebuild_memory_index_sync(&reindex_dir)
        });

        let delete_dir = memory_dir;
        let delete_started = started_tx;
        let delete = std::thread::spawn(move || {
            delete_started.send(()).unwrap();
            delete_memory_topic_for_product_sync(&delete_dir, "shared-guard").map(|_| ())
        });

        for _ in 0..3 {
            started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(50));
        let completed_while_locked =
            save.is_finished() || reindex.is_finished() || delete.is_finished();
        drop(guard);

        let save_result = save.join().unwrap();
        let reindex_result = reindex.join().unwrap();
        let delete_result = delete.join().unwrap();

        assert!(!completed_while_locked);
        save_result.unwrap();
        reindex_result.unwrap();
        delete_result.unwrap();
    }
}
