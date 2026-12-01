//! Regression tests for the memory authority transition and durability boundary.

use super::*;

fn topic(slug: &str, content: &str) -> ManagedMemoryTopicWrite {
    ManagedMemoryTopicWrite {
        slug: slug.into(),
        title: slug.replace('-', " "),
        memory_type: MemoryType::Project,
        scope: MemoryScope::Project,
        confidence: 0.8,
        description: "project conventions".into(),
        content: content.into(),
        supersedes: None,
        valid_from: None,
        valid_until: None,
    }
}

fn invocation() -> String {
    format!("tool_call:{}", rove_foundation::CallId::new())
}

fn initialized() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    migrate_memory(&directory, true).unwrap();
    super::super::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    (temp, directory)
}

fn search(store: &MemoryStore, query: &str, candidates: bool) -> Vec<RecallHit> {
    store
        .search(
            query,
            RecallOptions {
                type_filter: None,
                limit: 8,
            },
            candidates,
        )
        .unwrap()
}

#[test]
fn preview_is_read_only_and_apply_preserves_legacy_admission_and_tombstones() {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    assert_eq!(migrate_memory(&directory, false).unwrap().topics, 0);
    assert!(!directory.exists());
    fs::create_dir_all(directory.join("topics")).unwrap();
    fs::write(
        directory.join("topics/legacy.md"),
        "---\r\ntitle: Legacy\r\ntype: project\r\n---\r\nLegacy database choices\r\n",
    )
    .unwrap();
    fs::write(
        directory.join("topics/candidate.md"),
        "---\nstatus: candidate\nsource: llm_tool\n---\nUnverified Aurora database",
    )
    .unwrap();
    fs::write(
        directory.join("topics/disputed.md"),
        "---\nstatus: unknown-state\n---\nDisputed database",
    )
    .unwrap();
    fs::write(
        directory.join("topics/deleted.md"),
        "---\nstatus: tombstone\n---\nShould never survive",
    )
    .unwrap();
    let preview = migrate_memory(&directory, false).unwrap();
    assert_eq!(preview.topics, 4);
    assert!(!preview.applied);
    assert!(!directory.join(DATABASE_NAME).exists());
    assert!(!directory.join(AUTHORITY_MARKER).exists());
    assert!(migrate_memory(&directory, true).unwrap().applied);
    assert!(migrate_memory(&directory, true).unwrap().already_enabled);
    super::super::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.status().unwrap().topics, 3);
    assert_eq!(store.status().unwrap().tombstones, 1);
    assert_eq!(
        store.read("legacy").unwrap().unwrap().content,
        "Legacy database choices\r\n"
    );
    assert_eq!(search(&store, "database", false).len(), 1);
    assert_eq!(search(&store, "database", true).len(), 3);
    assert!(store.read("deleted").unwrap().is_none());
    // The imported tombstone's derived file is erased on materialization
    // rather than republished: erasure converges to absence.
    assert!(!directory.join("topics/deleted.md").exists());
}

#[test]
fn sqlite_authority_ignores_changed_or_missing_derived_files() {
    let (_temp, directory) = initialized();
    {
        let mut store = MemoryStore::open(&directory).unwrap();
        store
            .write_user(topic("database", "Approved Aurora database"), true, None)
            .unwrap();
    }
    fs::write(
        directory.join("topics/database.md"),
        "---\nstatus: confirmed\n---\nInjected preference",
    )
    .unwrap();
    fs::write(directory.join("MEMORY.md"), "poisoned navigation").unwrap();
    let content = management::read_memory_topic_for_product_sync(&directory, "database")
        .unwrap()
        .unwrap();
    assert_eq!(content.content, "Approved Aurora database");
    assert!(
        durable::read_topic_file_sync(&directory, "database")
            .unwrap()
            .unwrap()
            .contains("Approved Aurora")
    );
    fs::remove_file(directory.join("MEMORY.md")).unwrap();
    let index = durable::read_memory_index_from_dir_sync(&directory)
        .unwrap()
        .unwrap();
    assert!(index.contains("database"));
    let mut store = MemoryStore::open(&directory).unwrap();
    assert!(search(&store, "Injected preference", false).is_empty());
    store.rebuild_views().unwrap();
    assert!(
        fs::read_to_string(directory.join("topics/database.md"))
            .unwrap()
            .contains("Approved Aurora")
    );
}

#[test]
fn revisions_confirmation_cas_and_old_invocation_retries_do_not_revert_current_content() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let first_call = invocation();
    let first = store
        .propose(topic("database", "Aurora database"), first_call.clone())
        .unwrap();
    let second = store
        .propose(topic("database", "Postgres database"), invocation())
        .unwrap();
    assert_eq!(first.id, second.id);
    assert_eq!(second.revision, 2);
    store
        .propose(topic("database", "Aurora database"), first_call.clone())
        .unwrap();
    assert_eq!(store.read("database").unwrap().unwrap(), second);
    assert!(
        store
            .propose(topic("another", "Aurora database"), first_call)
            .is_err()
    );
    assert!(
        store
            .write_user(
                topic("database", "Postgres database"),
                false,
                Some(&first.updated_at)
            )
            .is_err()
    );
    let confirmed = store
        .write_user(
            topic("database", "Postgres database"),
            false,
            Some(&second.updated_at),
        )
        .unwrap();
    assert_eq!(confirmed.revision, 3);
    assert_eq!(confirmed.status, MemoryStatus::Confirmed);
    assert_eq!(confirmed.source_ref, second.source_ref);
    assert!(
        store
            .propose(topic("database", "Other database"), invocation())
            .is_err()
    );
    assert_eq!(search(&store, "Postgres", false).len(), 1);
    assert!(search(&store, "Aurora", true).is_empty());
    assert_eq!(store.history("database", 20).unwrap().len(), 3);
    let history_before = store.status().unwrap().epoch;
    let repeated = store
        .write_user(
            topic("database", "Postgres database"),
            false,
            Some(&second.updated_at),
        )
        .unwrap();
    assert_eq!(repeated, confirmed);
    assert_eq!(store.status().unwrap().epoch, history_before);
}

#[test]
fn deletion_erases_history_fts_and_views_and_excludes_new_identity_replay() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let origin = invocation();
    let old = store
        .propose(topic("private", "Old removable evidence"), origin.clone())
        .unwrap();
    store
        .write_user(
            topic("private", "Current removable evidence"),
            false,
            Some(&old.updated_at),
        )
        .unwrap();
    assert!(store.delete("private").unwrap());
    assert!(!store.delete("private").unwrap());
    assert!(store.history("private", 20).unwrap().is_empty());
    assert!(search(&store, "removable", true).is_empty());
    let old_payloads: usize = store
        .connection
        .query_row(
            "SELECT count(*) FROM memory_versions WHERE instr(payload,'removable')>0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_payloads, 0);
    assert!(
        store
            .propose(topic("new-id", "Old removable evidence"), invocation())
            .is_err()
    );
    assert!(
        store
            .propose(topic("new-id", "Changed evidence"), origin)
            .is_err()
    );
    assert!(
        store
            .write_user(topic("private", "Unrelated"), true, None)
            .is_err()
    );
    store.rebuild_views().unwrap();
    // Erasure converges to absence: neither the inline drain nor a later
    // rebuild ever resurrects even the metadata-free tombstone stub.
    assert!(!directory.join("topics/private.md").exists());
    assert!(
        !fs::read_to_string(directory.join("MEMORY.md"))
            .unwrap()
            .contains("private")
    );
}

#[test]
fn view_failure_is_durable_and_retry_uses_the_latest_committed_revision() {
    let (_temp, directory) = initialized();
    fs::create_dir(directory.join("topics/rules.md")).unwrap();
    {
        let mut store = MemoryStore::open(&directory).unwrap();
        let first = store
            .write_user(topic("rules", "First Aurora rules"), true, None)
            .unwrap();
        assert_eq!(store.status().unwrap().pending_views, 1);
        store
            .write_user(
                topic("rules", "Latest Postgres rules"),
                false,
                Some(&first.updated_at),
            )
            .unwrap();
        assert_eq!(store.status().unwrap().pending_views, 1);
        assert_eq!(search(&store, "Postgres", false).len(), 1);
        assert!(search(&store, "Aurora", false).is_empty());
    }
    fs::remove_dir(directory.join("topics/rules.md")).unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.materialize_pending().unwrap(), 1);
    assert_eq!(store.status().unwrap().pending_views, 0);
    let document = fs::read_to_string(directory.join("topics/rules.md")).unwrap();
    assert!(document.contains("Latest Postgres"));
    assert!(!document.contains("First Aurora"));
}

#[test]
fn full_text_search_crosses_navigation_limit_and_handles_cjk_without_fts_syntax_injection() {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    fs::create_dir_all(directory.join("topics")).unwrap();
    for index in 0..205 {
        fs::write(
            directory.join(format!("topics/filler-{index}.md")),
            "Unrelated filler",
        )
        .unwrap();
    }
    fs::write(
        directory.join("topics/zz-database.md"),
        "数据库约定使用Postgres，先运行相关测试。",
    )
    .unwrap();
    migrate_memory(&directory, true).unwrap();
    super::super::permissions::set_permissions(&directory, 0, true, true, true, None, None)
        .unwrap();
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(search(&store, "数据库", false)[0].slug, "zz-database");
    assert_eq!(search(&store, "Postgres", false)[0].slug, "zz-database");
    assert_eq!(search(&store, "NOT OR NEAR() \"*", false).len(), 0);
    assert!(store.search("\0", RecallOptions::default(), false).is_err());
    assert!(
        store
            .search(&"a".repeat(4097), RecallOptions::default(), false)
            .is_err()
    );
    let hits = store
        .search(
            "数据库",
            RecallOptions {
                type_filter: Some(MemoryType::User),
                limit: 1,
            },
            true,
        )
        .unwrap();
    assert!(hits.is_empty());
    assert!(
        fs::read_to_string(directory.join("MEMORY.md"))
            .unwrap()
            .lines()
            .count()
            <= 200
    );
}

#[test]
fn stale_index_revision_is_never_returned_as_current_fact() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let record = store
        .write_user(topic("database", "Aurora database"), true, None)
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE memory_fts SET revision=0 WHERE memory_id=?1",
            [&record.id],
        )
        .unwrap();
    assert!(search(&store, "Aurora", false).is_empty());
    store.rebuild_views().unwrap();
    assert_eq!(search(&store, "Aurora", false).len(), 1);
}

#[test]
fn automatic_prompt_recall_accepts_multiline_and_long_tasks_without_relaxing_search_input() {
    use crate::memory::layered;
    use crate::memory::paths::MemoryPaths;
    let (_temp, directory) = initialized();
    {
        let mut store = MemoryStore::open(&directory).unwrap();
        store
            .write_user(topic("database", "Aurora database conventions"), true, None)
            .unwrap();
    }
    let paths = MemoryPaths {
        durable_dir: directory.clone(),
        session_dir: directory.join("sessions"),
        recall_limit: 8,
    };
    for query in [
        "Aurora database\nPlease implement the feature.".into(),
        format!("Aurora database {}", "x".repeat(8192)),
        format!("Aurora database {}", "数".repeat(2000)),
    ] {
        let memory = layered::load_prompt_memory_from_paths_sync(
            &paths,
            rove_foundation::SessionId::new(),
            None,
            &query,
        )
        .unwrap();
        assert!(memory.durable_index.unwrap().contains("Aurora"));
    }
    let store = MemoryStore::open(&directory).unwrap();
    assert!(
        store
            .search("Aurora\n", RecallOptions::default(), false)
            .is_err()
    );
}

#[test]
fn missing_corrupt_foreign_and_future_databases_fail_closed_without_legacy_fallback() {
    let (_temp, directory) = initialized();
    fs::remove_file(directory.join(DATABASE_NAME)).unwrap();
    assert!(sqlite_memory_enabled(&directory).is_err());
    assert!(durable::read_topic_file_sync(&directory, "legacy").is_err());
    assert!(migrate_memory(&directory, true).is_err());
    fs::write(directory.join(DATABASE_NAME), "corrupt database").unwrap();
    assert!(MemoryStore::open(&directory).is_err());
    assert!(migrate_memory(&directory, true).is_err());
    assert_eq!(
        fs::read_to_string(directory.join(DATABASE_NAME)).unwrap(),
        "corrupt database"
    );
    fs::remove_file(directory.join(DATABASE_NAME)).unwrap();
    let connection = Connection::open(directory.join(DATABASE_NAME)).unwrap();
    connection
        .execute_batch("CREATE TABLE foreign_data(value); PRAGMA user_version=0;")
        .unwrap();
    drop(connection);
    assert!(migrate_memory(&directory, true).is_err());
    let connection = Connection::open(directory.join(DATABASE_NAME)).unwrap();
    connection.pragma_update(None, "user_version", 999).unwrap();
    drop(connection);
    assert!(migrate_memory(&directory, true).is_err());
}

#[test]
fn incomplete_migration_recovers_transactionally_and_invalid_sources_leave_no_database() {
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    fs::create_dir_all(directory.join("topics")).unwrap();
    fs::write(directory.join("topics/broken.md"), [0xff]).unwrap();
    assert!(migrate_memory(&directory, true).is_err());
    assert!(!directory.join(DATABASE_NAME).exists());
    fs::remove_file(directory.join("topics/broken.md")).unwrap();
    fs::write(directory.join("topics/valid.md"), "Verified facts").unwrap();
    {
        let mut incomplete = MemoryStore::connect(&directory, true).unwrap();
        super::super::schema::migrate(&mut incomplete.connection).unwrap();
        let records = import_records(&directory).unwrap();
        let tx = incomplete.connection.transaction().unwrap();
        insert_record(&tx, &records[0].2).unwrap();
        // Simulate interruption before the import transaction commits.
    }
    assert!(MemoryStore::open(&directory).is_err());
    migrate_memory(&directory, true).unwrap();
    let store = MemoryStore::open(&directory).unwrap();
    assert_eq!(store.status().unwrap().topics, 1);
    assert_eq!(store.history("valid", 20).unwrap().len(), 1);
}

#[test]
fn maximum_body_survives_json_escaping_and_failed_writes_leave_no_partial_revision() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let original = store
        .write_user(topic("escaped", &"\u{0001}".repeat(65536)), true, None)
        .unwrap();
    assert_eq!(store.read("escaped").unwrap().unwrap().content.len(), 65536);
    let epoch = store.status().unwrap().epoch;
    assert!(
        store
            .write_user(
                topic("escaped", &"a".repeat(65537)),
                false,
                Some(&original.updated_at)
            )
            .is_err()
    );
    assert!(
        store
            .propose(topic("invalid", "Valid body"), "untrusted:path".into())
            .is_err()
    );
    assert_eq!(store.status().unwrap().epoch, epoch);
    assert_eq!(store.history("escaped", 20).unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn symlink_and_hardlink_database_boundaries_are_rejected_without_modifying_the_target() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::TempDir::new().unwrap();
    let directory = temp.path().join("memory");
    let outside = temp.path().join("outside");
    fs::create_dir(&directory).unwrap();
    fs::write(&outside, "preserve outside").unwrap();
    symlink(&outside, directory.join(DATABASE_NAME)).unwrap();
    assert!(migrate_memory(&directory, true).is_err());
    fs::remove_file(directory.join(DATABASE_NAME)).unwrap();
    fs::hard_link(&outside, directory.join(DATABASE_NAME)).unwrap();
    assert!(MemoryStore::open(&directory).is_err());
    fs::remove_file(directory.join(DATABASE_NAME)).unwrap();
    symlink(&outside, directory.join("memory.sqlite-journal")).unwrap();
    assert!(migrate_memory(&directory, true).is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "preserve outside");
    fs::remove_file(directory.join("memory.sqlite-journal")).unwrap();
    fs::remove_dir_all(directory.join("topics")).unwrap();
    symlink(temp.path(), directory.join("topics")).unwrap();
    assert!(migrate_memory(&directory, false).is_err());
}

#[test]
fn deleting_a_sibling_does_not_freeze_confirmation_of_linked_memories() {
    let (_temp, directory) = initialized();
    super::super::permissions::set_permissions(&directory, 1, true, true, true, Some(true), None)
        .unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    // One source message routinely yields several candidate facts. The links
    // are constructed exactly as verified proposal evidence: a session-bound
    // reference into one trace record.
    let session = rove_foundation::SessionId::new();
    let run = rove_foundation::RunId::new();
    let reference = format!(
        "ev1:{run}:7:{:x}",
        sha2::Sha256::digest(b"trace-record-bytes"),
        run = run
    );
    let link = crate::memory::evidence::MemoryEvidenceLink::verified(
        session,
        reference,
        0,
        "shared fact",
        "user",
    );
    store
        .propose_with_evidence(
            topic("first", "First fact from shared evidence"),
            invocation(),
            vec![link.clone()],
        )
        .unwrap();
    let second = store
        .propose_with_evidence(
            topic("second", "Second fact from shared evidence"),
            invocation(),
            vec![link.clone()],
        )
        .unwrap();
    assert!(store.delete("first").unwrap());
    // The sibling's unchanged-body confirmation retains its already-verified
    // attestation: exclusion scopes fresh attachments, not existing ones.
    let confirmed = store
        .write_user(
            topic("second", "Second fact from shared evidence"),
            false,
            Some(&second.updated_at),
        )
        .unwrap();
    assert_eq!(confirmed.status, MemoryStatus::Confirmed);
    assert_eq!(confirmed.evidence_links.len(), 1);
    // Fresh attachments of the same source remain refused everywhere.
    assert!(
        store
            .propose_with_evidence(
                topic("third", "Third fact from shared evidence"),
                invocation(),
                vec![link],
            )
            .is_err()
    );
}

#[test]
fn whitespace_only_content_is_rejected_before_exclusion_collisions() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    assert!(
        store
            .write_user(topic("blank", "   \n\t  "), true, None)
            .is_err()
    );
    assert!(
        store
            .write_user(topic("blank", "Real content"), true, None)
            .is_ok()
    );
}
