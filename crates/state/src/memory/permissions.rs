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
}

#[derive(Debug, Clone, Copy)]
pub enum MemoryPurpose {
    AutomaticRecall,
    ToolRetrieval,
    ModelProposals,
    SessionRetrieval,
}

impl MemoryStore {
    pub fn permissions(&self) -> std::io::Result<MemoryPermissions> {
        self.connection.query_row(
            "SELECT revision,automatic_recall,tool_retrieval,model_proposals,session_retrieval FROM memory_permissions WHERE singleton=1",
            [],
            |row| Ok(MemoryPermissions {
                revision: row.get(0)?,
                automatic_recall: row.get(1)?,
                tool_retrieval: row.get(2)?,
                model_proposals: row.get(3)?,
                session_retrieval: row.get(4)?,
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
    pub fn set_permissions(
        &mut self,
        expected_revision: u64,
        automatic_recall: bool,
        tool_retrieval: bool,
        model_proposals: bool,
        session_retrieval: Option<bool>,
    ) -> std::io::Result<MemoryPermissions> {
        if expected_revision > i64::MAX as u64 {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid memory permission revision",
            ));
        }
        let current = self.permissions()?;
        let session_retrieval = session_retrieval.unwrap_or(current.session_retrieval);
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
        ) == (
            current.automatic_recall,
            current.tool_retrieval,
            current.model_proposals,
            current.session_retrieval,
        ) {
            return Ok(current);
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let changed = tx.execute(
            "UPDATE memory_permissions SET revision=revision+1,automatic_recall=?1,tool_retrieval=?2,model_proposals=?3,session_retrieval=?4 WHERE singleton=1 AND revision=?5 AND revision<9223372036854775807",
            params![automatic_recall, tool_retrieval, model_proposals, session_retrieval, expected_revision],
        ).map_err(store::database_error)?;
        if changed != 1 {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "memory permission revision cannot advance",
            ));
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

pub fn set_permissions(
    directory: &Path,
    expected_revision: u64,
    automatic_recall: bool,
    tool_retrieval: bool,
    model_proposals: bool,
    session_retrieval: Option<bool>,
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
    )
}
