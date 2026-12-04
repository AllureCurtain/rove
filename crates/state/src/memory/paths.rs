use std::path::PathBuf;

use rove_foundation::Workspace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryPaths {
    pub session_dir: PathBuf,
    pub durable_dir: PathBuf,
    /// The user-level memory store shared across workspaces, when the host
    /// resolved a user data root. `None` for embedders without one: global-
    /// scoped writes then refuse (never silently workspace-confined) and
    /// recall composes the workspace store alone. Populated by the bootstrap
    /// configuration layer — runtime crates never resolve user roots.
    pub user_durable_dir: Option<PathBuf>,
    pub recall_limit: usize,
}

impl MemoryPaths {
    pub fn from_workspace(workspace: &Workspace, recall_limit: usize) -> Self {
        let durable_dir = workspace.state_dir.join("memory");
        Self {
            session_dir: durable_dir.join("sessions"),
            durable_dir,
            user_durable_dir: None,
            recall_limit,
        }
    }
}
