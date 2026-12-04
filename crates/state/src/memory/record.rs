//! Canonical memory identity and revision payload shared by tools and product reads.
use std::io::{Error, ErrorKind};

use serde::{Deserialize, Serialize};

use super::admission::{MemorySourceKind, MemoryStatus};
use super::durable::{MemoryScope, MemoryType, RecallHit};
use super::evidence::{MAX_EVIDENCE_LINKS, MAX_TOTAL_FRAGMENT_BYTES, MemoryEvidenceLink};
use super::management::{self, ManagedMemorySource, ManagedMemoryTopicInfo};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemoryRecord {
    pub id: String,
    pub slug: String,
    pub revision: u64,
    pub title: String,
    pub memory_type: MemoryType,
    pub scope: MemoryScope,
    pub confidence: f32,
    pub description: String,
    #[serde(default)]
    pub content: String,
    pub status: MemoryStatus,
    pub source: String,
    pub source_kind: MemorySourceKind,
    pub source_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_links: Vec<MemoryEvidenceLink>,
    /// Slug of the fact this record replaces, when the write claimed one.
    /// Model-proposed links are claims: the supersession applies only when an
    /// operator confirmation carries the link through `write_user`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// Slug of the confirmed successor, set exactly once by the supersession
    /// transaction and never cleared: deleting the successor must not revive
    /// an outdated fact. System-managed; carried across the record's own
    /// revisions independently of write input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    /// Start of the fact's valid-time interval, canonical RFC3339 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    /// End of the fact's valid-time interval; current-fact surfaces exclude
    /// the record once this instant passes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    /// Machine-authored explanation of the current status, set when the
    /// system itself changes state (derivation-cascade disputes). Operator
    /// and model writes never carry it, so the next write clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    /// Session identity binding for session-scoped records. Runtime-bound at
    /// write time — the model never supplies it; operator writes may rebind
    /// deliberately (the remediation path for unbound legacy records).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_session: Option<String>,
    /// Agent-selector binding (`<source>:<agent_id>`) for agent-scoped
    /// records, bound by the runtime from the resolved run profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_agent: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Canonicalize one operator- or model-supplied valid-time bound. SQL filters
/// compare valid-time lexicographically, which is only sound when every stored
/// value shares one fixed-width format: UTC, microseconds, `Z` suffix.
pub fn canonical_valid_time(raw: &str) -> Option<String> {
    let parsed = chrono::DateTime::parse_from_rfc3339(raw).ok()?;
    Some(
        parsed
            .with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
    )
}

fn valid_temporal_field(value: &Option<String>) -> bool {
    match value {
        None => true,
        Some(raw) => canonical_valid_time(raw).as_deref() == Some(raw.as_str()),
    }
}

fn temporal_bounds_inverted(valid_from: &Option<String>, valid_until: &Option<String>) -> bool {
    match (valid_from, valid_until) {
        (Some(from), Some(until)) => from >= until,
        _ => false,
    }
}

fn valid_slug_field(value: &Option<String>) -> bool {
    match value {
        None => true,
        Some(slug) => management::is_valid_memory_topic_slug(slug),
    }
}

impl MemoryRecord {
    pub(crate) fn validate(&self) -> std::io::Result<()> {
        let single_line = |value: &str, limit: usize| {
            value.len() <= limit && !value.chars().any(char::is_control)
        };
        if !management::is_valid_memory_topic_slug(&self.slug)
            || self.id.parse::<ulid::Ulid>().is_err()
            || self.revision == 0
            || !single_line(&self.title, 256)
            || !single_line(&self.description, 1024)
            || self.content.len() > management::PRODUCT_MEMORY_CONTENT_LIMIT_BYTES
            || self.content.contains('\0')
            || !self.confidence.is_finite()
            || !(0.0..=1.0).contains(&self.confidence)
            || !matches!(
                self.source.as_str(),
                "llm_tool" | "product_settings" | "extraction" | "other" | "unknown"
            )
            || chrono::DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || chrono::DateTime::parse_from_rfc3339(&self.updated_at).is_err()
            || self
                .source_ref
                .as_ref()
                .is_some_and(|reference| !valid_source_ref(reference))
            || self.evidence_links.len() > MAX_EVIDENCE_LINKS
            || self.evidence_links.iter().any(|link| !link.validate())
            || self
                .evidence_links
                .iter()
                .map(MemoryEvidenceLink::byte_len)
                .sum::<usize>()
                > MAX_TOTAL_FRAGMENT_BYTES
            || self
                .evidence_links
                .windows(2)
                .any(|links| links[0] >= links[1])
            || (self.status == MemoryStatus::Tombstone && !self.evidence_links.is_empty())
            || !valid_temporal_field(&self.valid_from)
            || !valid_temporal_field(&self.valid_until)
            || temporal_bounds_inverted(&self.valid_from, &self.valid_until)
            || !valid_slug_field(&self.supersedes)
            || !valid_slug_field(&self.superseded_by)
            || self.supersedes.as_deref() == Some(self.slug.as_str())
            || self.superseded_by.as_deref() == Some(self.slug.as_str())
            || self
                .status_note
                .as_ref()
                .is_some_and(|note| !single_line(note, 512))
            || self
                .scope_session
                .as_ref()
                .is_some_and(|binding| !single_line(binding, 64))
            || self
                .scope_agent
                .as_ref()
                .is_some_and(|binding| !single_line(binding, 256))
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory record is invalid or exceeds its budget",
            ));
        }
        Ok(())
    }

    pub(super) fn recall_hit(&self, score: f64) -> RecallHit {
        let content = self.content.trim();
        let mut end = content.len().min(1200);
        while !content.is_char_boundary(end) {
            end -= 1;
        }
        let snippet = content[..end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        RecallHit {
            slug: self.slug.clone(),
            title: self.title.clone(),
            memory_type: self.memory_type,
            scope: self.scope,
            confidence: self.confidence,
            status: self.status,
            source_kind: self.source_kind,
            score,
            snippet: if snippet.is_empty() {
                None
            } else {
                Some(snippet)
            },
        }
    }

    pub fn document(&self) -> String {
        if self.status == MemoryStatus::Tombstone {
            return format!(
                "---\nstatus: tombstone\nmemory_id: {}\nrevision: {}\nupdated_at: {}\n---\n",
                self.id, self.revision, self.updated_at
            );
        }
        let source_ref = self
            .source_ref
            .as_ref()
            .map(|value| format!("source_ref: {value}\n"))
            .unwrap_or_default();
        let evidence = if self.evidence_links.is_empty() {
            String::new()
        } else {
            // Validated link fields contain only identities, offsets and hashes.
            format!(
                "evidence_links: {}\n",
                serde_json::to_string(&self.evidence_links).expect("serializable evidence links")
            )
        };
        let temporal = [
            ("supersedes", &self.supersedes),
            ("superseded_by", &self.superseded_by),
            ("valid_from", &self.valid_from),
            ("valid_until", &self.valid_until),
            ("status_note", &self.status_note),
            ("scope_session", &self.scope_session),
            ("scope_agent", &self.scope_agent),
        ]
        .iter()
        .filter_map(|(key, value)| value.as_ref().map(|value| format!("{key}: {value}\n")))
        .collect::<String>();
        format!(
            "---\ntitle: {}\ntype: {}\nscope: {}\nsource: {}\nsource_kind: {}\n{source_ref}{evidence}status: {}\nconfidence: {:.2}\ndescription: {}\nmemory_id: {}\nrevision: {}\n{temporal}created_at: {}\nupdated_at: {}\n---\n{}",
            self.title,
            self.memory_type.as_str(),
            self.scope.as_str(),
            self.source,
            self.source_kind.as_str(),
            self.status.as_str(),
            self.confidence,
            self.description,
            self.id,
            self.revision,
            self.created_at,
            self.updated_at,
            self.content,
        )
    }

    pub(crate) fn topic_info(&self) -> ManagedMemoryTopicInfo {
        ManagedMemoryTopicInfo {
            slug: self.slug.clone(),
            title: self.title.clone(),
            memory_type: self.memory_type,
            scope: self.scope,
            confidence: self.confidence,
            status: self.status,
            source_kind: self.source_kind,
            source_ref: self.source_ref.clone(),
            created_at: Some(self.created_at.clone()),
            updated_at: Some(self.updated_at.clone()),
            description: self.description.clone(),
            supersedes: self.supersedes.clone(),
            superseded_by: self.superseded_by.clone(),
            valid_from: self.valid_from.clone(),
            valid_until: self.valid_until.clone(),
            status_note: self.status_note.clone(),
            scope_session: self.scope_session.clone(),
            scope_agent: self.scope_agent.clone(),
            metadata_truncated: false,
            source: match self.source.as_str() {
                "llm_tool" => ManagedMemorySource::LlmTool,
                "product_settings" => ManagedMemorySource::ProductSettings,
                "extraction" => ManagedMemorySource::Extraction,
                "other" => ManagedMemorySource::Other,
                _ => ManagedMemorySource::Unknown,
            },
        }
    }
}

/// Provenance references are either one interactive tool call invocation or
/// one background extraction attempt scoped to a run and a topic slug; both
/// forms are canonical identities, never free text.
fn valid_source_ref(reference: &str) -> bool {
    if reference
        .strip_prefix("tool_call:")
        .and_then(|id| id.parse::<rove_foundation::CallId>().ok())
        .is_some()
    {
        return true;
    }
    let Some(rest) = reference.strip_prefix("extraction:") else {
        return false;
    };
    let mut parts = rest.splitn(2, ':');
    let (Some(run), Some(slug)) = (parts.next(), parts.next()) else {
        return false;
    };
    run.parse::<rove_foundation::types::RunId>()
        .is_ok_and(|run_id| run_id.to_string() == run)
        && management::is_valid_memory_topic_slug(slug)
}
