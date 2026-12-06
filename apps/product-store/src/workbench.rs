//! Product control-plane contracts for the local knowledge workbench.
//!
//! These records hold turn attribution, scheduler settings, editable Skill
//! drafts, and immutable per-run Skill snapshots. Knowledge source/page facts
//! remain in the workspace StateStore; runtime events remain canonical.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    ProductControlId, ProductErrorCode, ProductSessionId, ProductStoreError, ProductWorkspaceId,
};

pub const MIN_KNOWLEDGE_SCAN_INTERVAL_SECONDS: u32 = 15;
pub const MAX_KNOWLEDGE_SCAN_INTERVAL_SECONDS: u32 = 86_400;
pub const DEFAULT_KNOWLEDGE_SCAN_INTERVAL_SECONDS: u32 = 300;
pub const MAX_WORKBENCH_SKILL_REFS: usize = 8;

/// Normalize, validate, and deduplicate through the canonical Agent SkillRef
/// grammar. Trimming is the only normalization; names are never case-folded.
pub fn normalize_skill_refs(refs: Vec<String>) -> Result<Vec<String>, ProductStoreError> {
    if refs.len() > MAX_WORKBENCH_SKILL_REFS {
        return Err(invalid("at most 8 skill_refs may be attached"));
    }
    let mut normalized = Vec::with_capacity(refs.len());
    for raw in refs {
        let value = rove_agents::skill::SkillRef::parse(raw.trim())
            .map_err(|_| {
                invalid("skill ref must use the canonical global:name or workspace:name grammar")
            })?
            .to_string();
        if !normalized.contains(&value) {
            normalized.push(value);
        }
    }
    normalized.sort();
    Ok(normalized)
}

/// Optional workbench behavior attached to one durable product message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ProductTurnWorkbenchRequest {
    #[serde(default)]
    pub skill_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ProductTurnWorkbenchAction>,
}

impl ProductTurnWorkbenchRequest {
    pub fn normalized(mut self) -> Result<Self, ProductStoreError> {
        self.skill_refs = normalize_skill_refs(self.skill_refs)?;
        if let Some(ProductTurnWorkbenchAction::KnowledgeProcess { job_id }) = &mut self.action {
            let normalized = job_id.trim().to_string();
            if normalized.is_empty()
                || normalized.len() > 256
                || normalized.chars().any(char::is_control)
            {
                return Err(invalid("knowledge process job_id is invalid"));
            }
            *job_id = normalized;
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProductTurnWorkbenchAction {
    KnowledgeProcess { job_id: String },
    SkillDistill,
}

/// Stored context for one product message/control, scoped to its session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProductTurnWorkbenchRecord {
    pub product_session_id: ProductSessionId,
    pub control_id: ProductControlId,
    pub skill_refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ProductTurnWorkbenchAction>,
    pub created_at: String,
}

impl ProductTurnWorkbenchRecord {
    pub fn request(&self) -> ProductTurnWorkbenchRequest {
        ProductTurnWorkbenchRequest {
            skill_refs: self.skill_refs.clone(),
            action: self.action.clone(),
        }
    }
}

/// Scheduler-owned settings for one workspace. Missing rows use disabled
/// defaults rather than creating an implicit source or scheduling work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceKnowledgeSettings {
    pub workspace_id: ProductWorkspaceId,
    pub auto_enabled: bool,
    pub interval_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_at: Option<String>,
}

impl WorkspaceKnowledgeSettings {
    pub fn disabled(workspace_id: ProductWorkspaceId) -> Self {
        Self {
            workspace_id,
            auto_enabled: false,
            interval_seconds: DEFAULT_KNOWLEDGE_SCAN_INTERVAL_SECONDS,
            last_scan_at: None,
        }
    }

    pub fn validated(&self) -> Result<Self, ProductStoreError> {
        if !(MIN_KNOWLEDGE_SCAN_INTERVAL_SECONDS..=MAX_KNOWLEDGE_SCAN_INTERVAL_SECONDS)
            .contains(&self.interval_seconds)
        {
            return Err(invalid(
                "knowledge interval_seconds must be between 15 and 86400",
            ));
        }
        if let Some(value) = &self.last_scan_at {
            normalize_timestamp(value)?;
        }
        Ok(self.clone())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillDraftStatus {
    Draft,
    Saved,
}

impl SkillDraftStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Saved => "saved",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProductStoreError> {
        match value {
            "draft" => Ok(Self::Draft),
            "saved" => Ok(Self::Saved),
            _ => Err(ProductStoreError::new(
                ProductErrorCode::ProductStorageFailure,
                "stored Skill draft status is invalid",
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillDraftInput {
    pub workspace_id: ProductWorkspaceId,
    pub session_id: ProductSessionId,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub body: String,
    #[serde(default = "empty_json_array")]
    pub resources_json: String,
}

fn empty_json_array() -> String {
    "[]".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillDraftRecord {
    pub id: String,
    pub workspace_id: ProductWorkspaceId,
    pub session_id: ProductSessionId,
    pub name: String,
    pub description: String,
    pub body: String,
    pub resources_json: String,
    pub status: SkillDraftStatus,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillDraftPage {
    pub drafts: Vec<SkillDraftRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// Explicit per-workspace Skill activation. A missing row means enabled for
/// discovered operator-created Skills; a persisted false survives restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkspaceSkillState {
    pub workspace_id: ProductWorkspaceId,
    pub skill_ref: String,
    pub enabled: bool,
    pub updated_at: String,
}

/// Content and binding facts captured before a run starts. The input excludes
/// run/session ownership and load accounting, which the store supplies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillRunSnapshotInput {
    pub skill_ref: String,
    pub name: String,
    pub version: String,
    pub content_hash: String,
    pub source_label: String,
    pub binding_reason: String,
    pub body: String,
    #[serde(default = "empty_json_array")]
    pub resources_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillRunSnapshot {
    pub run_id: String,
    pub session_id: ProductSessionId,
    pub skill_ref: String,
    pub name: String,
    pub version: String,
    pub content_hash: String,
    pub source_label: String,
    pub binding_reason: String,
    pub body: String,
    pub resources_json: String,
    pub attached_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_at: Option<String>,
    pub load_count: u64,
}

pub(crate) fn normalize_timestamp(value: &str) -> Result<String, ProductStoreError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|value| {
            value
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        })
        .map_err(|_| invalid("timestamp must be an RFC3339 instant"))
}

pub(crate) fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Body-free history projection. Byte/resource counts are computed by SQLite;
/// neither body nor resource payload is selected for a history page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillRunSnapshotSummary {
    pub run_id: String,
    pub session_id: ProductSessionId,
    pub skill_ref: String,
    pub name: String,
    pub version: String,
    pub content_hash: String,
    pub source_label: String,
    pub binding_reason: String,
    pub attached_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loaded_at: Option<String>,
    pub load_count: u64,
    pub body_bytes: usize,
    pub resource_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillRunSnapshotPage {
    pub snapshots: Vec<SkillRunSnapshotSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

pub(crate) fn invalid(message: impl Into<String>) -> ProductStoreError {
    ProductStoreError::new(ProductErrorCode::ProductInvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::normalize_skill_refs;

    #[test]
    fn skill_refs_use_canonical_grammar_and_eight_item_bound() {
        assert!(normalize_skill_refs(vec!["workspace:Uppercase".to_string()]).is_err());
        assert!(normalize_skill_refs(vec!["workspace:under_score".to_string()]).is_err());
        assert!(
            normalize_skill_refs(
                (0..9)
                    .map(|index| format!("global:skill-{index}"))
                    .collect()
            )
            .is_err()
        );
        assert_eq!(
            normalize_skill_refs(vec![
                " workspace:valid-name ".to_string(),
                "workspace:valid-name".to_string(),
            ])
            .unwrap(),
            vec!["workspace:valid-name"]
        );
    }
}
