//! Admission and provenance metadata for durable memory.
//!
//! Memory content still lives in the existing Markdown topic files in this
//! phase. These small, serializable classifications make the admission
//! boundary explicit without changing the storage path or the prompt
//! contract for legacy topics.

use serde::{Deserialize, Serialize};

/// Lifecycle state of a durable memory topic.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    /// Extracted from a model observation and not yet user-confirmed.
    Candidate,
    /// Safe to use as a durable fact under the topic's scope.
    #[default]
    Confirmed,
    /// Conflicting evidence exists and the topic needs review.
    Disputed,
    /// Logically deleted; readers must not return it.
    Tombstone,
}

impl MemoryStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Confirmed => "confirmed",
            Self::Disputed => "disputed",
            Self::Tombstone => "tombstone",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "candidate" => Some(Self::Candidate),
            "confirmed" => Some(Self::Confirmed),
            "disputed" => Some(Self::Disputed),
            "tombstone" | "tombstoned" => Some(Self::Tombstone),
            _ => None,
        }
    }
}

/// Trust category for the evidence that produced a memory.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MemorySourceKind {
    /// The user explicitly stated or confirmed the fact.
    UserExplicit,
    /// The runtime observed the fact while executing a task.
    AgentObservation,
    /// A model inferred the fact without explicit confirmation.
    ModelInference,
    /// The fact came from an external source or imported record.
    External,
    /// Legacy or unspecified provenance.
    #[default]
    Unknown,
}

impl MemorySourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserExplicit => "user_explicit",
            Self::AgentObservation => "agent_observation",
            Self::ModelInference => "model_inference",
            Self::External => "external",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "user_explicit" => Some(Self::UserExplicit),
            "agent_observation" => Some(Self::AgentObservation),
            "model_inference" => Some(Self::ModelInference),
            "external" => Some(Self::External),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

pub(crate) fn contains_sensitive_text(value: &str) -> bool {
    let registry = rove_foundation::secrets::registry();
    if registry.redact_text_with_count(value).1 > 0
        || rove_foundation::secret_patterns::contains_secret_pattern(value)
    {
        return true;
    }
    serde_json::from_str::<serde_json::Value>(value).is_ok_and(|mut json| {
        contains_credential_field(&json) || registry.redact_json_value(&mut json) > 0
    })
}

fn contains_credential_field(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
            rove_foundation::secrets::is_declared_secret_field_name(key)
                || contains_credential_field(value)
        }),
        serde_json::Value::Array(values) => values.iter().any(contains_credential_field),
        _ => false,
    }
}

pub(crate) fn redacted_worker_reason(error: &std::io::Error) -> String {
    let text = error.to_string();
    if serde_json::from_str::<serde_json::Value>(&text)
        .is_ok_and(|value| contains_credential_field(&value))
    {
        return "[REDACTED:credential-bearing worker error]".to_string();
    }
    rove_foundation::secret_patterns::redact_secret_patterns(
        rove_foundation::secrets::registry().redact_text(&text),
    )
    .0
}

#[cfg(test)]
mod tests {
    use super::{MemorySourceKind, MemoryStatus};

    #[test]
    fn credential_fields_are_rejected_without_registered_provider_keys() {
        assert!(super::contains_sensitive_text(
            r#"{"config":[{"api_key":"synthetic-credential"}]}"#
        ));
        assert!(!super::contains_sensitive_text(
            r#"{"token_estimate":42,"total_tokens":100}"#
        ));
        let reason = super::redacted_worker_reason(&std::io::Error::other(
            r#"{"password":"synthetic-credential"}"#,
        ));
        assert!(!reason.contains("synthetic-credential"));
    }

    #[test]
    fn legacy_defaults_are_safe_and_backward_compatible() {
        assert_eq!(MemoryStatus::default(), MemoryStatus::Confirmed);
        assert_eq!(MemorySourceKind::default(), MemorySourceKind::Unknown);
        assert_eq!(
            MemoryStatus::parse("tombstoned"),
            Some(MemoryStatus::Tombstone)
        );
    }
}
