//! Purpose grants, explicit upgrades and revocation regression evidence.

use super::*;
use crate::memory::durable::{self, MemoryScope, MemoryType, RecallOptions};
use crate::memory::management::ManagedMemoryTopicWrite;

fn topic(slug: &str) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: slug.into(),
        title: "Aurora convention".into(),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.8,
        description: "Aurora".into(),
        content: "Use Aurora database".into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
        scope_session: None,
        scope_agent: None,
    }
}

fn initialized() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    store::migrate_memory(&directory, true).unwrap();
    MemoryStore::open(&directory)
        .unwrap()
        .write_user(topic("approved"), true, None)
        .unwrap();
    (temp, directory)
}

#[test]
fn migrated_store_requires_separate_purpose_consent_and_keeps_operator_crud() {
    let (_temp, directory) = initialized();
    assert_eq!(
        read_permissions(&directory).unwrap(),
        Some(MemoryPermissions::default())
    );
    let mut store = MemoryStore::open(&directory).unwrap();
    assert!(
        store
            .require_purpose(MemoryPurpose::AutomaticRecall)
            .is_err()
    );
    assert!(store.require_purpose(MemoryPurpose::ToolRetrieval).is_err());
    assert!(
        store
            .require_purpose(MemoryPurpose::ModelProposals)
            .is_err()
    );
    assert!(
        store
            .propose(
                topic("candidate"),
                format!("tool_call:{}", rove_foundation::CallId::new())
            )
            .is_err()
    );
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(store.read("approved").unwrap().is_some());
    assert!(store.delete("approved").unwrap());
}

#[test]
fn grants_are_independent_and_revocation_affects_every_fresh_controlled_read() {
    let (_temp, directory) = initialized();
    let grant = set_permissions(&directory, 0, true, false, false, None, None).unwrap();
    assert_eq!(grant.revision, 1);
    assert!(
        durable::recall_durable_memory_from_dir_sync(
            &directory,
            "Aurora",
            8,
            Default::default(),
            None
        )
        .unwrap()
        .is_some()
    );
    assert!(
        durable::read_memory_index_from_dir_sync(&directory)
            .unwrap()
            .is_some()
    );
    assert!(
        durable::recall_with_candidates_from_dir_sync(
            &directory,
            "Aurora",
            RecallOptions::default()
        )
        .is_err()
    );
    assert!(
        durable::read_topic_for_model_sync(&directory, "approved", &Default::default()).is_err()
    );
    let grant = set_permissions(&directory, 1, false, true, false, None, None).unwrap();
    assert_eq!(grant.revision, 2);
    assert!(
        durable::recall_durable_memory_from_dir_sync(
            &directory,
            "Aurora",
            8,
            Default::default(),
            None
        )
        .is_err()
    );
    assert!(durable::read_memory_index_from_dir_sync(&directory).is_err());
    assert!(
        durable::read_topic_for_model_sync(&directory, "approved", &Default::default())
            .unwrap()
            .is_some()
    );
    assert_eq!(
        durable::recall_with_candidates_from_dir_sync(
            &directory,
            "Aurora",
            RecallOptions::default()
        )
        .unwrap()
        .len(),
        1
    );
    set_permissions(&directory, 2, false, false, true, None, None).unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .propose(
            topic("candidate"),
            format!("tool_call:{}", rove_foundation::CallId::new()),
        )
        .unwrap();
    assert!(store.require_purpose(MemoryPurpose::ToolRetrieval).is_err());
    assert!(
        store
            .require_purpose(MemoryPurpose::AutomaticRecall)
            .is_err()
    );
    assert_eq!(
        store.read("candidate").unwrap().unwrap().status,
        crate::memory::admission::MemoryStatus::Candidate
    );
    drop(store);
    set_permissions(&directory, 3, false, false, false, None, None).unwrap();
    assert!(
        durable::read_topic_for_model_sync(&directory, "approved", &Default::default()).is_err()
    );
    assert!(
        durable::read_topic_file_sync(&directory, "approved")
            .unwrap()
            .is_some()
    );
}

#[test]
fn stale_grant_cannot_overwrite_revocation_and_noop_does_not_advance_epoch() {
    let (_temp, directory) = initialized();
    let initial_epoch = MemoryStore::open(&directory)
        .unwrap()
        .status()
        .unwrap()
        .epoch;
    assert_eq!(
        set_permissions(&directory, 0, false, false, false, None, None)
            .unwrap()
            .revision,
        0
    );
    assert_eq!(
        MemoryStore::open(&directory)
            .unwrap()
            .status()
            .unwrap()
            .epoch,
        initial_epoch
    );
    set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    set_permissions(&directory, 1, false, false, false, None, None).unwrap();
    assert_eq!(
        set_permissions(&directory, 1, true, true, true, None, None)
            .unwrap_err()
            .kind(),
        ErrorKind::AlreadyExists
    );
    assert_eq!(
        set_permissions(&directory, u64::MAX, true, true, true, None, None)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(read_permissions(&directory).unwrap().unwrap().revision, 2);
    assert_eq!(
        MemoryStore::open(&directory)
            .unwrap()
            .status()
            .unwrap()
            .epoch,
        initial_epoch + 2
    );
}

#[test]
fn version_one_upgrade_is_explicit_read_only_preview_and_defaults_to_no_grants() {
    let (_temp, directory) = initialized();
    {
        let store = MemoryStore::open(&directory).unwrap();
        store
            .connection
            .execute_batch("DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; DROP TABLE memory_permissions; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=1;")
            .unwrap();
    }
    let before = std::fs::read(directory.join("memory.sqlite")).unwrap();
    assert!(MemoryStore::open(&directory).is_err());
    assert!(
        store::migrate_memory(&directory, false)
            .unwrap()
            .schema_upgrade_required
    );
    assert_eq!(
        std::fs::read(directory.join("memory.sqlite")).unwrap(),
        before
    );
    assert!(
        store::migrate_memory(&directory, true)
            .unwrap()
            .already_enabled
    );
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.status().unwrap().schema_version, 8);
    assert_eq!(store.permissions().unwrap(), MemoryPermissions::default());
    assert_eq!(store.read("approved").unwrap().unwrap().revision, 1);
}

#[test]
fn empty_database_after_interrupted_creation_requires_explicit_recovery() {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    std::fs::create_dir_all(directory.join("topics")).unwrap();
    std::fs::write(directory.join("topics/approved.md"), "Use Aurora database").unwrap();
    drop(rusqlite::Connection::open(directory.join("memory.sqlite")).unwrap());
    let before = std::fs::read(directory.join("memory.sqlite")).unwrap();
    assert!(MemoryStore::open(&directory).is_err());
    assert!(store::migrate_memory(&directory, false).is_err());
    assert_eq!(
        std::fs::read(directory.join("memory.sqlite")).unwrap(),
        before
    );

    assert!(store::migrate_memory(&directory, true).unwrap().applied);
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.permissions().unwrap(), MemoryPermissions::default());
    assert_eq!(store.status().unwrap().topics, 1);
    assert_eq!(
        store.read("approved").unwrap().unwrap().content,
        "Use Aurora database"
    );
}

#[test]
fn unsupported_versions_cannot_use_the_interrupted_creation_recovery_path() {
    for version in [-1, 9] {
        let (_temp, directory) = initialized();
        {
            let store = MemoryStore::open(&directory).unwrap();
            store
                .connection
                .execute_batch("DROP TABLE memory_permissions;")
                .unwrap();
            store
                .connection
                .pragma_update(None, "user_version", version)
                .unwrap();
        }
        let before = std::fs::read(directory.join("memory.sqlite")).unwrap();
        assert!(MemoryStore::open(&directory).is_err());
        assert!(store::migrate_memory(&directory, false).is_err());
        assert!(store::migrate_memory(&directory, true).is_err());
        assert_eq!(
            std::fs::read(directory.join("memory.sqlite")).unwrap(),
            before
        );
    }
}

#[test]
fn legacy_storage_cannot_silently_gain_permission_enforcement_or_be_migrated() {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("missing");
    assert_eq!(read_permissions(&directory).unwrap(), None);
    assert!(set_permissions(&directory, 0, true, true, true, None, None).is_err());
    assert!(!directory.exists());
}

#[test]
fn missing_authority_never_reopens_legacy_grants() {
    let (_temp, directory) = initialized();
    set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    std::fs::remove_file(directory.join("memory.sqlite")).unwrap();
    assert!(read_permissions(&directory).is_err());
    assert!(set_permissions(&directory, 1, false, false, false, None, None).is_err());
    assert!(
        durable::read_topic_for_model_sync(&directory, "approved", &Default::default()).is_err()
    );
}

#[test]
fn version_two_upgrade_preserves_grants_and_adds_session_retrieval_disabled() {
    let (_temp, directory) = initialized();
    set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    {
        let store = MemoryStore::open(&directory).unwrap();
        store.connection.execute_batch(
            "DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN session_retrieval; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=2;"
        ).unwrap();
    }
    let before = std::fs::read(directory.join("memory.sqlite")).unwrap();
    assert!(read_permissions(&directory).is_err());
    assert!(
        store::migrate_memory(&directory, false)
            .unwrap()
            .schema_upgrade_required
    );
    assert_eq!(
        std::fs::read(directory.join("memory.sqlite")).unwrap(),
        before
    );
    store::migrate_memory(&directory, true).unwrap();
    let permissions = read_permissions(&directory).unwrap().unwrap();
    assert_eq!(permissions.revision, 1);
    assert!(
        permissions.automatic_recall && permissions.tool_retrieval && permissions.model_proposals
    );
    assert!(!permissions.session_retrieval);
    let store = MemoryStore::open(&directory).unwrap();
    assert!(
        store
            .require_purpose(MemoryPurpose::SessionRetrieval)
            .is_err()
    );
}

#[test]
fn older_operator_updates_preserve_session_grants_without_implicitly_granting_them() {
    let (_temp, directory) = initialized();
    let initial = set_permissions(&directory, 0, true, true, true, None, None).unwrap();
    assert!(!initial.session_retrieval);
    let granted = set_permissions(&directory, 1, true, true, true, Some(true), None).unwrap();
    assert_eq!(granted.revision, 2);
    let old_operator = set_permissions(&directory, 2, false, false, false, None, None).unwrap();
    assert!(old_operator.session_retrieval);
    assert_eq!(old_operator.revision, 3);
    assert!(set_permissions(&directory, 2, true, true, true, Some(true), None).is_err());
    assert!(
        !set_permissions(&directory, 3, false, false, false, Some(false), None)
            .unwrap()
            .session_retrieval
    );
}

#[test]
fn version_three_upgrade_preserves_every_grant_epoch_and_existing_revision_bytes() {
    let (_temp, directory) = initialized();
    set_permissions(&directory, 0, true, true, true, Some(true), None).unwrap();
    let (epoch, record, payload) = {
        let store = MemoryStore::open(&directory).unwrap();
        let payload: String = store
            .connection
            .query_row("SELECT payload FROM memory_versions LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert!(!payload.contains("evidence_links"));
        store
            .connection
            .execute_batch("DROP TABLE memory_procedure_candidates; DROP TABLE memory_erasure_shingles; DROP TABLE memory_evidence_exclusions; DROP TABLE memory_worker_jobs; DROP TABLE memory_worker_cursors; ALTER TABLE memory_permissions DROP COLUMN background_extraction; ALTER TABLE memory_records DROP COLUMN content_hash; PRAGMA user_version=3;")
            .unwrap();
        (
            store.status().unwrap().epoch,
            store.read("approved").unwrap().unwrap(),
            payload,
        )
    };
    let before = std::fs::read(directory.join("memory.sqlite")).unwrap();
    assert!(MemoryStore::open(&directory).is_err());
    assert!(
        store::migrate_memory(&directory, false)
            .unwrap()
            .schema_upgrade_required
    );
    assert_eq!(
        std::fs::read(directory.join("memory.sqlite")).unwrap(),
        before
    );
    store::migrate_memory(&directory, true).unwrap();
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.status().unwrap().schema_version, 8);
    assert_eq!(store.status().unwrap().epoch, epoch);
    assert_eq!(store.read("approved").unwrap().unwrap(), record);
    let after: String = store
        .connection
        .query_row("SELECT payload FROM memory_versions LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(after, payload);
    let grants = store.permissions().unwrap();
    assert_eq!(grants.revision, 1);
    assert!(
        grants.automatic_recall
            && grants.tool_retrieval
            && grants.model_proposals
            && grants.session_retrieval
    );
}
