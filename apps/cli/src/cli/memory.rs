//! Operator-only memory migration and derived-view maintenance.

use std::path::{Component, PathBuf};

use rove_app_bootstrap::{AppConfig, AppConfigOverrides};
use rove_foundation::boundary;
use rove_foundation::root::Workspace;
use rove_state::memory::store::{self, MemoryStore};
use rove_state::memory::{management, permissions};

use super::args::MemoryCommand;

pub fn run(
    cwd: Option<String>,
    trust_project: bool,
    command: MemoryCommand,
    user: bool,
) -> anyhow::Result<()> {
    let cwd = cwd.map(PathBuf::from).unwrap_or(std::env::current_dir()?);
    let mut workspace = Workspace::detect(&cwd)?;
    let config = AppConfig::load(
        &workspace.root,
        AppConfigOverrides {
            trust_project,
            ..AppConfigOverrides::default()
        },
    )?;
    // State and memory live under the contract layout: rebase the workspace
    // exactly like runtime sessions do, or scans read an empty legacy index.
    workspace.state_dir = config.state_dir();
    let directory = if user {
        // The user-level store is shared across every workspace and lives at
        // the user data root by construction — deliberately outside any
        // workspace boundary, which the workspace resolution below enforces
        // the opposite of.
        config.user_memory_durable_dir().ok_or_else(|| {
            anyhow::anyhow!("the user-level memory directory could not be resolved on this host")
        })?
    } else {
        resolved_directory(&workspace, &config)?
    };
    let report = match command {
        MemoryCommand::Provenance {
            topic,
            limit,
            as_of,
        } => {
            serde_json::json!({
                "revisions": read_provenance(&directory, &topic, limit)?,
                "as_of": match as_of {
                    Some(instant) => Some(read_provenance_at(&directory, &topic, &instant)?),
                    None => None,
                },
                "trust": "point_in_time_source_identity_only"
            })
        }
        MemoryCommand::Permissions => {
            serde_json::to_value(permissions::read_permissions(&directory)?)?
        }
        MemoryCommand::SetPermissions {
            expected_revision,
            automatic_recall,
            tool_retrieval,
            model_proposals,
            session_retrieval,
            background_extraction,
        } => serde_json::to_value(permissions::set_permissions(
            &directory,
            expected_revision,
            automatic_recall,
            tool_retrieval,
            model_proposals,
            session_retrieval,
            background_extraction,
        )?)?,
        MemoryCommand::Migrate { apply } => {
            serde_json::to_value(store::migrate_memory(&directory, apply)?)?
        }
        MemoryCommand::Status => {
            let _guard = management::management_guard()?;
            if store::sqlite_memory_enabled(&directory)? {
                let store = MemoryStore::open(&directory)?;
                serde_json::json!({"backend": "sqlite", "status": store.status()?, "queue": store.worker_status()?})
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
        MemoryCommand::Worker { redrive_dead } => {
            let _guard = management::management_guard()?;
            if !store::sqlite_memory_enabled(&directory)? {
                anyhow::bail!("memory worker requires an explicitly migrated SQLite store");
            }
            // The deterministic pass owns one short-lived handle; extraction
            // opens its own per phase so the cross-process barrier never
            // outlives a provider call.
            // The user-store pass scans the current workspace's session
            // notes as extra corpus: copies of global facts live in
            // workspace session notes, so scanning only the user store's own
            // sessions directory would redact nothing. Other workspaces are
            // covered by the API host's fleet-wide tick.
            let scan_extras: Vec<PathBuf> = if user {
                resolved_directory(&workspace, &config)
                    .map(|workspace_memory| vec![workspace_memory.join("sessions")])
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let (redriven, report) = {
                let mut store = MemoryStore::open(&directory)?;
                let redriven = redrive_dead
                    .then(|| store.redrive_dead_jobs())
                    .transpose()?;
                let report = store.worker_pass_scanning(&scan_extras)?;
                (redriven, report)
            };
            if user {
                // Extraction scans this workspace's sessions into this
                // workspace's candidates; it is never a user-store operation.
                // The user-store pass drains its erasure jobs only.
                let store = MemoryStore::open(&directory)?;
                serde_json::json!({
                    "pass": report,
                    "redriven_dead": redriven,
                    "extraction": serde_json::Value::Null,
                    "extraction_note": "extraction is workspace-scoped and never targets the user store",
                    "queue": store.worker_status()?,
                    "status": store.status()?,
                })
            } else {
                let index = rove_state::state::index::StateIndex::new(&workspace.state_dir);
                let extraction = rove_app_bootstrap::memory_extraction::run_extraction_cycle(
                    &directory, &workspace, &index, &config,
                )?;
                let store = MemoryStore::open(&directory)?;
                serde_json::json!({
                    "pass": report,
                    "redriven_dead": redriven,
                    "extraction": extraction.pass,
                    "extraction_scan": extraction.scan,
                    "extraction_model_unavailable": extraction.model_unavailable,
                    "queue": store.worker_status()?,
                    "status": store.status()?,
                })
            }
        }
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn read_provenance(
    directory: &std::path::Path,
    topic: &str,
    limit: u8,
) -> anyhow::Result<Vec<serde_json::Value>> {
    if !(1..=20).contains(&limit) {
        anyhow::bail!("memory provenance limit must be between 1 and 20");
    }
    let _guard = management::management_guard()?;
    if !store::sqlite_memory_enabled(directory)? {
        anyhow::bail!("memory provenance requires an explicitly migrated SQLite store");
    }
    let store = MemoryStore::open(directory)?;
    Ok(store
        .history(topic, usize::from(limit))?
        .into_iter()
        .map(|record| provenance_metadata(&record))
        .collect())
}

/// Revision metadata — never content, title or description, which stay
/// product-only. Temporal provenance (supersession chain, valid-time bounds,
/// status notes) is identity metadata and belongs in operator output.
fn provenance_metadata(record: &rove_state::memory::record::MemoryRecord) -> serde_json::Value {
    serde_json::json!({
        "memory_id": record.id,
        "revision": record.revision,
        "status": record.status,
        "source_kind": record.source_kind,
        "source_ref": record.source_ref,
        "evidence_links": record.evidence_links,
        "supersedes": record.supersedes,
        "superseded_by": record.superseded_by,
        "valid_from": record.valid_from,
        "valid_until": record.valid_until,
        "status_note": record.status_note,
        "updated_at": record.updated_at,
    })
}

fn read_provenance_at(
    directory: &std::path::Path,
    topic: &str,
    as_of: &str,
) -> anyhow::Result<serde_json::Value> {
    let _guard = management::management_guard()?;
    if !store::sqlite_memory_enabled(directory)? {
        anyhow::bail!("memory provenance requires an explicitly migrated SQLite store");
    }
    let store = MemoryStore::open(directory)?;
    Ok(match store.history_at(topic, as_of)? {
        Some(record) => provenance_metadata(&record),
        None => serde_json::Value::Null,
    })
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

    #[test]
    fn provenance_command_is_bounded_and_operator_reads_never_return_topic_text() {
        use clap::Parser;
        use rove_state::memory::durable::{MemoryScope, MemoryType};
        use rove_state::memory::management::ManagedMemoryTopicWrite;

        for limit in ["0", "21", "-1", "256"] {
            assert!(
                super::super::args::Args::try_parse_from([
                    "rove",
                    "memory",
                    "provenance",
                    "database",
                    "--limit",
                    limit
                ])
                .is_err()
            );
        }
        assert!(
            super::super::args::Args::try_parse_from(["rove", "memory", "provenance", "database"])
                .is_ok()
        );
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().join("memory");
        assert!(read_provenance(&directory, "database", 1).is_err());
        assert!(!directory.exists());
        store::migrate_memory(&directory, true).unwrap();
        MemoryStore::open(&directory)
            .unwrap()
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "database".into(),
                    title: "Title must stay private".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.8,
                    description: "Description must stay private".into(),
                    content: "Body must stay private".into(),
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                true,
                None,
            )
            .unwrap();
        let result = read_provenance(&directory, "database", 20).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0]["revision"], 1);
        assert_eq!(result[0]["evidence_links"], serde_json::json!([]));
        assert!(!serde_json::to_string(&result).unwrap().contains("private"));
        assert!(read_provenance(&directory, "../database", 1).is_err());
        assert!(read_provenance(&directory, "database", 0).is_err());
        MemoryStore::open(&directory)
            .unwrap()
            .delete("database")
            .unwrap();
        assert!(
            read_provenance(&directory, "database", 20)
                .unwrap()
                .is_empty()
        );
    }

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
