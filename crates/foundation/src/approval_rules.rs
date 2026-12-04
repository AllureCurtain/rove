//! Operator-authored approval choices; tool/model data cannot create these.

use rove_core::ToolError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalRuleScope {
    Session,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRuleChoice {
    pub scope: ApprovalRuleScope,
    /// None grants this tool; Some grants only a literal shell argv prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRule {
    #[serde(default)]
    pub active: bool,
    pub id: String,
    pub tool: String,
    pub scope: ApprovalRuleScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_prefix: Option<String>,
}

/// Bound to one real pending request by the operator's provider adapter.
/// Only the interface handling that request receives this handle.
pub trait ApprovalRuleGrant: std::fmt::Debug + Send + Sync {
    /// Stage an explicit choice; persistence occurs only when the live pending
    /// response is consumed as Approve. The returned request receipt is not a rule id.
    fn grant(&self, choice: &ApprovalRuleChoice) -> Result<String, ToolError>;
}
