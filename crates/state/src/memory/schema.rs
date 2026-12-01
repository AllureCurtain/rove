//! Versioned schema for the independent memory authority (not StateIndex).
use rusqlite::{Connection, TransactionBehavior};

use super::store;

pub(super) const CURRENT_SCHEMA_VERSION: i64 = 8;
const APPLICATION_ID: i64 = 0x524d454d;

pub(super) fn verify(connection: &Connection) -> std::io::Result<()> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(store::database_error)?;
    let application: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(store::database_error)?;
    if version != CURRENT_SCHEMA_VERSION || application != APPLICATION_ID {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported memory database schema",
        ));
    }
    Ok(())
}

pub(super) fn verify_compatible(connection: &Connection) -> std::io::Result<()> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(store::database_error)?;
    let application: i64 = connection
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(store::database_error)?;
    if !(1..=CURRENT_SCHEMA_VERSION).contains(&version) || application != APPLICATION_ID {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported memory database schema",
        ));
    }
    Ok(())
}

pub(super) fn migrate(connection: &mut Connection) -> std::io::Result<()> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(store::database_error)?;
    let version: i64 = tx
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(store::database_error)?;
    let application: i64 = tx
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(store::database_error)?;
    if !(0..=CURRENT_SCHEMA_VERSION).contains(&version)
        || (application != 0 && application != APPLICATION_ID)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "unsupported memory database schema",
        ));
    }
    if version == 0 {
        let tables: i64 = tx
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .map_err(store::database_error)?;
        if tables != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "memory database is not an empty or recognized store",
            ));
        }
        tx.execute_batch(
            "CREATE TABLE memory_metadata (
                singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
                ready INTEGER NOT NULL DEFAULT 0 CHECK(ready IN (0,1)),
                epoch INTEGER NOT NULL DEFAULT 0
            );
            INSERT INTO memory_metadata(singleton) VALUES(1);
            CREATE TABLE memory_records (
                id TEXT PRIMARY KEY,
                slug TEXT NOT NULL UNIQUE,
                revision INTEGER NOT NULL CHECK(revision > 0),
                status TEXT NOT NULL CHECK(status IN ('candidate','confirmed','disputed','tombstone')),
                payload TEXT NOT NULL CHECK(length(CAST(payload AS BLOB)) <= 450000)
                    CHECK(json_valid(payload) AND json_extract(payload,'$.id')=id
                        AND json_extract(payload,'$.slug')=slug
                        AND json_extract(payload,'$.revision')=revision
                        AND json_extract(payload,'$.status')=status)
            );
            CREATE TABLE memory_versions (
                memory_id TEXT NOT NULL REFERENCES memory_records(id),
                revision INTEGER NOT NULL CHECK(revision > 0),
                recorded_at TEXT NOT NULL,
                replaced_at TEXT,
                payload TEXT NOT NULL CHECK(length(CAST(payload AS BLOB)) <= 450000),
                PRIMARY KEY(memory_id, revision)
            );
            CREATE TABLE memory_view_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                memory_id TEXT NOT NULL REFERENCES memory_records(id),
                revision INTEGER NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                UNIQUE(memory_id, revision)
            );
            CREATE TABLE memory_exclusions(value TEXT PRIMARY KEY CHECK(length(value) <= 128));
            CREATE INDEX memory_versions_source ON memory_versions(json_extract(payload,'$.source_ref'));
            CREATE VIRTUAL TABLE memory_fts USING fts5(memory_id UNINDEXED, revision UNINDEXED, title, description, body, tokenize='unicode61');"
        ).map_err(store::database_error)?;
        tx.execute(
            "INSERT INTO memory_fts(memory_fts,rank) VALUES('secure-delete',1)",
            [],
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)
            .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 1)
            .map_err(store::database_error)?;
    } else if application != APPLICATION_ID {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "memory database identity is invalid",
        ));
    }
    if version < 2 {
        tx.execute_batch(
            "CREATE TABLE memory_permissions (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                revision INTEGER NOT NULL DEFAULT 0 CHECK(revision>=0),
                automatic_recall INTEGER NOT NULL DEFAULT 0 CHECK(automatic_recall IN (0,1)),
                tool_retrieval INTEGER NOT NULL DEFAULT 0 CHECK(tool_retrieval IN (0,1)),
                model_proposals INTEGER NOT NULL DEFAULT 0 CHECK(model_proposals IN (0,1))
            );
            INSERT INTO memory_permissions(singleton) VALUES(1);",
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 2)
            .map_err(store::database_error)?;
    }
    if version < 3 {
        tx.execute_batch(
            "ALTER TABLE memory_permissions ADD COLUMN session_retrieval INTEGER NOT NULL DEFAULT 0 CHECK(session_retrieval IN (0,1));",
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 3)
            .map_err(store::database_error)?;
    }
    if version < 4 {
        tx.execute_batch(
            "CREATE TABLE memory_evidence_exclusions(value TEXT PRIMARY KEY CHECK(length(value) = 64));",
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 4)
            .map_err(store::database_error)?;
    }
    if version < 5 {
        tx.execute_batch(
            "CREATE TABLE memory_worker_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                kind TEXT NOT NULL CHECK(kind IN ('erasure_cleanup','extraction')),
                idempotency_key TEXT NOT NULL UNIQUE CHECK(length(idempotency_key) <= 160),
                payload TEXT NOT NULL CHECK(length(CAST(payload AS BLOB)) <= 2048 AND json_valid(payload)),
                state TEXT NOT NULL DEFAULT 'pending' CHECK(state IN ('pending','running','done','dead')),
                attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
                created_at TEXT NOT NULL,
                available_at TEXT NOT NULL,
                lease_until TEXT,
                last_error TEXT CHECK(length(CAST(COALESCE(last_error,'') AS BLOB)) <= 512)
            );
            CREATE INDEX memory_worker_jobs_claimable
                ON memory_worker_jobs(state, available_at);
            CREATE TABLE memory_worker_cursors (
                name TEXT PRIMARY KEY CHECK(length(name) <= 64),
                position TEXT NOT NULL CHECK(length(CAST(position AS BLOB)) <= 512),
                updated_at TEXT NOT NULL
            );",
        )
        .map_err(store::database_error)?;
        // Tombstones written before the worker existed owe the same derived-file
        // erasure. Retroactive jobs share the deterministic key, so a later
        // duplicate enqueue is a no-op.
        tx.execute(
            "INSERT OR IGNORE INTO memory_worker_jobs(kind,idempotency_key,payload,created_at,available_at)
             SELECT 'erasure_cleanup', 'erasure:'||id, json_object('memory_id', id, 'slug', slug),
                    strftime('%Y-%m-%dT%H:%M:%fZ','now'), strftime('%Y-%m-%dT%H:%M:%fZ','now')
             FROM memory_records WHERE status='tombstone'",
            [],
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 5)
            .map_err(store::database_error)?;
    }
    if version < 6 {
        tx.execute_batch(
            "ALTER TABLE memory_permissions ADD COLUMN background_extraction INTEGER NOT NULL DEFAULT 0 CHECK(background_extraction IN (0,1));
             ALTER TABLE memory_records ADD COLUMN content_hash TEXT NOT NULL DEFAULT '' CHECK(length(content_hash) = 0 OR length(content_hash) = 71);",
        )
        .map_err(store::database_error)?;
        // Backfill content hashes for existing records so feedback-loop
        // deduplication covers pre-upgrade memories. Tombstones keep the empty
        // hash: their content is already covered by memory_exclusions.
        let backfill = {
            let mut statement = tx
                .prepare("SELECT id, json_extract(payload,'$.content') FROM memory_records WHERE status!='tombstone'")
                .map_err(store::database_error)?;
            statement
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(store::database_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(store::database_error)?
        };
        for (id, content) in backfill {
            tx.execute(
                "UPDATE memory_records SET content_hash=?2 WHERE id=?1",
                rusqlite::params![id, super::store::content_identity(&content)],
            )
            .map_err(store::database_error)?;
        }
        tx.pragma_update(None, "user_version", 6)
            .map_err(store::database_error)?;
    }
    if version < 7 {
        // Temporal facts and prose-derivation erasure. Valid-time bounds and
        // the supersession relation live in the record payload and are
        // filtered through json_extract: the catalog is bounded to 4096
        // topics, so a redundant denormalized column (and the payload/column
        // consistency machinery it would need) buys nothing. Supersession is
        // orthogonal to admission status — a record can be confirmed AND
        // superseded — so no table rebuild extends the status CHECK.
        //
        // `memory_erasure_shingles` holds hashes of the deleted content's
        // distinctive fragments, written in the same transaction as the
        // tombstone. The erasure worker scans prose derivations (session
        // notes and summaries) for matching spans and redacts them in place.
        // Hashes, never content: the table itself must not become a copy of
        // what erasure removes.
        tx.execute_batch(
            "CREATE TABLE memory_erasure_shingles (
                memory_id TEXT NOT NULL REFERENCES memory_records(id),
                hash TEXT NOT NULL CHECK(length(hash) = 64),
                PRIMARY KEY(memory_id, hash)
             ) WITHOUT ROWID;",
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 7)
            .map_err(store::database_error)?;
    }
    if version < 8 {
        // Skill extraction: machine-distilled procedure candidates. These are
        // NOT memory records — a method is not a fact — so they never enter
        // recall, search, FTS or the memory catalog. Rows begin as
        // single-run observations and ripen into candidates only when
        // corroborated across distinct sessions, because a procedure seen
        // once is a session note wearing a costume. `evidence` and
        // `contributing_sessions` are JSON: evidence links serialize exactly
        // like memory evidence, and the session set is what corroboration
        // counts — one session can never corroborate itself.
        // Content-bearing fields are budgeted like memory content; the body
        // is tighter because a distilled procedure is a method summary, not
        // a transcript dump.
        tx.execute_batch(
            "CREATE TABLE memory_procedure_candidates (
                slug TEXT PRIMARY KEY CHECK(length(slug) <= 128),
                status TEXT NOT NULL CHECK(status IN ('observation','candidate','promoted','retired')),
                revision INTEGER NOT NULL CHECK(revision > 0),
                title TEXT NOT NULL CHECK(length(CAST(title AS BLOB)) <= 256),
                summary TEXT NOT NULL CHECK(length(CAST(summary AS BLOB)) <= 1024),
                body TEXT NOT NULL CHECK(length(CAST(body AS BLOB)) <= 8192),
                mode TEXT NOT NULL CHECK(mode IN ('diagnose','remediate','verify','general')),
                risk_level TEXT NOT NULL CHECK(risk_level IN ('low','medium','high')),
                evidence TEXT NOT NULL CHECK(length(CAST(evidence AS BLOB)) <= 16384 AND json_valid(evidence)),
                contributing_sessions TEXT NOT NULL CHECK(length(CAST(contributing_sessions AS BLOB)) <= 2048 AND json_valid(contributing_sessions)),
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                status_note TEXT CHECK(length(CAST(COALESCE(status_note,'') AS BLOB)) <= 512),
                promoted_path TEXT CHECK(length(CAST(COALESCE(promoted_path,'') AS BLOB)) <= 512)
            );",
        )
        .map_err(store::database_error)?;
        tx.pragma_update(None, "user_version", 8)
            .map_err(store::database_error)?;
    }
    tx.commit().map_err(store::database_error)
}
