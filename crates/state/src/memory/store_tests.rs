//! Regression tests for the memory authority transition and durability boundary.

use super::*;
use crate::memory::durable::ScopeVisibility;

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
        scope_session: None,
        scope_agent: None,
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
                visibility: Default::default(),
                user_memory_dir: None,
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
                visibility: Default::default(),
                user_memory_dir: None,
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
        user_durable_dir: None,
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
            Default::default(),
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

fn temporal_topic(
    slug: &str,
    content: &str,
    supersedes: Option<&str>,
    valid_from: Option<&str>,
    valid_until: Option<&str>,
) -> ManagedMemoryTopicWrite {
    let mut write = topic(slug, content);
    write.supersedes = supersedes.map(str::to_string);
    // Input boundaries canonicalize before the write reaches the store; the
    // helper mirrors them. Non-canonical input is a test bug unless the test
    // is explicitly probing rejection — those construct the write inline.
    write.valid_from = valid_from.map(|raw| {
        crate::memory::record::canonical_valid_time(raw).unwrap_or_else(|| raw.to_string())
    });
    write.valid_until = valid_until.map(|raw| {
        crate::memory::record::canonical_valid_time(raw).unwrap_or_else(|| raw.to_string())
    });
    write
}

#[test]
fn supersession_marks_the_predecessor_and_excludes_it_from_current_recall() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("old-fact", "use the legacy alpha store"), true, None)
        .unwrap();
    // A confirmed write carrying supersedes retires the target atomically.
    let successor = store
        .write_user(
            temporal_topic(
                "new-fact",
                "use the aurora store",
                Some("old-fact"),
                None,
                None,
            ),
            true,
            None,
        )
        .unwrap();
    assert_eq!(successor.supersedes.as_deref(), Some("old-fact"));
    let predecessor = store.read("old-fact").unwrap().unwrap();
    assert_eq!(predecessor.superseded_by.as_deref(), Some("new-fact"));
    assert_eq!(predecessor.revision, 2, "the marking is a real revision");
    assert_eq!(
        predecessor.status,
        MemoryStatus::Confirmed,
        "supersession is orthogonal to admission status"
    );
    // Current-fact surfaces exclude the superseded record.
    assert_eq!(search(&store, "store", false).len(), 1);
    assert_eq!(search(&store, "aurora", false)[0].slug, "new-fact");
    assert!(
        search(&store, "legacy alpha", false).is_empty(),
        "the predecessor no longer recalls: {:?}",
        search(&store, "legacy alpha", false)
    );
    // …but it stays readable as history with its verdict attached.
    assert!(store.read("old-fact").unwrap().is_some());
}

#[test]
fn supersession_is_strict_on_first_application_and_lenient_when_carried() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    // First application against a missing target fails the write outright.
    assert!(
        store
            .write_user(
                temporal_topic("new-fact", "content", Some("missing-target"), None, None),
                true,
                None,
            )
            .is_err()
    );
    assert!(store.read("new-fact").unwrap().is_none());
    store
        .write_user(topic("old-fact", "original"), true, None)
        .unwrap();
    store
        .write_user(
            temporal_topic("new-fact", "revision one", Some("old-fact"), None, None),
            true,
            None,
        )
        .unwrap();
    // Deleting the target afterwards must not freeze later edits of the
    // successor: the carried edge re-applies leniently.
    store.delete("old-fact").unwrap();
    let updated_at = store.read("new-fact").unwrap().unwrap().updated_at;
    let revision = store
        .write_user(
            temporal_topic("new-fact", "revision two", Some("old-fact"), None, None),
            false,
            Some(&updated_at),
        )
        .unwrap();
    assert_eq!(revision.content, "revision two");
    assert_eq!(revision.supersedes.as_deref(), Some("old-fact"));
}

#[test]
fn supersession_first_application_is_strict_even_from_a_disputed_record() {
    // Regression: strictness used to be computed from the prior revision's
    // STATUS, so a disputed record's first application leniently skipped —
    // the edge silently never applied and both conflicting facts ended up
    // current. Leniency is only for edges ALREADY applied (visible in the
    // target's own mark), never for lifecycle paths.
    let (_temp, directory) = initialized();
    super::super::permissions::set_permissions(&directory, 1, true, true, true, None, None)
        .unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    // The challenger enters disputed the honest way: it echoes a memory the
    // operator then deletes.
    store
        .write_user(topic("erased-source", "the echoed arrangement"), true, None)
        .unwrap();
    store
        .propose(
            temporal_topic(
                "challenger",
                "the echoed arrangement",
                Some("erased-target"),
                None,
                None,
            ),
            invocation(),
        )
        .unwrap();
    store.delete("erased-source").unwrap();
    let challenger = store.read("challenger").unwrap().unwrap();
    assert_eq!(challenger.status, MemoryStatus::Disputed);
    // First application against a target that does not exist: strict, even
    // though the record arrives from the disputed path. The confirm writes
    // amend the echo — the documented way out of a cascade dispute — so
    // content exclusion is never what decides these writes.
    assert!(
        store
            .write_user(
                temporal_topic(
                    "challenger",
                    "the echoed arrangement, amended",
                    Some("erased-target"),
                    None,
                    None,
                ),
                false,
                Some(&challenger.updated_at),
            )
            .is_err(),
        "a disputed record's first application must fail loudly, not skip"
    );
    // First application against an unconfirmed target: strict as well.
    store
        .propose(
            topic("unconfirmed-target", "the target arrangement"),
            invocation(),
        )
        .unwrap();
    let challenger = store.read("challenger").unwrap().unwrap();
    assert!(
        store
            .write_user(
                temporal_topic(
                    "challenger",
                    "the echoed arrangement, amended",
                    Some("unconfirmed-target"),
                    None,
                    None,
                ),
                false,
                Some(&challenger.updated_at),
            )
            .is_err(),
        "superseding an unconfirmed target fails rather than dropping the edge"
    );
    assert!(
        store
            .read("unconfirmed-target")
            .unwrap()
            .unwrap()
            .superseded_by
            .is_none(),
        "no silent partial application"
    );
    // And confirming the target first makes the edge apply — the operator's
    // remediation path works exactly as the strictness intends.
    let target = store.read("unconfirmed-target").unwrap().unwrap();
    store
        .write_user(
            topic("unconfirmed-target", "the target arrangement"),
            false,
            Some(&target.updated_at),
        )
        .unwrap();
    let challenger = store.read("challenger").unwrap().unwrap();
    store
        .write_user(
            temporal_topic(
                "challenger",
                "the echoed arrangement, amended",
                Some("unconfirmed-target"),
                None,
                None,
            ),
            false,
            Some(&challenger.updated_at),
        )
        .unwrap();
    assert_eq!(
        store
            .read("unconfirmed-target")
            .unwrap()
            .unwrap()
            .superseded_by
            .as_deref(),
        Some("challenger"),
        "first application against a confirmed target applies atomically"
    );
}

#[test]
fn candidate_supersession_defers_until_confirmation() {
    let (_temp, directory) = initialized();
    super::super::permissions::set_permissions(&directory, 1, true, true, true, None, None)
        .unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("established", "the established fact"), true, None)
        .unwrap();
    // A model proposal may CLAIM a supersession; nothing applies while the
    // memory is a candidate.
    store
        .propose(
            temporal_topic(
                "challenger",
                "the challenging fact",
                Some("established"),
                None,
                None,
            ),
            invocation(),
        )
        .unwrap();
    assert!(
        store
            .read("established")
            .unwrap()
            .unwrap()
            .superseded_by
            .is_none(),
        "the claim alone must not retire the target"
    );
    assert_eq!(
        store
            .read("challenger")
            .unwrap()
            .unwrap()
            .supersedes
            .as_deref(),
        Some("established"),
        "the claim is recorded on the candidate"
    );
    // Confirming the candidate applies the supersession atomically.
    let challenger = store.read("challenger").unwrap().unwrap();
    store
        .write_user(
            temporal_topic(
                "challenger",
                "the challenging fact",
                Some("established"),
                None,
                None,
            ),
            false,
            Some(&challenger.updated_at),
        )
        .unwrap();
    assert_eq!(
        store
            .read("established")
            .unwrap()
            .unwrap()
            .superseded_by
            .as_deref(),
        Some("challenger")
    );
}

#[test]
fn valid_time_windows_exclude_out_of_window_facts_from_current_recall() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            temporal_topic(
                "expired",
                "the expired arrangement",
                None,
                Some("2020-01-01T00:00:00Z"),
                Some("2020-12-31T23:59:59Z"),
            ),
            true,
            None,
        )
        .unwrap();
    store
        .write_user(
            temporal_topic(
                "future",
                "the future arrangement",
                None,
                Some("2999-01-01T00:00:00Z"),
                None,
            ),
            true,
            None,
        )
        .unwrap();
    store
        .write_user(topic("evergreen", "the evergreen arrangement"), true, None)
        .unwrap();
    let hits = search(&store, "arrangement", false);
    let slugs: Vec<&str> = hits.iter().map(|hit| hit.slug.as_str()).collect();
    assert_eq!(
        slugs,
        vec!["evergreen"],
        "only current facts recall: {slugs:?}"
    );
    // The records themselves remain readable with their bounds intact.
    let expired = store.read("expired").unwrap().unwrap();
    assert_eq!(
        expired.valid_until.as_deref(),
        Some("2020-12-31T23:59:59.000000Z"),
        "bounds are stored in canonical form"
    );
}

#[test]
fn inverted_or_noncanonical_temporal_writes_are_rejected() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    assert!(
        store
            .write_user(
                temporal_topic(
                    "inverted",
                    "content",
                    None,
                    Some("2026-06-01T00:00:00.000000Z"),
                    Some("2026-01-01T00:00:00.000000Z"),
                ),
                true,
                None,
            )
            .is_err(),
        "an inverted interval never reaches the store"
    );
    {
        // Canonicalization ACCEPTS parseable input (the tool boundary rewrites
        // +08:00 into canonical Z form rather than rejecting it), so probe the
        // store's strictness with a write that bypasses canonicalization: the
        // field is already RFC3339-Z but lacks the fixed-width micros.
        let mut write = topic("noncanonical", "content");
        write.valid_from = Some("2026-01-01T00:00:00Z".to_string());
        assert!(
            store.write_user(write, true, None).is_err(),
            "a stored bound must be in the canonical fixed-width form"
        );
    }
    assert!(
        store
            .write_user(
                temporal_topic("self-ref", "content", Some("self-ref"), None, None),
                true,
                None,
            )
            .is_err(),
        "a memory cannot supersede itself"
    );
}

#[test]
fn deletion_cascade_disputes_echoing_candidates_but_not_independent_sharers() {
    let (_temp, directory) = initialized();
    super::super::permissions::set_permissions(&directory, 1, true, true, true, None, None)
        .unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    let echo = "the exact body that gets copied verbatim into a derivation";
    store.propose(topic("origin", echo), invocation()).unwrap();
    store
        .propose(topic("echoing-copy", echo), invocation())
        .unwrap();
    store
        .propose(
            topic("independent", "an unrelated fact entirely"),
            invocation(),
        )
        .unwrap();
    // The cascade must not touch the deleted record itself: confirming the
    // deletion is impossible, but the store must stay consistent.
    store.delete("origin").unwrap();
    let echoing = store.read("echoing-copy").unwrap().unwrap();
    assert_eq!(echoing.status, MemoryStatus::Disputed);
    assert!(
        echoing
            .status_note
            .as_deref()
            .is_some_and(|note| note.contains("derivation cascade")),
        "the note names the cause: {:?}",
        echoing.status_note
    );
    assert_eq!(
        store.read("independent").unwrap().unwrap().status,
        MemoryStatus::Candidate,
        "independent candidates are untouched"
    );
    let tombstone = store.current("origin").unwrap().unwrap();
    assert_eq!(tombstone.status, MemoryStatus::Tombstone);
}

#[test]
fn deletion_cascade_never_disputes_confirmed_echoes() {
    let (_temp, directory) = initialized();
    super::super::permissions::set_permissions(&directory, 1, true, true, true, None, None)
        .unwrap();
    let mut store = MemoryStore::open(&directory).unwrap();
    let echo = "a confirmed memory whose content matches exactly";
    store.write_user(topic("victim", echo), true, None).unwrap();
    store
        .write_user(topic("confirmed-echo", echo), true, None)
        .unwrap();
    store.delete("victim").unwrap();
    assert_eq!(
        store.read("confirmed-echo").unwrap().unwrap().status,
        MemoryStatus::Confirmed,
        "confirmed memories carry their own human confirmation and never cascade"
    );
}

#[test]
fn deletion_captures_shingles_and_scrubs_write_time_temporal_fields() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let content = "a long enough body to produce several shingles over sixty four bytes of normalized text at least";
    store
        .write_user(
            temporal_topic(
                "shingled",
                content,
                Some("neverexisted-but-carried-leniently-no"),
                Some("2020-01-01T00:00:00Z"),
                Some("2999-01-01T00:00:00Z"),
            ),
            true,
            None,
        )
        .unwrap_err();
    store
        .write_user(
            temporal_topic(
                "shingled",
                content,
                None,
                Some("2020-01-01T00:00:00Z"),
                Some("2999-01-01T00:00:00Z"),
            ),
            true,
            None,
        )
        .unwrap();
    store.delete("shingled").unwrap();
    // One store handle per process lifetime: query through the same handle.
    let shingle_count: i64 = store
        .connection
        .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        shingle_count > 0,
        "the tombstone transaction captures shingles"
    );
    // Hashes are 64 hex characters — content never enters the table.
    let hash: String = store
        .connection
        .query_row(
            "SELECT hash FROM memory_erasure_shingles LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(hash.len(), 64);
    let tombstone = store.current("shingled").unwrap().unwrap();
    assert!(tombstone.valid_from.is_none() && tombstone.valid_until.is_none());
    assert!(tombstone.supersedes.is_none());
}

/// Permanent shingles must never become permanent censorship of facts the
/// operator attests, and must never become permanent leakage either: the
/// coverage shelter is DYNAMIC — shingle rows stage in full at deletion and
/// never mutate, while scans-aside projections subtract whatever a
/// currently confirmed memory states. Static eviction and static
/// deletion-time filtering both proved unreversible: the tombstone no
/// longer carries the content needed to re-stage, so editing the covering
/// memory rather than deleting it re-opened the erased content forever.
#[test]
fn dynamic_coverage_shelters_attestation_and_follows_edits_in_both_directions() {
    let shingle_count = |store: &MemoryStore| -> i64 {
        store
            .connection
            .query_row("SELECT count(*) FROM memory_erasure_shingles", [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    let project = |store: &MemoryStore, text: &str| -> String {
        let shingles = crate::memory::invalidation::load_erasure_shingles_for_test(store);
        crate::memory::erasure::apply_redactions(
            text,
            &crate::memory::erasure::find_redaction_spans(text, &shingles),
        )
    };
    let shared = "use the aurora database for every service in this workspace because it scales horizontally across regions";
    let victim_text = format!("{shared}, and replication lag must stay under one second");
    let survivor_text = format!("{shared}, with automated failover across availability zones");

    // Deletion stages every window, covered or not: the rows are permanent
    // and complete, because coverage is a projection-time question now.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("victim", &victim_text), true, None)
        .unwrap();
    store
        .write_user(topic("survivor", &survivor_text), true, None)
        .unwrap();
    store.delete("victim").unwrap();
    let fully_staged = shingle_count(&store);
    assert!(fully_staged > 0, "shingles staged at deletion");
    // The survivor's attestation shelters its own text in the projection
    // even though every shingle is staged — the projection subtracts what
    // a live confirmed memory states.
    let victim_projection = project(&store, &victim_text);
    let survivor_projection = project(&store, &survivor_text);
    assert!(
        victim_projection.contains(crate::memory::erasure::REDACTION_MARKER),
        "the victim's copies redact through the active set: {victim_projection}"
    );
    assert_eq!(
        survivor_projection, survivor_text,
        "the survivor's attested text is never censored while it lives"
    );

    // THE MUTABLE-COVERAGE REGRESSION: editing the covering memory to
    // disjoint content must reactivate the erased windows — the sequence
    // static eviction and static filtering could never reverse, because
    // neither deletion nor re-attestation ever fires to re-stage anything.
    store
        .write_user(
            topic(
                "survivor",
                "orthogonal operations guidance with no shared prose at all here",
            ),
            false,
            Some(&store.read("survivor").unwrap().unwrap().updated_at),
        )
        .unwrap();
    assert_eq!(
        shingle_count(&store),
        fully_staged,
        "the rows never moved: reactivation is dynamic, not re-staging"
    );
    let reactivated = project(&store, &survivor_text);
    assert!(
        reactivated.contains(crate::memory::erasure::REDACTION_MARKER),
        "editing the cover away reactivates the erased windows: {reactivated}"
    );

    // Re-attestation shelters again, in the other direction: recreating the
    // fact as confirmed makes its own text safe to quote.
    store
        .write_user(topic("restated", &survivor_text), true, None)
        .unwrap();
    assert_eq!(
        shingle_count(&store),
        fully_staged,
        "attestation never mutates shingle rows either"
    );
    assert_eq!(
        project(&store, &survivor_text),
        survivor_text,
        "the re-attested fact is sheltered again"
    );
    // Victim-unique content never shelters: nothing live attests it.
    let victim_projection = project(&store, &victim_text);
    assert!(
        !victim_projection.contains("replication lag"),
        "victim-unique content redacts on every coverage state: {victim_projection}"
    );
    // Deleting the restated memory reactivates everything, same dynamic.
    store.delete("restated").unwrap();
    let after = project(&store, &survivor_text);
    assert!(
        after.contains(crate::memory::erasure::REDACTION_MARKER),
        "deleting the shelter reactivates the shared windows: {after}"
    );

    // Machine-authored candidates never shelter: exclusion lets an
    // overlapping proposal in, and unattested machine output must not
    // un-redact anything — only the operator's confirmation does.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("victim", &victim_text), true, None)
        .unwrap();
    store.delete("victim").unwrap();
    store
        .propose(topic("machine-echo", &survivor_text), invocation())
        .unwrap();
    let machine_projection = project(&store, &survivor_text);
    assert!(
        machine_projection.contains(crate::memory::erasure::REDACTION_MARKER),
        "a machine candidate shelters nothing: {machine_projection}"
    );
    let candidate = store.read("machine-echo").unwrap().unwrap();
    store
        .write_user(
            topic("machine-echo", &survivor_text),
            false,
            Some(&candidate.updated_at),
        )
        .unwrap();
    assert_eq!(
        project(&store, &survivor_text),
        survivor_text,
        "operator confirmation is the attestation that shelters"
    );
}

#[test]
fn history_at_resolves_point_in_time_revisions() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("evolving", "revision one body"), true, None)
        .unwrap();
    let first = store.read("evolving").unwrap().unwrap();
    let midway = store
        .write_user(
            topic("evolving", "revision two body"),
            false,
            Some(&first.updated_at),
        )
        .unwrap();
    assert_eq!(midway.revision, 2);
    // Before creation: nothing. At revision one's interval: the first body.
    assert!(
        store
            .history_at("evolving", "2000-01-01T00:00:00Z")
            .unwrap()
            .is_none()
    );
    let at_first = store
        .history_at("evolving", &first.updated_at)
        .unwrap()
        .unwrap();
    assert_eq!(at_first.revision, 1);
    assert_eq!(at_first.content, "revision one body");
    // At revision two's own timestamp the second body wins.
    let at_second = store
        .history_at("evolving", &midway.updated_at)
        .unwrap()
        .unwrap();
    assert_eq!(at_second.revision, 2);
    assert_eq!(at_second.content, "revision two body");
    // The tombstone is a point-in-time truth too.
    store.delete("evolving").unwrap();
    let tombstone = store.current("evolving").unwrap().unwrap();
    let at_end = store
        .history_at("evolving", &tombstone.updated_at)
        .unwrap()
        .unwrap();
    assert_eq!(at_end.status, MemoryStatus::Tombstone);
    // Erasure blanks pre-deletion version payloads BY DESIGN, so a
    // pre-deletion instant can no longer return the body — but it must not
    // error either: the revision existed, and the exact question this
    // feature answers is what memory claimed before a deletion. The answer
    // is the erased marker: revision identity and interval, no content.
    let erased = store
        .history_at("evolving", &first.updated_at)
        .unwrap()
        .expect("pre-deletion instants resolve after deletion, not error");
    assert_eq!(erased.revision, 1);
    assert!(
        erased.content.is_empty(),
        "erased revisions carry no content: {}",
        erased.content
    );
    assert!(
        erased
            .status_note
            .as_deref()
            .is_some_and(|note| note.contains("erased")),
        "the marker explains the erasure: {:?}",
        erased.status_note
    );
    // Non-timestamps never reach the query.
    assert!(store.history_at("evolving", "not a time").is_err());
}

fn scoped_topic(
    slug: &str,
    content: &str,
    scope: MemoryScope,
    scope_session: Option<&str>,
    scope_agent: Option<&str>,
) -> ManagedMemoryTopicWrite {
    let mut write = topic(slug, content);
    write.scope = scope;
    write.scope_session = scope_session.map(str::to_string);
    write.scope_agent = scope_agent.map(str::to_string);
    write
}

fn search_visible(
    store: &MemoryStore,
    query: &str,
    candidates: bool,
    visibility: ScopeVisibility,
) -> Vec<RecallHit> {
    store
        .search(
            query,
            RecallOptions {
                type_filter: None,
                limit: 8,
                visibility,
                user_memory_dir: None,
            },
            candidates,
        )
        .unwrap()
}

fn visibility(session: Option<&str>, agent: Option<&str>) -> ScopeVisibility {
    ScopeVisibility {
        session_id: session.map(str::to_string),
        agent: agent.map(str::to_string),
        unrestricted: false,
    }
}

#[test]
fn session_scoped_memory_is_visible_only_to_its_owning_session() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            scoped_topic(
                "session-secret",
                "zephyrine tokens configured",
                MemoryScope::Session,
                Some("session-alpha"),
                None,
            ),
            true,
            None,
        )
        .unwrap();
    store
        .write_user(
            topic("shared-fact", "zephyrine tokens documented"),
            true,
            None,
        )
        .unwrap();

    // The owning session sees both; any other session sees only the project fact.
    let own = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(Some("session-alpha"), None),
    );
    assert_eq!(own.len(), 2, "{own:?}");
    let other = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(Some("session-beta"), None),
    );
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].slug, "shared-fact");
    // An identityless caller (extraction, housekeeping) never sees it.
    let anonymous = search_visible(&store, "zephyrine", false, ScopeVisibility::anonymous());
    assert_eq!(anonymous.len(), 1);
    assert_eq!(anonymous[0].slug, "shared-fact");
    // Candidate review surfaces filter identically: hidden means hidden.
    let candidates = search_visible(
        &store,
        "zephyrine",
        true,
        visibility(Some("session-beta"), None),
    );
    assert_eq!(candidates.len(), 1);
}

#[test]
fn unbound_session_memory_is_fail_closed_invisible_and_operator_visible() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    // A pre-enforcement or mishandled record: session scope, no binding.
    // Validation refuses this shape on every write path now, so the test
    // crafts it exactly the way it exists in the wild: written bound, then
    // stripped in place — precisely what pre-enforcement data looks like.
    store
        .write_user(
            scoped_topic(
                "unbound",
                "zephyrine unbound secret",
                MemoryScope::Session,
                Some("session-alpha"),
                None,
            ),
            true,
            None,
        )
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE memory_records SET payload=json_remove(payload, '$.scope_session') WHERE slug='unbound'",
            [],
        )
        .unwrap();
    // Even a caller WITH a session identity cannot see it: the binding side
    // of the comparison is missing, and fail-closed is the erasure direction.
    let hits = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(Some("session-alpha"), None),
    );
    assert!(hits.is_empty(), "{hits:?}");
    // The operator surface still sees it — that is the remediation path.
    let operator = search_visible(&store, "zephyrine", false, ScopeVisibility::operator());
    assert_eq!(operator.len(), 1);
}

#[test]
fn agent_scoped_memory_matches_the_resolved_selector_only() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            scoped_topic(
                "reviewer-notes",
                "zephyrine review style",
                MemoryScope::Agent,
                None,
                Some("builtin:reviewer"),
            ),
            true,
            None,
        )
        .unwrap();
    let same_agent = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(None, Some("builtin:reviewer")),
    );
    assert_eq!(same_agent.len(), 1);
    let other_agent = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(None, Some("workspace:implementer")),
    );
    assert!(other_agent.is_empty());
    let no_agent = search_visible(
        &store,
        "zephyrine",
        false,
        visibility(Some("session-alpha"), None),
    );
    assert!(no_agent.is_empty());
}

#[test]
fn scope_change_away_clears_stale_bindings() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(
            scoped_topic(
                "narrowed",
                "zephyrine narrowing",
                MemoryScope::Session,
                Some("session-alpha"),
                None,
            ),
            true,
            None,
        )
        .unwrap();
    // Widening back to project scope drops the session binding rather than
    // letting a project-scoped record carry one it no longer means.
    let current = store.read("narrowed").unwrap().unwrap();
    let mut widened = topic("narrowed", "zephyrine narrowing");
    widened.scope = MemoryScope::Project;
    store
        .write_user(widened, false, Some(&current.updated_at))
        .unwrap();
    let record = store.read("narrowed").unwrap().unwrap();
    assert_eq!(record.scope, MemoryScope::Project);
    assert_eq!(record.scope_session, None, "stale binding must be cleared");
    // And the record is now visible to everyone, as project scope means.
    let hits = search_visible(&store, "zephyrine", false, ScopeVisibility::anonymous());
    assert_eq!(hits.len(), 1);
}

#[test]
fn scope_narrowing_removes_the_record_from_other_sessions_recall() {
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    store
        .write_user(topic("narrowing", "zephyrine narrowing target"), true, None)
        .unwrap();
    assert_eq!(
        search_visible(
            &store,
            "zephyrine",
            false,
            visibility(Some("session-beta"), None)
        )
        .len(),
        1
    );
    // The operator narrows it to one session: every other session loses it.
    let current = store.read("narrowing").unwrap().unwrap();
    let mut narrowed = topic("narrowing", "zephyrine narrowing target");
    narrowed.scope = MemoryScope::Session;
    narrowed.scope_session = Some("session-alpha".to_string());
    store
        .write_user(narrowed, false, Some(&current.updated_at))
        .unwrap();
    assert!(
        search_visible(
            &store,
            "zephyrine",
            false,
            visibility(Some("session-beta"), None)
        )
        .is_empty()
    );
    assert_eq!(
        search_visible(
            &store,
            "zephyrine",
            false,
            visibility(Some("session-alpha"), None)
        )
        .len(),
        1
    );
}

#[test]
fn binding_only_rewrite_is_never_a_silent_noop() {
    // Regression: same_topic compared neither binding, so the operator's
    // documented remediation for an unbound, fail-closed-invisible record —
    // filling in its binding — collapsed into the no-op fast path, reported
    // success, and stored nothing. The record stayed invisible forever.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let mut write = topic("session-bound", "zephyr binding detail");
    write.scope = MemoryScope::Session;
    write.scope_session = Some("session-alpha".into());
    store.write_user(write.clone(), true, None).unwrap();
    let before = store.read("session-bound").unwrap().unwrap();
    let revision_before = before.revision;
    let expected_updated_at = before.updated_at.clone();

    // Simulate the pre-enforcement unbound record: same everything, binding
    // stripped in place. The remediation write changes ONLY the binding.
    store
        .connection
        .execute(
            "UPDATE memory_records SET payload=json_remove(payload, '$.scope_session') WHERE slug='session-bound'",
            [],
        )
        .unwrap();
    assert_eq!(
        store.read("session-bound").unwrap().unwrap().scope_session,
        None
    );
    store
        .write_user(write, false, Some(&expected_updated_at))
        .unwrap();
    let record = store.read("session-bound").unwrap().unwrap();
    assert_eq!(
        record.scope_session.as_deref(),
        Some("session-alpha"),
        "the binding-only write must land"
    );
    assert!(
        record.revision > revision_before,
        "a binding change is a real revision, never a silent no-op"
    );
}

#[test]
fn narrow_scope_writes_without_bindings_are_refused() {
    // A bound scope with no binding is born invisible to every session —
    // writing it is never what any surface means, so the shared validation
    // refuses it on every path.
    let (_temp, directory) = initialized();
    let mut store = MemoryStore::open(&directory).unwrap();
    let mut write = topic("unbound-session", "zephyr invisible detail");
    write.scope = MemoryScope::Session;
    write.scope_session = None;
    assert!(
        store.write_user(write.clone(), true, None).is_err(),
        "session scope without a binding is refused"
    );
    write.scope_session = Some("   ".into());
    assert!(
        store.write_user(write.clone(), true, None).is_err(),
        "whitespace-only bindings are nonsense identities and equally refused"
    );
    write.scope = MemoryScope::Agent;
    write.scope_session = None;
    write.scope_agent = None;
    assert!(store.write_user(write, true, None).is_err());
    assert!(store.read("unbound-session").unwrap().is_none());
}

#[test]
fn empty_bindings_never_match_empty_caller_identity() {
    // Regression: an empty-string binding compared equal to an empty-string
    // caller identity — a nonsense identity pair granting visibility. The
    // visibility predicate closes both sides.
    let visibility = ScopeVisibility {
        session_id: Some(String::new()),
        agent: Some(String::new()),
        unrestricted: false,
    };
    assert!(
        !visibility.permits(MemoryScope::Session, Some(""), Some("agent:x")),
        "empty binding never matches an empty caller identity"
    );
    assert!(
        !visibility.permits(MemoryScope::Agent, Some("session:x"), Some("   ")),
        "whitespace bindings never match either"
    );
    let real = ScopeVisibility {
        session_id: Some("session-real".to_string()),
        agent: None,
        unrestricted: false,
    };
    assert!(
        real.permits(MemoryScope::Session, Some("session-real"), None),
        "control: a genuine binding still matches its own identity"
    );
}
