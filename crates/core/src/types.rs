use serde::{Deserialize, Serialize};

/// Unique identity for one tool invocation.
///
/// Defined in `rove-protocol` and re-exported here so existing
/// `rove_core::CallId` imports keep resolving. See that crate for the
/// generation, `Display`, and `FromStr` behaviour.
pub use rove_protocol::CallId;

/// Action normalized from one completed model turn.
#[derive(Debug, Clone)]
pub enum Action {
    Final {
        text: String,
    },
    ToolCall {
        call_id: CallId,
        tool_use_id: Option<String>,
        name: String,
        args: serde_json::Value,
    },
    ToolBatch {
        calls: Vec<ToolCallAction>,
    },
    Malformed {
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct ToolCallAction {
    pub call_id: CallId,
    pub tool_use_id: Option<String>,
    pub name: String,
    pub args: serde_json::Value,
}

/// Operational tool metadata owned by the Agent layer.
///
/// `model_schema` projects this descriptor into the provider-neutral wire
/// schema without leaking safety or scheduling fields to model adapters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    pub destructive: bool,
    pub parallel_safe: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interactive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<ToolCapability>,
}

impl ToolDescriptor {
    pub fn model_schema(&self) -> rove_models::ModelToolSchema {
        rove_models::ModelToolSchema {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCapability {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ToolResult {
    #[schema(value_type = String, format = "ulid")]
    pub call_id: CallId,
    pub output: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mutations: Vec<ToolMutation>,
    #[serde(default)]
    pub metadata: ToolExecutionMetadata,
    /// Rich result detail, when the tool produced one.
    ///
    /// Additive and skipped when absent, so an artifact written by an older
    /// build still deserializes and a consumer that only reads `output` and
    /// `metadata` is unaffected. Boxed to keep `ToolResult` small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<Box<crate::tool_result::ToolOutputEnvelope>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ToolMutation {
    pub path: String,
    pub operation: ToolMutationOperation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// Exact file bytes before/after the mutation, for verified rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolMutationOperation {
    Create,
    Update,
    Delete,
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolExecutionStatus {
    #[default]
    Ok,
    Error,
    Rejected,
    PartialSuccess,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToolRiskLevel {
    #[default]
    Low,
    High,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct FileObservationFact {
    pub path: String,
    pub version: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub total_bytes: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
pub struct ToolExecutionMetadata {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_files: Vec<FileObservationFact>,
    pub status: ToolExecutionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_event_type: Option<String>,
    pub risk_level: ToolRiskLevel,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_paths: Vec<String>,
    pub workspace_changed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diff_summary: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_exit_code: Option<i32>,
}

#[cfg(test)]
mod tests {
    use super::{ToolCapability, ToolDescriptor, ToolMutation};

    #[test]
    fn legacy_mutation_bytes_remain_unchanged_without_versions() {
        let legacy = serde_json::json!({"path":"a.txt","operation":"create","diff":"+a"});
        let mutation: ToolMutation = serde_json::from_value(legacy.clone()).unwrap();
        assert!(mutation.before_version.is_none());
        assert!(mutation.after_version.is_none());
        assert_eq!(serde_json::to_value(mutation).unwrap(), legacy);
    }

    #[test]
    fn model_schema_projection_excludes_operational_metadata() {
        let descriptor = ToolDescriptor {
            name: "write".to_string(),
            description: "Write a file".to_string(),
            parameters: serde_json::json!({"type":"object"}),
            destructive: true,
            parallel_safe: false,
            interactive: false,
            capability_id: Some("workspace.fs.write".to_string()),
            capability: Some(ToolCapability {
                status: "enabled".to_string(),
                feature: None,
                message: None,
            }),
        };

        let value = serde_json::to_value(descriptor.model_schema()).unwrap();

        assert_eq!(value["name"], "write");
        assert_eq!(value["parameters"]["type"], "object");
        assert!(value.get("destructive").is_none());
        assert!(value.get("parallel_safe").is_none());
        assert!(value.get("capability_id").is_none());
        assert!(value.get("capability").is_none());
    }
}
