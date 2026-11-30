//! Canonical memory identity and revision payload shared by tools and product reads.
use std::io::{Error, ErrorKind};

use serde::{Deserialize, Serialize};

use super::admission::{MemorySourceKind, MemoryStatus};
use super::durable::{MemoryScope, MemoryType};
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
                "llm_tool" | "product_settings" | "other" | "unknown"
            )
            || chrono::DateTime::parse_from_rfc3339(&self.created_at).is_err()
            || chrono::DateTime::parse_from_rfc3339(&self.updated_at).is_err()
            || self.source_ref.as_ref().is_some_and(|reference| {
                reference
                    .strip_prefix("tool_call:")
                    .and_then(|id| id.parse::<rove_foundation::CallId>().ok())
                    .is_none()
            })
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
        format!(
            "---\ntitle: {}\ntype: {}\nscope: {}\nsource: {}\nsource_kind: {}\n{source_ref}status: {}\nconfidence: {:.2}\ndescription: {}\nmemory_id: {}\nrevision: {}\ncreated_at: {}\nupdated_at: {}\n---\n{}",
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
                "other" => ManagedMemorySource::Other,
                _ => ManagedMemorySource::Unknown,
            },
        }
    }
}
