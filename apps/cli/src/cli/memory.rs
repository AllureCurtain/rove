//! Operator-only memory migration and derived-view maintenance.

use std::path::{Component, PathBuf};

use rove_app_bootstrap::{AppConfig, AppConfigOverrides};
use rove_foundation::boundary;
use rove_foundation::root::Workspace;
use rove_state::memory::store::{self, MemoryStore};
use rove_state::memory::{management, permissions};

use super::args::MemoryCommand;

pub fn run(cwd: Option<String>, trust_project: bool, command: MemoryCommand) -> anyhow::Result<()> {
    let cwd = cwd.map(PathBuf::from).unwrap_or(std::env::current_dir()?);
    let workspace = Workspace::detect(&cwd)?;
    let config = AppConfig::load(
        &workspace.root,
        AppConfigOverrides {
            trust_project,
            ..AppConfigOverrides::default()
        },
    )?;
    let directory = resolved_directory(&workspace, &config)?;
    let report = match command {
        MemoryCommand::Permissions => {
            serde_json::to_value(permissions::read_permissions(&directory)?)?
        }
        MemoryCommand::SetPermissions {
            expected_revision,
            automatic_recall,
            tool_retrieval,
            model_proposals,
            session_retrieval,
        } => serde_json::to_value(permissions::set_permissions(
            &directory,
            expected_revision,
            automatic_recall,
            tool_retrieval,
            model_proposals,
            session_retrieval,
        )?)?,
        MemoryCommand::Migrate { apply } => {
            serde_json::to_value(store::migrate_memory(&directory, apply)?)?
        }
        MemoryCommand::Status => {
            let _guard = management::management_guard()?;
            if store::sqlite_memory_enabled(&directory)? {
                let status = MemoryStore::open(&directory)?.status()?;
                serde_json::json!({"backend": "sqlite", "status": status})
            } else {
                serde_json::json!({"backend": "markdown"})
            }
        }
        MemoryCommand::Repair => {
            let _guard = management::management_guard()?;
            if !store::sqlite_memory_enabled(&directory)? {
                anyhow::bail!("memory repair requires an explicitly migrated SQLite store");
            }
            let mut store = MemoryStore::open(&directory)?;
            let repaired = store.rebuild_views()?;
            serde_json::json!({"repaired_views": repaired, "status": store.status()?})
        }
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn resolved_directory(workspace: &Workspace, config: &AppConfig) -> anyhow::Result<PathBuf> {
    let directory = config.memory_durable_dir();
    // The runtime keeps the configured path. Normalizing `missing/../memory`
    // only here would activate a directory that runtime operations cannot open.
    if directory
        .components()
        .any(|component| component == Component::ParentDir)
    {
        anyhow::bail!("memory directory must use a normalized path without '..'");
    }
    if !config.memory.durable_dir.as_os_str().is_empty() && !config.state.allow_external_paths {
        let relative = directory.strip_prefix(&workspace.root).map_err(|_| {
            anyhow::anyhow!("memory directory resolves outside the selected workspace")
        })?;
        let relative = relative
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("memory directory is not UTF-8"))?;
        return boundary::resolve_workspace_write_path(&workspace.root, relative)
            .map_err(|_| anyhow::anyhow!("memory directory has an unsafe workspace path"));
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn missing_memory_directory_cannot_follow_an_escaping_ancestor() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::TempDir::new().unwrap();
        let workspace_dir = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        std::fs::create_dir(&workspace_dir).unwrap();
        std::fs::create_dir(&outside).unwrap();
        let workspace = Workspace::detect(&workspace_dir).unwrap();
        symlink(&outside, workspace.root.join("escape")).unwrap();
        let mut config = AppConfig::default();
        config.rebase_to_workspace(&workspace.root);
        config.memory.durable_dir = "escape/memory".into();
        assert!(resolved_directory(&workspace, &config).is_err());
        assert!(!outside.join("memory").exists());
        config.memory.durable_dir = "new/memory".into();
        assert_eq!(
            resolved_directory(&workspace, &config).unwrap(),
            workspace.root.join("new/memory")
        );
        config.memory.durable_dir = "missing/../memory".into();
        assert!(resolved_directory(&workspace, &config).is_err());
        assert!(!workspace.root.join("missing").exists());
    }
}
