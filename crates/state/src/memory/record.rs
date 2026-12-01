//! Canonical memory identity and revision payload shared by tools and product reads.
use std::io::{Error, ErrorKind};

use serde::{Deserialize, Serialize};

use super::admission::{MemorySourceKind, MemoryStatus};
use super::durable::{MemoryScope, MemoryType};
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
    pub created_at: String,
    pub updated_at: String,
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
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory record is invalid or exceeds its budget",
            ));
        }
        Ok(())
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
        format!(
            "---\ntitle: {}\ntype: {}\nscope: {}\nsource: {}\nsource_kind: {}\n{source_ref}{evidence}status: {}\nconfidence: {:.2}\ndescription: {}\nmemory_id: {}\nrevision: {}\ncreated_at: {}\nupdated_at: {}\n---\n{}",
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
