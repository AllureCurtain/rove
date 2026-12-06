//! Data-only canvas documents and optimistic, atomic canvas mutations.
//!
//! The contract deliberately contains no rendering, styling, URL, HTML, or
//! component escape hatch. Strings remain data; a future renderer must apply
//! its own output encoding and markdown policy.

use std::collections::BTreeSet;
use std::fmt;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The only canvas document schema this module reads and writes.
pub const CANVAS_SCHEMA_VERSION: u32 = 1;
/// Version assigned by [`CanvasDocument::try_new`].
pub const CANVAS_INITIAL_VERSION: u64 = 1;

pub const MAX_CANVAS_TITLE_BYTES: usize = 200;
pub const MAX_CANVAS_SUMMARY_BYTES: usize = 4_000;
pub const MAX_CANVAS_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_CANVAS_EXPORT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_CANVAS_BLOCKS: usize = 100;
pub const MAX_CANVAS_EVIDENCE: usize = 128;
pub const MAX_CANVAS_ID_BYTES: usize = 128;
pub const MAX_CANVAS_METRIC_LABEL_BYTES: usize = 200;
pub const MAX_CANVAS_METRIC_VALUE_BYTES: usize = 500;
pub const MAX_CANVAS_METRIC_DELTA_BYTES: usize = 200;
pub const MAX_CANVAS_COMPARISON_COLUMNS: usize = 12;
pub const MAX_CANVAS_COMPARISON_ROWS: usize = 100;
pub const MAX_CANVAS_COMPARISON_CELL_BYTES: usize = 2_000;
pub const MAX_CANVAS_CHART_LABELS: usize = 100;
pub const MAX_CANVAS_CHART_SERIES: usize = 12;
pub const MAX_CANVAS_CHART_SERIES_NAME_BYTES: usize = 200;
pub const MAX_CANVAS_TIMELINE_ENTRIES: usize = 100;
pub const MAX_CANVAS_TIMELINE_TITLE_BYTES: usize = 200;
pub const MAX_CANVAS_TIMELINE_DESCRIPTION_BYTES: usize = 4_000;
pub const MAX_CANVAS_EVIDENCE_REFS: usize = 100;
pub const MAX_CANVAS_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_CANVAS_EVIDENCE_REFERENCE_BYTES: usize = 1_000;
pub const MAX_CANVAS_EVIDENCE_LABEL_BYTES: usize = 200;
pub const MAX_CANVAS_EVIDENCE_EXCERPT_BYTES: usize = 4_000;
pub const CANVAS_VERSION_DEFAULT_PAGE_LIMIT: usize = 50;
pub const CANVAS_VERSION_MAX_PAGE_LIMIT: usize = 100;

/// A complete canvas at one optimistic-concurrency version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasDocument {
    pub schema_version: u32,
    pub version: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub blocks: Vec<CanvasBlock>,
    #[serde(default)]
    pub evidence: Vec<CanvasEvidence>,
}

/// One whitelisted canvas block. `kind` selects the wire representation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
#[non_exhaustive]
pub enum CanvasBlock {
    Metric {
        id: String,
        label: String,
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delta: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<CanvasMetricTone>,
    },
    Comparison {
        id: String,
        columns: Vec<String>,
        rows: Vec<CanvasComparisonRow>,
    },
    Chart {
        id: String,
        chart_type: CanvasChartType,
        labels: Vec<String>,
        series: Vec<CanvasChartSeries>,
    },
    Timeline {
        id: String,
        entries: Vec<CanvasTimelineEntry>,
    },
    EvidenceGallery {
        id: String,
        #[serde(default)]
        evidence_ids: Vec<String>,
    },
    Text {
        id: String,
        format: CanvasTextFormat,
        text: String,
    },
}

/// Presentation-independent tone for a metric; no color is part of the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CanvasMetricTone {
    Neutral,
    Positive,
    Negative,
    Warning,
}

/// One comparison row. Cell count must equal the parent block's column count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasComparisonRow {
    pub cells: Vec<String>,
}

/// Supported chart geometries. Rendering is intentionally outside this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CanvasChartType {
    Bar,
    Line,
}

/// One named numeric chart series.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasChartSeries {
    pub name: String,
    pub values: Vec<f64>,
}

/// One timeline item. Evidence IDs refer to the document's evidence collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasTimelineEntry {
    pub date: NaiveDate,
    pub title: String,
    pub description: String,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
}

/// Text is either plain data or bounded markdown data, never an HTML field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CanvasTextFormat {
    Plain,
    Markdown,
}

/// A stable, opaque reference supporting a canvas without embedding a resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasEvidence {
    pub id: String,
    pub kind: CanvasEvidenceKind,
    /// Opaque to the canvas. It is not a URL and is never dereferenced here.
    pub reference: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// The resource namespaces a canvas evidence reference may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CanvasEvidenceKind {
    WikiPage,
    KnowledgeSource,
    WorkspaceFile,
    Subtask,
}

/// An atomic delta against one observed canvas version.
///
/// Omitted `title` and `summary` preserve their current values. Added blocks are
/// appended, replacements retain their existing positions, and removals happen
/// in the same transaction. Evidence upserts are visible to blocks in this same
/// mutation. An empty mutation still advances the version.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasMutation {
    pub base_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_blocks: Vec<CanvasBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replace_blocks: Vec<CanvasBlock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_block_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upsert_evidence: Vec<CanvasEvidence>,
}

/// Run and tool-call provenance recorded with an immutable canvas version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
}

/// Current catalog metadata for one canvas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasRecord {
    pub canvas_id: String,
    pub workspace_id: String,
    pub product_session_id: String,
    pub title: String,
    pub current_version: u64,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_run_id: Option<String>,
}

/// Metadata for one immutable canvas snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasVersionMetadata {
    pub canvas_id: String,
    pub version: u64,
    pub change_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_call_id: Option<String>,
    pub created_at: String,
}

/// One bounded, newest-first page of immutable canvas version metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasVersionPage {
    pub versions: Vec<CanvasVersionMetadata>,
    /// Opaque keyset cursor for the next page; present exactly when `has_more`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

/// A full canvas snapshot together with its current catalog record.
///
/// `version.version` always equals `document.version`. When an older version is
/// selected, `canvas.current_version` still reports the latest stored version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CanvasResponse {
    pub canvas: CanvasRecord,
    pub version: CanvasVersionMetadata,
    pub document: CanvasDocument,
}

/// Why canvas creation, validation, or mutation was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CanvasError {
    UnsupportedSchemaVersion {
        actual: u32,
    },
    EmptyField {
        field: String,
    },
    FieldTooLong {
        field: String,
        max_bytes: usize,
        actual_bytes: usize,
    },
    TooManyItems {
        field: String,
        max_items: usize,
        actual_items: usize,
    },
    DocumentTooLarge {
        max_bytes: usize,
        actual_bytes: usize,
    },
    DuplicateBlockId {
        id: String,
    },
    DuplicateEvidenceId {
        id: String,
    },
    UnknownBlockId {
        id: String,
    },
    UnknownEvidenceId {
        block_id: String,
        evidence_id: String,
    },
    ComparisonRowLengthMismatch {
        block_id: String,
        row_index: usize,
        expected: usize,
        actual: usize,
    },
    ChartSeriesLengthMismatch {
        block_id: String,
        series_index: usize,
        expected: usize,
        actual: usize,
    },
    NonFiniteChartValue {
        block_id: String,
        series_index: usize,
        value_index: usize,
    },
    VersionMismatch {
        base_version: u64,
        current_version: u64,
    },
    CurrentVersionMismatch {
        document_version: u64,
        current_version: u64,
    },
    VersionOverflow {
        current_version: u64,
    },
}

impl CanvasDocument {
    /// Creates a version-1 schema document after validating the complete value.
    pub fn try_new(
        title: impl Into<String>,
        summary: Option<String>,
        blocks: Vec<CanvasBlock>,
        evidence: Vec<CanvasEvidence>,
    ) -> Result<Self, CanvasError> {
        let document = Self {
            schema_version: CANVAS_SCHEMA_VERSION,
            version: CANVAS_INITIAL_VERSION,
            title: title.into(),
            summary,
            blocks,
            evidence,
        };
        document.validate()?;
        Ok(document)
    }

    /// Validates schema, bounds, unique IDs, shapes, numbers, and evidence refs.
    pub fn validate(&self) -> Result<(), CanvasError> {
        if self.schema_version != CANVAS_SCHEMA_VERSION {
            return Err(CanvasError::UnsupportedSchemaVersion {
                actual: self.schema_version,
            });
        }
        validate_text("title", &self.title, MAX_CANVAS_TITLE_BYTES, true)?;
        if let Some(summary) = &self.summary {
            validate_text("summary", summary, MAX_CANVAS_SUMMARY_BYTES, false)?;
        }
        validate_count("blocks", self.blocks.len(), MAX_CANVAS_BLOCKS)?;
        validate_count("evidence", self.evidence.len(), MAX_CANVAS_EVIDENCE)?;

        let mut block_ids = BTreeSet::new();
        for (index, block) in self.blocks.iter().enumerate() {
            validate_text(
                format!("blocks[{index}].id"),
                block.id(),
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            if !block_ids.insert(block.id()) {
                return Err(CanvasError::DuplicateBlockId {
                    id: block.id().to_owned(),
                });
            }
            validate_block(block, index)?;
        }

        let mut evidence_ids = BTreeSet::new();
        for (index, evidence) in self.evidence.iter().enumerate() {
            validate_text(
                format!("evidence[{index}].id"),
                &evidence.id,
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            validate_text(
                format!("evidence[{index}].reference"),
                &evidence.reference,
                MAX_CANVAS_EVIDENCE_REFERENCE_BYTES,
                true,
            )?;
            validate_text(
                format!("evidence[{index}].label"),
                &evidence.label,
                MAX_CANVAS_EVIDENCE_LABEL_BYTES,
                true,
            )?;
            if let Some(excerpt) = &evidence.excerpt {
                validate_text(
                    format!("evidence[{index}].excerpt"),
                    excerpt,
                    MAX_CANVAS_EVIDENCE_EXCERPT_BYTES,
                    false,
                )?;
            }
            if !evidence_ids.insert(evidence.id.as_str()) {
                return Err(CanvasError::DuplicateEvidenceId {
                    id: evidence.id.clone(),
                });
            }
        }

        validate_document_payload(self)?;
        for block in &self.blocks {
            validate_block_evidence_refs(block, &evidence_ids)?;
        }
        Ok(())
    }
}

impl CanvasBlock {
    /// The stable identity shared by additions, replacements, and removals.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Metric { id, .. }
            | Self::Comparison { id, .. }
            | Self::Chart { id, .. }
            | Self::Timeline { id, .. }
            | Self::EvidenceGallery { id, .. }
            | Self::Text { id, .. } => id,
        }
    }
}

impl CanvasMutation {
    /// Creates an empty delta against `base_version`.
    #[must_use]
    pub fn new(base_version: u64) -> Self {
        Self {
            base_version,
            ..Self::default()
        }
    }

    /// Applies this delta atomically and returns the complete next document.
    ///
    /// `current_version` is supplied by the caller's authoritative store rather
    /// than trusted from the mutation. Both it and `current.version` must match
    /// `base_version`. The input document is never modified.
    pub fn apply(
        &self,
        current: &CanvasDocument,
        current_version: u64,
    ) -> Result<CanvasDocument, CanvasError> {
        if self.base_version != current_version {
            return Err(CanvasError::VersionMismatch {
                base_version: self.base_version,
                current_version,
            });
        }
        if current.version != current_version {
            return Err(CanvasError::CurrentVersionMismatch {
                document_version: current.version,
                current_version,
            });
        }
        current.validate()?;
        self.validate_operation_bounds()?;
        let next_version = current_version
            .checked_add(1)
            .ok_or(CanvasError::VersionOverflow { current_version })?;

        let current_block_ids: BTreeSet<&str> =
            current.blocks.iter().map(CanvasBlock::id).collect();
        let mut mutated_block_ids = BTreeSet::new();

        for (index, block) in self.add_blocks.iter().enumerate() {
            validate_text(
                format!("add_blocks[{index}].id"),
                block.id(),
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            if current_block_ids.contains(block.id()) || !mutated_block_ids.insert(block.id()) {
                return Err(CanvasError::DuplicateBlockId {
                    id: block.id().to_owned(),
                });
            }
        }
        for (index, block) in self.replace_blocks.iter().enumerate() {
            validate_text(
                format!("replace_blocks[{index}].id"),
                block.id(),
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            if !current_block_ids.contains(block.id()) {
                return Err(CanvasError::UnknownBlockId {
                    id: block.id().to_owned(),
                });
            }
            if !mutated_block_ids.insert(block.id()) {
                return Err(CanvasError::DuplicateBlockId {
                    id: block.id().to_owned(),
                });
            }
        }
        for (index, id) in self.remove_block_ids.iter().enumerate() {
            validate_text(
                format!("remove_block_ids[{index}]"),
                id,
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            if !current_block_ids.contains(id.as_str()) {
                return Err(CanvasError::UnknownBlockId { id: id.clone() });
            }
            if !mutated_block_ids.insert(id.as_str()) {
                return Err(CanvasError::DuplicateBlockId { id: id.clone() });
            }
        }

        let mut upserted_evidence_ids = BTreeSet::new();
        for (index, evidence) in self.upsert_evidence.iter().enumerate() {
            validate_text(
                format!("upsert_evidence[{index}].id"),
                &evidence.id,
                MAX_CANVAS_ID_BYTES,
                true,
            )?;
            if !upserted_evidence_ids.insert(evidence.id.as_str()) {
                return Err(CanvasError::DuplicateEvidenceId {
                    id: evidence.id.clone(),
                });
            }
        }

        let mut next = current.clone();
        if let Some(title) = &self.title {
            next.title = title.clone();
        }
        if let Some(summary) = &self.summary {
            next.summary = Some(summary.clone());
        }

        for evidence in &self.upsert_evidence {
            if let Some(existing) = next
                .evidence
                .iter_mut()
                .find(|existing| existing.id == evidence.id)
            {
                *existing = evidence.clone();
            } else {
                next.evidence.push(evidence.clone());
            }
        }
        next.blocks.extend(self.add_blocks.iter().cloned());
        for replacement in &self.replace_blocks {
            let existing = next
                .blocks
                .iter_mut()
                .find(|block| block.id() == replacement.id());
            if let Some(existing) = existing {
                *existing = replacement.clone();
            }
        }
        let removed: BTreeSet<&str> = self.remove_block_ids.iter().map(String::as_str).collect();
        next.blocks.retain(|block| !removed.contains(block.id()));
        next.version = next_version;
        next.validate()?;
        Ok(next)
    }

    fn validate_operation_bounds(&self) -> Result<(), CanvasError> {
        validate_count("add_blocks", self.add_blocks.len(), MAX_CANVAS_BLOCKS)?;
        validate_count(
            "replace_blocks",
            self.replace_blocks.len(),
            MAX_CANVAS_BLOCKS,
        )?;
        validate_count(
            "remove_block_ids",
            self.remove_block_ids.len(),
            MAX_CANVAS_BLOCKS,
        )?;
        validate_count(
            "upsert_evidence",
            self.upsert_evidence.len(),
            MAX_CANVAS_EVIDENCE,
        )?;
        if let Some(title) = &self.title {
            validate_text("title", title, MAX_CANVAS_TITLE_BYTES, true)?;
        }
        if let Some(summary) = &self.summary {
            validate_text("summary", summary, MAX_CANVAS_SUMMARY_BYTES, false)?;
        }
        Ok(())
    }
}

impl fmt::Display for CanvasError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion { actual } => write!(
                formatter,
                "unsupported canvas schema version {actual}; expected {CANVAS_SCHEMA_VERSION}"
            ),
            Self::EmptyField { field } => {
                write!(formatter, "canvas field `{field}` must not be empty")
            }
            Self::FieldTooLong {
                field,
                max_bytes,
                actual_bytes,
            } => write!(
                formatter,
                "canvas field `{field}` is {actual_bytes} bytes; maximum is {max_bytes}"
            ),
            Self::TooManyItems {
                field,
                max_items,
                actual_items,
            } => write!(
                formatter,
                "canvas field `{field}` has {actual_items} items; maximum is {max_items}"
            ),
            Self::DocumentTooLarge {
                max_bytes,
                actual_bytes,
            } => write!(
                formatter,
                "canvas raw document payload is at least {actual_bytes} bytes; maximum is {max_bytes}"
            ),
            Self::DuplicateBlockId { id } => {
                write!(formatter, "duplicate canvas block id {id:?}")
            }
            Self::DuplicateEvidenceId { id } => {
                write!(formatter, "duplicate canvas evidence id {id:?}")
            }
            Self::UnknownBlockId { id } => {
                write!(formatter, "unknown canvas block id {id:?}")
            }
            Self::UnknownEvidenceId {
                block_id,
                evidence_id,
            } => write!(
                formatter,
                "canvas block {block_id:?} references unknown evidence id {evidence_id:?}"
            ),
            Self::ComparisonRowLengthMismatch {
                block_id,
                row_index,
                expected,
                actual,
            } => write!(
                formatter,
                "canvas comparison block {block_id:?} row {row_index} has {actual} cells; expected {expected}"
            ),
            Self::ChartSeriesLengthMismatch {
                block_id,
                series_index,
                expected,
                actual,
            } => write!(
                formatter,
                "canvas chart block {block_id:?} series {series_index} has {actual} values; expected {expected}"
            ),
            Self::NonFiniteChartValue {
                block_id,
                series_index,
                value_index,
            } => write!(
                formatter,
                "canvas chart block {block_id:?} series {series_index} value {value_index} is not finite"
            ),
            Self::VersionMismatch {
                base_version,
                current_version,
            } => write!(
                formatter,
                "canvas base version {base_version} does not match current version {current_version}"
            ),
            Self::CurrentVersionMismatch {
                document_version,
                current_version,
            } => write!(
                formatter,
                "canvas document version {document_version} does not match supplied current version {current_version}"
            ),
            Self::VersionOverflow { current_version } => write!(
                formatter,
                "canvas version {current_version} cannot be incremented"
            ),
        }
    }
}

impl std::error::Error for CanvasError {}

fn validate_text(
    field: impl Into<String>,
    value: &str,
    max_bytes: usize,
    required: bool,
) -> Result<(), CanvasError> {
    let field = field.into();
    if required && value.trim().is_empty() {
        return Err(CanvasError::EmptyField { field });
    }
    if value.len() > max_bytes {
        return Err(CanvasError::FieldTooLong {
            field,
            max_bytes,
            actual_bytes: value.len(),
        });
    }
    Ok(())
}

fn validate_count(
    field: impl Into<String>,
    actual_items: usize,
    max_items: usize,
) -> Result<(), CanvasError> {
    if actual_items > max_items {
        return Err(CanvasError::TooManyItems {
            field: field.into(),
            max_items,
            actual_items,
        });
    }
    Ok(())
}

#[derive(Default)]
struct RawPayloadSize {
    bytes: usize,
}

impl RawPayloadSize {
    fn add(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_add(bytes);
    }

    fn add_text(&mut self, value: &str) {
        self.add(value.len());
    }

    fn add_items(&mut self, count: usize, bytes_per_item: usize) {
        self.add(count.saturating_mul(bytes_per_item));
    }
}

/// Account for aggregate in-memory input without serializing untrusted content.
///
/// String lengths dominate the budget. Fixed per-item allowances cover tags,
/// field names, enum values, dates, and structural punctuation; numeric vectors
/// contribute their raw `f64` widths. Saturating arithmetic makes even a
/// programmatically constructed value unable to wrap the accounting.
fn validate_document_payload(document: &CanvasDocument) -> Result<(), CanvasError> {
    let mut size = RawPayloadSize { bytes: 64 };
    size.add_text(&document.title);
    if let Some(summary) = &document.summary {
        size.add_text(summary);
    }
    for block in &document.blocks {
        size.add_text(block.id());
        size.add(32);
        match block {
            CanvasBlock::Metric {
                label,
                value,
                delta,
                ..
            } => {
                size.add_text(label);
                size.add_text(value);
                if let Some(delta) = delta {
                    size.add_text(delta);
                }
            }
            CanvasBlock::Comparison { columns, rows, .. } => {
                size.add_items(columns.len(), 8);
                for column in columns {
                    size.add_text(column);
                }
                for row in rows {
                    size.add_items(row.cells.len(), 8);
                    for cell in &row.cells {
                        size.add_text(cell);
                    }
                }
            }
            CanvasBlock::Chart { labels, series, .. } => {
                size.add_items(labels.len(), 8);
                for label in labels {
                    size.add_text(label);
                }
                for series in series {
                    size.add_text(&series.name);
                    size.add_items(series.values.len(), size_of::<f64>() + 8);
                }
            }
            CanvasBlock::Timeline { entries, .. } => {
                for entry in entries {
                    size.add(48);
                    size.add_text(&entry.title);
                    size.add_text(&entry.description);
                    size.add_items(entry.evidence_ids.len(), 8);
                    for evidence_id in &entry.evidence_ids {
                        size.add_text(evidence_id);
                    }
                }
            }
            CanvasBlock::EvidenceGallery { evidence_ids, .. } => {
                size.add_items(evidence_ids.len(), 8);
                for evidence_id in evidence_ids {
                    size.add_text(evidence_id);
                }
            }
            CanvasBlock::Text { text, .. } => size.add_text(text),
        }
    }
    for evidence in &document.evidence {
        size.add(48);
        size.add_text(&evidence.id);
        size.add_text(&evidence.reference);
        size.add_text(&evidence.label);
        if let Some(excerpt) = &evidence.excerpt {
            size.add_text(excerpt);
        }
    }
    if size.bytes > MAX_CANVAS_DOCUMENT_BYTES {
        return Err(CanvasError::DocumentTooLarge {
            max_bytes: MAX_CANVAS_DOCUMENT_BYTES,
            actual_bytes: size.bytes,
        });
    }
    Ok(())
}

fn validate_block(block: &CanvasBlock, block_index: usize) -> Result<(), CanvasError> {
    let prefix = format!("blocks[{block_index}]");
    match block {
        CanvasBlock::Metric {
            label,
            value,
            delta,
            ..
        } => {
            validate_text(
                format!("{prefix}.label"),
                label,
                MAX_CANVAS_METRIC_LABEL_BYTES,
                true,
            )?;
            validate_text(
                format!("{prefix}.value"),
                value,
                MAX_CANVAS_METRIC_VALUE_BYTES,
                true,
            )?;
            if let Some(delta) = delta {
                validate_text(
                    format!("{prefix}.delta"),
                    delta,
                    MAX_CANVAS_METRIC_DELTA_BYTES,
                    false,
                )?;
            }
        }
        CanvasBlock::Comparison { id, columns, rows } => {
            validate_count(
                format!("{prefix}.columns"),
                columns.len(),
                MAX_CANVAS_COMPARISON_COLUMNS,
            )?;
            validate_count(
                format!("{prefix}.rows"),
                rows.len(),
                MAX_CANVAS_COMPARISON_ROWS,
            )?;
            for (column_index, column) in columns.iter().enumerate() {
                validate_text(
                    format!("{prefix}.columns[{column_index}]"),
                    column,
                    MAX_CANVAS_EVIDENCE_LABEL_BYTES,
                    true,
                )?;
            }
            for (row_index, row) in rows.iter().enumerate() {
                if row.cells.len() != columns.len() {
                    return Err(CanvasError::ComparisonRowLengthMismatch {
                        block_id: id.clone(),
                        row_index,
                        expected: columns.len(),
                        actual: row.cells.len(),
                    });
                }
                for (cell_index, cell) in row.cells.iter().enumerate() {
                    validate_text(
                        format!("{prefix}.rows[{row_index}].cells[{cell_index}]"),
                        cell,
                        MAX_CANVAS_COMPARISON_CELL_BYTES,
                        false,
                    )?;
                }
            }
        }
        CanvasBlock::Chart {
            id, labels, series, ..
        } => {
            validate_count(
                format!("{prefix}.labels"),
                labels.len(),
                MAX_CANVAS_CHART_LABELS,
            )?;
            validate_count(
                format!("{prefix}.series"),
                series.len(),
                MAX_CANVAS_CHART_SERIES,
            )?;
            for (label_index, label) in labels.iter().enumerate() {
                validate_text(
                    format!("{prefix}.labels[{label_index}]"),
                    label,
                    MAX_CANVAS_EVIDENCE_LABEL_BYTES,
                    false,
                )?;
            }
            for (series_index, series) in series.iter().enumerate() {
                validate_text(
                    format!("{prefix}.series[{series_index}].name"),
                    &series.name,
                    MAX_CANVAS_CHART_SERIES_NAME_BYTES,
                    true,
                )?;
                if series.values.len() != labels.len() {
                    return Err(CanvasError::ChartSeriesLengthMismatch {
                        block_id: id.clone(),
                        series_index,
                        expected: labels.len(),
                        actual: series.values.len(),
                    });
                }
                for (value_index, value) in series.values.iter().enumerate() {
                    if !value.is_finite() {
                        return Err(CanvasError::NonFiniteChartValue {
                            block_id: id.clone(),
                            series_index,
                            value_index,
                        });
                    }
                }
            }
        }
        CanvasBlock::Timeline { entries, .. } => {
            validate_count(
                format!("{prefix}.entries"),
                entries.len(),
                MAX_CANVAS_TIMELINE_ENTRIES,
            )?;
            for (entry_index, entry) in entries.iter().enumerate() {
                validate_text(
                    format!("{prefix}.entries[{entry_index}].title"),
                    &entry.title,
                    MAX_CANVAS_TIMELINE_TITLE_BYTES,
                    true,
                )?;
                validate_text(
                    format!("{prefix}.entries[{entry_index}].description"),
                    &entry.description,
                    MAX_CANVAS_TIMELINE_DESCRIPTION_BYTES,
                    false,
                )?;
                validate_evidence_ref_list(
                    &format!("{prefix}.entries[{entry_index}].evidence_ids"),
                    &entry.evidence_ids,
                )?;
            }
        }
        CanvasBlock::EvidenceGallery { evidence_ids, .. } => {
            validate_evidence_ref_list(&format!("{prefix}.evidence_ids"), evidence_ids)?;
        }
        CanvasBlock::Text { text, .. } => {
            validate_text(format!("{prefix}.text"), text, MAX_CANVAS_TEXT_BYTES, false)?;
        }
    }
    Ok(())
}

fn validate_evidence_ref_list(field: &str, ids: &[String]) -> Result<(), CanvasError> {
    validate_count(field, ids.len(), MAX_CANVAS_EVIDENCE_REFS)?;
    for (index, id) in ids.iter().enumerate() {
        validate_text(format!("{field}[{index}]"), id, MAX_CANVAS_ID_BYTES, true)?;
    }
    Ok(())
}

fn validate_block_evidence_refs(
    block: &CanvasBlock,
    known_ids: &BTreeSet<&str>,
) -> Result<(), CanvasError> {
    let validate = |evidence_id: &str| {
        if known_ids.contains(evidence_id) {
            Ok(())
        } else {
            Err(CanvasError::UnknownEvidenceId {
                block_id: block.id().to_owned(),
                evidence_id: evidence_id.to_owned(),
            })
        }
    };
    match block {
        CanvasBlock::Timeline { entries, .. } => {
            for entry in entries {
                for evidence_id in &entry.evidence_ids {
                    validate(evidence_id)?;
                }
            }
        }
        CanvasBlock::EvidenceGallery { evidence_ids, .. } => {
            for evidence_id in evidence_ids {
                validate(evidence_id)?;
            }
        }
        CanvasBlock::Metric { .. }
        | CanvasBlock::Comparison { .. }
        | CanvasBlock::Chart { .. }
        | CanvasBlock::Text { .. } => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(id: &str) -> CanvasEvidence {
        CanvasEvidence {
            id: id.to_owned(),
            kind: CanvasEvidenceKind::WikiPage,
            reference: format!("wiki:{id}"),
            label: format!("Evidence {id}"),
            excerpt: Some("A quoted excerpt".to_owned()),
        }
    }

    fn text_block(id: &str) -> CanvasBlock {
        CanvasBlock::Text {
            id: id.to_owned(),
            format: CanvasTextFormat::Plain,
            text: format!("Text for {id}"),
        }
    }

    fn gallery_block(id: &str, evidence_id: &str) -> CanvasBlock {
        CanvasBlock::EvidenceGallery {
            id: id.to_owned(),
            evidence_ids: vec![evidence_id.to_owned()],
        }
    }

    fn chart_block(id: &str, values: Vec<f64>) -> CanvasBlock {
        CanvasBlock::Chart {
            id: id.to_owned(),
            chart_type: CanvasChartType::Line,
            labels: vec!["November".to_owned(), "December".to_owned()],
            series: vec![CanvasChartSeries {
                name: "Revenue".to_owned(),
                values,
            }],
        }
    }

    fn empty_mutation(base_version: u64) -> CanvasMutation {
        CanvasMutation::new(base_version)
    }

    #[test]
    fn create_validation_accepts_only_well_formed_whitelisted_content() {
        let blocks = vec![
            CanvasBlock::Metric {
                id: "metric".to_owned(),
                label: "Revenue".to_owned(),
                value: "$12,500".to_owned(),
                delta: Some("+4.2%".to_owned()),
                tone: Some(CanvasMetricTone::Positive),
            },
            CanvasBlock::Comparison {
                id: "comparison".to_owned(),
                columns: vec!["Before".to_owned(), "After".to_owned()],
                rows: vec![CanvasComparisonRow {
                    cells: vec!["10".to_owned(), "12".to_owned()],
                }],
            },
            chart_block("chart", vec![10.0, 12.0]),
            CanvasBlock::Timeline {
                id: "timeline".to_owned(),
                entries: vec![CanvasTimelineEntry {
                    date: NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
                    title: "Published".to_owned(),
                    description: "The page was published".to_owned(),
                    evidence_ids: vec!["wiki".to_owned()],
                }],
            },
            gallery_block("gallery", "wiki"),
            CanvasBlock::Text {
                id: "text".to_owned(),
                format: CanvasTextFormat::Markdown,
                text: "**Plain markdown data**".to_owned(),
            },
        ];
        let mut wiki = evidence("wiki");
        wiki.kind = CanvasEvidenceKind::WikiPage;
        let mut knowledge = evidence("knowledge");
        knowledge.kind = CanvasEvidenceKind::KnowledgeSource;
        let mut file = evidence("file");
        file.kind = CanvasEvidenceKind::WorkspaceFile;
        let mut subtask = evidence("subtask");
        subtask.kind = CanvasEvidenceKind::Subtask;

        let document = CanvasDocument::try_new(
            "Launch report",
            Some("A bounded summary".to_owned()),
            blocks,
            vec![wiki, knowledge, file, subtask],
        )
        .unwrap();

        assert_eq!(document.schema_version, CANVAS_SCHEMA_VERSION);
        assert_eq!(document.version, CANVAS_INITIAL_VERSION);
        document.validate().unwrap();
        let encoded = serde_json::to_string(&document).unwrap();
        assert!(encoded.contains("\"kind\":\"metric\""));
        assert!(encoded.contains("\"chart_type\":\"line\""));
        assert_eq!(
            serde_json::from_str::<CanvasDocument>(&encoded).unwrap(),
            document
        );

        let mut wrong_schema = document.clone();
        wrong_schema.schema_version = 2;
        assert_eq!(
            wrong_schema.validate(),
            Err(CanvasError::UnsupportedSchemaVersion { actual: 2 })
        );
        assert!(matches!(
            CanvasDocument::try_new("  ", None, Vec::new(), Vec::new()),
            Err(CanvasError::EmptyField { .. })
        ));
    }

    #[test]
    fn mutations_add_replace_remove_upsert_and_check_versions() {
        let original = CanvasDocument::try_new(
            "Original",
            None,
            vec![text_block("a"), text_block("b")],
            vec![evidence("e1")],
        )
        .unwrap();
        let mut replacement_evidence = evidence("e1");
        replacement_evidence.label = "Updated evidence".to_owned();
        let mutation = CanvasMutation {
            base_version: 1,
            title: Some("Updated".to_owned()),
            summary: Some("Now with evidence".to_owned()),
            add_blocks: vec![chart_block("c", vec![1.0, 2.0])],
            replace_blocks: vec![gallery_block("b", "e2")],
            remove_block_ids: vec!["a".to_owned()],
            upsert_evidence: vec![replacement_evidence, evidence("e2")],
        };

        let next = mutation.apply(&original, 1).unwrap();
        assert_eq!(next.version, 2);
        assert_eq!(next.title, "Updated");
        assert_eq!(next.summary.as_deref(), Some("Now with evidence"));
        assert_eq!(
            next.blocks.iter().map(CanvasBlock::id).collect::<Vec<_>>(),
            ["b", "c"]
        );
        assert_eq!(next.evidence[0].label, "Updated evidence");
        assert_eq!(next.evidence[1].id, "e2");
        assert_eq!(original.version, 1);
        assert_eq!(original.blocks.len(), 2);
        assert_eq!(original.title, "Original");

        let mut second = empty_mutation(next.version);
        second.add_blocks.push(text_block("d"));
        let third = second.apply(&next, next.version).unwrap();
        assert_eq!(third.version, 3);
        assert_eq!(third.blocks.last().unwrap().id(), "d");

        let stale = empty_mutation(1).apply(&third, 3);
        assert_eq!(
            stale,
            Err(CanvasError::VersionMismatch {
                base_version: 1,
                current_version: 3,
            })
        );
        let inconsistent = empty_mutation(9).apply(&third, 9);
        assert_eq!(
            inconsistent,
            Err(CanvasError::CurrentVersionMismatch {
                document_version: 3,
                current_version: 9,
            })
        );
    }

    #[test]
    fn duplicate_block_and_evidence_ids_are_rejected() {
        let duplicate_blocks = CanvasDocument::try_new(
            "Duplicate blocks",
            None,
            vec![text_block("same"), text_block("same")],
            Vec::new(),
        );
        assert_eq!(
            duplicate_blocks,
            Err(CanvasError::DuplicateBlockId {
                id: "same".to_owned()
            })
        );

        let duplicate_evidence = CanvasDocument::try_new(
            "Duplicate evidence",
            None,
            Vec::new(),
            vec![evidence("same"), evidence("same")],
        );
        assert_eq!(
            duplicate_evidence,
            Err(CanvasError::DuplicateEvidenceId {
                id: "same".to_owned()
            })
        );

        let document = CanvasDocument::try_new(
            "Mutation duplicates",
            None,
            vec![text_block("existing")],
            Vec::new(),
        )
        .unwrap();
        let mut add_duplicate = empty_mutation(1);
        add_duplicate.add_blocks = vec![text_block("new"), text_block("new")];
        assert_eq!(
            add_duplicate.apply(&document, 1),
            Err(CanvasError::DuplicateBlockId {
                id: "new".to_owned()
            })
        );

        let mut conflicting_operations = empty_mutation(1);
        conflicting_operations.replace_blocks = vec![text_block("existing")];
        conflicting_operations.remove_block_ids = vec!["existing".to_owned()];
        assert_eq!(
            conflicting_operations.apply(&document, 1),
            Err(CanvasError::DuplicateBlockId {
                id: "existing".to_owned()
            })
        );

        let mut evidence_duplicate = empty_mutation(1);
        evidence_duplicate.upsert_evidence = vec![evidence("new"), evidence("new")];
        assert_eq!(
            evidence_duplicate.apply(&document, 1),
            Err(CanvasError::DuplicateEvidenceId {
                id: "new".to_owned()
            })
        );
    }

    #[test]
    fn every_block_evidence_reference_must_exist() {
        let gallery = CanvasDocument::try_new(
            "Bad gallery",
            None,
            vec![gallery_block("gallery", "missing")],
            Vec::new(),
        );
        assert_eq!(
            gallery,
            Err(CanvasError::UnknownEvidenceId {
                block_id: "gallery".to_owned(),
                evidence_id: "missing".to_owned(),
            })
        );

        let timeline = CanvasBlock::Timeline {
            id: "timeline".to_owned(),
            entries: vec![CanvasTimelineEntry {
                date: NaiveDate::from_ymd_opt(2026, 12, 4).unwrap(),
                title: "Event".to_owned(),
                description: String::new(),
                evidence_ids: vec!["also-missing".to_owned()],
            }],
        };
        assert_eq!(
            CanvasDocument::try_new("Bad timeline", None, vec![timeline], Vec::new()),
            Err(CanvasError::UnknownEvidenceId {
                block_id: "timeline".to_owned(),
                evidence_id: "also-missing".to_owned(),
            })
        );
    }

    #[test]
    fn programmatic_nonfinite_chart_values_are_rejected() {
        for bad_value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let document = CanvasDocument::try_new(
                "Chart",
                None,
                vec![chart_block("chart", vec![1.0, bad_value])],
                Vec::new(),
            );
            assert_eq!(
                document,
                Err(CanvasError::NonFiniteChartValue {
                    block_id: "chart".to_owned(),
                    series_index: 0,
                    value_index: 1,
                })
            );
        }
    }

    #[test]
    fn malformed_comparison_rows_and_chart_series_are_rejected() {
        let comparison = CanvasBlock::Comparison {
            id: "comparison".to_owned(),
            columns: vec!["One".to_owned(), "Two".to_owned()],
            rows: vec![CanvasComparisonRow {
                cells: vec!["only one".to_owned()],
            }],
        };
        assert!(matches!(
            CanvasDocument::try_new("Bad comparison", None, vec![comparison], Vec::new()),
            Err(CanvasError::ComparisonRowLengthMismatch { .. })
        ));

        assert!(matches!(
            CanvasDocument::try_new(
                "Bad chart",
                None,
                vec![chart_block("chart", vec![1.0])],
                Vec::new(),
            ),
            Err(CanvasError::ChartSeriesLengthMismatch { .. })
        ));
    }

    #[test]
    fn oversize_values_and_unknown_or_forbidden_fields_are_rejected() {
        let oversize = CanvasDocument::try_new(
            "x".repeat(MAX_CANVAS_TITLE_BYTES + 1),
            None,
            Vec::new(),
            Vec::new(),
        );
        assert!(matches!(oversize, Err(CanvasError::FieldTooLong { .. })));

        let too_many_blocks = (0..=MAX_CANVAS_BLOCKS)
            .map(|index| text_block(&format!("block-{index}")))
            .collect();
        assert!(matches!(
            CanvasDocument::try_new("Too many", None, too_many_blocks, Vec::new()),
            Err(CanvasError::TooManyItems { .. })
        ));

        let unknown_document_field = serde_json::from_str::<CanvasDocument>(
            r#"{"schema_version":1,"version":1,"title":"Test","blocks":[],"evidence":[],"css":"body{}"}"#,
        );
        assert!(unknown_document_field.is_err());

        let html_escape_hatch = serde_json::from_str::<CanvasBlock>(
            r#"{"kind":"text","id":"text","format":"plain","text":"safe","html":"<b>not allowed</b>"}"#,
        );
        assert!(html_escape_hatch.is_err());

        let evidence_url = serde_json::from_str::<CanvasEvidence>(
            r#"{"id":"e1","kind":"wiki_page","reference":"wiki:home","label":"Home","url":"https://example.invalid"}"#,
        );
        assert!(evidence_url.is_err());

        let event_handler =
            serde_json::from_str::<CanvasMutation>(r#"{"base_version":1,"on_click":"alert(1)"}"#);
        assert!(event_handler.is_err());

        let unknown_block_kind = serde_json::from_str::<CanvasBlock>(
            r#"{"kind":"iframe","id":"frame","src":"https://example.invalid"}"#,
        );
        assert!(unknown_block_kind.is_err());
    }

    #[test]
    fn aggregate_document_payload_is_bounded_without_json_serialization() {
        let within_limit = (0..16)
            .map(|index| CanvasBlock::Text {
                id: format!("text-{index}"),
                format: CanvasTextFormat::Plain,
                text: "x".repeat(MAX_CANVAS_TEXT_BYTES),
            })
            .collect();
        CanvasDocument::try_new("Within limit", None, within_limit, Vec::new()).unwrap();

        let over_limit = (0..32)
            .map(|index| CanvasBlock::Text {
                id: format!("text-{index}"),
                format: CanvasTextFormat::Plain,
                text: "x".repeat(MAX_CANVAS_TEXT_BYTES),
            })
            .collect();
        assert!(matches!(
            CanvasDocument::try_new("Over limit", None, over_limit, Vec::new()),
            Err(CanvasError::DocumentTooLarge {
                max_bytes: MAX_CANVAS_DOCUMENT_BYTES,
                actual_bytes,
            }) if actual_bytes > MAX_CANVAS_DOCUMENT_BYTES
        ));
    }

    #[test]
    fn evidence_count_limit_is_shared_at_128() {
        let make_evidence = |count| {
            (0..count)
                .map(|index| evidence(&format!("evidence-{index}")))
                .collect::<Vec<_>>()
        };
        CanvasDocument::try_new(
            "128 evidence records",
            None,
            Vec::new(),
            make_evidence(MAX_CANVAS_EVIDENCE),
        )
        .unwrap();
        assert!(matches!(
            CanvasDocument::try_new(
                "129 evidence records",
                None,
                Vec::new(),
                make_evidence(MAX_CANVAS_EVIDENCE + 1),
            ),
            Err(CanvasError::TooManyItems { .. })
        ));
    }

    #[test]
    fn escaping_sensitive_strings_round_trip_as_unmodified_data() {
        let title = "</title><script>alert(\"quoted\")</script>\n\\path";
        let markdown = "**data** <img src=x onerror=\"alert('x')\"> & text\n`code`";
        let mut source = evidence("e1");
        source.label = "<Label & \"data\">".to_owned();
        source.excerpt = Some("</script><svg onload=alert(1)>\0".to_owned());
        let document = CanvasDocument::try_new(
            title,
            Some("<summary>\n\"data\"".to_owned()),
            vec![CanvasBlock::Text {
                id: "text".to_owned(),
                format: CanvasTextFormat::Markdown,
                text: markdown.to_owned(),
            }],
            vec![source],
        )
        .unwrap();

        let encoded = serde_json::to_string(&document).unwrap();
        let decoded: CanvasDocument = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, document);
        assert_eq!(decoded.title, title);
        assert_eq!(decoded.summary.as_deref(), Some("<summary>\n\"data\""));
        assert_eq!(decoded.evidence[0].label, "<Label & \"data\">");
        assert_eq!(
            decoded.evidence[0].excerpt.as_deref(),
            Some("</script><svg onload=alert(1)>\0")
        );
        match &decoded.blocks[0] {
            CanvasBlock::Text { text, .. } => assert_eq!(text, markdown),
            other => panic!("expected text block, got {other:?}"),
        }
    }
}
