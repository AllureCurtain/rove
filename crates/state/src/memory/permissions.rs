//! Operator-owned workspace permissions. Model content cannot grant these uses.

use std::io::{Error, ErrorKind};
use std::path::Path;

use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::management;
use super::store::{self, MemoryStore};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryPermissions {
    pub revision: u64,
    pub automatic_recall: bool,
    pub tool_retrieval: bool,
    pub model_proposals: bool,
    #[serde(default)]
    pub session_retrieval: bool,
    #[serde(default)]
    pub background_extraction: bool,
}

#[derive(Debug, Clone, Copy)]
pub enum MemoryPurpose {
    AutomaticRecall,
    ToolRetrieval,
    ModelProposals,
    SessionRetrieval,
    BackgroundExtraction,
}

impl MemoryStore {
    pub fn permissions(&self) -> std::io::Result<MemoryPermissions> {
        self.connection.query_row(
            "SELECT revision,automatic_recall,tool_retrieval,model_proposals,session_retrieval,background_extraction FROM memory_permissions WHERE singleton=1",
            [],
            |row| Ok(MemoryPermissions {
                revision: row.get(0)?,
                automatic_recall: row.get(1)?,
                tool_retrieval: row.get(2)?,
                model_proposals: row.get(3)?,
                session_retrieval: row.get(4)?,
                background_extraction: row.get(5)?,
            }),
        ).map_err(store::database_error)
    }

    pub fn require_purpose(&self, purpose: MemoryPurpose) -> std::io::Result<()> {
        let permissions = self.permissions()?;
        let allowed = match purpose {
            MemoryPurpose::AutomaticRecall => permissions.automatic_recall,
            MemoryPurpose::ToolRetrieval => permissions.tool_retrieval,
            MemoryPurpose::ModelProposals => permissions.model_proposals,
            MemoryPurpose::SessionRetrieval => permissions.session_retrieval,
            MemoryPurpose::BackgroundExtraction => permissions.background_extraction,
        };
        if !allowed {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory purpose is not authorized; an operator can update Memory permissions",
            ));
        }
        Ok(())
    }

    /// Call only from an operator surface, never from a model tool or proposal.
    ///
    /// `session_retrieval` and `background_extraction` are optional because
    /// older operator surfaces predate them; omission preserves stored values
    /// rather than silently granting or revoking them.
    #[allow(clippy::too_many_arguments)]
    pub fn set_permissions(
        &mut self,
        expected_revision: u64,
        automatic_recall: bool,
        tool_retrieval: bool,
        model_proposals: bool,
        session_retrieval: Option<bool>,
        background_extraction: Option<bool>,
    ) -> std::io::Result<MemoryPermissions> {
        if expected_revision > i64::MAX as u64 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid memory permission revision",
            ));
        }
        let current = self.permissions()?;
        let session_retrieval = session_retrieval.unwrap_or(current.session_retrieval);
        let background_extraction = background_extraction.unwrap_or(current.background_extraction);
        if expected_revision != current.revision {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "memory permissions changed; reload before updating",
            ));
        }
        if (
            automatic_recall,
            tool_retrieval,
            model_proposals,
            session_retrieval,
            background_extraction,
        ) == (
            current.automatic_recall,
            current.tool_retrieval,
            current.model_proposals,
            current.session_retrieval,
            current.background_extraction,
        ) {
            return Ok(current);
        }
        // Extraction work depends on two independent grants: the extraction
        // scan/execution consent and the proposal admission path. Revoking
        // either cancels everything extraction has not yet committed.
        let extraction_cancelled = (current.background_extraction && !background_extraction)
            || (current.model_proposals && !model_proposals);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let changed = tx.execute(
            "UPDATE memory_permissions SET revision=revision+1,automatic_recall=?1,tool_retrieval=?2,model_proposals=?3,session_retrieval=?4,background_extraction=?5 WHERE singleton=1 AND revision=?6 AND revision<9223372036854775807",
            params![automatic_recall, tool_retrieval, model_proposals, session_retrieval, background_extraction, expected_revision],
        ).map_err(store::database_error)?;
        if changed != 1 {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "memory permission revision cannot advance",
            ));
        }
        if extraction_cancelled {
            // Retention and purpose authorization are separate decisions:
            // revocation cancels everything it has not yet committed. Running
            // jobs are fenced out at their final grant re-validation.
            tx.execute(
                "DELETE FROM memory_worker_jobs WHERE kind='extraction' AND state IN ('pending','running')",
                [],
            )
            .map_err(store::database_error)?;
            // The scan cursor dies with the jobs: consent is forward-only per
            // consent period, so re-enabling re-seeds the watermark at the
            // newest run instead of sweeping work created while the grant was
            // withdrawn — or re-creating the jobs this transaction cancels.
            tx.execute(
                "DELETE FROM memory_worker_cursors WHERE name='extraction-scan'",
                [],
            )
            .map_err(store::database_error)?;
        }
        tx.execute(
            "UPDATE memory_metadata SET epoch=epoch+1 WHERE singleton=1",
            [],
        )
        .map_err(store::database_error)?;
        tx.commit().map_err(store::database_error)?;
        self.permissions()
    }
}

#[cfg(test)]
#[path = "permissions_tests.rs"]
mod tests;

pub fn read_permissions(directory: &Path) -> std::io::Result<Option<MemoryPermissions>> {
    let _guard = management::management_guard()?;
    if !store::sqlite_memory_enabled(directory)? {
        return Ok(None);
    }
    MemoryStore::open(directory)?.permissions().map(Some)
}

#[allow(clippy::too_many_arguments)]
pub fn set_permissions(
    directory: &Path,
    expected_revision: u64,
    automatic_recall: bool,
    tool_retrieval: bool,
    model_proposals: bool,
    session_retrieval: Option<bool>,
    background_extraction: Option<bool>,
) -> std::io::Result<MemoryPermissions> {
    let _guard = management::management_guard()?;
    if !store::sqlite_memory_enabled(directory)? {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "memory permissions require an explicitly migrated SQLite store",
        ));
    }
    MemoryStore::open(directory)?.set_permissions(
        expected_revision,
        automatic_recall,
        tool_retrieval,
        model_proposals,
        session_retrieval,
        background_extraction,
    )
}
