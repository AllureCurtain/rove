//! Opt-in authoritative memory store, bounded retrieval and recoverable file views.
//!
//! Each handle owns the workspace's cross-process barrier. Runtime callers open
//! a fresh handle per operation; no read transaction survives a memory change.
use std::fs;
use std::fs::{File, OpenOptions};
use std::io::{Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::admission::{MemorySourceKind, MemoryStatus};
use super::durable::{self, MemoryScope, MemoryType, RecallHit, RecallOptions};
use super::evidence::MemoryEvidenceLink;
use super::management::{self, ManagedMemoryTopicWrite};
use super::permissions::MemoryPurpose;
use super::record::MemoryRecord;
use crate::state::migration_lock::{self, MigrationLock};

const DATABASE_NAME: &str = "memory.sqlite";
const AUTHORITY_MARKER: &str = "SQLITE_AUTHORITY";
const MAX_TOPICS: usize = 4096;
const MAX_REVISIONS: u64 = 128;
const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;
const MAX_DOCUMENT_BYTES: usize = 72 * 1024;
// JSON escaping can expand a 64 KiB body by six times.
const MAX_PAYLOAD_BYTES: usize = 450_000;

pub struct MemoryStore {
    pub(super) connection: Connection,
    directory: PathBuf,
    _guard: MigrationLock,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryMigrationReport {
    pub topics: usize,
    pub source_bytes: usize,
    pub applied: bool,
    pub already_enabled: bool,
    pub schema_upgrade_required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryStoreStatus {
    pub schema_version: i64,
    pub epoch: u64,
    pub topics: usize,
    pub tombstones: usize,
    pub pending_views: usize,
}

pub fn sqlite_memory_enabled(directory: &Path) -> std::io::Result<bool> {
    let database_exists = regular_file_exists(&directory.join(DATABASE_NAME))?;
    let marker_exists = regular_file_exists(&directory.join(AUTHORITY_MARKER))?;
    if !database_exists && marker_exists {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "authoritative memory database is missing; restore it before accessing memory",
        ));
    }
    Ok(database_exists)
}

fn regular_file_exists(path: &Path) -> std::io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(Error::new(
            ErrorKind::PermissionDenied,
            "memory authority path must be a regular file",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl MemoryStore {
    pub fn open(directory: &Path) -> std::io::Result<Self> {
        let store = Self::connect(directory, false)?;
        super::schema::verify(&store.connection)?;
        let ready: i64 = store
            .connection
            .query_row(
                "SELECT ready FROM memory_metadata WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if ready != 1 {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory migration is incomplete; rerun memory migrate --apply",
            ));
        }
        Ok(store)
    }

    fn connect(directory: &Path, create: bool) -> std::io::Result<Self> {
        let metadata = fs::symlink_metadata(directory)?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory directory must be a regular directory",
            ));
        }
        let directory = fs::canonicalize(directory)?;
        let path = directory.join(DATABASE_NAME);
        let guard = migration_lock::acquire_migration_lock(&path)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let candidate = directory.join(format!("{DATABASE_NAME}{suffix}"));
            match fs::symlink_metadata(&candidate) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        "memory database or sidecar must be a regular file",
                    ));
                }
                Ok(metadata) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        if metadata.nlink() != 1 {
                            return Err(Error::new(
                                ErrorKind::PermissionDenied,
                                "memory database or sidecar has multiple links",
                            ));
                        }
                    }
                    #[cfg(not(unix))]
                    let _ = metadata;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let connection = Connection::open_with_flags(&path, flags).map_err(database_error)?;
        connection
            .busy_timeout(Duration::from_secs(2))
            .map_err(database_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(database_error)?;
        connection
            .pragma_update(None, "secure_delete", "ON")
            .map_err(database_error)?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(database_error)?;
        Ok(Self {
            connection,
            directory,
            _guard: guard,
        })
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn status(&self) -> std::io::Result<MemoryStoreStatus> {
        let schema_version = self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(database_error)?;
        let epoch = self
            .connection
            .query_row(
                "SELECT epoch FROM memory_metadata WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        let count = |sql| {
            self.connection
                .query_row(sql, [], |row| row.get(0))
                .map_err(database_error)
        };
        Ok(MemoryStoreStatus {
            schema_version,
            epoch,
            topics: count("SELECT count(*) FROM memory_records WHERE status!='tombstone'")?,
            tombstones: count("SELECT count(*) FROM memory_records WHERE status='tombstone'")?,
            pending_views: count("SELECT count(*) FROM memory_view_jobs")?,
        })
    }

    pub fn read(&self, slug: &str) -> std::io::Result<Option<MemoryRecord>> {
        Ok(self
            .current(slug)?
            .filter(|record| record.status != MemoryStatus::Tombstone))
    }

    pub(super) fn current(&self, slug: &str) -> std::io::Result<Option<MemoryRecord>> {
        if !management::is_valid_memory_topic_slug(slug) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid memory topic slug",
            ));
        }
        let payload: Option<String> = self.connection.query_row(
            "SELECT CASE WHEN length(CAST(payload AS BLOB)) <= 450000 THEN payload ELSE NULL END FROM memory_records WHERE slug=?1", [slug], |row| row.get(0),
        ).optional().map_err(database_error)?;
        payload.map(|payload| decode_record(&payload)).transpose()
    }

    pub fn list(&self) -> std::io::Result<Vec<MemoryRecord>> {
        let mut statement = self.connection.prepare("SELECT json_remove(payload, '$.content') FROM memory_records WHERE status!='tombstone' ORDER BY slug LIMIT 4097").map_err(database_error)?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(database_error)?;
        let mut records = Vec::new();
        for row in rows {
            records.push(decode_record(&row.map_err(database_error)?)?);
            if records.len() > MAX_TOPICS {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "memory catalog exceeds its supported size",
                ));
            }
        }
        Ok(records)
    }

    pub fn history(&self, slug: &str, limit: usize) -> std::io::Result<Vec<MemoryRecord>> {
        let Some(record) = self.read(slug)? else {
            return Ok(Vec::new());
        };
        let mut statement = self.connection.prepare("SELECT payload FROM memory_versions WHERE memory_id=?1 ORDER BY revision DESC LIMIT ?2").map_err(database_error)?;
        let rows = statement
            .query_map(params![record.id, limit.clamp(1, 20)], |row| {
                row.get::<_, String>(0)
            })
            .map_err(database_error)?;
        rows.map(|row| decode_record(&row.map_err(database_error)?))
            .collect()
    }

    /// The revision of `slug` visible at `as_of`: the version row whose
    /// recorded interval covers that instant. Temporal comparisons parse the
    /// stored timestamps rather than comparing strings, because revisions
    /// written before the canonical-width fix carry variable-width RFC3339.
    /// Returns `None` when the topic did not exist yet or the instant falls
    /// in a gap (theoretically impossible for contiguous replacement, kept
    /// total for corrupted rows). The tombstone revision is returned like
    /// any other — point-in-time truth includes the deletion.
    pub fn history_at(&self, slug: &str, as_of: &str) -> std::io::Result<Option<MemoryRecord>> {
        let as_of = super::record::canonical_valid_time(as_of).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidInput,
                "memory as-of instant must be an RFC3339 timestamp",
            )
        })?;
        let as_of = chrono::DateTime::parse_from_rfc3339(&as_of)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "invalid as-of timestamp"))?
            .with_timezone(&Utc);
        let Some(record) = self.current(slug)? else {
            return Ok(None);
        };
        let mut statement = self
            .connection
            .prepare(
                "SELECT revision, payload, recorded_at, replaced_at FROM memory_versions WHERE memory_id=?1 ORDER BY revision",
            )
            .map_err(database_error)?;
        let rows = statement
            .query_map([&record.id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?;
        for (revision, payload, recorded_at, replaced_at) in rows {
            let parse = |raw: &str| {
                chrono::DateTime::parse_from_rfc3339(raw)
                    .ok()
                    .map(|time| time.with_timezone(&Utc))
            };
            let Some(recorded) = parse(&recorded_at) else {
                continue;
            };
            let replaced = replaced_at.as_deref().and_then(parse);
            if recorded <= as_of && replaced.is_none_or(|replaced| replaced > as_of) {
                match decode_record(&payload) {
                    Ok(record) => return Ok(Some(record)),
                    // Erasure blanks every pre-deletion version payload: the
                    // revision's content is gone BY DESIGN, but its existence
                    // is not corruption. Answer with the erased marker form —
                    // revision identity and time interval intact, content
                    // absent — rather than failing the exact point-in-time
                    // question this feature exists for.
                    Err(_) if payload == "{}" => {
                        let mut erased = record.clone();
                        erased.revision = revision as u64;
                        erased.updated_at = recorded_at.clone();
                        erased.title.clear();
                        erased.description.clear();
                        erased.content.clear();
                        erased.source_ref = None;
                        erased.evidence_links.clear();
                        erased.status_note = Some(
                            "revision content erased by deletion; only revision identity survives"
                                .to_string(),
                        );
                        return Ok(Some(erased));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(None)
    }

    pub fn write_user(
        &mut self,
        topic: ManagedMemoryTopicWrite,
        create: bool,
        expected_updated_at: Option<&str>,
    ) -> std::io::Result<MemoryRecord> {
        management::validate_memory_topic_write(&topic)?;
        let existing = self.current(&topic.slug)?;
        if let Some(current) = &existing {
            if current.status == MemoryStatus::Tombstone {
                return Err(Error::new(
                    if create {
                        ErrorKind::AlreadyExists
                    } else {
                        ErrorKind::NotFound
                    },
                    "memory identity is deleted",
                ));
            }
            let same = same_topic(current, &topic) && current.status == MemoryStatus::Confirmed;
            if same {
                return Ok(current.clone());
            }
            if create {
                return Err(Error::new(
                    ErrorKind::AlreadyExists,
                    "memory topic already exists",
                ));
            }
            if Some(current.updated_at.as_str()) != expected_updated_at {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "memory topic changed since it was loaded",
                ));
            }
        } else if !create {
            return Err(Error::new(
                ErrorKind::NotFound,
                "memory topic does not exist",
            ));
        }
        let evidence_links = existing
            .as_ref()
            .filter(|current| current.content == topic.content)
            .map(|current| current.evidence_links.clone())
            .unwrap_or_default();
        // Carried-forward links attach nothing fresh: they were verified at
        // proposal time and exclusion is scoped to new attachments. Without
        // this exemption, deleting one memory would freeze every sibling
        // candidate that happens to share its source message, because the
        // operator could neither confirm nor metadata-edit it again.
        let carried = existing
            .as_ref()
            .filter(|current| current.content == topic.content)
            .map(|current| {
                current
                    .evidence_links
                    .iter()
                    .map(MemoryEvidenceLink::exclusion_key)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut record = record_from_write(
            topic,
            existing.as_ref(),
            MemoryStatus::Confirmed,
            "product_settings",
            MemorySourceKind::UserExplicit,
            existing
                .as_ref()
                .and_then(|record| record.source_ref.clone()),
        );
        record.evidence_links = evidence_links;
        self.commit_record_exempting(record, &carried, &[])
    }

    pub fn propose(
        &mut self,
        topic: ManagedMemoryTopicWrite,
        source_ref: String,
    ) -> std::io::Result<MemoryRecord> {
        self.propose_with_evidence(topic, source_ref, Vec::new())
    }

    pub(crate) fn propose_with_evidence(
        &mut self,
        topic: ManagedMemoryTopicWrite,
        source_ref: String,
        evidence_links: Vec<MemoryEvidenceLink>,
    ) -> std::io::Result<MemoryRecord> {
        self.require_purpose(MemoryPurpose::ModelProposals)?;
        if !evidence_links.is_empty() {
            self.require_purpose(MemoryPurpose::SessionRetrieval)?;
        }
        management::validate_memory_topic_write(&topic)?;
        // Invocation identity is global across topics and survives later edits.
        // Retrying an older successful invocation must never roll a topic back.
        let prior: Option<String> = self.connection.query_row(
            "SELECT payload FROM memory_versions WHERE json_extract(payload,'$.source_ref')=?1 ORDER BY revision LIMIT 1",
            [&source_ref], |row| row.get(0),
        ).optional().map_err(database_error)?;
        if let Some(prior) = prior {
            let prior = decode_record(&prior)?;
            if prior.slug == topic.slug
                && same_topic(&prior, &topic)
                && prior.evidence_links == evidence_links
            {
                return Ok(prior);
            }
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory invocation was already committed with different content",
            ));
        }
        let existing = self.current(&topic.slug)?;
        if let Some(current) = &existing
            && current.status != MemoryStatus::Candidate
        {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only candidate memory topics may be updated by a model; confirmed and deleted topics are protected",
            ));
        }
        let mut record = record_from_write(
            topic,
            existing.as_ref(),
            MemoryStatus::Candidate,
            "llm_tool",
            MemorySourceKind::ModelInference,
            Some(source_ref),
        );
        record.evidence_links = evidence_links;
        self.commit_record(record)
    }

    /// Commit one verified extraction candidate. Unlike interactive proposals,
    /// the evidence here is the operator-authorized background scan of a
    /// terminal run, so the session-evidence grant does not apply; the
    /// extraction grant takes its place. Both grants are re-validated inside
    /// the commit transaction so revocation between job claim and commit
    /// cannot admit a candidate against withdrawn consent.
    pub(crate) fn propose_extracted(
        &mut self,
        topic: ManagedMemoryTopicWrite,
        source_ref: String,
        evidence_links: Vec<MemoryEvidenceLink>,
    ) -> std::io::Result<MemoryRecord> {
        self.require_purpose(MemoryPurpose::BackgroundExtraction)?;
        self.require_purpose(MemoryPurpose::ModelProposals)?;
        management::validate_memory_topic_write(&topic)?;
        if evidence_links.is_empty() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "extraction candidates require verified evidence",
            ));
        }
        // Same invocation-identity rule as interactive proposals: retrying a
        // completed extraction must never rewrite the topic it first wrote.
        let prior: Option<String> = self.connection.query_row(
            "SELECT payload FROM memory_versions WHERE json_extract(payload,'$.source_ref')=?1 ORDER BY revision LIMIT 1",
            [&source_ref], |row| row.get(0),
        ).optional().map_err(database_error)?;
        if let Some(prior) = prior {
            let prior = decode_record(&prior)?;
            if prior.slug == topic.slug
                && same_topic(&prior, &topic)
                && prior.evidence_links == evidence_links
            {
                return Ok(prior);
            }
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory extraction invocation was already committed with different content",
            ));
        }
        let existing = self.current(&topic.slug)?;
        if let Some(current) = &existing
            && current.status != MemoryStatus::Candidate
        {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "only candidate memory topics may be updated by extraction; confirmed and deleted topics are protected",
            ));
        }
        let mut record = record_from_write(
            topic,
            existing.as_ref(),
            MemoryStatus::Candidate,
            "extraction",
            MemorySourceKind::ModelInference,
            Some(source_ref),
        );
        record.evidence_links = evidence_links;
        self.commit_record_exempting(
            record,
            &[],
            &[
                MemoryPurpose::BackgroundExtraction,
                MemoryPurpose::ModelProposals,
            ],
        )
    }

    fn commit_record(&mut self, record: MemoryRecord) -> std::io::Result<MemoryRecord> {
        self.commit_record_exempting(record, &[], &[])
    }

    /// Commit one revision. `revalidate` lists consent purposes re-checked
    /// inside the commit transaction itself, closing the window between a
    /// caller's earlier check and the write; interactive paths pass nothing
    /// because their caller holds the cross-process management guard across
    /// check and commit.
    fn commit_record_exempting(
        &mut self,
        record: MemoryRecord,
        exempt_link_keys: &[String],
        revalidate: &[MemoryPurpose],
    ) -> std::io::Result<MemoryRecord> {
        record.validate()?;
        if record.revision > MAX_REVISIONS {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory revision history has reached its supported capacity",
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        if !revalidate.is_empty() {
            let grants: (bool, bool) = tx
                .query_row(
                    "SELECT background_extraction, model_proposals FROM memory_permissions WHERE singleton=1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(database_error)?;
            let permitted = revalidate.iter().all(|purpose| match purpose {
                MemoryPurpose::BackgroundExtraction => grants.0,
                MemoryPurpose::ModelProposals => grants.1,
                // Only extraction commits revalidate; other purposes are
                // gated before entry and never reach this list.
                _ => true,
            });
            if !permitted {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "memory purpose authorization was revoked before the commit landed",
                ));
            }
        }
        let actual: Option<u64> = tx
            .query_row(
                "SELECT revision FROM memory_records WHERE id=?1",
                [&record.id],
                |row| row.get(0),
            )
            .optional()
            .map_err(database_error)?;
        if actual.unwrap_or(0) != record.revision - 1 {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory revision changed before commit",
            ));
        }
        if record.revision == 1 {
            let count: usize = tx
                .query_row("SELECT count(*) FROM memory_records", [], |row| row.get(0))
                .map_err(database_error)?;
            if count >= MAX_TOPICS {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "memory catalog has reached its supported capacity",
                ));
            }
        }
        let excluded: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_exclusions WHERE value=?1 OR value=?2)",
                params![
                    content_identity(&record.content),
                    record.source_ref.as_deref().unwrap_or("")
                ],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if excluded {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory evidence was previously deleted",
            ));
        }
        for link in &record.evidence_links {
            if exempt_link_keys
                .iter()
                .any(|exempt| *exempt == link.exclusion_key())
            {
                continue;
            }
            let excluded: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memory_evidence_exclusions WHERE value=?1)",
                    [link.exclusion_key()],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            if excluded {
                return Err(Error::new(
                    ErrorKind::PermissionDenied,
                    "linked session evidence was previously deleted from memory",
                ));
            }
        }
        if record.status == MemoryStatus::Confirmed
            && let Some(target_slug) = record.supersedes.clone()
        {
            apply_supersession(&tx, &record, &target_slug)?;
        }
        tx.execute(
            "UPDATE memory_versions SET replaced_at=?2 WHERE memory_id=?1 AND replaced_at IS NULL",
            params![record.id, record.updated_at],
        )
        .map_err(database_error)?;
        insert_record(&tx, &record)?;
        // Live confirmed content shelters the erasure shingles its own
        // windows cover — dynamically, at every scan and projection, never by
        // mutating the shingle rows. Static eviction (deleting covered rows
        // at attestation) and static coverage filtering (never staging them
        // at deletion) both proved unreversible the moment the covering
        // memory was EDITED rather than deleted: shingles are permanent
        // state derived from content the tombstone no longer carries, so a
        // window suppressed for coverage could never be re-staged, and
        // editing the cover away re-opened the erased content forever.
        // Dynamic coverage is the only reversible design: rows stage in
        // full at deletion and never leave, while the scan reads the raw
        // rows by deliberate asymmetry and the prompt-assembly projections
        // subtract whatever a CURRENTLY confirmed record states. (The
        // derivation cascade is coverage-independent by nature: it matches
        // whole-content exact echoes by content hash, and an exact echo of
        // erased content is a resurrection attempt no live memory can
        // shelter.) Redaction then follows the live attested state in both
        // directions — covering content pauses it, editing or deleting the
        // cover resumes it. Only confirmed records count as coverage:
        // candidates are unattested machine output and must never un-redact
        // anything, and the exact-echo exclusion already keeps the
        // byte-identical erased text from re-entering at all.
        tx.execute(
            "UPDATE memory_metadata SET epoch=epoch+1 WHERE singleton=1",
            [],
        )
        .map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        self.try_materialize();
        Ok(record)
    }

    pub fn delete(&mut self, slug: &str) -> std::io::Result<bool> {
        let Some(mut record) = self.read(slug)? else {
            return Ok(false);
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let history = {
            // Newest revision first: the per-memory shingle cap is consumed
            // in scan order, and the newest content is the most quoted —
            // oldest-first ordering would let superseded revisions starve
            // the current fact's windows entirely.
            let mut statement = tx
                .prepare(
                    "SELECT payload FROM memory_versions WHERE memory_id=?1 ORDER BY revision DESC",
                )
                .map_err(database_error)?;
            statement
                .query_map([&record.id], |row| row.get::<_, String>(0))
                .map_err(database_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(database_error)?
        };
        // Derivation erasure input: shingle hashes of every revision's
        // content, captured before the versions below are blanked. The scan
        // side reads hashes, never content, so this table is not itself a
        // copy of what erasure removes. Revisions scan newest-first with a
        // per-memory cap — the newest content is the most quoted. EVERY
        // window stages, including windows a live confirmed memory currently
        // states: coverage shelter is dynamic (see the commit path) because
        // tombstones no longer carry the content a static suppression would
        // need to re-derive when the cover changes. Cross-store overlap is
        // out of reach — each store is an independent authority — so a
        // global memory duplicating a workspace fact still over-redacts;
        // documented in docs/memory-subsystem.md.
        let mut shingle_count = 0usize;
        let mut staged_shingles: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for payload in &history {
            let previous = decode_record(payload)?;
            for hash in super::erasure::shingle_hashes(&previous.content) {
                if shingle_count >= super::erasure::MAX_SHINGLES_PER_MEMORY {
                    break;
                }
                let inserted = tx
                    .execute(
                        "INSERT OR IGNORE INTO memory_erasure_shingles(memory_id, hash) VALUES(?1, ?2)",
                        params![record.id, hash.clone()],
                    )
                    .map_err(database_error)?;
                shingle_count += inserted;
                staged_shingles.insert(hash);
            }
        }
        let mut excluded_content_hashes = Vec::new();
        for payload in history {
            let previous = decode_record(&payload)?;
            for link in &previous.evidence_links {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_evidence_exclusions(value) VALUES(?1)",
                    [link.exclusion_key()],
                )
                .map_err(database_error)?;
            }
            let content_key = content_identity(&previous.content);
            excluded_content_hashes.push(content_key.clone());
            tx.execute(
                "INSERT OR IGNORE INTO memory_exclusions(value) VALUES(?1)",
                [content_key],
            )
            .map_err(database_error)?;
            if let Some(reference) = previous.source_ref {
                tx.execute(
                    "INSERT OR IGNORE INTO memory_exclusions(value) VALUES(?1)",
                    [reference],
                )
                .map_err(database_error)?;
            }
        }
        // Derivation cascade: an unconfirmed candidate whose content IS the
        // deleted content is near-certainly derived from it — a copy the
        // deletion means to erase — so it must not silently confirm later.
        // Drop it to disputed with a machine-authored note naming the cause.
        // The override for an operator who judges the echo independent is
        // EDITING the content before confirming: confirming the byte-identical
        // echo unchanged is refused by content exclusion, because that
        // refusal is what deletion means — resurrecting the exact erased
        // text would be a resurrection, not an adjudication. Evidence
        // overlap is deliberately NOT a cascade trigger: independent facts
        // routinely share one source message, and the carried-link exemption
        // keeps such pre-verified candidates confirmable when a sibling dies.
        // Confirmed memories never cascade: they carry their own human
        // confirmation.
        cascade_deletion_to_candidates(&tx, &excluded_content_hashes, &record.slug, &record.id)?;
        // Procedure candidates carry distilled prose rather than memory
        // echoes, so exact-identity cascade cannot reach them — but their
        // bodies quote transcript spans that quote memory, which is exactly
        // what shingles recognize. A match retires the draft inside this
        // transaction with the reason recorded. The cascade reads the raw
        // staged shingles, never the coverage-sheltered active set, for the
        // same reason the session-note scan does: it is a one-shot cleanup
        // nothing re-runs when the covering memory is edited away, and a
        // sheltered retirement that never fired would leave erased-memory
        // echoes promotable forever.
        super::procedure::cascade_deletion_to_procedure_candidates(
            &tx,
            &staged_shingles,
            &record.slug,
        )?;
        record.revision += 1;
        record.updated_at = next_timestamp(Some(&record));
        record.status = MemoryStatus::Tombstone;
        record.title.clear();
        record.description.clear();
        record.content.clear();
        record.source_ref = None;
        record.evidence_links.clear();
        record.source = "unknown".into();
        record.source_kind = MemorySourceKind::Unknown;
        record.supersedes = None;
        record.valid_from = None;
        record.valid_until = None;
        record.status_note = None;
        // superseded_by deliberately survives the scrub: it is anti-revival
        // identity metadata, not fact content.
        tx.execute(
            "UPDATE memory_versions SET payload='{}', replaced_at=?2 WHERE memory_id=?1",
            params![record.id, record.updated_at],
        )
        .map_err(database_error)?;
        insert_record(&tx, &record)?;
        // The asynchronous half of erasure commits in the same transaction as
        // the tombstone: the worker clears the derived topic file even when
        // this process dies before materialization finishes.
        super::worker::enqueue_worker_job_tx(
            &tx,
            super::worker::WorkerJobKind::ErasureCleanup,
            &format!("erasure:{}", record.id),
            &serde_json::to_string(&super::worker::ErasureCleanupPayload {
                memory_id: record.id.clone(),
                slug: record.slug.clone(),
            })
            .map_err(|_| {
                Error::new(
                    ErrorKind::InvalidData,
                    "memory erasure job serialization failed",
                )
            })?,
        )?;
        tx.execute(
            "UPDATE memory_metadata SET epoch=epoch+1 WHERE singleton=1",
            [],
        )
        .map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        self.try_materialize();
        Ok(true)
    }

    pub fn search(
        &self,
        query: &str,
        options: RecallOptions,
        include_candidates: bool,
    ) -> std::io::Result<Vec<RecallHit>> {
        self.require_purpose(if include_candidates {
            MemoryPurpose::ToolRetrieval
        } else {
            MemoryPurpose::AutomaticRecall
        })?;
        if query.len() > 4096 || query.chars().any(char::is_control) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "memory query exceeds its supported budget",
            ));
        }
        let terms = durable::tokenize(query)
            .into_iter()
            .take(64)
            .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        // Current-fact exclusion: superseded records are history, and facts
        // outside their valid-time interval are not current. The comparisons
        // are lexicographic over canonical fixed-width UTC strings, which is
        // exactly temporal order; NULL means unbounded/unsuperseded.
        let now = super::record::canonical_valid_time(&chrono::Utc::now().to_rfc3339())
            .expect("system time is a valid RFC3339 timestamp");
        let mut statement = self.connection.prepare(
            "SELECT r.payload, bm25(memory_fts, 0.0, 0.0, 3.0, 1.5, 1.0) AS rank FROM memory_fts JOIN memory_records r ON r.id=memory_fts.memory_id AND r.revision=memory_fts.revision
             WHERE memory_fts MATCH ?1 AND r.status!='tombstone' AND (?2 OR r.status='confirmed')
               AND (?3 IS NULL OR json_extract(r.payload, '$.memory_type')=?3)
               AND json_extract(r.payload, '$.superseded_by') IS NULL
               AND (json_extract(r.payload, '$.valid_until') IS NULL OR json_extract(r.payload, '$.valid_until') > ?5)
               AND (json_extract(r.payload, '$.valid_from') IS NULL OR json_extract(r.payload, '$.valid_from') <= ?5)
               AND (?8 OR json_extract(r.payload, '$.scope') IN ('global', 'project')
                    OR (json_extract(r.payload, '$.scope')='session' AND trim(COALESCE(json_extract(r.payload, '$.scope_session'), ''))!='' AND json_extract(r.payload, '$.scope_session')=?6)
                    OR (json_extract(r.payload, '$.scope')='agent' AND trim(COALESCE(json_extract(r.payload, '$.scope_agent'), ''))!='' AND json_extract(r.payload, '$.scope_agent')=?7))
             ORDER BY rank, r.slug LIMIT ?4"
        ).map_err(database_error)?;
        let rows = statement
            .query_map(
                params![
                    terms,
                    include_candidates,
                    options.type_filter.map(|kind| kind.as_str()),
                    if options.limit == 0 {
                        8
                    } else {
                        options.limit.min(200)
                    },
                    now,
                    options.visibility.session_id.as_deref(),
                    options.visibility.agent.as_deref(),
                    options.visibility.unrestricted,
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?)),
            )
            .map_err(database_error)?;
        let mut hits = Vec::new();
        for row in rows {
            let (payload, rank) = row.map_err(database_error)?;
            let record = decode_record(&payload)?;
            let snippet = bounded_snippet(&record.content);
            hits.push(RecallHit {
                slug: record.slug,
                title: record.title,
                memory_type: record.memory_type,
                scope: record.scope,
                confidence: record.confidence,
                status: record.status,
                source_kind: record.source_kind,
                score: -rank,
                snippet: if snippet.is_empty() {
                    None
                } else {
                    Some(snippet)
                },
            });
        }
        Ok(hits)
    }

    pub fn rebuild_views(&mut self) -> std::io::Result<usize> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(database_error)?;
        let ids = {
            let mut statement = tx
                .prepare("SELECT id FROM memory_records LIMIT 4097")
                .map_err(database_error)?;
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(database_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(database_error)?
        };
        if ids.len() > MAX_TOPICS {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory catalog exceeds its supported capacity",
            ));
        }
        tx.execute("DELETE FROM memory_fts", [])
            .map_err(database_error)?;
        for id in ids {
            let payload: String = tx
                .query_row(
                    "SELECT payload FROM memory_records WHERE id=?1",
                    [id],
                    |row| row.get(0),
                )
                .map_err(database_error)?;
            index_record(&tx, &decode_record(&payload)?)?;
        }
        tx.execute("INSERT OR IGNORE INTO memory_view_jobs(memory_id,revision) SELECT id,revision FROM memory_records", []).map_err(database_error)?;
        tx.commit().map_err(database_error)?;
        self.materialize_pending()
    }

    fn try_materialize(&mut self) {
        if self.materialize_pending().is_err() {
            tracing::warn!("memory change committed; derived views await repair");
        }
    }

    pub fn materialize_pending(&mut self) -> std::io::Result<usize> {
        let jobs = {
            let mut statement = self.connection.prepare("SELECT j.id, r.slug FROM memory_view_jobs j JOIN memory_records r ON r.id=j.memory_id ORDER BY j.id LIMIT 4096").map_err(database_error)?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(database_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(database_error)?
        };
        for (id, slug) in &jobs {
            let record = self.current(slug)?.ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidData,
                    "memory view job has no current record",
                )
            })?;
            // Erasure converges here as well as in the worker queue: a
            // tombstone's derived end state is absence, never a resurrected
            // stub. Replaying either path after the other is harmless because
            // removing a missing file is the desired end state.
            let publication = if record.status == MemoryStatus::Tombstone {
                management::erase_derived_topic_file(&self.directory, &record.slug)
            } else {
                management::publish_derived_topic(
                    &self.directory,
                    &record.slug,
                    record.document().as_bytes(),
                )
            };
            if let Err(error) = publication {
                self.connection
                    .execute(
                        "UPDATE memory_view_jobs SET attempts=attempts+1 WHERE id=?1",
                        [id],
                    )
                    .map_err(database_error)?;
                return Err(error);
            }
        }
        let records = self.list()?;
        let mut index = String::from("# rove Memory\n\n");
        for record in records {
            let title = record.title.replace(['[', ']'], " ");
            let line = format!(
                "- [{title}](topics/{}.md) — {} {} memory\n",
                record.slug,
                record.scope.as_str(),
                record.memory_type.as_str()
            );
            if index.len() + line.len() > 25_000 || index.lines().count() >= 200 {
                break;
            }
            index.push_str(&line);
        }
        management::recover_interrupted_index_replacement(&self.directory)?;
        management::write_memory_index_unlocked(&self.directory, index.into_bytes())?;
        for (id, _) in &jobs {
            self.connection
                .execute("DELETE FROM memory_view_jobs WHERE id=?1", [id])
                .map_err(database_error)?;
        }
        Ok(jobs.len())
    }
}

/// Preview or explicitly apply a one-way conversion. Never falls back to files
/// after a database or authority marker has appeared.
pub fn migrate_memory(directory: &Path, apply: bool) -> std::io::Result<MemoryMigrationReport> {
    let _process = management::management_guard()?;
    if sqlite_memory_enabled(directory)? {
        let mut store = MemoryStore::connect(directory, false)?;
        match super::schema::verify_compatible(&store.connection) {
            Ok(()) => {}
            Err(error) if !apply => return Err(error),
            // Only an explicit apply may recover a proven-empty pre-schema store.
            Err(_) => super::schema::migrate(&mut store.connection)?,
        }
        let ready: bool = store
            .connection
            .query_row(
                "SELECT ready FROM memory_metadata WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .map_err(database_error)?;
        if ready {
            if apply {
                super::schema::migrate(&mut store.connection)?;
                publish_authority_marker(&store.directory)?;
            }
            let status = store.status()?;
            return Ok(MemoryMigrationReport {
                topics: status.topics,
                source_bytes: 0,
                applied: false,
                already_enabled: true,
                schema_upgrade_required: status.schema_version
                    < super::schema::CURRENT_SCHEMA_VERSION,
            });
        }
        if !apply {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory migration is incomplete; rerun memory migrate --apply",
            ));
        }
    }
    let preview = import_records(directory)?;
    if !apply {
        reject_pending_legacy_recovery(directory)?;
        return Ok(MemoryMigrationReport {
            topics: preview.len(),
            source_bytes: preview.iter().map(|(_, document, _)| document.len()).sum(),
            applied: false,
            already_enabled: false,
            schema_upgrade_required: false,
        });
    }
    drop(preview);
    // Preflight validates existing directory boundaries before creating anything.
    fs::create_dir_all(directory.join("topics"))?;
    let mut store = MemoryStore::connect(directory, true)?;
    super::schema::migrate(&mut store.connection)?;
    management::recover_interrupted_index_replacement(directory)?;
    management::recover_interrupted_topic_replacements(directory)?;
    let records = import_records(directory)?;
    let report = MemoryMigrationReport {
        topics: records.len(),
        source_bytes: records.iter().map(|(_, document, _)| document.len()).sum(),
        applied: true,
        already_enabled: false,
        schema_upgrade_required: false,
    };
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(database_error)?;
    let ready: bool = tx
        .query_row(
            "SELECT ready FROM memory_metadata WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(database_error)?;
    if ready {
        return Ok(MemoryMigrationReport {
            applied: false,
            already_enabled: true,
            ..report
        });
    }
    for (_, _, record) in &records {
        insert_record(&tx, record)?;
    }
    let checked = import_records(directory)?;
    if records.len() != checked.len()
        || records
            .iter()
            .zip(&checked)
            .any(|(a, b)| a.0 != b.0 || a.1 != b.1)
    {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "memory source changed during migration",
        ));
    }
    // Persist the no-fallback marker before activation. An interruption leaves a
    // resumable, explicitly incomplete store rather than writable legacy files.
    publish_authority_marker(&store.directory)?;
    tx.execute(
        "UPDATE memory_metadata SET ready=1,epoch=1 WHERE singleton=1",
        [],
    )
    .map_err(database_error)?;
    tx.commit().map_err(database_error)?;
    store.try_materialize();
    Ok(report)
}

fn publish_authority_marker(directory: &Path) -> std::io::Result<()> {
    use std::io::Write;
    let path = directory.join(AUTHORITY_MARKER);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            file.write_all(b"rove-memory-sqlite-v1\n")?;
            file.sync_all()?;
            #[cfg(unix)]
            File::open(directory)?.sync_all()?;
            Ok(())
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            regular_file_exists(&path)?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn import_records(directory: &Path) -> std::io::Result<Vec<(PathBuf, String, MemoryRecord)>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "memory directory must be a regular directory",
        ));
    }
    let topics = directory.join("topics");
    match fs::symlink_metadata(&topics) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "memory topics must be a regular directory",
            ));
        }
        Ok(_) => {}
    }
    let mut records = Vec::new();
    let mut bytes = 0usize;
    for (index, entry) in fs::read_dir(&topics)?.enumerate() {
        if index >= MAX_TOPICS {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "legacy memory directory exceeds its supported capacity",
            ));
        }
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("md") {
            continue;
        }
        let slug = path
            .file_stem()
            .and_then(|value| value.to_str())
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid memory filename"))?;
        if !management::is_valid_memory_topic_slug(slug) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid memory topic slug",
            ));
        }
        let path = management::checked_topic_file(directory, slug)?
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "memory source disappeared"))?;
        let document = bounded_document(&path)?;
        bytes = bytes.saturating_add(document.len());
        if bytes > MAX_IMPORT_BYTES {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "memory migration exceeds its 32 MiB source budget",
            ));
        }
        let fm = durable::parse_frontmatter(&document);
        let now = Utc::now().to_rfc3339();
        let timestamp = |key| {
            fm.get(key)
                .filter(|value| chrono::DateTime::parse_from_rfc3339(value).is_ok())
                .cloned()
                .unwrap_or_else(|| now.clone())
        };
        let status = fm
            .get("status")
            .map(|value| MemoryStatus::parse(value).unwrap_or(MemoryStatus::Disputed))
            .unwrap_or_default();
        let mut record = MemoryRecord {
            id: ulid::Ulid::new().to_string(),
            slug: slug.to_string(),
            revision: 1,
            evidence_links: Vec::new(),
            title: if status == MemoryStatus::Tombstone {
                String::new()
            } else {
                fm.get("title")
                    .cloned()
                    .unwrap_or_else(|| slug.replace('-', " "))
            },
            memory_type: fm
                .get("type")
                .and_then(|value| MemoryType::parse(value))
                .unwrap_or(MemoryType::Reference),
            scope: fm
                .get("scope")
                .map(|value| MemoryScope::parse(value))
                .unwrap_or_default(),
            confidence: fm
                .get("confidence")
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite())
                .unwrap_or(0.7)
                .clamp(0.0, 1.0),
            description: if status == MemoryStatus::Tombstone {
                String::new()
            } else {
                fm.get("description").cloned().unwrap_or_default()
            },
            content: if status == MemoryStatus::Tombstone {
                String::new()
            } else {
                super::management::product_topic_body(&document)?.to_string()
            },
            status,
            source: match fm.get("source").map(String::as_str) {
                Some("llm_tool") => "llm_tool",
                Some("product_settings") => "product_settings",
                Some(_) => "other",
                None => "unknown",
            }
            .into(),
            source_kind: fm
                .get("source_kind")
                .and_then(|value| MemorySourceKind::parse(value))
                .unwrap_or_default(),
            source_ref: management::memory_source_ref(&fm),
            supersedes: fm
                .get("supersedes")
                .filter(|slug| management::is_valid_memory_topic_slug(slug))
                .cloned(),
            superseded_by: fm
                .get("superseded_by")
                .filter(|slug| management::is_valid_memory_topic_slug(slug))
                .cloned(),
            valid_from: fm
                .get("valid_from")
                .and_then(|value| {
                    let canonical = super::record::canonical_valid_time(value);
                    if canonical.is_none() {
                        // A bound the canonical form cannot express cannot be
                        // enforced; importing it verbatim would fail record
                        // validation, and dropping the record would lose the
                        // whole fact. The bound drops with a loud trace —
                        // rebinding the window in Settings is the remediation.
                        tracing::warn!(
                            topic = %slug,
                            bound = "valid_from",
                            "legacy memory valid-time bound is not RFC3339-parseable and drops at import"
                        );
                    }
                    canonical
                }),
            valid_until: fm
                .get("valid_until")
                .and_then(|value| {
                    let canonical = super::record::canonical_valid_time(value);
                    if canonical.is_none() {
                        tracing::warn!(
                            topic = %slug,
                            bound = "valid_until",
                            "legacy memory valid-time bound is not RFC3339-parseable and drops at import"
                        );
                    }
                    canonical
                }),
            status_note: fm
                .get("status_note")
                .filter(|value| value.len() <= 512 && !value.chars().any(char::is_control))
                .cloned(),
            scope_session: fm.get("scope_session").cloned(),
            scope_agent: fm.get("scope_agent").cloned(),
            created_at: timestamp("created_at"),
            updated_at: timestamp("updated_at"),
        };
        if status == MemoryStatus::Tombstone {
            record.source = "unknown".into();
            record.source_kind = MemorySourceKind::Unknown;
            record.source_ref = None;
            // superseded_by survives the scrub on purpose: it is identity
            // metadata, not fact content, and clearing it would let the
            // outdated fact revive as current.
        }
        record.validate()?;
        records.push((path, document, record));
    }
    records.sort_by(|a, b| a.2.slug.cmp(&b.2.slug));
    Ok(records)
}

/// Apply one confirmed supersession inside the writer's own commit
/// transaction: the target gains exactly one new revision whose only change is
/// `superseded_by`, so current-fact surfaces exclude it from the same instant
/// the successor exists — and forever after, because the marker is carried
/// across the target's revisions independently of any write input and survives
/// the successor's deletion.
///
/// Strictness depends on where the edge is in its lifecycle. The first
/// application — a direct write introducing the edge, or the confirmation of a
/// candidate that proposed it — must apply or fail loudly: silently dropping
/// the edge there would mute an explicit claim. Edges merely carried forward
/// by later metadata edits of the confirmed successor are inert when the
/// target has become unusable, so a vanished target cannot freeze every future
/// edit of the successor.
/// Rewrite every candidate whose content hashes to an excluded body — whose
/// content IS the deleted content — as disputed, inside the deleting
/// transaction. Each rewrite is a real revision, so provenance records when
/// and why the admission state changed. The record being deleted is excluded
/// by id: while still a candidate its content trivially echoes itself, and
/// disputing it would write revision N+1 before the tombstone mutation writes
/// the same revision.
fn cascade_deletion_to_candidates(
    tx: &rusqlite::Transaction<'_>,
    excluded_content_hashes: &[String],
    deleted_slug: &str,
    deleted_id: &str,
) -> std::io::Result<()> {
    if excluded_content_hashes.is_empty() {
        return Ok(());
    }
    let payloads = {
        let mut statement = tx
            .prepare("SELECT payload FROM memory_records WHERE status='candidate' AND id != ?1")
            .map_err(database_error)?;
        statement
            .query_map([deleted_id], |row| row.get::<_, String>(0))
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?
    };
    for payload in payloads {
        let mut candidate = decode_record(&payload)?;
        let echoes_content = excluded_content_hashes
            .iter()
            .any(|key| *key == content_identity(&candidate.content));
        if !echoes_content {
            continue;
        }
        candidate.revision += 1;
        candidate.updated_at = next_timestamp(Some(&candidate));
        candidate.status = MemoryStatus::Disputed;
        candidate.status_note = Some(format!(
            "derivation cascade: content echoes deleted memory '{deleted_slug}'"
        ));
        tx.execute(
            "UPDATE memory_versions SET replaced_at=?2 WHERE memory_id=?1 AND replaced_at IS NULL",
            params![candidate.id, candidate.updated_at],
        )
        .map_err(database_error)?;
        insert_record(tx, &candidate)?;
    }
    Ok(())
}

fn apply_supersession(
    tx: &rusqlite::Transaction<'_>,
    record: &MemoryRecord,
    target_slug: &str,
) -> std::io::Result<()> {
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload FROM memory_records WHERE slug=?1",
            [target_slug],
            |row| row.get(0),
        )
        .optional()
        .map_err(database_error)?;
    let unusable = || {
        Err(Error::new(
            ErrorKind::PermissionDenied,
            "supersession target is missing, deleted, already superseded, or still a candidate",
        ))
    };
    let Some(payload) = payload else {
        // A missing target is strict whenever the edge has never been
        // applied — which it cannot have been, since application requires
        // the target to exist. First applications must fail loudly; the
        // lenient skip exists only for edges carried forward AFTER applying.
        return unusable();
    };
    let mut target = decode_record(&payload)?;
    if target.superseded_by.as_deref() == Some(record.slug.as_str()) {
        // Already applied (retry, or a carried edge): nothing to do, and
        // from here on the edge is carried — later edits may skip silently
        // even if the target is subsequently deleted, because supersession
        // was decided and applied at its one strict moment.
        return Ok(());
    }
    if target.status != MemoryStatus::Confirmed && target.status != MemoryStatus::Disputed
        || target.superseded_by.is_some()
    {
        // The mark is the record of application: a target not marked by
        // THIS successor means the edge has never applied — whatever the
        // successor's own lifecycle path (candidate activation, disputed
        // re-confirmation, legacy import). First application is always
        // strict: silently dropping a declared supersession would leave two
        // conflicting facts current with neither marked.
        return unusable();
    }
    target.revision += 1;
    target.updated_at = next_timestamp(Some(&target));
    target.superseded_by = Some(record.slug.clone());
    tx.execute(
        "UPDATE memory_versions SET replaced_at=?2 WHERE memory_id=?1 AND replaced_at IS NULL",
        params![target.id, target.updated_at],
    )
    .map_err(database_error)?;
    insert_record(tx, &target)
}

fn insert_record(tx: &rusqlite::Transaction<'_>, record: &MemoryRecord) -> std::io::Result<()> {
    let payload = serde_json::to_string(record)
        .map_err(|_| Error::new(ErrorKind::InvalidData, "memory record serialization failed"))?;
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "memory payload exceeds its budget",
        ));
    }
    let content_hash = if record.status == MemoryStatus::Tombstone {
        String::new()
    } else {
        content_identity(&record.content)
    };
    tx.execute("INSERT INTO memory_records(id,slug,revision,status,payload,content_hash) VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET revision=excluded.revision,status=excluded.status,payload=excluded.payload,content_hash=excluded.content_hash", params![record.id, record.slug, record.revision, record.status.as_str(), payload, content_hash]).map_err(database_error)?;
    tx.execute(
        "INSERT INTO memory_versions(memory_id,revision,recorded_at,payload) VALUES(?1,?2,?3,?4)",
        params![record.id, record.revision, record.updated_at, payload],
    )
    .map_err(database_error)?;
    index_record(tx, record)?;
    tx.execute(
        "DELETE FROM memory_view_jobs WHERE memory_id=?1",
        [&record.id],
    )
    .map_err(database_error)?;
    tx.execute(
        "INSERT INTO memory_view_jobs(memory_id,revision) VALUES(?1,?2)",
        params![record.id, record.revision],
    )
    .map_err(database_error)?;
    Ok(())
}

fn index_record(tx: &rusqlite::Transaction<'_>, record: &MemoryRecord) -> std::io::Result<()> {
    tx.execute("DELETE FROM memory_fts WHERE memory_id=?1", [&record.id])
        .map_err(database_error)?;
    if record.status != MemoryStatus::Tombstone {
        let terms = |text| {
            durable::tokenize(text)
                .into_iter()
                .collect::<Vec<_>>()
                .join(" ")
        };
        tx.execute(
            "INSERT INTO memory_fts(memory_id,revision,title,description,body) VALUES(?1,?2,?3,?4,?5)",
            params![
                record.id,
                record.revision,
                terms(&format!("{} {}", record.title, record.slug.replace('-', " "))),
                terms(&record.description),
                terms(&record.content)
            ],
        )
        .map_err(database_error)?;
    }
    Ok(())
}

fn record_from_write(
    topic: ManagedMemoryTopicWrite,
    existing: Option<&MemoryRecord>,
    status: MemoryStatus,
    source: &str,
    source_kind: MemorySourceKind,
    source_ref: Option<String>,
) -> MemoryRecord {
    let now = next_timestamp(existing);
    MemoryRecord {
        id: existing
            .map(|record| record.id.clone())
            .unwrap_or_else(|| ulid::Ulid::new().to_string()),
        revision: existing.map(|record| record.revision + 1).unwrap_or(1),
        created_at: existing
            .map(|record| record.created_at.clone())
            .unwrap_or_else(|| now.clone()),
        updated_at: now,
        slug: topic.slug,
        title: topic.title,
        memory_type: topic.memory_type,
        scope: topic.scope,
        confidence: topic.confidence,
        description: topic.description,
        content: topic.content,
        status,
        source: source.into(),
        source_kind,
        source_ref,
        evidence_links: Vec::new(),
        supersedes: topic.supersedes,
        // superseded_by is system-managed evidence that a confirmed successor
        // exists. It is set exactly once by the supersession transaction and
        // carried across this record's own revisions independently of write
        // input, so deleting or editing the successor never revives the fact.
        superseded_by: existing.and_then(|record| record.superseded_by.clone()),
        valid_from: topic.valid_from,
        valid_until: topic.valid_until,
        // Machine-authored status explanations describe a state the write
        // itself replaces; the next write never carries one forward.
        status_note: None,
        // Scope bindings apply only under their matching scope: a scope
        // change away clears the stale binding rather than letting a
        // project-scoped revision carry a session binding it no longer means.
        scope_session: if matches!(topic.scope, super::durable::MemoryScope::Session) {
            topic.scope_session
        } else {
            None
        },
        scope_agent: if matches!(topic.scope, super::durable::MemoryScope::Agent) {
            topic.scope_agent
        } else {
            None
        },
    }
}

fn next_timestamp(previous: Option<&MemoryRecord>) -> String {
    let now = Utc::now();
    let previous = previous
        .and_then(|record| chrono::DateTime::parse_from_rfc3339(&record.updated_at).ok())
        .map(|time| time.with_timezone(&Utc));
    // Fixed-width UTC micros with the Z suffix: lexicographic order over the
    // stored strings is then exactly temporal order, which memory_versions
    // as-of queries rely on. chrono's default RFC3339 emits a variable-width
    // fraction and a +00:00 offset, neither of which compares correctly.
    previous
        .map(|previous| now.max(previous + chrono::Duration::microseconds(1)))
        .unwrap_or(now)
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn same_topic(record: &MemoryRecord, topic: &ManagedMemoryTopicWrite) -> bool {
    // Bindings compare under the same effective-scope rule the write applies:
    // they exist only under their matching scope. A binding-only write — the
    // operator's documented remediation for an unbound, fail-closed-invisible
    // record — must never collapse into a silent no-op here, which was the
    // exact defect: the write reported success and stored nothing.
    let effective_session = matches!(topic.scope, super::durable::MemoryScope::Session)
        .then(|| topic.scope_session.clone())
        .flatten();
    let effective_agent = matches!(topic.scope, super::durable::MemoryScope::Agent)
        .then(|| topic.scope_agent.clone())
        .flatten();
    record.title == topic.title
        && record.memory_type == topic.memory_type
        && record.scope == topic.scope
        && (record.confidence - topic.confidence).abs() < 0.005
        && record.description == topic.description
        && record.content == topic.content
        && record.supersedes == topic.supersedes
        && record.valid_from == topic.valid_from
        && record.valid_until == topic.valid_until
        && record.scope_session == effective_session
        && record.scope_agent == effective_agent
}

fn decode_record(payload: &str) -> std::io::Result<MemoryRecord> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "memory payload exceeds its budget",
        ));
    }
    let record: MemoryRecord = serde_json::from_str(payload)
        .map_err(|_| Error::new(ErrorKind::InvalidData, "memory record is corrupt"))?;
    record.validate()?;
    Ok(record)
}

fn bounded_document(path: &Path) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((MAX_DOCUMENT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_DOCUMENT_BYTES {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "memory migration source exceeds 72 KiB; edit or delete it before migration",
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        Error::new(
            ErrorKind::InvalidData,
            "memory migration source is not UTF-8",
        )
    })
}

pub(super) fn content_identity(content: &str) -> String {
    let normalized = content.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("sha256:{:x}", Sha256::digest(normalized.as_bytes()))
}

fn bounded_snippet(content: &str) -> String {
    let content = content.trim();
    let mut end = content.len().min(1200);
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    content[..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The ACTIVE erasure shingle set: every staged hash minus the windows a
/// currently confirmed memory states. Shingle rows are permanent and never
/// mutate after staging; shelter is dynamic because static suppression
/// (eviction at attestation, filtering at deletion) cannot reverse when the
/// covering memory is edited rather than deleted — the tombstone no longer
/// carries the content needed to re-stage. Confirmed records only, exactly
/// the attestation rule the superseded static design used: candidates are
/// unattested machine output and never shelter anything. Superseded but
/// still-confirmed records count — they remain operator-attested facts of
/// record until tombstoned, mirroring what recall treats as visible. When
/// `memory_id` is given, only that deletion's shingles load (the worker's
/// per-job scan); `None` unions every memory's shingles (the prompt-assembly
/// projection). Position-independent coverage hashing matches the scan's
/// own recognition: generation windows land at arbitrary offsets inside a
/// copy, so stride-aligned coverage would miss everything the scan matches.
pub(crate) fn active_erasure_shingles(
    connection: &rusqlite::Connection,
    memory_id: Option<&str>,
) -> std::io::Result<std::collections::HashSet<String>> {
    let mut staged = std::collections::HashSet::new();
    match memory_id {
        Some(memory_id) => {
            let mut statement = connection
                .prepare("SELECT hash FROM memory_erasure_shingles WHERE memory_id=?1")
                .map_err(database_error)?;
            let rows = statement
                .query_map([memory_id], |row| row.get::<_, String>(0))
                .map_err(database_error)?;
            for row in rows {
                staged.insert(row.map_err(database_error)?);
            }
        }
        None => {
            let mut statement = connection
                .prepare("SELECT DISTINCT hash FROM memory_erasure_shingles")
                .map_err(database_error)?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(database_error)?;
            for row in rows {
                staged.insert(row.map_err(database_error)?);
            }
        }
    }
    if staged.is_empty() {
        // No deletions outstanding: skip the coverage read entirely. This is
        // the dominant steady state, and it keeps the position-independent
        // hashing below off the capture path until erasure actually exists.
        return Ok(staged);
    }
    let contents: Vec<String> = {
        let mut statement = connection
            .prepare("SELECT json_extract(payload,'$.content') FROM memory_records WHERE status='confirmed'")
            .map_err(database_error)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(database_error)?
    };
    for content in contents {
        for hash in super::erasure::coverage_shingle_hashes(&content) {
            staged.remove(&hash);
        }
    }
    Ok(staged)
}

pub(super) fn database_error(error: rusqlite::Error) -> Error {
    let kind = match &error {
        rusqlite::Error::SqliteFailure(code, _)
            if matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) =>
        {
            ErrorKind::WouldBlock
        }
        _ => ErrorKind::InvalidData,
    };
    Error::new(kind, "memory database operation failed")
}

fn reject_pending_legacy_recovery(directory: &Path) -> std::io::Result<()> {
    for (path, prefix, limit) in [
        (directory.to_path_buf(), ".memory-index-", 256),
        (directory.join("topics"), ".memory-topic-", MAX_TOPICS + 24),
    ] {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for (index, entry) in entries.enumerate() {
            if index >= limit || entry?.file_name().to_string_lossy().starts_with(prefix) {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "legacy memory needs recovery; repair with reindex_memory before previewing migration",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;
