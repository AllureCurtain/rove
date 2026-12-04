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
            // outlives a provider call. The corpus names the configured
            // session-notes directory explicitly: notes land where
            // `memory.session_dir` resolves, and a custom location outside
            // the durable directory is invisible to the store's default
            // `<durable>/sessions` guess. The user-store pass scans the same
            // notes as extra corpus because copies of global facts live in
            // workspace session notes; other workspaces are covered by the
            // API host's fleet-wide tick.
            let session_notes = config.memory_session_dir();
            let scan_extras: Vec<PathBuf> = vec![session_notes];
            let (redriven, report) = {
                let mut store = MemoryStore::open(&directory)?;
                let redriven = redrive_dead
                    .then(|| store.redrive_dead_jobs())
                    .transpose()?;
                let coverage = if user {
                    rove_state::memory::worker::ErasureCoverage::Partial
                } else {
                    rove_state::memory::worker::ErasureCoverage::Complete
                };
                let report = store.worker_pass_scanning_coverage(&scan_extras, coverage)?;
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
        MemoryCommand::Procedures => {
            refuse_user_store_procedures(user)?;
            serde_json::json!({"candidates": read_procedure_candidates(&directory)?})
        }
        MemoryCommand::ProcedureShow { slug } => {
            refuse_user_store_procedures(user)?;
            read_procedure_candidate(&directory, &slug)?
        }
        MemoryCommand::ProcedurePromote { slug } => {
            refuse_user_store_procedures(user)?;
            promote_procedure_candidate(&directory, &slug, &workspace.root)?
        }
        MemoryCommand::ProcedureRetire { slug } => {
            refuse_user_store_procedures(user)?;
            retire_procedure_candidate(&directory, &slug, &workspace.root)?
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

/// Procedure candidates are workspace-scoped exactly like extraction itself:
/// the user-level store never distills and never holds rows, so `--user` on a
/// procedure surface would query a store that is empty by doctrine. Refusing
/// is the honest answer — the same posture the worker pass documents for
/// extraction.
fn refuse_user_store_procedures(user: bool) -> anyhow::Result<()> {
    if user {
        anyhow::bail!(
            "procedure candidates are workspace-scoped: extraction never targets the user store"
        );
    }
    Ok(())
}

/// Guarded store acquisition shared by the procedure surfaces: the
/// management mutex, the explicit-migration gate, then the one store handle.
/// The guard returns with the store so neither outlives the other.
fn open_procedure_store(
    directory: &std::path::Path,
) -> anyhow::Result<(std::sync::MutexGuard<'static, ()>, MemoryStore)> {
    let guard = management::management_guard()?;
    if !store::sqlite_memory_enabled(directory)? {
        anyhow::bail!("memory procedures require an explicitly migrated SQLite store");
    }
    let store = MemoryStore::open(directory)?;
    Ok((guard, store))
}

/// List-row metadata for one candidate: counts instead of evidence and
/// session ids, and never the distilled content — `procedure-show` is the
/// content surface, the list stays scannable.
fn procedure_list_metadata(
    candidate: &rove_state::memory::procedure::ProcedureCandidate,
) -> serde_json::Value {
    serde_json::json!({
        "slug": candidate.slug,
        "status": candidate.status,
        "revision": candidate.revision,
        "title": candidate.title,
        "mode": candidate.mode,
        "risk_level": candidate.risk_level,
        "contributing_session_count": candidate.contributing_sessions.len(),
        "evidence_count": candidate.evidence.len(),
        "updated_at": candidate.updated_at,
        "status_note": candidate.status_note,
        "promoted_path": candidate.promoted_path,
    })
}

fn read_procedure_candidates(
    directory: &std::path::Path,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let (_guard, store) = open_procedure_store(directory)?;
    Ok(store
        .list_procedure_candidates()?
        .iter()
        .map(procedure_list_metadata)
        .collect())
}

/// The full inspection surface: the operator reviews exactly what promotion
/// would publish — the distilled body and summary verbatim, plus every
/// evidence link and contributing session behind the corroboration count.
/// Content is correct here because this is the operator's adjudication
/// surface, never a trace-facing one.
fn read_procedure_candidate(
    directory: &std::path::Path,
    slug: &str,
) -> anyhow::Result<serde_json::Value> {
    let (_guard, store) = open_procedure_store(directory)?;
    let Some(candidate) = store.read_procedure_candidate(slug)? else {
        anyhow::bail!("procedure candidate '{slug}' does not exist");
    };
    Ok(serde_json::json!({
        "slug": candidate.slug,
        "status": candidate.status,
        "revision": candidate.revision,
        "title": candidate.title,
        "summary": candidate.summary,
        "body": candidate.body,
        "mode": candidate.mode,
        "risk_level": candidate.risk_level,
        "evidence": serde_json::to_value(&candidate.evidence)?,
        "contributing_sessions": candidate.contributing_sessions,
        "created_at": candidate.created_at,
        "updated_at": candidate.updated_at,
        "status_note": candidate.status_note,
        "promoted_path": candidate.promoted_path,
    }))
}

fn promote_procedure_candidate(
    directory: &std::path::Path,
    slug: &str,
    workspace_root: &std::path::Path,
) -> anyhow::Result<serde_json::Value> {
    let (_guard, mut store) = open_procedure_store(directory)?;
    // Diverged-file and retired-row refusals are store errors carrying the
    // file-authority doctrine in their message; they propagate unchanged so
    // the operator reads the store's own words.
    let promotion = store.promote_procedure_candidate(slug, workspace_root)?;
    let status = store
        .read_procedure_candidate(slug)?
        .map(|candidate| candidate.status);
    Ok(serde_json::json!({
        "slug": slug,
        "path": promotion.path,
        "already_promoted": promotion.already_promoted,
        "status": status,
        "next_step": "the procedure file now lives in procedures/; an agent must list that root in procedure_policy.roots for selection to consider it",
    }))
}

fn retire_procedure_candidate(
    directory: &std::path::Path,
    slug: &str,
    workspace_root: &std::path::Path,
) -> anyhow::Result<serde_json::Value> {
    use rove_state::memory::procedure::ProcedureRetirementOutcome;
    let (_guard, mut store) = open_procedure_store(directory)?;
    let retirement = store.retire_procedure_candidate(slug, workspace_root)?;
    let status = store
        .read_procedure_candidate(slug)?
        .map(|candidate| candidate.status);
    Ok(serde_json::json!({
        "slug": slug,
        "retired": retirement.outcome == ProcedureRetirementOutcome::Retired,
        "outcome": match retirement.outcome {
            ProcedureRetirementOutcome::Missing => "missing",
            ProcedureRetirementOutcome::AlreadyRetired => "already_retired",
            ProcedureRetirementOutcome::Retired => "retired",
        },
        // True only when the machine-published byte-identical file was
        // withdrawn; a diverged operator-owned file survives untouched.
        "file_withdrawn": retirement.file_withdrawn,
        "status": status,
    }))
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

    struct ProcedureFixture {
        _temp: tempfile::TempDir,
        workspace: Workspace,
        memory_directory: PathBuf,
    }

    impl ProcedureFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let workspace = Workspace::open_folder(temp.path()).unwrap();
            let memory_directory = workspace.state_dir.join("memory");
            store::migrate_memory(&memory_directory, true).unwrap();
            Self {
                _temp: temp,
                workspace,
                memory_directory,
            }
        }

        /// Seed one procedure row with raw SQL. These are operator-surface
        /// fixtures: admission itself is integration-tested in rove-state,
        /// whose entry point is crate-private, so the CLI tests insert the
        /// rows admission would have produced. `memory.sqlite` is the store's
        /// database file name; the connection is dropped before any
        /// MemoryStore handle opens because the store holds an exclusive lock.
        #[allow(clippy::too_many_arguments)]
        fn seed(
            &self,
            slug: &str,
            status: &str,
            updated_at: &str,
            evidence: serde_json::Value,
            sessions: &[&str],
        ) {
            let connection =
                rusqlite::Connection::open(self.memory_directory.join("memory.sqlite")).unwrap();
            connection
                .execute(
                    "INSERT INTO memory_procedure_candidates
                     (slug, status, revision, title, summary, body, mode, risk_level, evidence,
                      contributing_sessions, created_at, updated_at)
                     VALUES (?1, ?2, 1, ?3, ?4, ?5, 'general', 'low', ?6, ?7, ?8, ?8)",
                    rusqlite::params![
                        slug,
                        status,
                        format!("Title for {slug}"),
                        PROCEDURE_SUMMARY,
                        PROCEDURE_BODY,
                        evidence.to_string(),
                        serde_json::to_string(&sessions).unwrap(),
                        updated_at,
                    ],
                )
                .unwrap();
        }
    }

    const PROCEDURE_SUMMARY: &str = "Read the failure, fix small, re-verify.";
    const PROCEDURE_BODY: &str = "## Steps\n\n1. Read the failure output completely.\n2. Fix the smallest scope.\n3. Re-run the check.";

    /// One evidence link in the exact shape `MemoryEvidenceLink` serializes:
    /// the admission ledger never exposes constructor access outside
    /// rove-state, so fixtures write the serialized form directly.
    fn evidence_link(session: &str, offset: usize, end: usize) -> serde_json::Value {
        serde_json::json!({
            "session_id": session,
            "source_ref": "trace.jsonl#history:0",
            "offset": offset,
            "end": end,
            "role": "user",
            "text_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        })
    }

    fn realistic_session() -> String {
        rove_foundation::types::SessionId::new().to_string()
    }

    #[test]
    fn procedure_subcommands_parse() {
        use clap::Parser;

        let list = super::super::args::Args::try_parse_from(["rove", "memory", "procedures"]);
        assert!(matches!(
            list.map(|args| args.command),
            Ok(Some(super::super::args::Command::Memory {
                command: MemoryCommand::Procedures,
                ..
            }))
        ));
        for (verb, expected) in [
            ("procedure-show", "build.fix-clippy"),
            ("procedure-promote", "build.fix-clippy"),
            ("procedure-retire", "build.fix-clippy"),
        ] {
            let args = super::super::args::Args::parse_from(["rove", "memory", verb, expected]);
            let Some(super::super::args::Command::Memory { command, .. }) = args.command else {
                panic!("expected memory command");
            };
            let slug = match command {
                MemoryCommand::ProcedureShow { slug }
                | MemoryCommand::ProcedurePromote { slug }
                | MemoryCommand::ProcedureRetire { slug } => slug,
                other => panic!("expected {verb}, got {other:?}"),
            };
            assert_eq!(slug, expected);
        }
    }

    #[test]
    fn procedures_list_is_empty_before_any_extraction() {
        let fixture = ProcedureFixture::new();
        assert!(
            read_procedure_candidates(&fixture.memory_directory)
                .unwrap()
                .is_empty()
        );
        // Content and mutation surfaces fail cleanly on a missing slug.
        assert!(read_procedure_candidate(&fixture.memory_directory, "build.missing").is_err());
        let error = promote_procedure_candidate(
            &fixture.memory_directory,
            "build.missing",
            &fixture.workspace.root,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("does not exist"),
            "the store's not-found reaches the operator: {error}"
        );
        // An unmigrated directory refuses rather than reading nothing.
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain-memory");
        assert!(read_procedure_candidates(&plain).is_err());
    }

    #[test]
    fn procedures_list_reports_metadata_never_content() {
        let fixture = ProcedureFixture::new();
        let session = realistic_session();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([evidence_link(&session, 0, 48)]),
            &[&session],
        );
        fixture.seed(
            "ops.deploy",
            "observation",
            "2026-01-01T00:00:00Z",
            serde_json::json!([]),
            &[],
        );
        let rows = read_procedure_candidates(&fixture.memory_directory).unwrap();
        assert_eq!(rows.len(), 2);
        // Candidates sort ahead of observations regardless of recency.
        assert_eq!(rows[0]["slug"], "build.fix-clippy");
        assert_eq!(rows[1]["slug"], "ops.deploy");
        let row = &rows[0];
        assert_eq!(row["status"], "candidate");
        assert_eq!(row["revision"], 1);
        assert_eq!(row["title"], "Title for build.fix-clippy");
        assert_eq!(row["mode"], "general");
        assert_eq!(row["risk_level"], "low");
        assert_eq!(row["contributing_session_count"], 1);
        assert_eq!(row["evidence_count"], 1);
        assert_eq!(row["updated_at"], "2026-01-02T00:00:00Z");
        assert_eq!(row["status_note"], serde_json::Value::Null);
        assert_eq!(row["promoted_path"], serde_json::Value::Null);
        // Content never appears in the list surface.
        let serialized = serde_json::to_string(&rows).unwrap();
        assert!(!serialized.contains(PROCEDURE_BODY));
        assert!(!serialized.contains(PROCEDURE_SUMMARY));
        assert!(!serialized.contains("text_sha256"));
    }

    #[test]
    fn procedure_show_returns_verbatim_content_and_full_evidence() {
        let fixture = ProcedureFixture::new();
        let first = realistic_session();
        let second = realistic_session();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([evidence_link(&first, 0, 48), evidence_link(&second, 3, 51)]),
            &[&first, &second],
        );
        let detail =
            read_procedure_candidate(&fixture.memory_directory, "build.fix-clippy").unwrap();
        assert_eq!(detail["slug"], "build.fix-clippy");
        assert_eq!(detail["status"], "candidate");
        assert_eq!(detail["summary"], PROCEDURE_SUMMARY);
        assert_eq!(detail["body"], PROCEDURE_BODY, "the body is verbatim");
        let evidence = detail["evidence"].as_array().unwrap();
        assert_eq!(evidence.len(), 2);
        assert_eq!(evidence[0]["session_id"], first);
        assert_eq!(evidence[0]["source_ref"], "trace.jsonl#history:0");
        assert_eq!(evidence[0]["offset"], 0);
        assert_eq!(evidence[0]["end"], 48);
        assert_eq!(evidence[0]["role"], "user");
        assert_eq!(evidence[1]["session_id"], second);
        let sessions = detail["contributing_sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(detail["created_at"], "2026-01-02T00:00:00Z");
    }

    #[test]
    fn procedure_promotion_writes_a_parseable_workspace_document() {
        let fixture = ProcedureFixture::new();
        let session = realistic_session();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([evidence_link(&session, 0, 48)]),
            &[&session],
        );
        let outcome = promote_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(outcome["path"], "procedures/build.fix-clippy.md");
        assert_eq!(outcome["already_promoted"], false);
        assert_eq!(outcome["status"], "promoted");
        assert!(
            outcome["next_step"]
                .as_str()
                .unwrap()
                .contains("procedure_policy.roots"),
            "the hint names the selection root: {outcome}"
        );
        let path = fixture
            .workspace
            .root
            .join("procedures/build.fix-clippy.md");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(PROCEDURE_BODY), "the body lands verbatim");
        let document = rove_agents::procedure::document::ProcedureDocument::parse(
            &text,
            rove_agents::procedure::trust::ProcedureOrigin::WorkspaceRoot,
            "procedures/build.fix-clippy.md",
        )
        .expect("the promoted document parses as a procedure");
        assert_eq!(document.metadata.id, "build.fix-clippy");
        assert!(document.is_selectable());
        // The ledger reports the promotion on the next listing.
        let rows = read_procedure_candidates(&fixture.memory_directory).unwrap();
        assert_eq!(rows[0]["status"], "promoted");
        assert_eq!(rows[0]["promoted_path"], "procedures/build.fix-clippy.md");
        // Re-promotion converges instead of erroring.
        let again = promote_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(again["already_promoted"], true);
        assert_eq!(again["status"], "promoted");
    }

    #[test]
    fn procedure_promotion_refusal_reaches_the_operator_with_the_doctrine() {
        let fixture = ProcedureFixture::new();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([]),
            &[],
        );
        // Operator-authored content already lives at the target path.
        let directory = fixture.workspace.root.join("procedures");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("build.fix-clippy.md"), "operator authored").unwrap();
        let error = promote_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("file authority"),
            "the refusal keeps the store's message: {error}"
        );
        // The operator's file is untouched.
        assert_eq!(
            std::fs::read_to_string(directory.join("build.fix-clippy.md")).unwrap(),
            "operator authored"
        );
    }

    #[test]
    fn procedure_retirement_is_terminal_and_reports_the_outcome() {
        let fixture = ProcedureFixture::new();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([]),
            &[],
        );
        let outcome = retire_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(outcome["retired"], true);
        assert_eq!(outcome["outcome"], "retired");
        // Nothing was ever promoted, so there is no machine file to withdraw.
        assert_eq!(outcome["file_withdrawn"], false);
        assert_eq!(outcome["status"], "retired");
        let detail =
            read_procedure_candidate(&fixture.memory_directory, "build.fix-clippy").unwrap();
        assert_eq!(detail["status"], "retired");
        assert!(
            detail["status_note"]
                .as_str()
                .unwrap()
                .contains("retired by the operator")
        );
        // Retiring again is a no-op outcome, not an error.
        let again = retire_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(again["retired"], false);
        assert_eq!(again["outcome"], "already_retired");
        assert_eq!(again["status"], "retired");
        // A missing slug reports no outcome and no row.
        let missing = retire_procedure_candidate(
            &fixture.memory_directory,
            "build.missing",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(missing["retired"], false);
        assert_eq!(missing["outcome"], "missing");
        assert_eq!(missing["file_withdrawn"], false);
        assert_eq!(missing["status"], serde_json::Value::Null);
        // And a retired row can never be promoted.
        let error = promote_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("retired"),
            "the retired refusal reaches the operator: {error}"
        );
    }

    #[test]
    fn procedure_retirement_withdraws_the_byte_identical_machine_file_only() {
        let fixture = ProcedureFixture::new();
        let session = realistic_session();
        fixture.seed(
            "build.fix-clippy",
            "candidate",
            "2026-01-02T00:00:00Z",
            serde_json::json!([evidence_link(&session, 0, 48)]),
            &[&session],
        );
        promote_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        let path = fixture
            .workspace
            .root
            .join("procedures/build.fix-clippy.md");
        assert!(path.exists(), "promotion published the file");
        // The untouched machine distillation is withdrawn with the row:
        // leaving it live would keep a procedure the operator just
        // adjudicated against selectable as trusted workspace content.
        let outcome = retire_procedure_candidate(
            &fixture.memory_directory,
            "build.fix-clippy",
            &fixture.workspace.root,
        )
        .unwrap();
        assert_eq!(outcome["outcome"], "retired");
        assert_eq!(outcome["file_withdrawn"], true);
        assert!(!path.exists(), "the machine file is gone");
    }

    #[test]
    fn procedure_surfaces_refuse_the_user_store() {
        // Extraction is workspace-scoped by doctrine: the user store never
        // distills and never holds procedure rows, so every procedure surface
        // refuses `--user` rather than answering from a store that is empty
        // by construction.
        let error = refuse_user_store_procedures(true).unwrap_err();
        assert!(
            error.to_string().contains("workspace-scoped"),
            "the refusal names the doctrine: {error}"
        );
        assert!(refuse_user_store_procedures(false).is_ok());
    }
}
