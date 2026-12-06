//! Reusable, explicitly attached Skills built on the procedure trust pipeline.
//!
//! A Skill uses the standard `SKILL.md` shape (`name` + `description` frontmatter
//! and a Markdown body), then adapts that source into a full [`ProcedureDocument`].
//! The adapter never reads trust from frontmatter: [`SkillScope`] chooses the
//! [`ProcedureOrigin`], and therefore the [`ProcedureTrust`].
//!
//! A [`SkillRunSnapshot`] owns the exact parsed documents and bounded UTF-8
//! resources admitted for one run. Body and resource projections perform no file
//! I/O. This keeps later disclosure independent of source edits and lets the
//! existing procedure eligibility and hydration checks remain authoritative.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use rove_foundation::boundary::{is_symlink_or_reparse, resolve_workspace_read_path_without_links};
use rove_foundation::prompt_metadata::stable_hash;

use crate::hashing::{composite_hash, content_hash, structured_hash};
use crate::procedure::catalog::{EligibilityContext, ProcedureCatalog};
use crate::procedure::document::{DocumentError, ProcedureDocument};
use crate::procedure::frontmatter::{FrontmatterValue, SplitDocument, split_document};
use crate::procedure::hydration::{HydratedProcedure, hydrate};
use crate::procedure::metadata::{
    PROCEDURE_SCHEMA_VERSION, ProcedureMetadata, ProcedureMode, ProcedureStatus, RiskLevel,
};
use crate::procedure::selection::{ProcedureSelection, SelectionRequest, select_procedures};
use crate::procedure::trust::{ProcedureOrigin, ProcedureProvenance, ProcedureTrust};

/// Skill frontmatter schema understood by this adapter.
pub const SKILL_SCHEMA_VERSION: u16 = 1;
/// Standard Skill names are lowercase alphanumeric/hyphen tokens of at most 64 chars.
pub const MAX_SKILL_NAME_CHARS: usize = 64;
pub const MAX_SKILL_DESCRIPTION_CHARS: usize = 1_024;
pub const MAX_SKILL_TITLE_CHARS: usize = 200;
pub const MAX_SKILL_VERSION_CHARS: usize = 32;
/// Largest UTF-8 resource retained for one Skill reference/template.
pub const MAX_SKILL_RESOURCE_BYTES: usize = 64 * 1024;
pub const MAX_SKILL_RESOURCE_PATH_BYTES: usize = 240;
pub const MAX_SKILL_RESOURCES_PER_RUN: usize = 64;
pub const MAX_SKILL_SNAPSHOT_RESOURCE_BYTES: usize = 1024 * 1024;

const SKILL_FRONTMATTER_KEYS: &[&str] = &[
    "name",
    "description",
    "version",
    "title",
    "tags",
    "references",
];
const SKILL_AGENT_ID: &str = "skill";
const SKILL_ELIGIBILITY_DATE: &str = "1970-01-01";

/// The operator-controlled namespace from which a Skill was loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    /// Explicitly installed by the operator outside the selected workspace.
    Global,
    /// Loaded from the currently authorized workspace Agent source tree.
    Workspace,
}

impl SkillScope {
    pub fn code(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "global" => Some(Self::Global),
            "workspace" => Some(Self::Workspace),
            _ => None,
        }
    }

    /// Trust is a function of the source namespace, never document content.
    pub fn procedure_origin(self) -> ProcedureOrigin {
        match self {
            Self::Global => ProcedureOrigin::OperatorInstalled,
            Self::Workspace => ProcedureOrigin::WorkspacePackage,
        }
    }

    pub fn trust(self) -> ProcedureTrust {
        self.procedure_origin().trust()
    }
}

/// A source-qualified Skill identity, serialized as `global:name` or `workspace:name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SkillRef {
    scope: SkillScope,
    name: String,
}

impl SkillRef {
    pub fn new(scope: SkillScope, name: impl Into<String>) -> Result<Self, SkillError> {
        let name = name.into();
        validate_skill_name(&name).map_err(|reason| SkillError::InvalidReference {
            input: bounded_label(&format!("{}:{name}", scope.code()), 96),
            reason,
        })?;
        Ok(Self { scope, name })
    }

    pub fn parse(value: &str) -> Result<Self, SkillError> {
        let Some((scope, name)) = value.split_once(':') else {
            return Err(SkillError::InvalidReference {
                input: bounded_label(value, 96),
                reason: "expected 'global:name' or 'workspace:name'".to_string(),
            });
        };
        if name.contains(':') {
            return Err(SkillError::InvalidReference {
                input: bounded_label(value, 96),
                reason: "a Skill reference contains exactly one namespace separator".to_string(),
            });
        }
        let scope = SkillScope::parse(scope).ok_or_else(|| SkillError::InvalidReference {
            input: bounded_label(value, 96),
            reason: "unknown Skill source namespace".to_string(),
        })?;
        Self::new(scope, name)
    }

    pub fn scope(&self) -> SkillScope {
        self.scope
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn trust(&self) -> ProcedureTrust {
        self.scope.trust()
    }

    fn procedure_id(&self) -> String {
        format!("{}.{}", self.scope.code(), self.name)
    }

    /// Every adapted document carries a unique explicit-attachment intent. The
    /// ordinary lexical selector can therefore select exactly the refs requested
    /// by a host even when there is no natural-language query.
    fn attachment_intent(&self) -> String {
        format!("rove.skill.attach:{self}")
    }
}

impl fmt::Display for SkillRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.scope.code(), self.name)
    }
}

impl FromStr for SkillRef {
    type Err = SkillError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl Serialize for SkillRef {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SkillRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// Typed Skill loading, eligibility, snapshot, and disclosure failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case", tag = "error")]
pub enum SkillError {
    #[error("invalid Skill reference '{input}': {reason}")]
    InvalidReference { input: String, reason: String },
    #[error("invalid Skill metadata field '{field}': {message}")]
    InvalidMetadata {
        field: String,
        code: String,
        message: String,
    },
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("Skill '{reference}' was not found")]
    NotFound { reference: SkillRef },
    #[error("Skill '{reference}' is disabled: {reason}")]
    Disabled { reference: SkillRef, reason: String },
    #[error("Skill '{reference}' is ineligible: {reasons:?}")]
    Ineligible {
        reference: SkillRef,
        reasons: Vec<String>,
    },
    #[error("Skill '{reference}' is not attached to this run")]
    NotAttached { reference: SkillRef },
    #[error("Skill '{reference}' occurs more than once")]
    Duplicate { reference: SkillRef },
    #[error("Skill attachment for '{reference}' is invalid: {reason}")]
    InvalidBinding { reference: SkillRef, reason: String },
    #[error("Skill catalog exceeds its {max}-entry bound")]
    CatalogTooLarge { max: usize },
    #[error("a run may explicitly attach at most {max} Skills")]
    TooManySkills { max: usize },
    #[error("invalid Skill resource path '{path}': {reason}")]
    InvalidResourcePath { path: String, reason: String },
    #[error("Skill resource '{path}' for '{reference}' could not be read: {reason}")]
    ResourceRead {
        reference: SkillRef,
        path: String,
        reason: String,
    },
    #[error("Skill resource '{path}' for '{reference}' is {len} bytes, over the {max}-byte bound")]
    ResourceTooLarge {
        reference: SkillRef,
        path: String,
        len: usize,
        max: usize,
    },
    #[error("Skill resource '{path}' for '{reference}' is not valid UTF-8")]
    ResourceNotUtf8 { reference: SkillRef, path: String },
    #[error("Skill resource '{path}' for '{reference}' is not attached to this run")]
    MissingResource { reference: SkillRef, path: String },
    #[error("Skill resource '{path}' for '{reference}' occurs more than once")]
    DuplicateResource { reference: SkillRef, path: String },
    #[error("Skill resource '{path}' for '{reference}' does not match its content hash")]
    ResourceHashMismatch { reference: SkillRef, path: String },
    #[error("Skill run exceeds its {max}-resource bound")]
    TooManyResources { max: usize },
    #[error("Skill run resource content exceeds its {max}-byte bound")]
    ResourceBudgetExceeded { max: usize },
    #[error("Skill '{reference}' does not match its parsed document hash")]
    DocumentHashMismatch { reference: SkillRef },
    #[error("Skill '{reference}' content changed after its attachment decision")]
    ContentChanged { reference: SkillRef },
    #[error("Skill run snapshot hash does not match its content")]
    SnapshotHashMismatch,
    #[error("Skill run snapshot is invalid: {reason}")]
    InvalidSnapshot { reason: String },
}

impl SkillError {
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidReference { .. } => "invalid_skill_reference",
            Self::InvalidMetadata { code, .. } => code.as_str(),
            Self::Document(error) => error.code(),
            Self::NotFound { .. } => "skill_not_found",
            Self::Disabled { .. } => "skill_disabled",
            Self::Ineligible { .. } => "skill_ineligible",
            Self::NotAttached { .. } => "skill_not_attached",
            Self::Duplicate { .. } => "duplicate_skill",
            Self::InvalidBinding { .. } => "invalid_skill_binding",
            Self::CatalogTooLarge { .. } => "skill_catalog_too_large",
            Self::TooManySkills { .. } => "too_many_skills",
            Self::InvalidResourcePath { .. } => "invalid_skill_resource_path",
            Self::ResourceRead { .. } => "skill_resource_read_failed",
            Self::ResourceTooLarge { .. } => "skill_resource_too_large",
            Self::ResourceNotUtf8 { .. } => "skill_resource_not_utf8",
            Self::MissingResource { .. } => "skill_resource_missing",
            Self::DuplicateResource { .. } => "duplicate_skill_resource",
            Self::ResourceHashMismatch { .. } => "skill_resource_hash_mismatch",
            Self::TooManyResources { .. } => "too_many_skill_resources",
            Self::ResourceBudgetExceeded { .. } => "skill_resource_budget_exceeded",
            Self::DocumentHashMismatch { .. } => "skill_document_hash_mismatch",
            Self::ContentChanged { .. } => "skill_content_changed",
            Self::SnapshotHashMismatch => "skill_snapshot_hash_mismatch",
            Self::InvalidSnapshot { .. } => "invalid_skill_snapshot",
        }
    }
}

/// Content-free metadata for one parsed Skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillMetadata {
    pub reference: SkillRef,
    pub name: String,
    pub description: String,
    pub version: String,
    pub title: String,
    pub trust: ProcedureTrust,
    pub source_path: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
}

/// Catalog/list projection. It contains metadata and eligibility, never a body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    #[serde(flatten)]
    pub metadata: SkillMetadata,
    pub eligible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ineligibility_codes: Vec<String>,
}

/// One parsed standard Skill and its full internal procedure representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDocument {
    reference: SkillRef,
    description: String,
    title: String,
    version: String,
    tags: BTreeSet<String>,
    references: BTreeSet<String>,
    procedure: ProcedureDocument,
}

impl SkillDocument {
    /// Parse a standard `SKILL.md` document and bind trust to its source scope.
    pub fn parse(
        text: &str,
        scope: SkillScope,
        source_path: impl Into<String>,
    ) -> Result<Self, SkillError> {
        if text.len() > super::procedure::document::MAX_PROCEDURE_BYTES {
            return Err(DocumentError::TooLarge {
                len: text.len(),
                max: super::procedure::document::MAX_PROCEDURE_BYTES,
            }
            .into());
        }
        let split = split_document(text).map_err(DocumentError::from)?;
        reject_unknown_frontmatter(&split)?;

        let name = required_scalar(&split, "name", MAX_SKILL_NAME_CHARS)?;
        let reference = SkillRef::new(scope, name)?;
        let description = required_scalar(&split, "description", MAX_SKILL_DESCRIPTION_CHARS)?;
        let version = optional_scalar(&split, "version", MAX_SKILL_VERSION_CHARS)?
            .unwrap_or_else(|| "0.0.0".to_string());
        let title = optional_scalar(&split, "title", MAX_SKILL_TITLE_CHARS)?
            .unwrap_or_else(|| reference.name().to_string());
        let tags = optional_sequence(&split, "tags", MAX_SKILL_NAME_CHARS)?;
        let references = optional_sequence(&split, "references", 500)?;

        let body = split.body.trim().to_string();
        if body.is_empty() {
            return Err(DocumentError::EmptyBody.into());
        }
        if body.len() > super::procedure::document::MAX_BODY_BYTES {
            return Err(DocumentError::BodyTooLarge {
                len: body.len(),
                max: super::procedure::document::MAX_BODY_BYTES,
            }
            .into());
        }

        let metadata = ProcedureMetadata {
            schema_version: PROCEDURE_SCHEMA_VERSION,
            id: reference.procedure_id(),
            version: version.clone(),
            status: ProcedureStatus::Active,
            title: title.clone(),
            summary: description.clone(),
            mode: ProcedureMode::General,
            agents: BTreeSet::new(),
            intents: BTreeSet::from([reference.attachment_intent()]),
            tags: tags.clone(),
            scope: None,
            workspace_kinds: BTreeSet::new(),
            platforms: BTreeSet::new(),
            required_capabilities: BTreeSet::new(),
            optional_capabilities: BTreeSet::new(),
            risk_level: RiskLevel::Low,
            side_effects: BTreeSet::new(),
            declared_parameters: BTreeSet::new(),
            owner: String::new(),
            reviewed_at: None,
            valid_until: None,
            references: references.clone(),
            supersedes: None,
            conflicts_with: BTreeSet::new(),
        };
        let source_path = bounded_label(&source_path.into(), 240);
        let provenance = ProcedureProvenance::new(
            scope.procedure_origin(),
            source_path,
            content_hash("skill-document", text),
        );
        let document_hash = procedure_document_hash(&metadata, &body);
        let procedure = ProcedureDocument {
            metadata,
            body,
            provenance,
            document_hash,
        };

        Ok(Self {
            reference,
            description,
            title,
            version,
            tags,
            references,
            procedure,
        })
    }

    pub fn reference(&self) -> &SkillRef {
        &self.reference
    }

    pub fn procedure(&self) -> &ProcedureDocument {
        &self.procedure
    }

    pub fn metadata(&self) -> SkillMetadata {
        SkillMetadata {
            reference: self.reference.clone(),
            name: self.reference.name().to_string(),
            description: self.description.clone(),
            version: self.version.clone(),
            title: self.title.clone(),
            trust: self.procedure.trust(),
            source_path: self.procedure.provenance.source_path.clone(),
            content_hash: self.procedure.provenance.content_hash.clone(),
            tags: self.tags.iter().cloned().collect(),
            references: self.references.iter().cloned().collect(),
        }
    }
}

/// Why an explicitly admitted Skill belongs to a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SkillBindingReason {
    /// The host explicitly attached this Skill to the run request.
    ExplicitAttachment,
    /// The host resolved an operator-configured role binding.
    RoleBinding { role_id: String, role_revision: u64 },
}

/// One requested run attachment and its provenance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBinding {
    pub reference: SkillRef,
    pub reason: SkillBindingReason,
}

impl SkillBinding {
    pub fn explicit(reference: SkillRef) -> Self {
        Self {
            reference,
            reason: SkillBindingReason::ExplicitAttachment,
        }
    }

    pub fn role(reference: SkillRef, role_id: impl Into<String>, role_revision: u64) -> Self {
        Self {
            reference,
            reason: SkillBindingReason::RoleBinding {
                role_id: role_id.into(),
                role_revision,
            },
        }
    }
}

/// Host-side catalog controls. Disabled state is supplied by the operator/host;
/// a document cannot enable or disable itself through frontmatter.
#[derive(Debug, Clone, Default)]
pub struct SkillCatalogOptions {
    pub disabled: BTreeSet<SkillRef>,
    pub disabled_reason: Option<String>,
}

/// A validated catalog whose selection input is always explicit Skill refs.
#[derive(Debug, Clone)]
pub struct SkillCatalog {
    documents: BTreeMap<SkillRef, SkillDocument>,
    procedures: ProcedureCatalog,
    disabled: BTreeSet<SkillRef>,
    disabled_reason: Option<String>,
}

impl SkillCatalog {
    pub fn compile(
        documents: impl IntoIterator<Item = SkillDocument>,
        options: SkillCatalogOptions,
    ) -> Result<Self, SkillError> {
        let mut retained = BTreeMap::new();
        for document in documents {
            let reference = document.reference.clone();
            if retained.insert(reference.clone(), document).is_some() {
                return Err(SkillError::Duplicate { reference });
            }
            if retained.len() > super::procedure::catalog::MAX_CATALOG_ENTRIES {
                return Err(SkillError::CatalogTooLarge {
                    max: super::procedure::catalog::MAX_CATALOG_ENTRIES,
                });
            }
        }
        let procedures = procedure_catalog(retained.values());
        Ok(Self {
            documents: retained,
            procedures,
            disabled: options.disabled,
            disabled_reason: options.disabled_reason,
        })
    }

    pub fn from_documents(
        documents: impl IntoIterator<Item = SkillDocument>,
    ) -> Result<Self, SkillError> {
        Self::compile(documents, SkillCatalogOptions::default())
    }

    pub fn len(&self) -> usize {
        self.documents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    pub fn summary(&self, reference: &SkillRef) -> Result<SkillSummary, SkillError> {
        let document = self
            .documents
            .get(reference)
            .ok_or_else(|| SkillError::NotFound {
                reference: reference.clone(),
            })?;
        let mut reasons = self.procedure_ineligibility_codes(reference);
        let disabled = self.disabled.contains(reference);
        if disabled {
            reasons.push("disabled".to_string());
        }
        Ok(SkillSummary {
            metadata: document.metadata(),
            eligible: reasons.is_empty(),
            ineligibility_codes: reasons,
        })
    }

    /// List metadata only. No variant of this projection contains a parsed body.
    pub fn summaries(&self) -> Vec<SkillSummary> {
        self.documents
            .keys()
            .filter_map(|reference| self.summary(reference).ok())
            .collect()
    }

    /// Select exactly the requested refs, with no dependence on a lexical query.
    pub fn select_explicit(
        &self,
        references: &[SkillRef],
    ) -> Result<ProcedureSelection, SkillError> {
        if references.len() > super::procedure::selection::MAX_SELECTED_PROCEDURES {
            return Err(SkillError::TooManySkills {
                max: super::procedure::selection::MAX_SELECTED_PROCEDURES,
            });
        }
        let mut seen = BTreeSet::new();
        for reference in references {
            if !seen.insert(reference.clone()) {
                return Err(SkillError::Duplicate {
                    reference: reference.clone(),
                });
            }
            self.ensure_selectable(reference)?;
        }
        if references.is_empty() {
            return Ok(ProcedureSelection {
                limit: 0,
                ..ProcedureSelection::default()
            });
        }
        let selection = select_procedures(
            &self.procedures,
            &SelectionRequest {
                intents: references.iter().map(SkillRef::attachment_intent).collect(),
                max_selected: Some(references.len()),
                ..SelectionRequest::default()
            },
            None,
        );
        if selection.selected.len() != references.len() {
            return Err(SkillError::InvalidSnapshot {
                reason: "explicit Skill selection did not retain every eligible attachment"
                    .to_string(),
            });
        }
        Ok(selection)
    }

    /// Freeze exact documents/resources for explicitly attached or role-bound Skills.
    pub fn snapshot(
        &self,
        bindings: Vec<SkillBinding>,
        resources: Vec<SkillResource>,
    ) -> Result<SkillRunSnapshot, SkillError> {
        let mut binding_map = BTreeMap::new();
        for binding in bindings {
            validate_binding(&binding)?;
            if binding_map
                .insert(binding.reference.clone(), binding.reason)
                .is_some()
            {
                return Err(SkillError::Duplicate {
                    reference: binding.reference,
                });
            }
        }
        let references = binding_map.keys().cloned().collect::<Vec<_>>();
        let selection = self.select_explicit(&references)?;
        let documents = references
            .iter()
            .map(|reference| {
                self.documents
                    .get(reference)
                    .cloned()
                    .map(|document| (reference.clone(), document))
                    .ok_or_else(|| SkillError::NotFound {
                        reference: reference.clone(),
                    })
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let resource_map = collect_resources(resources, &binding_map)?;
        SkillRunSnapshot::new(documents, resource_map, binding_map, selection)
    }

    fn ensure_selectable(&self, reference: &SkillRef) -> Result<(), SkillError> {
        if self.disabled.contains(reference) {
            return Err(SkillError::Disabled {
                reference: reference.clone(),
                reason: self
                    .disabled_reason
                    .clone()
                    .unwrap_or_else(|| "disabled by operator or host policy".to_string()),
            });
        }
        let Some(document) = self.documents.get(reference) else {
            return Err(SkillError::NotFound {
                reference: reference.clone(),
            });
        };
        let reasons = self.procedure_ineligibility_codes(reference);
        if !reasons.is_empty() || !document.procedure.is_selectable() {
            let mut all_reasons = reasons;
            if all_reasons.is_empty() {
                all_reasons.push("not_selectable_trust".to_string());
            }
            return Err(SkillError::Ineligible {
                reference: reference.clone(),
                reasons: all_reasons,
            });
        }
        Ok(())
    }

    fn procedure_ineligibility_codes(&self, reference: &SkillRef) -> Vec<String> {
        self.procedures
            .get(&reference.procedure_id())
            .map(|entry| {
                entry
                    .eligibility
                    .reasons()
                    .iter()
                    .map(|reason| reason.code().to_string())
                    .collect()
            })
            .unwrap_or_else(|| vec!["not_in_catalog".to_string()])
    }
}

/// Metadata for a bounded resource. The content is deliberately absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillResourceMetadata {
    pub skill: SkillRef,
    pub path: String,
    pub byte_length: usize,
    pub content_hash: String,
}

/// An exact bounded UTF-8 reference/template resource owned by a run snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillResource {
    skill: SkillRef,
    path: String,
    content: String,
    content_hash: String,
    byte_length: usize,
}

impl SkillResource {
    /// Construct an immutable resource from text already read by a trusted service.
    pub fn from_utf8(
        skill: SkillRef,
        path: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, SkillError> {
        let path = normalize_resource_path(&path.into())?;
        let content = content.into();
        if content.len() > MAX_SKILL_RESOURCE_BYTES {
            return Err(SkillError::ResourceTooLarge {
                reference: skill,
                path,
                len: content.len(),
                max: MAX_SKILL_RESOURCE_BYTES,
            });
        }
        let byte_length = content.len();
        // Unlike prose documents, resources are hashed byte-for-byte. Whitespace
        // in a template can be meaningful and must change its identity.
        let content_hash = stable_hash(&content);
        Ok(Self {
            skill,
            path,
            content,
            content_hash,
            byte_length,
        })
    }

    /// Read one resource beneath an operator-selected Skill root.
    ///
    /// Absolute paths, traversal, drive/URI-like paths, and every linked component
    /// are refused. The returned value owns its text; later source edits cannot
    /// change what a run discloses.
    pub fn read_utf8(
        skill: SkillRef,
        skill_root: &Path,
        logical_path: &str,
    ) -> Result<Self, SkillError> {
        let path = normalize_resource_path(logical_path)?;
        let root_metadata =
            std::fs::symlink_metadata(skill_root).map_err(|error| SkillError::ResourceRead {
                reference: skill.clone(),
                path: path.clone(),
                reason: bounded_label(&error.to_string(), 200),
            })?;
        if !root_metadata.is_dir() || is_symlink_or_reparse(&root_metadata) {
            return Err(SkillError::ResourceRead {
                reference: skill,
                path,
                reason: "Skill root is not a real directory".to_string(),
            });
        }
        let resolved =
            resolve_workspace_read_path_without_links(skill_root, &path).map_err(|error| {
                SkillError::InvalidResourcePath {
                    path: path.clone(),
                    reason: bounded_label(&error.to_string(), 200),
                }
            })?;
        let metadata =
            std::fs::symlink_metadata(&resolved).map_err(|error| SkillError::ResourceRead {
                reference: skill.clone(),
                path: path.clone(),
                reason: bounded_label(&error.to_string(), 200),
            })?;
        if !metadata.is_file() || is_symlink_or_reparse(&metadata) {
            return Err(SkillError::ResourceRead {
                reference: skill,
                path,
                reason: "resource is not a regular, non-linked file".to_string(),
            });
        }
        let observed_len = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
        if observed_len > MAX_SKILL_RESOURCE_BYTES {
            return Err(SkillError::ResourceTooLarge {
                reference: skill,
                path,
                len: observed_len,
                max: MAX_SKILL_RESOURCE_BYTES,
            });
        }
        let file = std::fs::File::open(&resolved).map_err(|error| SkillError::ResourceRead {
            reference: skill.clone(),
            path: path.clone(),
            reason: bounded_label(&error.to_string(), 200),
        })?;
        let mut bytes = Vec::with_capacity(observed_len.min(8 * 1024));
        file.take((MAX_SKILL_RESOURCE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| SkillError::ResourceRead {
                reference: skill.clone(),
                path: path.clone(),
                reason: bounded_label(&error.to_string(), 200),
            })?;
        if bytes.len() > MAX_SKILL_RESOURCE_BYTES {
            return Err(SkillError::ResourceTooLarge {
                reference: skill,
                path,
                len: bytes.len(),
                max: MAX_SKILL_RESOURCE_BYTES,
            });
        }
        let content = String::from_utf8(bytes).map_err(|_| SkillError::ResourceNotUtf8 {
            reference: skill.clone(),
            path: path.clone(),
        })?;
        Self::from_utf8(skill, path, content)
    }

    pub fn metadata(&self) -> SkillResourceMetadata {
        SkillResourceMetadata {
            skill: self.skill.clone(),
            path: self.path.clone(),
            byte_length: self.byte_length,
            content_hash: self.content_hash.clone(),
        }
    }

    fn validate(&self) -> Result<(), SkillError> {
        let normalized = normalize_resource_path(&self.path)?;
        if normalized != self.path
            || self.byte_length != self.content.len()
            || self.content_hash != stable_hash(&self.content)
        {
            return Err(SkillError::ResourceHashMismatch {
                reference: self.skill.clone(),
                path: self.path.clone(),
            });
        }
        if self.content.len() > MAX_SKILL_RESOURCE_BYTES {
            return Err(SkillError::ResourceTooLarge {
                reference: self.skill.clone(),
                path: self.path.clone(),
                len: self.content.len(),
                max: MAX_SKILL_RESOURCE_BYTES,
            });
        }
        Ok(())
    }
}

/// An on-demand body projection backed by the existing procedure hydration checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBodyProjection {
    pub skill: SkillRef,
    pub binding_reason: SkillBindingReason,
    pub document_hash: String,
    pub procedure: HydratedProcedure,
}

/// An on-demand resource projection from immutable run-owned content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillResourceProjection {
    pub skill: SkillRef,
    pub binding_reason: SkillBindingReason,
    pub path: String,
    pub content: String,
    pub content_hash: String,
}

/// The immutable Skill source generation admitted for one run.
///
/// Maps are private and ordered. Construction recomputes the snapshot identity;
/// deserialization can be checked with [`Self::validate`]. All body/resource reads
/// are projections from these owned values, never fresh filesystem reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRunSnapshot {
    schema_version: u16,
    documents: BTreeMap<SkillRef, SkillDocument>,
    resources: BTreeMap<SkillRef, BTreeMap<String, SkillResource>>,
    bindings: BTreeMap<SkillRef, SkillBindingReason>,
    selection: ProcedureSelection,
    snapshot_hash: String,
}

impl SkillRunSnapshot {
    fn new(
        documents: BTreeMap<SkillRef, SkillDocument>,
        resources: BTreeMap<SkillRef, BTreeMap<String, SkillResource>>,
        bindings: BTreeMap<SkillRef, SkillBindingReason>,
        selection: ProcedureSelection,
    ) -> Result<Self, SkillError> {
        let mut snapshot = Self {
            schema_version: SKILL_SCHEMA_VERSION,
            documents,
            resources,
            bindings,
            selection,
            snapshot_hash: String::new(),
        };
        snapshot.snapshot_hash = compute_snapshot_hash(&snapshot);
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub fn snapshot_hash(&self) -> &str {
        &self.snapshot_hash
    }

    pub fn len(&self) -> usize {
        self.documents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    /// Metadata and binding reasons for attached Skills, without any bodies.
    pub fn summaries(&self) -> Vec<SkillSummary> {
        self.documents
            .values()
            .map(|document| SkillSummary {
                metadata: document.metadata(),
                eligible: true,
                ineligibility_codes: Vec::new(),
            })
            .collect()
    }

    pub fn binding_reason(&self, reference: &SkillRef) -> Result<&SkillBindingReason, SkillError> {
        self.bindings
            .get(reference)
            .ok_or_else(|| SkillError::NotAttached {
                reference: reference.clone(),
            })
    }

    pub fn resource_metadata(
        &self,
        reference: &SkillRef,
    ) -> Result<Vec<SkillResourceMetadata>, SkillError> {
        self.binding_reason(reference)?;
        Ok(self
            .resources
            .get(reference)
            .into_iter()
            .flat_map(|resources| resources.values())
            .map(SkillResource::metadata)
            .collect())
    }

    /// Exact parsed source body retained for durable history. Unlike `body()`,
    /// this is not the 16 KiB prompt-bounded hydration projection.
    pub fn source_body(&self, reference: &SkillRef) -> Result<&str, SkillError> {
        let document = self
            .documents
            .get(reference)
            .ok_or_else(|| SkillError::NotAttached {
                reference: reference.clone(),
            })?;
        self.validate()?;
        Ok(document.procedure.body.as_str())
    }

    /// Disclose a selected body using `procedure::hydration::hydrate` against
    /// the exact document generation retained in this snapshot.
    pub fn body(&self, reference: &SkillRef) -> Result<SkillBodyProjection, SkillError> {
        let document = self
            .documents
            .get(reference)
            .ok_or_else(|| SkillError::NotAttached {
                reference: reference.clone(),
            })?;
        let binding_reason = self.binding_reason(reference)?.clone();
        let selected = self
            .selection
            .selected
            .iter()
            .find(|selected| selected.reference.id == reference.procedure_id())
            .ok_or_else(|| SkillError::InvalidSnapshot {
                reason: format!("attached Skill '{reference}' has no explicit selection"),
            })?;
        let catalog = procedure_catalog(self.documents.values());
        let procedure = hydrate(selected, &catalog).map_err(|error| match error.code() {
            "content_changed" => SkillError::ContentChanged {
                reference: reference.clone(),
            },
            "not_selectable" | "not_eligible" => SkillError::Ineligible {
                reference: reference.clone(),
                reasons: vec![error.code().to_string()],
            },
            _ => SkillError::InvalidSnapshot {
                reason: format!("Skill hydration failed: {}", error.code()),
            },
        })?;
        // Hydration checks source identity/eligibility; this additionally checks
        // the owned document bytes, resource hashes, bindings, and snapshot hash.
        self.validate()?;
        Ok(SkillBodyProjection {
            skill: reference.clone(),
            binding_reason,
            document_hash: document.procedure.document_hash.clone(),
            procedure,
        })
    }

    /// Disclose a resource only if it was attached to the same Skill/run and its
    /// exact content still matches the recorded byte hash.
    pub fn resource(
        &self,
        reference: &SkillRef,
        path: &str,
    ) -> Result<SkillResourceProjection, SkillError> {
        let path = normalize_resource_path(path)?;
        let binding_reason = self.binding_reason(reference)?.clone();
        let resource = self
            .resources
            .get(reference)
            .and_then(|resources| resources.get(&path))
            .ok_or_else(|| SkillError::MissingResource {
                reference: reference.clone(),
                path: path.clone(),
            })?;
        resource.validate()?;
        self.validate()?;
        Ok(SkillResourceProjection {
            skill: reference.clone(),
            binding_reason,
            path: resource.path.clone(),
            content: resource.content.clone(),
            content_hash: resource.content_hash.clone(),
        })
    }

    /// Validate a restored snapshot before using it for resume or disclosure.
    pub fn validate(&self) -> Result<(), SkillError> {
        if self.schema_version != SKILL_SCHEMA_VERSION {
            return Err(SkillError::InvalidSnapshot {
                reason: format!(
                    "unsupported Skill snapshot schema {}; expected {}",
                    self.schema_version, SKILL_SCHEMA_VERSION
                ),
            });
        }
        if self.bindings.len() != self.documents.len()
            || self.selection.selected.len() != self.documents.len()
        {
            return Err(SkillError::InvalidSnapshot {
                reason: "document, binding, and explicit selection counts differ".to_string(),
            });
        }
        for (reference, reason) in &self.bindings {
            validate_binding(&SkillBinding {
                reference: reference.clone(),
                reason: reason.clone(),
            })?;
        }
        for (reference, document) in &self.documents {
            if &document.reference != reference {
                return Err(SkillError::InvalidSnapshot {
                    reason: "document is stored under a different Skill reference".to_string(),
                });
            }
            validate_document(document)?;
            if !self.bindings.contains_key(reference) {
                return Err(SkillError::InvalidSnapshot {
                    reason: format!("Skill '{reference}' has no attachment reason"),
                });
            }
            let selected = self
                .selection
                .selected
                .iter()
                .find(|selected| selected.reference.id == reference.procedure_id())
                .ok_or_else(|| SkillError::InvalidSnapshot {
                    reason: format!("Skill '{reference}' has no explicit selection"),
                })?;
            if selected.reference != document.procedure.reference() {
                return Err(SkillError::InvalidSnapshot {
                    reason: format!(
                        "Skill '{reference}' selection identity differs from its document"
                    ),
                });
            }
        }
        let mut resource_count = 0usize;
        let mut resource_bytes = 0usize;
        for (reference, resources) in &self.resources {
            if !self.bindings.contains_key(reference) {
                return Err(SkillError::MissingResource {
                    reference: reference.clone(),
                    path: resources
                        .keys()
                        .next()
                        .cloned()
                        .unwrap_or_else(|| "<unknown>".to_string()),
                });
            }
            for (path, resource) in resources {
                resource_count += 1;
                resource_bytes = resource_bytes.saturating_add(resource.content.len());
                if &resource.skill != reference || &resource.path != path {
                    return Err(SkillError::InvalidSnapshot {
                        reason: "resource is stored under a different Skill or logical path"
                            .to_string(),
                    });
                }
                resource.validate()?;
            }
        }
        if resource_count > MAX_SKILL_RESOURCES_PER_RUN {
            return Err(SkillError::TooManyResources {
                max: MAX_SKILL_RESOURCES_PER_RUN,
            });
        }
        if resource_bytes > MAX_SKILL_SNAPSHOT_RESOURCE_BYTES {
            return Err(SkillError::ResourceBudgetExceeded {
                max: MAX_SKILL_SNAPSHOT_RESOURCE_BYTES,
            });
        }
        if compute_snapshot_hash(self) != self.snapshot_hash {
            return Err(SkillError::SnapshotHashMismatch);
        }
        Ok(())
    }
}

fn procedure_catalog<'a>(
    documents: impl IntoIterator<Item = &'a SkillDocument>,
) -> ProcedureCatalog {
    let mut eligibility =
        EligibilityContext::new(SKILL_AGENT_ID, std::env::consts::OS, SKILL_ELIGIBILITY_DATE);
    // UserInstalled is eligible only because SkillScope::Global represents an
    // explicit operator installation. There is no RuntimeSupplied SkillScope.
    eligibility
        .allowed_trust_levels
        .insert(ProcedureTrust::UserInstalled);
    ProcedureCatalog::build(
        documents
            .into_iter()
            .map(|document| document.procedure.clone()),
        &eligibility,
    )
}

fn procedure_document_hash(metadata: &ProcedureMetadata, body: &str) -> String {
    composite_hash(
        "procedure",
        &[
            &structured_hash("procedure-metadata", metadata),
            &content_hash("procedure-body", body),
        ],
    )
}

fn validate_document(document: &SkillDocument) -> Result<(), SkillError> {
    let procedure = &document.procedure;
    if procedure.metadata.id != document.reference.procedure_id()
        || procedure.metadata.version != document.version
        || procedure.metadata.title != document.title
        || procedure.metadata.summary != document.description
        || procedure.metadata.tags != document.tags
        || procedure.metadata.references != document.references
        || !procedure
            .metadata
            .intents
            .contains(&document.reference.attachment_intent())
        || procedure.provenance.trust != procedure.provenance.origin.trust()
        || procedure.provenance.origin != document.reference.scope.procedure_origin()
    {
        return Err(SkillError::InvalidSnapshot {
            reason: format!(
                "Skill '{}' metadata or source trust is inconsistent",
                document.reference
            ),
        });
    }
    if procedure.document_hash != procedure_document_hash(&procedure.metadata, &procedure.body) {
        return Err(SkillError::DocumentHashMismatch {
            reference: document.reference.clone(),
        });
    }
    Ok(())
}

fn collect_resources(
    resources: Vec<SkillResource>,
    bindings: &BTreeMap<SkillRef, SkillBindingReason>,
) -> Result<BTreeMap<SkillRef, BTreeMap<String, SkillResource>>, SkillError> {
    let mut retained: BTreeMap<SkillRef, BTreeMap<String, SkillResource>> = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut count = 0usize;
    for resource in resources {
        resource.validate()?;
        if !bindings.contains_key(&resource.skill) {
            return Err(SkillError::MissingResource {
                reference: resource.skill.clone(),
                path: resource.path.clone(),
            });
        }
        count += 1;
        if count > MAX_SKILL_RESOURCES_PER_RUN {
            return Err(SkillError::TooManyResources {
                max: MAX_SKILL_RESOURCES_PER_RUN,
            });
        }
        total_bytes = total_bytes.saturating_add(resource.content.len());
        if total_bytes > MAX_SKILL_SNAPSHOT_RESOURCE_BYTES {
            return Err(SkillError::ResourceBudgetExceeded {
                max: MAX_SKILL_SNAPSHOT_RESOURCE_BYTES,
            });
        }
        let skill_resources = retained.entry(resource.skill.clone()).or_default();
        if skill_resources
            .insert(resource.path.clone(), resource.clone())
            .is_some()
        {
            return Err(SkillError::DuplicateResource {
                reference: resource.skill,
                path: resource.path,
            });
        }
    }
    Ok(retained)
}

fn validate_binding(binding: &SkillBinding) -> Result<(), SkillError> {
    if let SkillBindingReason::RoleBinding {
        role_id,
        role_revision,
    } = &binding.reason
        && (role_id.trim().is_empty()
            || role_id.len() > 128
            || role_id.chars().any(char::is_control)
            || *role_revision == 0)
    {
        return Err(SkillError::InvalidBinding {
            reference: binding.reference.clone(),
            reason: "role bindings need a bounded role id and a positive revision".to_string(),
        });
    }
    Ok(())
}

fn compute_snapshot_hash(snapshot: &SkillRunSnapshot) -> String {
    #[derive(Serialize)]
    struct SnapshotIdentity<'a> {
        schema_version: u16,
        documents: &'a BTreeMap<SkillRef, SkillDocument>,
        resources: &'a BTreeMap<SkillRef, BTreeMap<String, SkillResource>>,
        bindings: &'a BTreeMap<SkillRef, SkillBindingReason>,
        selection: &'a ProcedureSelection,
    }
    structured_hash(
        "skill-run-snapshot",
        &SnapshotIdentity {
            schema_version: snapshot.schema_version,
            documents: &snapshot.documents,
            resources: &snapshot.resources,
            bindings: &snapshot.bindings,
            selection: &snapshot.selection,
        },
    )
}

fn validate_skill_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.chars().count() > MAX_SKILL_NAME_CHARS {
        return Err(format!(
            "Skill name must contain 1..={MAX_SKILL_NAME_CHARS} characters"
        ));
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("Skill name cannot start or end with '-'".to_string());
    }
    if !name.chars().all(|character| {
        character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
    }) {
        return Err(
            "Skill name may contain only lowercase ASCII letters, digits, and '-'".to_string(),
        );
    }
    Ok(())
}

fn reject_unknown_frontmatter(document: &SplitDocument) -> Result<(), SkillError> {
    for key in document.frontmatter.keys() {
        if !SKILL_FRONTMATTER_KEYS.contains(&key.as_str()) {
            return Err(metadata_error(
                key,
                "unknown_key",
                "key is not part of the standard Skill schema; trust and execution policy cannot be self-declared",
            ));
        }
    }
    Ok(())
}

fn required_scalar(
    document: &SplitDocument,
    key: &str,
    max_chars: usize,
) -> Result<String, SkillError> {
    let Some(value) = document.frontmatter.get(key) else {
        return Err(metadata_error(
            key,
            "missing_field",
            "required field is absent",
        ));
    };
    let FrontmatterValue::Scalar(value) = value else {
        return Err(metadata_error(key, "expected_scalar", "expected a scalar"));
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(metadata_error(key, "empty_field", "value is empty"));
    }
    if value.chars().count() > max_chars {
        return Err(metadata_error(
            key,
            "field_too_long",
            format!("value exceeds {max_chars} characters"),
        ));
    }
    Ok(value.to_string())
}

fn optional_scalar(
    document: &SplitDocument,
    key: &str,
    max_chars: usize,
) -> Result<Option<String>, SkillError> {
    document
        .frontmatter
        .contains_key(key)
        .then(|| required_scalar(document, key, max_chars))
        .transpose()
}

fn optional_sequence(
    document: &SplitDocument,
    key: &str,
    max_chars: usize,
) -> Result<BTreeSet<String>, SkillError> {
    let Some(value) = document.frontmatter.get(key) else {
        return Ok(BTreeSet::new());
    };
    let FrontmatterValue::Sequence(items) = value else {
        return Err(metadata_error(
            key,
            "expected_sequence",
            "expected a sequence such as [one, two]",
        ));
    };
    let mut retained = BTreeSet::new();
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            return Err(metadata_error(
                key,
                "empty_item",
                "sequence has an empty item",
            ));
        }
        if item.chars().count() > max_chars {
            return Err(metadata_error(
                key,
                "item_too_long",
                format!("item exceeds {max_chars} characters"),
            ));
        }
        if !retained.insert(item.to_string()) {
            return Err(metadata_error(
                key,
                "duplicate_item",
                "sequence contains a duplicate item",
            ));
        }
    }
    Ok(retained)
}

fn metadata_error(field: &str, code: &str, message: impl Into<String>) -> SkillError {
    SkillError::InvalidMetadata {
        field: bounded_label(field, 64),
        code: code.to_string(),
        message: bounded_label(&message.into(), 240),
    }
}

/// Validate and normalize a logical resource path without performing I/O.
pub fn normalize_resource_path(path: &str) -> Result<String, SkillError> {
    let invalid = |reason: &str| SkillError::InvalidResourcePath {
        path: bounded_label(path, MAX_SKILL_RESOURCE_PATH_BYTES),
        reason: reason.to_string(),
    };
    if path.is_empty() || path.len() > MAX_SKILL_RESOURCE_PATH_BYTES {
        return Err(invalid("resource path is empty or too long"));
    }
    if path.starts_with('/') || path.starts_with('\\') || path.contains(':') {
        return Err(invalid(
            "absolute, drive-qualified, and URI-like paths are not allowed",
        ));
    }
    if path.contains('\\') || path.chars().any(char::is_control) {
        return Err(invalid(
            "use portable '/' separators and printable characters",
        ));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(invalid(
                "empty, '.' and '..' path components are not allowed",
            ));
        }
    }
    Ok(path.to_string())
}

fn bounded_label(value: &str, max_chars: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const MINIMAL: &str = "---\nname: review\nsummary: ignored\n---\n\n# Steps\n\nBODY_SENTINEL\n";

    fn minimal() -> String {
        "---\nname: review\ndescription: Review a change carefully.\n---\n\n# Steps\n\nRead the diff.\n"
            .to_string()
    }

    fn document(text: &str, scope: SkillScope) -> SkillDocument {
        SkillDocument::parse(text, scope, "skills/review/SKILL.md").unwrap()
    }

    fn reference(scope: SkillScope) -> SkillRef {
        SkillRef::new(scope, "review").unwrap()
    }

    fn snapshot_with_resource() -> SkillRunSnapshot {
        let skill = reference(SkillScope::Workspace);
        let catalog =
            SkillCatalog::from_documents([document(&minimal(), SkillScope::Workspace)]).unwrap();
        catalog
            .snapshot(
                vec![SkillBinding::explicit(skill.clone())],
                vec![
                    SkillResource::from_utf8(skill, "references/checklist.md", "ORIGINAL_RESOURCE")
                        .unwrap(),
                ],
            )
            .unwrap()
    }

    #[test]
    fn minimal_standard_skill_parses_with_conservative_procedure_metadata() {
        let parsed = document(&minimal(), SkillScope::Workspace);

        assert_eq!(parsed.reference().to_string(), "workspace:review");
        assert_eq!(parsed.version, "0.0.0");
        assert_eq!(parsed.title, "review");
        assert_eq!(parsed.procedure.trust(), ProcedureTrust::WorkspaceTrusted);
        assert_eq!(parsed.procedure.metadata.status, ProcedureStatus::Active);
        assert_eq!(parsed.procedure.metadata.mode, ProcedureMode::General);
        assert_eq!(parsed.procedure.metadata.risk_level, RiskLevel::Low);
        assert!(parsed.procedure.body.contains("Read the diff"));
        assert_eq!(
            serde_json::to_value(parsed.reference()).unwrap(),
            serde_json::json!("workspace:review")
        );
    }

    #[test]
    fn full_frontmatter_adapts_into_typed_procedure_metadata() {
        let parsed = document(
            "---\nname: review\ndescription: Review a release: check safety and evidence.\nversion: 2.1.0\ntitle: Release review\ntags: [release, safety]\nreferences: [references/checklist.md, https://example.test/runbook]\n---\n\n# Verify\n\nRead the checklist.\n",
            SkillScope::Global,
        );

        assert_eq!(parsed.reference().to_string(), "global:review");
        assert_eq!(parsed.version, "2.1.0");
        assert_eq!(parsed.title, "Release review");
        assert_eq!(
            parsed.tags,
            BTreeSet::from(["release".into(), "safety".into()])
        );
        assert!(parsed.references.contains("references/checklist.md"));
        assert!(parsed.references.contains("https://example.test/runbook"));
        assert_eq!(parsed.procedure.metadata.id, "global.review");
        assert_eq!(parsed.procedure.metadata.summary, parsed.description);
        assert_eq!(parsed.procedure.metadata.title, "Release review");
        assert_eq!(parsed.procedure.metadata.references, parsed.references);
        assert!(
            parsed
                .procedure
                .metadata
                .intents
                .contains(&parsed.reference.attachment_intent())
        );
        assert_eq!(parsed.procedure.trust(), ProcedureTrust::UserInstalled);
    }

    #[test]
    fn self_declared_trust_and_execution_fields_are_rejected() {
        for field in ["trust: builtin_trusted", "hooks: [run]", "approval: auto"] {
            let text = minimal().replace("---\n\n# Steps", &format!("{field}\n---\n\n# Steps"));
            let error = SkillDocument::parse(&text, SkillScope::Workspace, "SKILL.md").unwrap_err();
            assert_eq!(error.code(), "unknown_key");
        }
    }

    #[test]
    fn global_and_workspace_origins_have_distinct_source_derived_trust() {
        let global = document(&minimal(), SkillScope::Global);
        let workspace = document(&minimal(), SkillScope::Workspace);

        assert_eq!(global.procedure.trust(), ProcedureTrust::UserInstalled);
        assert_eq!(
            workspace.procedure.trust(),
            ProcedureTrust::WorkspaceTrusted
        );
        assert_ne!(global.reference(), workspace.reference());
        assert_ne!(
            global.procedure.provenance.origin,
            workspace.procedure.provenance.origin
        );
    }

    #[test]
    fn explicit_global_attachment_selects_without_any_lexical_query() {
        let skill = reference(SkillScope::Global);
        let catalog =
            SkillCatalog::from_documents([document(&minimal(), SkillScope::Global)]).unwrap();

        let snapshot = catalog
            .snapshot(vec![SkillBinding::explicit(skill.clone())], Vec::new())
            .unwrap();
        let projected = snapshot.body(&skill).unwrap();

        assert_eq!(snapshot.len(), 1);
        assert!(projected.procedure.body.contains("Read the diff"));
        assert_eq!(projected.skill, skill);
        assert!(matches!(
            projected.binding_reason,
            SkillBindingReason::ExplicitAttachment
        ));
    }

    #[test]
    fn missing_disabled_and_ineligible_skills_are_explicit_errors() {
        let skill = reference(SkillScope::Workspace);
        let catalog =
            SkillCatalog::from_documents([document(&minimal(), SkillScope::Workspace)]).unwrap();
        let missing = SkillRef::new(SkillScope::Workspace, "missing").unwrap();
        assert_eq!(
            catalog.select_explicit(&[missing]).unwrap_err().code(),
            "skill_not_found"
        );

        let disabled = SkillCatalog::compile(
            [document(&minimal(), SkillScope::Workspace)],
            SkillCatalogOptions {
                disabled: BTreeSet::from([skill.clone()]),
                disabled_reason: Some("disabled by test".to_string()),
            },
        )
        .unwrap();
        assert_eq!(
            disabled
                .select_explicit(std::slice::from_ref(&skill))
                .unwrap_err()
                .code(),
            "skill_disabled"
        );

        let mut ineligible = document(&minimal(), SkillScope::Workspace);
        ineligible.procedure.provenance.origin = ProcedureOrigin::RuntimeSupplied;
        ineligible.procedure.provenance.trust = ProcedureTrust::ExternalUntrusted;
        let catalog = SkillCatalog::from_documents([ineligible]).unwrap();
        let error = catalog.select_explicit(&[skill]).unwrap_err();
        assert_eq!(error.code(), "skill_ineligible");
        assert!(error.to_string().contains("not_selectable_trust"));
    }

    #[test]
    fn resource_paths_reject_traversal_absolute_and_linked_escapes() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("skill");
        fs::create_dir_all(root.join("references")).unwrap();
        fs::write(root.join("references/checklist.md"), "safe").unwrap();
        fs::write(temp.path().join("outside.md"), "outside").unwrap();
        let skill = reference(SkillScope::Workspace);

        for path in [
            "../outside.md",
            "/etc/passwd",
            "C:/secret",
            "references/../x.md",
        ] {
            let error = SkillResource::read_utf8(skill.clone(), &root, path).unwrap_err();
            assert_eq!(error.code(), "invalid_skill_resource_path", "{path}");
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                temp.path().join("outside.md"),
                root.join("references/linked.md"),
            )
            .unwrap();
            let error =
                SkillResource::read_utf8(skill.clone(), &root, "references/linked.md").unwrap_err();
            assert_eq!(error.code(), "invalid_skill_resource_path");
        }

        let loaded = SkillResource::read_utf8(skill, &root, "references/checklist.md").unwrap();
        assert_eq!(loaded.content, "safe");
    }

    #[test]
    fn snapshot_body_and_resources_do_not_change_when_sources_are_edited() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("skill");
        fs::create_dir_all(root.join("references")).unwrap();
        let source_document = root.join("SKILL.md");
        let source_resource = root.join("references/checklist.md");
        fs::write(&source_document, minimal()).unwrap();
        fs::write(&source_resource, "ORIGINAL_RESOURCE").unwrap();
        let skill = reference(SkillScope::Workspace);
        let parsed = SkillDocument::parse(
            &fs::read_to_string(&source_document).unwrap(),
            SkillScope::Workspace,
            "skills/review/SKILL.md",
        )
        .unwrap();
        let resource =
            SkillResource::read_utf8(skill.clone(), &root, "references/checklist.md").unwrap();
        let snapshot = SkillCatalog::from_documents([parsed])
            .unwrap()
            .snapshot(
                vec![SkillBinding::role(skill.clone(), "role-1", 7)],
                vec![resource],
            )
            .unwrap();

        fs::write(
            &source_document,
            minimal().replace("Read the diff", "CHANGED_BODY"),
        )
        .unwrap();
        fs::write(&source_resource, "CHANGED_RESOURCE").unwrap();

        assert!(
            snapshot
                .body(&skill)
                .unwrap()
                .procedure
                .body
                .contains("Read the diff")
        );
        assert_eq!(
            snapshot
                .resource(&skill, "references/checklist.md")
                .unwrap()
                .content,
            "ORIGINAL_RESOURCE"
        );
        assert!(matches!(
            snapshot.binding_reason(&skill).unwrap(),
            SkillBindingReason::RoleBinding {
                role_revision: 7,
                ..
            }
        ));
    }

    #[test]
    fn metadata_and_resource_lists_never_contain_bodies() {
        let snapshot = snapshot_with_resource();
        let skill = reference(SkillScope::Workspace);
        let catalog =
            SkillCatalog::from_documents([document(&minimal(), SkillScope::Workspace)]).unwrap();

        for json in [
            serde_json::to_string(&catalog.summaries()).unwrap(),
            serde_json::to_string(&snapshot.summaries()).unwrap(),
            serde_json::to_string(&snapshot.resource_metadata(&skill).unwrap()).unwrap(),
        ] {
            assert!(!json.contains("Read the diff"));
            assert!(!json.contains("ORIGINAL_RESOURCE"));
            assert!(!json.contains("procedure\""));
        }
    }

    #[test]
    fn resource_tamper_and_missing_resources_are_refused() {
        let snapshot = snapshot_with_resource();
        let skill = reference(SkillScope::Workspace);
        assert_eq!(
            snapshot
                .resource(&skill, "references/missing.md")
                .unwrap_err()
                .code(),
            "skill_resource_missing"
        );

        let mut tampered = snapshot.clone();
        tampered
            .resources
            .get_mut(&skill)
            .unwrap()
            .get_mut("references/checklist.md")
            .unwrap()
            .content = "TAMPERED".to_string();
        assert_eq!(
            tampered
                .resource(&skill, "references/checklist.md")
                .unwrap_err()
                .code(),
            "skill_resource_hash_mismatch"
        );

        let mut missing = snapshot;
        missing.resources.get_mut(&skill).unwrap().clear();
        assert_eq!(
            missing
                .resource(&skill, "references/checklist.md")
                .unwrap_err()
                .code(),
            "skill_resource_missing"
        );
    }

    #[test]
    fn snapshot_round_trip_preserves_identity_and_projection() {
        let snapshot = snapshot_with_resource();
        let json = serde_json::to_string(&snapshot).unwrap();
        let restored: SkillRunSnapshot = serde_json::from_str(&json).unwrap();

        restored.validate().unwrap();
        assert_eq!(restored.snapshot_hash(), snapshot.snapshot_hash());
        assert!(
            restored
                .body(&reference(SkillScope::Workspace))
                .unwrap()
                .procedure
                .body
                .contains("Read the diff")
        );
    }

    #[test]
    fn invalid_utf8_and_oversized_resources_are_bounded_errors() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("skill");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("bad.txt"), [0xff, 0xfe]).unwrap();
        fs::write(
            root.join("large.txt"),
            vec![b'x'; MAX_SKILL_RESOURCE_BYTES + 1],
        )
        .unwrap();
        let skill = reference(SkillScope::Workspace);

        assert_eq!(
            SkillResource::read_utf8(skill.clone(), &root, "bad.txt")
                .unwrap_err()
                .code(),
            "skill_resource_not_utf8"
        );
        assert_eq!(
            SkillResource::read_utf8(skill, &root, "large.txt")
                .unwrap_err()
                .code(),
            "skill_resource_too_large"
        );
    }

    #[test]
    fn malformed_minimal_fixture_is_still_rejected() {
        let error = SkillDocument::parse(MINIMAL, SkillScope::Workspace, "SKILL.md").unwrap_err();
        assert_eq!(error.code(), "unknown_key");
    }
}
