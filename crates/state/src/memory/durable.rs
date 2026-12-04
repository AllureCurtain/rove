//! Bounded durable-memory reads and recall across legacy and SQLite stores.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use rove_foundation::Workspace;

use super::admission::{MemorySourceKind, MemoryStatus};
use super::management::{
    management_guard, memory_source_ref, recover_interrupted_topic_replacements,
};
use super::permissions::MemoryPurpose;
use super::store::{self, MemoryStore};

const MAX_MEMORY_INDEX_LINES: usize = 200;
const MAX_MEMORY_INDEX_BYTES: usize = 25_000;
const MAX_TOPIC_SNIPPET_BYTES: usize = 1_200;
const MAX_TOPIC_DOCUMENT_BYTES: usize = 72 * 1_024;
/// Minimum character length for Latin word tokens.
const MIN_LATIN_TOKEN_LEN: usize = 3;
/// CJK bigram length (characters).
const CJK_BIGRAM_WINDOW: usize = 2;

// ── Public types ──────────────────────────────────────────────────────

/// Parsed memory topic metadata from frontmatter.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TopicMetadata {
    pub title: String,
    pub memory_type: MemoryType,
    pub scope: MemoryScope,
    pub source: String,
    pub confidence: f32,
    #[serde(default)]
    pub status: MemoryStatus,
    #[serde(default)]
    pub source_kind: MemorySourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<String>,
    /// Session binding for session-scoped topics; round-trips through legacy
    /// frontmatter so the legacy recall path can enforce isolation too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_session: Option<String>,
    /// Agent-selector binding for agent-scoped topics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_agent: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

/// Memory type categories.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MemoryType {
    User,
    Feedback,
    Project,
    Reference,
}

impl MemoryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Feedback => "feedback",
            Self::Project => "project",
            Self::Reference => "reference",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "user" => Some(Self::User),
            "feedback" => Some(Self::Feedback),
            "project" => Some(Self::Project),
            "reference" => Some(Self::Reference),
            _ => None,
        }
    }
}

/// Memory scope controls how broadly a memory applies.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    /// Applies to all projects for this user.
    Global,
    /// Applies to the current project/workspace only.
    #[default]
    Project,
    /// Applies to a specific session/conversation only.
    Session,
    /// Applies to a specific agent profile only.
    Agent,
}

impl MemoryScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
            Self::Session => "session",
            Self::Agent => "agent",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "global" => Self::Global,
            "session" => Self::Session,
            "agent" => Self::Agent,
            _ => Self::Project,
        }
    }
}

/// The visibility context a recall or search enforces. Scope filtering is
/// compositional: it participates in candidate selection, never post-filters
/// a retrieved window, so a hidden record cannot occupy a Top-K slot.
///
/// `None` bindings mean the caller carries no such identity — a non-session
/// caller (background extraction, housekeeping) — and therefore cannot see
/// bound records of that scope. Records of a bound scope whose binding is
/// absent (written before enforcement) are fail-closed: invisible on
/// model-facing surfaces until an operator rebinds them. Operator inspection
/// surfaces bypass visibility by construction and are the remediation path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeVisibility {
    /// The current run's session identity; matches `scope_session` bindings.
    pub session_id: Option<String>,
    /// The current run's resolved agent selector (`<source>:<agent_id>`);
    /// matches `scope_agent` bindings.
    pub agent: Option<String>,
    /// Operator inspection bypass. Not reachable through the identity
    /// fields — a caller either is the operator surface or it is not.
    pub unrestricted: bool,
}

impl ScopeVisibility {
    /// Visibility for a caller with no run identity at all: sees only
    /// project- and global-scope records.
    pub fn anonymous() -> Self {
        Self::default()
    }

    /// Unrestricted visibility for operator inspection surfaces. Never use
    /// on a model-facing path: it sees every scope, every binding.
    pub fn operator() -> Self {
        Self {
            session_id: None,
            agent: None,
            unrestricted: true,
        }
    }

    /// Whether a record with the given scope and bindings is visible.
    pub fn permits(
        &self,
        scope: MemoryScope,
        scope_session: Option<&str>,
        scope_agent: Option<&str>,
    ) -> bool {
        if self.unrestricted {
            return true;
        }
        // An empty binding is a nonsense identity: nothing may match it, or
        // an equally empty caller identity would see the record. Write paths
        // refuse empty bindings outright; this guard closes the read side
        // for data that predates or bypasses them.
        fn non_empty(identity: Option<&str>) -> Option<&str> {
            identity.filter(|value| !value.trim().is_empty())
        }
        match scope {
            MemoryScope::Global | MemoryScope::Project => true,
            MemoryScope::Session => match (
                non_empty(scope_session),
                non_empty(self.session_id.as_deref()),
            ) {
                (Some(bound), Some(caller)) => bound == caller,
                _ => false,
            },
            MemoryScope::Agent => {
                match (non_empty(scope_agent), non_empty(self.agent.as_deref())) {
                    (Some(bound), Some(caller)) => bound == caller,
                    _ => false,
                }
            }
        }
    }
}

/// A scored memory recall result.
#[derive(Debug, Clone, Serialize)]
pub struct RecallHit {
    pub slug: String,
    pub title: String,
    pub memory_type: MemoryType,
    pub scope: MemoryScope,
    pub confidence: f32,
    pub status: MemoryStatus,
    pub source_kind: MemorySourceKind,
    pub score: f64,
    pub snippet: Option<String>,
}

impl RecallHit {
    /// The model-facing search line, shared with context invalidation so
    /// historical snippets are attested by content as well as topic name.
    pub fn search_line(&self) -> String {
        let mut line = format!(
            "- [{}] {} — {} {} memory; status={}, source={} (confidence {:.0}%)",
            self.slug,
            self.title,
            self.scope.as_str(),
            self.memory_type.as_str(),
            self.status.as_str(),
            self.source_kind.as_str(),
            self.confidence * 100.0,
        );
        if let Some(snippet) = &self.snippet {
            line.push_str(&format!("; snippet: {snippet}"));
        }
        line
    }
}

pub(super) fn legacy_search_hits(memory_dir: &Path) -> Vec<RecallHit> {
    let Some(index) = read_memory_index_unlocked(memory_dir).ok().flatten() else {
        return Vec::new();
    };
    parse_memory_index_with_metadata(memory_dir, &index)
        .into_iter()
        .map(|entry| RecallHit {
            slug: entry.slug.clone(),
            title: entry.title,
            memory_type: entry.metadata.memory_type,
            scope: entry.metadata.scope,
            confidence: entry.metadata.confidence,
            status: entry.metadata.status,
            source_kind: entry.metadata.source_kind,
            score: 0.0,
            snippet: read_topic_snippet(memory_dir, &entry.slug).ok().flatten(),
        })
        .collect()
}

/// Options for a recall query.
#[derive(Debug, Clone, Default)]
pub struct RecallOptions {
    pub type_filter: Option<MemoryType>,
    pub limit: usize,
    /// Scope visibility enforced at candidate selection. The default
    /// (no identities) sees only project- and global-scope records.
    pub visibility: ScopeVisibility,
    /// The user-level store to compose after workspace hits, when the host
    /// resolved one. Consumed only by the composing recall layer —
    /// `MemoryStore::search` itself is always store-local.
    pub user_memory_dir: Option<std::path::PathBuf>,
}

// ── Public API ────────────────────────────────────────────────────────

/// Read `.rove/memory/MEMORY.md` for prompt construction.
pub fn read_memory_index_sync(workspace: &Workspace) -> std::io::Result<Option<String>> {
    read_memory_index_from_dir_sync(&workspace.state_dir.join("memory"))
}

pub fn read_memory_index_from_dir_sync(memory_dir: &Path) -> std::io::Result<Option<String>> {
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        let store = MemoryStore::open(memory_dir)?;
        store.require_purpose(MemoryPurpose::AutomaticRecall)?;
        let records = store.list()?;
        let mut index = String::from("# rove Memory\n\n");
        for record in records
            .into_iter()
            .filter(|record| record.status == MemoryStatus::Confirmed)
        {
            index.push_str(&format!(
                "- [{}](topics/{}.md) — {} {} memory\n",
                record.title.replace(['[', ']'], " "),
                record.slug,
                record.scope.as_str(),
                record.memory_type.as_str()
            ));
        }
        return Ok(Some(truncate_memory_index(&index)));
    }
    read_memory_index_unlocked(memory_dir)
}

fn read_memory_index_unlocked(memory_dir: &Path) -> std::io::Result<Option<String>> {
    let path = memory_dir.join("MEMORY.md");
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(std::io::Error::new(
            ErrorKind::PermissionDenied,
            "memory index must be a regular file",
        ));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_MEMORY_INDEX_BYTES + 4) as u64)
        .read_to_end(&mut bytes)?;
    let content = String::from_utf8_lossy(&bytes);
    let truncated = truncate_memory_index(&content);
    if truncated.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(truncated))
    }
}

/// Recall a bounded, relevant subset of durable memory for prompt construction.
///
/// This is the main prompt-construction entry point. It returns all memory types
/// (no type filtering); use [`recall_with_scores_sync`] with [`RecallOptions`]
/// when you need `type_filter` (e.g. a debug endpoint that only wants `decision`).
pub fn recall_durable_memory_sync(
    workspace: &Workspace,
    query: &str,
    limit: usize,
    visibility: ScopeVisibility,
    user_memory_dir: Option<PathBuf>,
) -> std::io::Result<Option<String>> {
    recall_durable_memory_from_dir_sync(
        &workspace.state_dir.join("memory"),
        query,
        limit,
        visibility,
        user_memory_dir,
    )
}

/// Automatic recall receives the full task, which commonly contains newlines
/// and code. Keep work bounded without applying explicit-search rejection to
/// ordinary task formatting. Interactive search still validates its own input.
/// Every caller of automatic recall must run the query through this exactly
/// once — the invalidation snapshot recomputes recall for the same task and
/// must hit the same terms, or every turn looks like a spurious change.
pub(crate) fn sanitize_automatic_recall_query(query: &str) -> String {
    truncate_to_byte_boundary(query, 4096)
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

pub fn recall_durable_memory_from_dir_sync(
    memory_dir: &Path,
    query: &str,
    limit: usize,
    visibility: ScopeVisibility,
    user_memory_dir: Option<PathBuf>,
) -> std::io::Result<Option<String>> {
    let query: String = sanitize_automatic_recall_query(query);
    let hits = recall_with_scores_from_dir_sync(
        memory_dir,
        &query,
        RecallOptions {
            limit,
            type_filter: None,
            visibility,
            user_memory_dir,
        },
    )?;
    if hits.is_empty() {
        return Ok(None);
    }
    let truncated = render_recall_index(&hits);
    if truncated.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(truncated))
    }
}

/// Render recall hits into the bounded prompt-facing index. Shared by the
/// run-start recall path and the active-context invalidation refresh, which
/// must present exactly the same memory section.
pub fn render_recall_index(hits: &[RecallHit]) -> String {
    let mut recalled = String::from("# rove Memory\n\n");
    for hit in hits {
        recalled.push_str(&format!(
            "- [{}](topics/{}.md) — {} {} memory (confidence: {:.0}%)\n",
            hit.title,
            hit.slug,
            hit.scope.as_str(),
            hit.memory_type.as_str(),
            hit.confidence * 100.0,
        ));
        if let Some(snippet) = &hit.snippet {
            recalled.push_str(&format!("  snippet: {snippet}\n"));
        }
    }
    truncate_memory_index(&recalled)
}

/// Recall with detailed scores — used by debug endpoints and testing.
pub fn recall_with_scores_sync(
    workspace: &Workspace,
    query: &str,
    opts: RecallOptions,
) -> std::io::Result<Vec<RecallHit>> {
    recall_with_scores_from_dir_sync(&workspace.state_dir.join("memory"), query, opts)
}

pub fn recall_with_scores_from_dir_sync(
    memory_dir: &Path,
    query: &str,
    opts: RecallOptions,
) -> std::io::Result<Vec<RecallHit>> {
    recall_with_policy_from_dir_sync(memory_dir, query, opts, false)
}

/// Recall including candidate and disputed entries for an explicit review
/// surface. Normal prompt recall must use [`recall_with_scores_from_dir_sync`]
/// so unconfirmed claims are not injected as facts.
pub fn recall_with_candidates_from_dir_sync(
    memory_dir: &Path,
    query: &str,
    opts: RecallOptions,
) -> std::io::Result<Vec<RecallHit>> {
    recall_with_policy_from_dir_sync(memory_dir, query, opts, true)
}

fn recall_with_policy_from_dir_sync(
    memory_dir: &Path,
    query: &str,
    opts: RecallOptions,
    include_unconfirmed: bool,
) -> std::io::Result<Vec<RecallHit>> {
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        let workspace_opts = RecallOptions {
            user_memory_dir: None,
            ..opts.clone()
        };
        let mut hits =
            MemoryStore::open(memory_dir)?.search(query, workspace_opts, include_unconfirmed)?;
        compose_user_store_hits(&mut hits, query, &opts, include_unconfirmed);
        return Ok(hits);
    }
    recover_interrupted_topic_replacements(memory_dir)?;
    let limit = if opts.limit == 0 {
        8
    } else {
        opts.limit.min(200)
    };
    // Composition never depends on the workspace corpus existing: a legacy
    // workspace with no entries of its own — the default state of a fresh,
    // unmigrated workspace — still recalls global memory from the user
    // store. Early returns therefore compose rather than yield empty.
    let user_only = |opts: &RecallOptions| -> Vec<RecallHit> {
        let mut hits = Vec::new();
        compose_user_store_hits(&mut hits, query, opts, include_unconfirmed);
        hits
    };
    let Some(content) = read_memory_index_unlocked(memory_dir)? else {
        return Ok(user_only(&opts));
    };
    let entries = parse_memory_index_with_metadata(memory_dir, &content);
    if entries.is_empty() {
        return Ok(user_only(&opts));
    }

    // Build corpus and compute IDF.
    let query_terms = tokenize(query);
    if query_terms.is_empty() {
        return Ok(Vec::new());
    }

    // Pre-tokenize all entries (title, slug, type, scope, description, body) for IDF.
    struct EntryTokens {
        title: BTreeSet<String>,
        slug: BTreeSet<String>,
        type_scope: BTreeSet<String>,
        description: BTreeSet<String>,
        body: BTreeSet<String>,
        entry: IndexEntry,
    }

    let mut tokenized: Vec<EntryTokens> = Vec::new();
    for entry in &entries {
        if entry.metadata.status == MemoryStatus::Tombstone
            || (!include_unconfirmed && entry.metadata.status != MemoryStatus::Confirmed)
            || opts
                .type_filter
                .is_some_and(|filter| entry.metadata.memory_type != filter)
            || !opts.visibility.permits(
                entry.metadata.scope,
                entry.metadata.scope_session.as_deref(),
                entry.metadata.scope_agent.as_deref(),
            )
        {
            continue;
        }
        // Read snippet body for scoring.
        let body_text = read_topic_body_text(memory_dir, &entry.slug).unwrap_or_default();
        let et = EntryTokens {
            title: tokenize(&entry.title),
            slug: tokenize(&entry.slug.replace('-', " ")),
            type_scope: {
                let mut s = BTreeSet::new();
                // `memory_type` (user/feedback/project/reference) is searchable text.
                // `scope` is a structural classification label, not content —
                // including it would let a query containing "project" match every
                // legacy topic that defaulted to scope=Project, over-recalling.
                // `source` is free-form provenance text and is searchable.
                s.insert(entry.metadata.memory_type.as_str().to_string());
                if !entry.metadata.source.is_empty() {
                    s.extend(tokenize(&entry.metadata.source));
                }
                s
            },
            description: tokenize(&entry.description),
            body: tokenize(&body_text),
            entry: entry.clone(),
        };
        tokenized.push(et);
    }

    // Compute IDF: smoothed log(N / df) for each term.
    let n = tokenized.len() as f64;
    let mut df: HashMap<&str, usize> = HashMap::new();
    for et in &tokenized {
        let mut all_terms = BTreeSet::new();
        all_terms.extend(&et.title);
        all_terms.extend(&et.slug);
        all_terms.extend(&et.type_scope);
        all_terms.extend(&et.description);
        all_terms.extend(&et.body);
        for term in all_terms {
            *df.entry(term.as_str()).or_insert(0) += 1;
        }
    }

    let idf = |term: &str| -> f64 {
        let doc_freq = *df.get(term).unwrap_or(&0);
        if doc_freq == 0 {
            return 0.0;
        }
        ((n + 1.0) / (doc_freq as f64 + 1.0)).ln() + 1.0
    };

    // Score each entry.
    let mut scored: Vec<(f64, IndexEntry, Option<String>)> = Vec::new();
    for et in &tokenized {
        let mut score = 0.0f64;

        // Title matches: weight 3.0
        for term in &query_terms {
            if et.title.contains(term) {
                score += 3.0 * idf(term);
            }
        }
        // Slug matches: weight 2.0
        for term in &query_terms {
            if et.slug.contains(term) {
                score += 2.0 * idf(term);
            }
        }
        // Type/scope/source matches: weight 2.0
        for term in &query_terms {
            if et.type_scope.contains(term) {
                score += 2.0 * idf(term);
            }
        }
        // Description matches: weight 1.5
        for term in &query_terms {
            if et.description.contains(term) {
                score += 1.5 * idf(term);
            }
        }
        // Body matches: weight 1.0
        for term in &query_terms {
            if et.body.contains(term) {
                score += 1.0 * idf(term);
            }
        }

        // Exact phrase bonus (full query appears in title).
        if !query.trim().is_empty() {
            let title_lower = et.entry.title.to_lowercase();
            let query_lower = query.trim().to_lowercase();
            if title_lower.contains(&query_lower) {
                score += 10.0;
            }
        }

        // Confidence weighting (0.0–1.0 multiplier).
        score *= et.entry.metadata.confidence.clamp(0.0, 1.0) as f64;

        // Recency bonus: updated_at within last 7 days gets a small boost.
        if let Some(updated_str) = &et.entry.metadata.updated_at
            && let Ok(updated) = chrono::DateTime::parse_from_rfc3339(updated_str)
        {
            let age_hours = (chrono::Utc::now() - updated.with_timezone(&chrono::Utc)).num_hours();
            if (0..24 * 7).contains(&age_hours) {
                let recency_factor = 1.0 + 0.1 * (1.0 - age_hours as f64 / (24.0 * 7.0));
                score *= recency_factor;
            }
        }

        if score > 0.0 {
            let snippet = read_topic_snippet(memory_dir, &et.entry.slug).unwrap_or(None);
            scored.push((score, et.entry.clone(), snippet));
        }
    }

    scored.sort_by(|(a_score, a_entry, _), (b_score, b_entry, _)| {
        b_score
            .partial_cmp(a_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a_entry.slug.cmp(&b_entry.slug))
    });

    let mut hits: Vec<RecallHit> = scored
        .into_iter()
        .take(limit)
        .map(|(score, entry, snippet)| RecallHit {
            slug: entry.slug,
            title: entry.title,
            memory_type: entry.metadata.memory_type,
            scope: entry.metadata.scope,
            confidence: entry.metadata.confidence,
            status: entry.metadata.status,
            source_kind: entry.metadata.source_kind,
            score,
            snippet,
        })
        .collect();
    compose_user_store_hits(&mut hits, query, &opts, include_unconfirmed);
    Ok(hits)
}

/// Append user-store hits after workspace hits within the shared limit.
///
/// Composition rules, all deliberate:
/// - workspace hits first, user hits second, never score-interleaved — two
///   independent BM25/IDF corpora produce incomparable scores, and scope
///   dominates relevance: a fact about this workspace outranks a
///   generalization at equal textual relevance;
/// - workspace shadows by slug: a slug present in both stores appears once,
///   as the workspace record (the narrower scope wins conflicts);
/// - the user store is SQLite-only: a legacy or missing user directory
///   composes nothing, and a denied user-store recall grant silently yields
///   no user hits — that silence IS the revocation. Other user-store errors
///   degrade fail-open to workspace-only recall, consistent with the
///   subsystem's enforcement posture.
fn compose_user_store_hits(
    hits: &mut Vec<RecallHit>,
    query: &str,
    opts: &RecallOptions,
    include_unconfirmed: bool,
) {
    let Some(user_dir) = opts.user_memory_dir.as_ref() else {
        return;
    };
    let limit = if opts.limit == 0 {
        8
    } else {
        opts.limit.min(200)
    };
    if hits.len() >= limit {
        return;
    }
    let enabled = match store::sqlite_memory_enabled(user_dir) {
        Ok(enabled) => enabled,
        Err(_) => return,
    };
    if !enabled {
        return;
    }
    let user_opts = RecallOptions {
        user_memory_dir: None,
        ..opts.clone()
    };
    let user_hits = MemoryStore::open(user_dir)
        .and_then(|store| store.search(query, user_opts, include_unconfirmed));
    let Ok(user_hits) = user_hits else {
        return;
    };
    let mut taken: std::collections::HashSet<String> =
        hits.iter().map(|hit| hit.slug.clone()).collect();
    for hit in user_hits {
        if hits.len() >= limit {
            break;
        }
        if taken.insert(hit.slug.clone()) {
            hits.push(hit);
        }
    }
}

/// List all topics in the memory index with their metadata.
pub fn list_memory_topics_sync(workspace: &Workspace) -> std::io::Result<Vec<MemoryTopicInfo>> {
    list_memory_topics_from_dir_sync(&workspace.state_dir.join("memory"))
}

pub fn list_memory_topics_from_dir_sync(
    memory_dir: &Path,
) -> std::io::Result<Vec<MemoryTopicInfo>> {
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        return Ok(MemoryStore::open(memory_dir)?
            .list()?
            .into_iter()
            .map(|record| MemoryTopicInfo {
                slug: record.slug,
                title: record.title,
                memory_type: record.memory_type,
                scope: record.scope,
                source: record.source,
                confidence: record.confidence,
                status: record.status,
                source_kind: record.source_kind,
                source_ref: record.source_ref,
                created_at: Some(record.created_at),
                updated_at: Some(record.updated_at),
                description: record.description,
            })
            .collect());
    }
    recover_interrupted_topic_replacements(memory_dir)?;
    let Some(content) = read_memory_index_unlocked(memory_dir)? else {
        return Ok(Vec::new());
    };
    let entries = parse_memory_index_with_metadata(memory_dir, &content);
    Ok(entries
        .into_iter()
        .filter(|entry| entry.metadata.status != MemoryStatus::Tombstone)
        .map(|e| MemoryTopicInfo {
            slug: e.slug,
            title: e.title,
            memory_type: e.metadata.memory_type,
            scope: e.metadata.scope,
            source: e.metadata.source,
            confidence: e.metadata.confidence,
            status: e.metadata.status,
            source_kind: e.metadata.source_kind,
            source_ref: e.metadata.source_ref,
            created_at: e.metadata.created_at,
            updated_at: e.metadata.updated_at,
            description: e.description,
        })
        .collect())
}

/// Read a topic file's full content (including frontmatter).
pub fn read_topic_file_sync(memory_dir: &Path, slug: &str) -> std::io::Result<Option<String>> {
    // Operator inspection bypasses scope visibility: the operator owns every
    // scope and this read is the remediation path for unbound records.
    read_topic_with_purpose_sync(memory_dir, slug, None, &ScopeVisibility::operator())
}

/// Model reads require explicit retrieval permission; operator inspection remains available.
pub fn read_topic_for_model_sync(
    memory_dir: &Path,
    slug: &str,
    visibility: &ScopeVisibility,
) -> std::io::Result<Option<String>> {
    read_topic_with_purpose_sync(
        memory_dir,
        slug,
        Some(MemoryPurpose::ToolRetrieval),
        visibility,
    )
}

fn read_topic_with_purpose_sync(
    memory_dir: &Path,
    slug: &str,
    purpose: Option<MemoryPurpose>,
    visibility: &ScopeVisibility,
) -> std::io::Result<Option<String>> {
    read_topic_in_store_sync(memory_dir, slug, purpose, visibility)
}

/// Read through the workspace store with user-store fallback: global-scoped
/// writes land in the user store, so a read that stopped at the workspace
/// would make them unreachable. The workspace shadows by slug — the
/// narrower scope wins conflicts — and visibility applies identically in
/// both stores. A denied user-store retrieval grant degrades to absent,
/// which is the revocation outcome, not an error the model should see.
pub fn read_topic_with_user_fallback_sync(
    memory_dir: &Path,
    slug: &str,
    visibility: &ScopeVisibility,
    user_memory_dir: Option<&Path>,
) -> std::io::Result<Option<String>> {
    if let Some(document) = read_topic_with_purpose_sync(
        memory_dir,
        slug,
        Some(MemoryPurpose::ToolRetrieval),
        visibility,
    )? {
        return Ok(Some(document));
    }
    let Some(user_dir) = user_memory_dir else {
        return Ok(None);
    };
    if !store::sqlite_memory_enabled(user_dir)? {
        return Ok(None);
    }
    match read_topic_in_store_sync(
        user_dir,
        slug,
        Some(MemoryPurpose::ToolRetrieval),
        visibility,
    ) {
        Ok(document) => Ok(document),
        // Grant denial or store trouble reads as absent: revocation is
        // silent by design, and the workspace copy already had its say.
        Err(_) => Ok(None),
    }
}

fn read_topic_in_store_sync(
    memory_dir: &Path,
    slug: &str,
    purpose: Option<MemoryPurpose>,
    visibility: &ScopeVisibility,
) -> std::io::Result<Option<String>> {
    let _guard = management_guard()?;
    if store::sqlite_memory_enabled(memory_dir)? {
        let store = MemoryStore::open(memory_dir)?;
        if let Some(purpose) = purpose {
            store.require_purpose(purpose)?;
        }
        return Ok(store
            .read(slug)?
            .filter(|record| {
                visibility.permits(
                    record.scope,
                    record.scope_session.as_deref(),
                    record.scope_agent.as_deref(),
                )
            })
            .map(|record| record.document()));
    }
    recover_interrupted_topic_replacements(memory_dir)?;
    let Some(content) = read_topic_document_unlocked(memory_dir, slug)? else {
        return Ok(None);
    };
    let metadata = parse_frontmatter(&content);
    if metadata
        .get("status")
        .and_then(|value| MemoryStatus::parse(value))
        == Some(MemoryStatus::Tombstone)
    {
        return Ok(None);
    }
    if !visibility.permits(
        MemoryScope::parse(metadata.get("scope").map(String::as_str).unwrap_or("")),
        metadata.get("scope_session").map(String::as_str),
        metadata.get("scope_agent").map(String::as_str),
    ) {
        return Ok(None);
    }
    Ok(Some(content))
}

fn read_topic_document_unlocked(memory_dir: &Path, slug: &str) -> std::io::Result<Option<String>> {
    if !is_valid_topic_slug(slug) {
        return Ok(None);
    }
    let topic_path = memory_dir.join("topics").join(format!("{slug}.md"));
    if !safe_topic_path(memory_dir, &topic_path) {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    File::open(topic_path)?
        .take((MAX_TOPIC_DOCUMENT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_TOPIC_DOCUMENT_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "memory topic exceeds its supported size",
        ));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| std::io::Error::new(ErrorKind::InvalidData, "memory topic is not valid UTF-8"))
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryTopicInfo {
    pub slug: String,
    pub title: String,
    pub memory_type: MemoryType,
    pub scope: MemoryScope,
    pub source: String,
    pub confidence: f32,
    pub status: MemoryStatus,
    pub source_kind: MemorySourceKind,
    pub source_ref: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub description: String,
}

// ── Internal types ────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct IndexEntry {
    slug: String,
    title: String,
    description: String,
    metadata: TopicMetadata,
}

// ── Parsing ───────────────────────────────────────────────────────────

fn parse_memory_index_with_metadata(memory_dir: &Path, content: &str) -> Vec<IndexEntry> {
    truncate_memory_index(content)
        .lines()
        .filter_map(|line| parse_memory_index_line(memory_dir, line))
        .collect()
}

fn parse_memory_index_line(memory_dir: &Path, line: &str) -> Option<IndexEntry> {
    let trimmed = line.trim();
    let after_list = trimmed.strip_prefix("- [")?;
    let (title, rest) = after_list.split_once("](topics/")?;
    let (slug, rest) = rest.split_once(".md)")?;
    let description = rest
        .trim_start()
        .trim_start_matches('-')
        .trim_start_matches('\u{2014}')
        .trim()
        .to_string();

    // Determine type from description (first word), for backward compat with
    // index lines written before topic metadata existed.
    let type_from_line = description
        .split_whitespace()
        .next()
        .and_then(MemoryType::parse)
        .unwrap_or(MemoryType::Reference);

    // Try to read full metadata from the topic file's frontmatter.
    let metadata = read_topic_metadata(memory_dir, slug, title, type_from_line)?;

    Some(IndexEntry {
        slug: slug.to_string(),
        title: title.to_string(),
        description,
        metadata,
    })
}

fn read_topic_metadata(
    memory_dir: &Path,
    slug: &str,
    fallback_title: &str,
    fallback_type: MemoryType,
) -> Option<TopicMetadata> {
    let content = read_topic_document_unlocked(memory_dir, slug).ok()??;

    let fm = parse_frontmatter(&content);
    let title = fm
        .get("title")
        .cloned()
        .unwrap_or_else(|| fallback_title.to_string());
    let memory_type = fm
        .get("type")
        .and_then(|v| MemoryType::parse(v))
        .unwrap_or(fallback_type);
    let scope = fm
        .get("scope")
        .map(|v| MemoryScope::parse(v))
        .unwrap_or_default();
    let source = fm.get("source").cloned().unwrap_or_default();
    let confidence = fm
        .get("confidence")
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(0.7);
    let status = match fm.get("status") {
        Some(value) => MemoryStatus::parse(value).unwrap_or(MemoryStatus::Disputed),
        None => MemoryStatus::Confirmed,
    };
    let source_kind = fm
        .get("source_kind")
        .and_then(|value| MemorySourceKind::parse(value))
        .unwrap_or(MemorySourceKind::Unknown);
    let source_ref = memory_source_ref(&fm);
    let created_at = fm.get("created_at").cloned();
    let updated_at = fm.get("updated_at").cloned();

    Some(TopicMetadata {
        title,
        memory_type,
        scope,
        source,
        confidence: confidence.clamp(0.0, 1.0),
        status,
        source_kind,
        source_ref,
        scope_session: fm.get("scope_session").cloned(),
        scope_agent: fm.get("scope_agent").cloned(),
        created_at,
        updated_at,
    })
}

/// Parse YAML frontmatter into a key-value map. Handles simple `key: value` pairs.
#[doc(hidden)]
pub fn parse_frontmatter(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return map;
    };
    for line in rest.lines() {
        if line == "---" {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim().to_string();
            let value = value.trim().to_string();
            if !key.is_empty() {
                map.insert(key, value);
            }
        }
    }
    map
}

// ── Tokenization (CJK-aware) ──────────────────────────────────────────

/// Tokenize text into searchable terms.
///
/// - For CJK characters: generate overlapping bigrams (2-char windows), which
///   provides robust sub-word matching without a dictionary. Individual
///   characters are also added as unigrams (each CJK char is meaningful).
/// - For Latin/Cyrillic/other alphabetic scripts: split on non-alphanumeric
///   boundaries, lowercase, filter by minimum length.
/// - Numbers are kept as-is (regardless of length).
pub(crate) fn tokenize(text: &str) -> BTreeSet<String> {
    let mut terms = BTreeSet::new();
    if text.is_empty() {
        return terms;
    }

    let lower = text.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();

    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];

        if is_cjk_char(ch) {
            // Collect consecutive CJK characters into a run, then produce bigrams.
            let run_start = i;
            while i < chars.len() && is_cjk_char(chars[i]) {
                i += 1;
            }
            let run: String = chars[run_start..i].iter().collect();
            // Add unigrams (single CJK characters are meaningful).
            for c in run.chars() {
                terms.insert(c.to_string());
            }
            // Add bigrams for better phrase matching.
            let run_chars: Vec<char> = run.chars().collect();
            if run_chars.len() >= CJK_BIGRAM_WINDOW {
                for window in run_chars.windows(CJK_BIGRAM_WINDOW) {
                    let bigram: String = window.iter().collect();
                    terms.insert(bigram);
                }
            }
            // Also add the entire CJK run as a term (trigram+).
            if run.chars().count() >= 3 {
                terms.insert(run);
            }
        } else if ch.is_alphanumeric() {
            // Collect a run of alphanumeric (Latin word or number).
            let run_start = i;
            while i < chars.len() && chars[i].is_alphanumeric() && !is_cjk_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[run_start..i].iter().collect();
            if word.len() >= MIN_LATIN_TOKEN_LEN || word.chars().all(|c| c.is_ascii_digit()) {
                terms.insert(word);
            }
        } else {
            i += 1;
        }
    }

    terms
}

/// Check if a character is a CJK Unified Ideograph or related script
/// (Hiragana, Katakana, Hangul). Used by [`tokenize`] for CJK-aware splitting.
fn is_cjk_char(ch: char) -> bool {
    // CJK Unified Ideographs (common)
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
    // CJK Unified Ideographs Extension A
    || ('\u{3400}'..='\u{4dbf}').contains(&ch)
    // CJK Compatibility Ideographs
    || ('\u{f900}'..='\u{faff}').contains(&ch)
    // Hiragana
    || ('\u{3040}'..='\u{309f}').contains(&ch)
    // Katakana
    || ('\u{30a0}'..='\u{30ff}').contains(&ch)
    // Hangul Syllables
    || ('\u{ac00}'..='\u{d7af}').contains(&ch)
    // Hangul Jamo
    || ('\u{1100}'..='\u{11ff}').contains(&ch)
}

// ── File reading helpers ──────────────────────────────────────────────

fn read_topic_snippet(memory_dir: &Path, slug: &str) -> std::io::Result<Option<String>> {
    let Some(content) = read_topic_document_unlocked(memory_dir, slug)? else {
        return Ok(None);
    };
    let metadata = parse_frontmatter(&content);
    if metadata
        .get("status")
        .is_some_and(|value| MemoryStatus::parse(value) == Some(MemoryStatus::Tombstone))
    {
        return Ok(None);
    }
    let body = strip_frontmatter(&content);
    let snippet = truncate_to_byte_boundary(body.trim(), MAX_TOPIC_SNIPPET_BYTES)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if snippet.is_empty() {
        Ok(None)
    } else {
        Ok(Some(snippet))
    }
}

fn read_topic_body_text(memory_dir: &Path, slug: &str) -> std::io::Result<String> {
    let Some(content) = read_topic_document_unlocked(memory_dir, slug)? else {
        return Ok(String::new());
    };
    Ok(strip_frontmatter(&content).to_string())
}

fn safe_topic_path(memory_dir: &Path, topic_path: &Path) -> bool {
    let topics_path = memory_dir.join("topics");
    let Ok(topics_metadata) = std::fs::symlink_metadata(&topics_path) else {
        return false;
    };
    if topics_metadata.file_type().is_symlink() || !topics_metadata.is_dir() {
        return false;
    }
    let Ok(metadata) = std::fs::symlink_metadata(topic_path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return false;
    }
    let Ok(canonical_topics) = std::fs::canonicalize(topics_path) else {
        return false;
    };
    let Ok(canonical_topic) = std::fs::canonicalize(topic_path) else {
        return false;
    };
    canonical_topic.parent() == Some(canonical_topics.as_path())
}

fn is_valid_topic_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 160
        && slug
            .chars()
            .all(|character| character.is_alphanumeric() || character == '-')
}

pub(crate) fn strip_frontmatter(content: &str) -> &str {
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return content;
    };
    if let Some((_, body)) = rest
        .split_once("\n---\n")
        .or_else(|| rest.split_once("\r\n---\r\n"))
    {
        body
    } else {
        content
    }
}

fn truncate_memory_index(content: &str) -> String {
    let byte_limited = truncate_to_byte_boundary(content, MAX_MEMORY_INDEX_BYTES);
    byte_limited
        .lines()
        .take(MAX_MEMORY_INDEX_LINES)
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_to_byte_boundary(content: &str, max_bytes: usize) -> &str {
    if content.len() <= max_bytes {
        return content;
    }
    let mut end = 0;
    for (idx, ch) in content.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &content[..end]
}

// ── Tests ─────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn setup_memory_dir() -> (TempDir, PathBuf) {
        let tmp = TempDir::new().unwrap();
        let memory_dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(memory_dir.join("topics")).unwrap();
        (tmp, memory_dir)
    }

    fn write_topic(memory_dir: &Path, slug: &str, title: &str, mtype: &str, content: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        let doc = format!(
            "---\ntitle: {title}\ntype: {mtype}\ncreated_at: {now}\nupdated_at: {now}\nscope: project\nsource: test\nconfidence: 0.8\n---\n\n{content}\n"
        );
        std::fs::write(memory_dir.join("topics").join(format!("{slug}.md")), doc).unwrap();
    }

    fn write_topic_with_confidence(
        memory_dir: &Path,
        slug: &str,
        title: &str,
        mtype: &str,
        confidence: f32,
        content: &str,
    ) {
        let now = chrono::Utc::now().to_rfc3339();
        let doc = format!(
            "---\ntitle: {title}\ntype: {mtype}\ncreated_at: {now}\nupdated_at: {now}\nscope: project\nsource: test\nconfidence: {confidence}\n---\n\n{content}\n"
        );
        std::fs::write(memory_dir.join("topics").join(format!("{slug}.md")), doc).unwrap();
    }

    fn write_index(memory_dir: &Path, entries: &[(&str, &str, &str)]) {
        let mut index = String::from("# rove Memory\n\n");
        for (slug, title, mtype) in entries {
            index.push_str(&format!("- [{title}](topics/{slug}.md) — {mtype} memory\n"));
        }
        std::fs::write(memory_dir.join("MEMORY.md"), index).unwrap();
    }

    #[test]
    fn cjk_tokenization_produces_unigrams_and_bigrams() {
        let terms = tokenize("数据库配置");
        // Should contain individual characters (unigrams)
        assert!(terms.contains("数"), "should contain unigram 数");
        assert!(terms.contains("据"), "should contain unigram 据");
        // Should contain bigrams
        assert!(terms.contains("数据"), "should contain bigram 数据");
        assert!(terms.contains("据库"), "should contain bigram 据库");
        assert!(terms.contains("库配"), "should contain bigram 库配");
        assert!(terms.contains("配置"), "should contain bigram 配置");
    }

    #[test]
    fn latin_tokenization_lowercases_and_filters_short_words() {
        let terms = tokenize("Database Configuration Setup");
        assert!(terms.contains("database"));
        assert!(terms.contains("configuration"));
        assert!(terms.contains("setup"));
        // Short words (<3 chars) should be filtered
        assert!(!terms.contains("is"));
        assert!(!terms.contains("a"));
    }

    #[test]
    fn mixed_cjk_and_latin_tokenizes_both() {
        let terms = tokenize("数据库 database 配置 config");
        assert!(terms.contains("数据"));
        assert!(terms.contains("database"));
        assert!(terms.contains("配置"));
        assert!(terms.contains("config"));
    }

    #[test]
    fn cjk_recall_finds_relevant_entry() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(
            &dir,
            "db-config",
            "数据库配置",
            "project",
            "MySQL 数据库连接字符串配置，使用环境变量 DATABASE_URL",
        );
        write_index(&dir, &[("db-config", "数据库配置", "project")]);

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "数据库",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(!hits.is_empty(), "CJK query should find the entry");
        assert_eq!(hits[0].slug, "db-config");
    }

    #[test]
    fn japanese_recall_works() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(
            &dir,
            "api-rules",
            "API設計ルール",
            "reference",
            "APIの設計ルールとガイドライン、REST原則に従う",
        );
        write_index(&dir, &[("api-rules", "API設計ルール", "reference")]);

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "設計ルール",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(!hits.is_empty(), "Japanese query should find the entry");
    }

    #[test]
    fn korean_recall_works() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(
            &dir,
            "coding-style",
            "코딩 스타일",
            "project",
            "코딩 스타일 가이드라인, 들여쓰기는 2칸 사용",
        );
        write_index(&dir, &[("coding-style", "코딩 스타일", "project")]);

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "코딩 스타일",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(!hits.is_empty(), "Korean query should find the entry");
    }

    #[test]
    fn rare_terms_rank_higher_than_common_terms() {
        let (_tmp, dir) = setup_memory_dir();
        // "model" is common across many entries; "circuit breaker" is rare
        write_topic(
            &dir,
            "routing",
            "Model Routing",
            "reference",
            "Model client routing with fallback support",
        );
        write_topic(
            &dir,
            "health",
            "Model Health Store",
            "reference",
            "Circuit breaker for model health tracking",
        );
        write_topic(
            &dir,
            "factory",
            "Model Factory",
            "reference",
            "Build model clients from configuration",
        );
        write_topic(
            &dir,
            "circuit-breaker",
            "Circuit Breaker Design",
            "reference",
            "Circuit breaker pattern implementation details",
        );
        write_index(
            &dir,
            &[
                ("routing", "Model Routing", "reference"),
                ("health", "Model Health Store", "reference"),
                ("factory", "Model Factory", "reference"),
                ("circuit-breaker", "Circuit Breaker Design", "reference"),
            ],
        );

        // Query for "circuit breaker" should rank the circuit breaker entry highest
        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "circuit breaker",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(
            hits[0].slug,
            "circuit-breaker",
            "circuit breaker entry should be ranked first, got {:?}",
            hits.iter().map(|h| (&h.slug, h.score)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn type_filter_excludes_other_types() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(
            &dir,
            "user-pref",
            "User Preferences",
            "user",
            "User prefers dark mode and concise responses",
        );
        write_topic(
            &dir,
            "proj-rules",
            "Project Rules",
            "project",
            "Run cargo fmt before committing",
        );
        write_index(
            &dir,
            &[
                ("user-pref", "User Preferences", "user"),
                ("proj-rules", "Project Rules", "project"),
            ],
        );

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "preferences rules",
            RecallOptions {
                limit: 8,
                type_filter: Some(MemoryType::User),
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].memory_type, MemoryType::User);
        assert_eq!(hits[0].slug, "user-pref");
    }

    #[test]
    fn confidence_weighting_affects_scoring() {
        let (_tmp, dir) = setup_memory_dir();
        // Two similar entries, one high confidence one low
        write_topic_with_confidence(
            &dir,
            "high-conf",
            "Important Fact",
            "reference",
            0.95,
            "The database uses PostgreSQL",
        );
        write_topic_with_confidence(
            &dir,
            "low-conf",
            "Important Fact",
            "reference",
            0.3,
            "The database uses PostgreSQL maybe",
        );
        write_index(
            &dir,
            &[
                ("high-conf", "Important Fact", "reference"),
                ("low-conf", "Important Fact", "reference"),
            ],
        );

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "database postgresql",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(hits.len() >= 2);
        assert!(
            hits[0].score > hits[1].score,
            "Higher confidence entry should score higher: {} vs {}",
            hits[0].score,
            hits[1].score
        );
        assert_eq!(hits[0].slug, "high-conf");
    }

    #[test]
    fn backward_compat_with_old_format_topics() {
        // Old format: only title, type, created_at, updated_at; no scope/source/confidence
        let (_tmp, dir) = setup_memory_dir();
        let now = chrono::Utc::now().to_rfc3339();
        let old_doc = format!(
            "---\ntitle: Old Topic\ntype: project\ncreated_at: {now}\nupdated_at: {now}\n---\n\nOld format content here\n"
        );
        std::fs::write(dir.join("topics/old-topic.md"), old_doc).unwrap();
        write_index(&dir, &[("old-topic", "Old Topic", "project")]);

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "old format content",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert_eq!(hits.len(), 1, "Old format entries should still be findable");
        assert_eq!(hits[0].slug, "old-topic");
        assert_eq!(hits[0].scope, MemoryScope::Project); // default
        assert!((hits[0].confidence - 0.7).abs() < 0.01); // default confidence
    }

    #[test]
    fn candidates_are_searchable_for_review_but_not_injected_as_facts() {
        let (_tmp, dir) = setup_memory_dir();
        std::fs::write(
            dir.join("topics/candidate.md"),
            "---\ntitle: Candidate Database Choice\ntype: reference\nscope: project\nsource: llm_tool\nsource_kind: model_inference\nsource_ref: tool_call:01ABC\nstatus: candidate\nconfidence: 0.80\n---\n\nPrefer the Aurora database adapter.\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("topics/deleted.md"),
            "---\ntitle: Deleted Database Choice\ntype: reference\nscope: project\nsource: llm_tool\nstatus: tombstone\n---\n\nPrefer the Aurora database adapter.\n",
        )
        .unwrap();
        write_index(
            &dir,
            &[
                ("candidate", "Candidate Database Choice", "reference"),
                ("deleted", "Deleted Database Choice", "reference"),
            ],
        );
        let options = RecallOptions {
            limit: 8,
            type_filter: None,
            visibility: Default::default(),
            user_memory_dir: None,
        };

        let prompt_hits =
            recall_with_scores_from_dir_sync(&dir, "Aurora database adapter", options.clone())
                .unwrap();
        assert!(prompt_hits.is_empty());

        let review_hits =
            recall_with_candidates_from_dir_sync(&dir, "Aurora database adapter", options).unwrap();
        assert_eq!(review_hits.len(), 1);
        assert_eq!(review_hits[0].slug, "candidate");
        assert_eq!(review_hits[0].status, MemoryStatus::Candidate);
        assert_eq!(review_hits[0].source_kind, MemorySourceKind::ModelInference);
        assert_eq!(read_topic_file_sync(&dir, "deleted").unwrap(), None);
    }

    #[test]
    fn crlf_status_metadata_cannot_bypass_admission_or_deletion() {
        let (_tmp, dir) = setup_memory_dir();
        for status in ["candidate", "disputed", "tombstone", "unrecognized"] {
            std::fs::write(dir.join(format!("topics/{status}.md")), format!(
                "---\r\ntitle: Aurora adapter\r\nstatus: {status}\r\n---\r\nAurora database body\r\n"
            )).unwrap();
        }
        write_index(
            &dir,
            &[
                ("candidate", "Aurora adapter", "project"),
                ("disputed", "Aurora adapter", "project"),
                ("tombstone", "Aurora adapter", "project"),
                ("unrecognized", "Aurora adapter", "project"),
            ],
        );
        assert!(
            recall_with_scores_from_dir_sync(&dir, "Aurora adapter", RecallOptions::default())
                .unwrap()
                .is_empty()
        );
        let review =
            recall_with_candidates_from_dir_sync(&dir, "Aurora adapter", RecallOptions::default())
                .unwrap();
        assert_eq!(review.len(), 3);
        assert!(
            review
                .iter()
                .all(|hit| hit.status != MemoryStatus::Confirmed)
        );
        assert_eq!(read_topic_file_sync(&dir, "tombstone").unwrap(), None);
        let candidate = read_topic_file_sync(&dir, "candidate").unwrap().unwrap();
        assert_eq!(strip_frontmatter(&candidate), "Aurora database body\r\n");
    }

    #[test]
    fn recall_for_prompt_injection_returns_formatted_string() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(&dir, "test-entry", "Test Entry", "project", "Test content");
        write_index(&dir, &[("test-entry", "Test Entry", "project")]);

        let result =
            recall_durable_memory_from_dir_sync(&dir, "test content", 8, Default::default(), None)
                .unwrap();
        assert!(result.is_some());
        let text = result.unwrap();
        assert!(text.contains("# rove Memory"));
        assert!(text.contains("Test Entry"));
    }

    #[test]
    fn empty_query_returns_no_hits() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(&dir, "test", "Test", "project", "content");
        write_index(&dir, &[("test", "Test", "project")]);

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn list_topics_returns_all_entries() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(&dir, "a", "Topic A", "project", "content a");
        write_topic(&dir, "b", "Topic B", "user", "content b");
        write_index(
            &dir,
            &[("a", "Topic A", "project"), ("b", "Topic B", "user")],
        );

        let topics = list_memory_topics_from_dir_sync(&dir).unwrap();
        assert_eq!(topics.len(), 2);
    }

    #[test]
    fn title_match_scores_higher_than_body_match() {
        let (_tmp, dir) = setup_memory_dir();
        write_topic(
            &dir,
            "rust-rules",
            "Rust Coding Rules",
            "project",
            "Use proper error handling in Rust code",
        );
        write_topic(
            &dir,
            "error-handling",
            "Error Handling Guide",
            "reference",
            "Rust error handling patterns with thiserror and anyhow",
        );
        write_index(
            &dir,
            &[
                ("rust-rules", "Rust Coding Rules", "project"),
                ("error-handling", "Error Handling Guide", "reference"),
            ],
        );

        let hits = recall_with_scores_from_dir_sync(
            &dir,
            "error handling",
            RecallOptions {
                limit: 8,
                type_filter: None,
                visibility: Default::default(),
                user_memory_dir: None,
            },
        )
        .unwrap();
        assert_eq!(
            hits[0].slug,
            "error-handling",
            "Title match for 'error handling' should rank higher, got {:?}",
            hits.iter().map(|h| &h.slug).collect::<Vec<_>>()
        );
    }

    #[test]
    fn tokenize_handles_empty_string() {
        let terms = tokenize("");
        assert!(terms.is_empty());
    }

    #[test]
    fn tokenize_handles_numbers() {
        let terms = tokenize("error 404 not found 2024");
        assert!(terms.contains("404"));
        assert!(terms.contains("2024"));
        assert!(terms.contains("error"));
        assert!(terms.contains("found"));
    }
}
