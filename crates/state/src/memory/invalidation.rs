//! Active-context invalidation support: cheap change probes and authoritative
//! snapshots for in-flight prompt repair.
//!
//! Memory loaded into a run's prompt is a snapshot: the durable index enters
//! working memory once at run start, and tool results quoting memory content
//! accumulate in history. When the operator deletes a topic or revokes a
//! purpose mid-run — or between two turns of one session — the next model
//! call must not keep retransmitting what the operator removed. Traces and
//! persisted history are immutable evidence and stay untouched; invalidation
//! is a projection applied when the prompt is assembled, which is what makes
//! it crash- and resume-safe: nothing needs replaying because nothing was
//! ever mutated.
//!
//! The probe is deliberately cheap because it runs before every model turn:
//! one read-only epoch query against the SQLite store (a few microseconds on
//! its hot path), or a handful of `stat` calls in legacy file mode. The
//! expensive snapshot — permissions, recall recomputation, the live slug set
//! — happens only when the probe reports a change. Probe or snapshot failure
//! invalidates nothing for that turn and retries at the next one: like the
//! run-start recall path, enforcement degrades to best effort rather than
//! dropping memory on a transient error.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::OpenFlags;

use super::durable::{self, RecallHit, RecallOptions, render_recall_index};
use super::management;
use super::permissions::MemoryPermissions;
use super::store::{self, MemoryStore};

/// A change detector for the memory backend. Compared by equality across
/// turns; any difference triggers exactly one snapshot refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceProbe {
    /// No memory backend exists at all (no SQLite authority, no topics).
    Absent,
    /// The SQLite authority's mutation epoch.
    Sqlite(u64),
    /// Legacy file mode: directory and index fingerprints. In-place edits of
    /// individual topic files that touch neither the directory nor the index
    /// rebuild are outside this probe — the runtime never writes that way,
    /// and legacy mode carries no purpose grants to revoke.
    Legacy {
        dir_stamp: Option<(u64, u64)>,
        index_stamp: Option<(u64, u64)>,
    },
}

/// A change detector for the memory backend pair. Compared by equality
/// across turns; any difference in either half triggers exactly one snapshot
/// refresh. The user epoch is orthogonal to the workspace backend shape: a
/// legacy workspace with an initialized user store must still refresh when
/// user memory changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryProbeToken {
    pub workspace: WorkspaceProbe,
    pub user_epoch: Option<u64>,
}

fn stamp(path: &Path) -> Option<(u64, u64)> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some((modified.as_nanos() as u64, metadata.len()))
}

/// Cheaply fingerprint the memory backend for one workspace. Errors are
/// reported to the caller, which decides whether to skip the turn — the probe
/// itself never guesses.
pub fn probe_memory_backend(
    memory_dir: &Path,
    user_memory_dir: Option<&Path>,
) -> std::io::Result<MemoryProbeToken> {
    let workspace = if store::sqlite_memory_enabled(memory_dir)? {
        probe_sqlite_epoch(memory_dir)?
    } else {
        let dir_stamp = stamp(&memory_dir.join("topics"));
        let index_stamp = stamp(&memory_dir.join("MEMORY.md"));
        if dir_stamp.is_none() && index_stamp.is_none() {
            WorkspaceProbe::Absent
        } else {
            WorkspaceProbe::Legacy {
                dir_stamp,
                index_stamp,
            }
        }
    };
    // The user store participates only when it exists as a SQLite authority:
    // revoking or editing user memory must refresh in-flight prompts exactly
    // like workspace memory, and a store that was never initialized probes
    // as nothing rather than an error.
    let user_epoch = match user_memory_dir {
        Some(user_dir) if store::sqlite_memory_enabled(user_dir)? => {
            match probe_sqlite_epoch(user_dir)? {
                WorkspaceProbe::Sqlite(epoch) => Some(epoch),
                WorkspaceProbe::Absent | WorkspaceProbe::Legacy { .. } => None,
            }
        }
        _ => None,
    };
    Ok(MemoryProbeToken {
        workspace,
        user_epoch,
    })
}

/// The SQLite epoch through a short-lived read-only connection. This never
/// takes the cross-process memory barrier: it is a pure reader, so SQLite's
/// own page-level consistency is sufficient, and a contending migration or
/// commit surfaces as a probe error for one turn rather than a stall.
fn probe_sqlite_epoch(memory_dir: &Path) -> std::io::Result<WorkspaceProbe> {
    let path = memory_dir.join("memory.sqlite");
    let connection = rusqlite::Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(store::database_error)?;
    connection
        .busy_timeout(std::time::Duration::from_millis(250))
        .map_err(store::database_error)?;
    let epoch: u64 = connection
        .query_row(
            "SELECT epoch FROM memory_metadata WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(store::database_error)?;
    Ok(WorkspaceProbe::Sqlite(epoch))
}

/// The authoritative memory state the prompt projection needs, captured once
/// per change event rather than per turn.
#[derive(Debug)]
pub struct MemorySnapshot {
    /// Current operator grants; SQLite mode only. Legacy mode carries no
    /// grants, so every purpose reads as implicitly allowed there.
    pub permissions: Option<MemoryPermissions>,
    /// Slugs whose records are live (any non-tombstone status). Tool results
    /// quoting a slug outside this set no longer have a source to attest.
    pub live_slugs: HashSet<String>,
    /// The recall hits the automatic-recall path would produce for the run's
    /// original query right now. Empty when the grant is off, recall finds
    /// nothing, or the backend is unmanaged — the projection treats all three
    /// as "no memory section", which is what an operator revocation means.
    pub recall_hits: Vec<RecallHit>,
    /// Erasure shingle hashes of deleted memory content, unioned across the
    /// workspace and user stores. They are permanent erasure state (hashes
    /// only, never content) and transport through the snapshot because
    /// deletion already bumps the content epoch, so prompt-assembly
    /// projection of compaction summaries recognizes verbatim copies without
    /// any store handle in the hot path. Bounded per deletion by the shingle
    /// cap; legacy stores carry no shingles and contribute nothing.
    pub erasure_shingles: HashSet<String>,
}

impl MemorySnapshot {
    /// The prompt-facing memory index for this snapshot, rendered exactly as
    /// the run-start recall path renders it.
    pub fn recall_index(&self) -> Option<String> {
        if self.recall_hits.is_empty() {
            return None;
        }
        let rendered = render_recall_index(&self.recall_hits);
        if rendered.trim().is_empty() {
            None
        } else {
            Some(rendered)
        }
    }

    pub fn automatic_recall_allowed(&self) -> bool {
        self.permissions
            .map(|permissions| permissions.automatic_recall)
            .unwrap_or(true)
    }

    pub fn tool_retrieval_allowed(&self) -> bool {
        self.permissions
            .map(|permissions| permissions.tool_retrieval)
            .unwrap_or(true)
    }

    pub fn is_live(&self, slug: &str) -> bool {
        self.live_slugs.contains(slug)
    }
}

/// Capture the authoritative memory state for the invalidation projection.
///
/// `query` is the run's original user message: automatic recall is
/// query-dependent, so the refresh must recompute it with the same input the
/// run started with. In SQLite mode this opens one short-lived store handle —
/// never held beyond the capture — and every read happens under the same
/// barrier discipline as the interactive paths.
pub fn capture_memory_snapshot(
    memory_dir: &Path,
    query: &str,
    recall_limit: usize,
    visibility: &durable::ScopeVisibility,
    user_memory_dir: Option<&Path>,
) -> std::io::Result<MemorySnapshot> {
    // The refresh must hit the same terms the run-start recall hit: store
    // search rejects control characters and over-long input, while the run
    // start sanitizes them away — capture with the raw task text would fail
    // (or worse, diverge) on every ordinary multiline prompt.
    let query = durable::sanitize_automatic_recall_query(query);
    let query = query.as_str();
    let mut snapshot = if store::sqlite_memory_enabled(memory_dir)? {
        capture_sqlite_snapshot(memory_dir, query, recall_limit, visibility)?
    } else {
        capture_legacy_snapshot(memory_dir, query, recall_limit, visibility)?
    };
    compose_user_store_snapshot(
        &mut snapshot,
        user_memory_dir,
        query,
        recall_limit,
        visibility,
    );
    Ok(snapshot)
}

/// Merge the user store into a captured snapshot under the same rules the
/// recall layer composes hits: workspace shadows by slug, grants intersect
/// (the user store is the global revocation point), and user hits append
/// after workspace hits within the shared limit. Capture-time composition
/// degrades fail-open to the workspace snapshot alone — except grant
/// denial, which is silent by design because it IS the revocation.
fn compose_user_store_snapshot(
    snapshot: &mut MemorySnapshot,
    user_memory_dir: Option<&Path>,
    query: &str,
    recall_limit: usize,
    visibility: &durable::ScopeVisibility,
) {
    let Some(user_dir) = user_memory_dir else {
        return;
    };
    let enabled = match store::sqlite_memory_enabled(user_dir) {
        Ok(enabled) => enabled,
        Err(_) => return,
    };
    if !enabled {
        return;
    }
    let user_store = match MemoryStore::open(user_dir) {
        Ok(store) => store,
        Err(_) => return,
    };
    let permissions = match user_store.permissions() {
        Ok(permissions) => permissions,
        Err(_) => return,
    };
    // The global revocation point: a denied user-store grant retracts user
    // memory everywhere without touching the workspace half.
    if permissions.automatic_recall {
        let hits = user_store.search(
            query,
            RecallOptions {
                limit: recall_limit,
                type_filter: None,
                visibility: visibility.clone(),
                user_memory_dir: None,
            },
            false,
        );
        if let Ok(user_hits) = hits {
            let mut taken: HashSet<String> = snapshot
                .recall_hits
                .iter()
                .map(|hit| hit.slug.clone())
                .collect();
            for hit in user_hits {
                if snapshot.recall_hits.len() >= recall_limit.max(1) {
                    break;
                }
                if taken.insert(hit.slug.clone()) {
                    snapshot.recall_hits.push(hit);
                }
            }
        }
    }
    // Liveness unions across stores for tool-result redaction: a slug live
    // in either store still attests its reads. Grants intersect: revoking
    // retrieval in the user store redacts user-store results even when the
    // workspace grant stands.
    if let Ok(mut statement) = user_store.connection.prepare(
        "SELECT slug FROM memory_records WHERE status!='tombstone'
           AND (?3 OR json_extract(payload, '$.scope') IN ('global', 'project')
                OR (json_extract(payload, '$.scope')='session' AND json_extract(payload, '$.scope_session')=?1)
                OR (json_extract(payload, '$.scope')='agent' AND json_extract(payload, '$.scope_agent')=?2))",
    ) {
        let rows = statement.query_map(
            rusqlite::params![
                visibility.session_id.as_deref(),
                visibility.agent.as_deref(),
                visibility.unrestricted,
            ],
            |row| row.get::<_, String>(0),
        );
        if let Ok(rows) = rows {
            for slug in rows.flatten() {
                snapshot.live_slugs.insert(slug);
            }
        }
    }
    if let Some(workspace_permissions) = snapshot.permissions.as_mut() {
        // Recall grants do NOT intersect: user hits are already excluded
        // when the user-store recall grant is off, and the user store's
        // switch has no authority over workspace memory. Retrieval grants
        // do intersect — deliberately conservative: liveness is a union the
        // projection cannot split per store, so a user-side revocation
        // over-redacts workspace reads rather than leaking user reads, the
        // same erasure-beats-availability tiebreak the rest of the
        // subsystem already takes.
        workspace_permissions.tool_retrieval =
            workspace_permissions.tool_retrieval && permissions.tool_retrieval;
    }
    // Erasure shingles union across stores exactly like liveness: a summary
    // quoting a deleted GLOBAL memory must redact in every workspace, and
    // the union cannot split attribution — nor needs to, because the
    // projection redacts content, not identities.
    snapshot
        .erasure_shingles
        .extend(load_erasure_shingles(&user_store));
}

fn capture_sqlite_snapshot(
    memory_dir: &Path,
    query: &str,
    recall_limit: usize,
    visibility: &durable::ScopeVisibility,
) -> std::io::Result<MemorySnapshot> {
    let store = MemoryStore::open(memory_dir)?;
    let permissions = store.permissions()?;
    let mut live_slugs = HashSet::new();
    {
        // Liveness is visibility-relative: a record scope-narrowed away from
        // this run must redact out of its in-flight tool results exactly as a
        // deletion does. SQL NULL semantics make unbound records and
        // identity-less callers fail-closed without a special case.
        let mut statement = store
            .connection
            .prepare(
                "SELECT slug FROM memory_records WHERE status!='tombstone'
                   AND (?3 OR json_extract(payload, '$.scope') IN ('global', 'project')
                        OR (json_extract(payload, '$.scope')='session' AND json_extract(payload, '$.scope_session')=?1)
                        OR (json_extract(payload, '$.scope')='agent' AND json_extract(payload, '$.scope_agent')=?2))",
            )
            .map_err(store::database_error)?;
        let rows = statement
            .query_map(
                rusqlite::params![
                    visibility.session_id.as_deref(),
                    visibility.agent.as_deref(),
                    visibility.unrestricted,
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(store::database_error)?;
        for slug in rows {
            live_slugs.insert(slug.map_err(store::database_error)?);
        }
    }
    // Enforcement reads run under the store handle even when the recall grant
    // is off: knowing which topics died is what revocation repair needs, and
    // it never reaches the model as content.
    let recall_hits = if permissions.automatic_recall {
        store.search(
            query,
            RecallOptions {
                limit: recall_limit,
                type_filter: None,
                visibility: visibility.clone(),
                user_memory_dir: None,
            },
            false,
        )?
    } else {
        Vec::new()
    };
    let erasure_shingles = load_erasure_shingles(&store);
    Ok(MemorySnapshot {
        permissions: Some(permissions),
        live_slugs,
        recall_hits,
        erasure_shingles,
    })
}

/// Erasure shingle hashes of one store. Failure degrades to empty — the
/// projection then simply does not redact summaries this capture, the same
/// best-effort posture as every other enforcement read. Shingles are
/// permanent erasure state, so no job-completion condition filters them.
/// The load is all-or-nothing: a partial shingle set would redact some
/// windows while silently leaking others — indistinguishable from success —
/// so any decode error degrades the whole capture's redaction to identity
/// with a warning rather than enforcing halves.
fn load_erasure_shingles(store: &MemoryStore) -> HashSet<String> {
    let load = || -> rusqlite::Result<HashSet<String>> {
        let mut statement = store
            .connection
            .prepare("SELECT DISTINCT hash FROM memory_erasure_shingles")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect()
    };
    match load() {
        Ok(shingles) => shingles,
        Err(error) => {
            tracing::warn!(error = %error, "erasure shingle load failed; projection degrades to identity");
            HashSet::new()
        }
    }
}

/// Test-only view of one store's staged shingles: eviction and coverage
/// regression tests assert through the same projection the engine applies,
/// never against raw rows.
#[cfg(test)]
pub(crate) fn load_erasure_shingles_for_test(store: &MemoryStore) -> HashSet<String> {
    load_erasure_shingles(store)
}

/// Project one operational-state text — a session summary, a compaction
/// input — through the erasure-shingle lens of these stores, outside any
/// captured snapshot. This is the one-off sibling of the guard's per-turn
/// projection, for prompt-assembly points with no guard in scope (manual
/// compaction folds the previous summary into the model call exactly once).
/// Store or load failure degrades to the identity projection with a warning:
/// the capture-based enforcement is the same documented best-effort posture,
/// and a blocked store must never block compaction.
pub fn project_text_through_erasure_shingles(
    memory_dir: &Path,
    user_memory_dir: Option<&Path>,
    text: &str,
) -> String {
    let mut shingles = HashSet::new();
    for dir in [Some(memory_dir), user_memory_dir].into_iter().flatten() {
        let enabled = match store::sqlite_memory_enabled(dir) {
            Ok(enabled) => enabled,
            Err(error) => {
                tracing::warn!(error = %error, "memory store probe failed; shingle projection skips it");
                continue;
            }
        };
        if !enabled {
            continue;
        }
        match MemoryStore::open(dir) {
            Ok(store) => shingles.extend(load_erasure_shingles(&store)),
            Err(error) => {
                tracing::warn!(error = %error, "memory store open failed; shingle projection skips it");
            }
        }
    }
    if shingles.is_empty() {
        return text.to_string();
    }
    let spans = super::erasure::find_redaction_spans(text, &shingles);
    super::erasure::apply_redactions(text, &spans)
}

fn capture_legacy_snapshot(
    memory_dir: &Path,
    query: &str,
    recall_limit: usize,
    visibility: &durable::ScopeVisibility,
) -> std::io::Result<MemorySnapshot> {
    // Legacy file mode has no purpose grants; recall and retrieval are always
    // on, and liveness is the topic file existing without a tombstone status.
    // A recall error propagates rather than degrading to an empty hit list:
    // treating transient IO failure as "everything is gone" would remove the
    // memory section on a healthy backend, which is exactly the fail-closed
    // behavior this subsystem is forbidden from having.
    let recall_hits = durable::recall_with_scores_from_dir_sync(
        memory_dir,
        query,
        RecallOptions {
            limit: recall_limit,
            type_filter: None,
            visibility: visibility.clone(),
            user_memory_dir: None,
        },
    )?;
    let mut live_slugs = HashSet::new();
    let topics_dir = memory_dir.join("topics");
    // A missing topics directory is a valid empty snapshot; any other read
    // failure must propagate. Swallowing it here would capture an empty
    // liveness set as a SUCCESSFUL snapshot and redact every memory tool
    // result until the backend next changed — fail-closed in a subsystem
    // whose contract is fail-open except for the documented per-file case.
    let entries = match std::fs::read_dir(&topics_dir) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if let Some(entries) = entries {
        for entry in entries.flatten().take(4_096) {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                continue;
            }
            let Some(slug) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !management::is_valid_memory_topic_slug(slug) {
                continue;
            }
            // A tombstoned legacy topic is not live. Reading one metadata
            // prefix per file is bounded by the directory cap and happens
            // only on a detected change. An unreadable file reads as dead:
            // deletion is the operator's erasure primitive, so between
            // hiding possibly-live content and leaking possibly-deleted
            // content the projection chooses erasure.
            let frontmatter = std::fs::File::open(&path).ok().map(|file| {
                use std::io::Read;
                let mut buffer = Vec::new();
                let _ = file.take(8 * 1_024u64).read_to_end(&mut buffer);
                let text = String::from_utf8_lossy(&buffer);
                durable::parse_frontmatter(&text)
            });
            let is_tombstone = frontmatter
                .as_ref()
                .map(|fm| {
                    fm.get("status")
                        .and_then(|value| super::admission::MemoryStatus::parse(value))
                        == Some(super::admission::MemoryStatus::Tombstone)
                })
                .unwrap_or(true);
            // Liveness is visibility-relative in file mode exactly as in
            // SQLite: a session- or agent-scoped topic bound elsewhere reads
            // as dead for this run. An unreadable file stays fail-closed.
            let visible = frontmatter
                .as_ref()
                .map(|fm| {
                    visibility.permits(
                        durable::MemoryScope::parse(
                            fm.get("scope").map(String::as_str).unwrap_or(""),
                        ),
                        fm.get("scope_session").map(String::as_str),
                        fm.get("scope_agent").map(String::as_str),
                    )
                })
                .unwrap_or(false);
            if !is_tombstone && visible {
                live_slugs.insert(slug.to_string());
            }
        }
    }
    if live_slugs.is_empty() && !topics_dir.exists() {
        // Not an error: everything deleted is a valid, important snapshot —
        // it is exactly the state that scrubs stale content from the prompt.
    }
    Ok(MemorySnapshot {
        permissions: None,
        live_slugs,
        recall_hits,
        // Legacy stores carry no shingles: shingling is schema-v7 SQLite
        // erasure state. Composition with the user store still unions the
        // user half below.
        erasure_shingles: HashSet::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::durable::{MemoryScope, MemoryType};
    use crate::memory::management::{ManagedMemoryTopicWrite, normalize_memory_topic_name};
    use crate::memory::permissions;
    use crate::memory::store::migrate_memory;

    fn write_topic(memory_dir: &Path, slug: &str, content: &str) {
        let mut store = MemoryStore::open(memory_dir).unwrap();
        store
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: slug.into(),
                    title: slug.into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.9,
                    description: String::new(),
                    content: content.into(),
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
    }

    #[test]
    fn sqlite_probe_tracks_the_epoch_and_snapshot_reads_grants_and_liveness() {
        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        migrate_memory(&memory_dir, true).unwrap();
        let token = probe_memory_backend(&memory_dir, None).unwrap();
        assert!(matches!(token.workspace, WorkspaceProbe::Sqlite(1)));
        write_topic(&memory_dir, "database", "Use Aurora database");
        let token_after = probe_memory_backend(&memory_dir, None).unwrap();
        assert_ne!(token, token_after, "every mutation bumps the epoch");

        permissions::set_permissions(&memory_dir, 0, true, true, false, None, None).unwrap();
        let snapshot =
            capture_memory_snapshot(&memory_dir, "Aurora", 8, &Default::default(), None).unwrap();
        assert_eq!(snapshot.permissions.map(|p| p.automatic_recall), Some(true));
        assert!(snapshot.is_live("database"));
        assert!(!snapshot.is_live("missing"));
        assert_eq!(snapshot.recall_hits.len(), 1);
        let index = snapshot.recall_index().unwrap();
        assert!(index.contains("database"), "{index}");

        // Recall revoked: the snapshot still knows liveness for enforcement
        // but produces no recall hits.
        permissions::set_permissions(&memory_dir, 1, false, true, false, None, None).unwrap();
        let snapshot =
            capture_memory_snapshot(&memory_dir, "Aurora", 8, &Default::default(), None).unwrap();
        assert!(snapshot.recall_hits.is_empty());
        assert!(snapshot.recall_index().is_none());
        assert!(
            snapshot.is_live("database"),
            "enforcement reads liveness even with recall revoked"
        );
        assert!(!snapshot.automatic_recall_allowed());
    }

    #[test]
    fn legacy_probe_and_snapshot_cover_file_mode() {
        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        let topics = memory_dir.join("topics");
        std::fs::create_dir_all(&topics).unwrap();
        std::fs::write(
            topics.join("database.md"),
            "---\nstatus: confirmed\n---\n\nUse Aurora\n",
        )
        .unwrap();
        std::fs::write(
            topics.join("gone.md"),
            "---\nstatus: tombstone\n---\n\nwas here\n",
        )
        .unwrap();
        let token = probe_memory_backend(&memory_dir, None).unwrap();
        assert!(matches!(token.workspace, WorkspaceProbe::Legacy { .. }));
        let snapshot =
            capture_memory_snapshot(&memory_dir, "Aurora", 8, &Default::default(), None).unwrap();
        assert!(snapshot.permissions.is_none());
        assert!(
            snapshot.automatic_recall_allowed(),
            "legacy mode has no grants"
        );
        assert!(snapshot.is_live("database"));
        assert!(!snapshot.is_live("gone"), "tombstones are not live");
    }

    #[test]
    fn absent_backend_probes_absent() {
        let temp = tempfile::TempDir::new().unwrap();
        let memory_dir = temp.path().join("memory");
        std::fs::create_dir_all(&memory_dir).unwrap();
        assert!(matches!(
            probe_memory_backend(&memory_dir, None).unwrap().workspace,
            WorkspaceProbe::Absent
        ));
    }

    #[test]
    fn normalization_is_unicode_aware_and_rejects_unsafe_names() {
        assert_eq!(
            normalize_memory_topic_name("Database Rules").as_deref(),
            Some("database-rules")
        );
        assert_eq!(
            normalize_memory_topic_name("偏好 设置").as_deref(),
            Some("偏好-设置")
        );
        assert_eq!(normalize_memory_topic_name("../escape"), None);
        assert_eq!(normalize_memory_topic_name(""), None);
        assert_eq!(normalize_memory_topic_name("a/b"), None);
        assert_eq!(normalize_memory_topic_name("with punctuation!"), None);
    }
}
