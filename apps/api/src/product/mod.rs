//! API-global product control plane.
//!
//! This module owns public contracts and routes, the SQLite ProductStore,
//! browser migration coordination, and canonical-event transcript projection.

pub(crate) mod annotations;
pub(crate) mod approval_rules;
pub(crate) mod artifacts;
pub(crate) mod attachments;
pub(crate) mod authorizations;
pub(crate) mod canvases;
pub(crate) mod compaction;
pub(crate) mod delivery;
pub(crate) mod delivery_batches;
pub(crate) mod delivery_checks;
#[cfg(test)]
mod delivery_tests;
pub(crate) mod diff;
pub(crate) mod export;
pub(crate) mod files;
pub(crate) mod knowledge;
pub(crate) mod mcp;
pub(crate) mod memory_permissions;
pub(crate) mod memory_worker;
pub(crate) mod message_adapter;
pub(crate) mod migration;
pub(crate) mod platform;
pub(crate) mod preview;
pub(crate) mod procedures;
pub(crate) mod provider_catalog;
pub(crate) mod provider_onboarding;
pub(crate) mod provider_test;
pub(crate) mod revert;
pub(crate) mod review;
pub(crate) mod routes;
pub(crate) mod scheduled_tasks;
pub(crate) mod session_tags;
pub(crate) mod skill_files;
pub(crate) mod skills;
pub(crate) mod suggestions;
pub(crate) mod trace_search;
pub(crate) mod transcript;
pub(crate) mod trust;
pub(crate) mod usage;
pub(crate) mod workbench_tools;
pub(crate) mod workspace_picker;

pub use artifacts::{
    ProductArtifactAvailability, ProductArtifactContentEnvelope, ProductArtifactPreviewKind,
    ProductArtifactSourceKind, ProductArtifactView, ProductArtifactsResponse,
};
pub use authorizations::{
    ProductAuthorizationOutcome, ProductAuthorizationRecord, ProductAuthorizationsResponse,
};
pub use diff::{ProductDiffEntry, ProductDiffOp, ProductDiffSource, ProductSessionDiffResponse};
pub use export::{
    ProductExportChild, ProductExportFormat, ProductExportLineage, ProductExportPartialReasons,
    ProductExportQuery, ProductExportRedactionSummary, ProductExportSafety, ProductExportSession,
    ProductExportWorkspace, ProductSessionExport,
};
pub use files::{
    ProductFileContentEnvelope, ProductFileEntry, ProductFileKind, ProductFileOpKind,
    ProductFileOpRequest, ProductFileOpResponse, ProductFilesResponse, ProductImageMetadata,
};
pub use preview::{CreateProductPreviewRequest, ProductPreviewSession};
pub use provider_onboarding::{
    OnboardProductProviderRequest, ProductProviderCatalogSelectionReceipt,
    ProductProviderOnboardingFailure, ProductProviderOnboardingFailureCode,
    ProductProviderOnboardingProbe, ProductProviderOnboardingReceipt,
    ProductProviderOnboardingRequest,
};
pub use revert::{
    ProductMutationRevertAction, ProductMutationRevertRequest, ProductMutationRevertResponse,
};
pub use rove_product_store::*;
