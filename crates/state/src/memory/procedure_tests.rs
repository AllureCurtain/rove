//! Skill-extraction regression tests: corroboration-gated admission, replay
//! idempotence, deletion cascade, promotion file authority and divergence.

use super::*;
use crate::memory::permissions;
use crate::memory::store::{MemoryStore, migrate_memory};
use crate::state::store::StateStore;
use rove_core::history::HistoryItem;
use rove_foundation::types::{JobId, SessionId};
use rove_models::Message;

struct Fixture {
    _temp: tempfile::TempDir,
    workspace: rove_foundation::root::Workspace,
    store: StateStore,
    memory_directory: std::path::PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::TempDir::new().unwrap();
        let workspace = rove_foundation::root::Workspace::open_folder(temp.path()).unwrap();
        let store = StateStore::new(&workspace.state_dir);
        let memory_directory = workspace.state_dir.join("memory");
        migrate_memory(&memory_directory, true).unwrap();
        Self {
            _temp: temp,
            workspace,
            store,
            memory_directory,
        }
    }

    fn grant_extraction(&self) {
        permissions::set_permissions(
            &self.memory_directory,
            0,
            false,
            false,
            true,
            None,
            Some(true),
        )
        .unwrap();
    }

    fn index(&self) -> crate::state::index::StateIndex {
        crate::state::index::StateIndex::new(&self.workspace.state_dir)
    }

    fn memory(&self) -> MemoryStore {
        MemoryStore::open(&self.memory_directory).unwrap()
    }

    fn with_memory<R>(&self, f: impl FnOnce(&mut MemoryStore) -> R) -> R {
        let mut memory = MemoryStore::open(&self.memory_directory).unwrap();
        f(&mut memory)
    }

    /// One terminal run in a FRESH session whose transcript carries the
    /// given user message — verbatim evidence fragments must copy it.
    fn run_in_session(
        &self,
        session_text: &str,
    ) -> (SessionId, crate::memory::extraction::ExtractionScanReport) {
        let session = SessionId::new();
        let run = self
            .store
            .start_run(session, JobId::new(), rove_foundation::types::RunId::new())
            .unwrap();
        run.trace_writer
            .append_history(&HistoryItem::Message(Message::user(session_text)))
            .unwrap();
        self.store
            .index
            .record_report(
                run.run_id,
                &run.run_dir.join("report.json"),
                "success",
                "final",
            )
            .unwrap();
        let report = self.memory().scan_for_extraction(&self.index()).unwrap();
        (session, report)
    }

    fn pass(
        &self,
        model: &mut dyn FnMut(
            &crate::memory::extraction::ExtractionPrompt,
        ) -> std::io::Result<String>,
    ) -> crate::memory::extraction::ExtractionPassReport {
        crate::memory::extraction::extraction_pass(
            &self.memory_directory,
            &self.workspace,
            &self.index(),
            model,
        )
        .unwrap()
    }
}

const WORKFLOW_TEXT: &str = "whenever the clippy lint fails, first read the lint output completely, then fix the smallest scope possible, and always rerun cargo clippy before declaring the work done";
const PROCEDURE_BODY: &str = "## Steps\n\n1. Read the lint output completely.\n2. Fix the smallest scope possible.\n3. Rerun cargo clippy and confirm zero warnings.\n\n## Verification\n\nThe lint exits clean.";

fn procedure_output(fragment: &str, source_ref: &str) -> String {
    format!(
        r#"{{"candidates": [], "procedures": [{{
            "slug": "build.fix-clippy",
            "title": "Fix clippy lints minimally",
            "summary": "Read, fix small, re-verify.",
            "body": {},
            "mode": "remediate",
            "risk_level": "low",
            "evidence": [{{"source_ref": {:?}, "fragment": {:?}}}]
        }}]}}"#,
        serde_json::to_string(PROCEDURE_BODY).unwrap(),
        source_ref,
        fragment
    )
}

/// Drive one extraction pass whose model emits the procedure observation
/// with evidence quoting the first transcript message verbatim.
fn admit_one_pass(fixture: &Fixture) -> crate::memory::extraction::ExtractionPassReport {
    let mut model =
        |prompt: &crate::memory::extraction::ExtractionPrompt| -> std::io::Result<String> {
            let message = prompt.transcript.first().expect("one transcript message");
            // A fragment long enough to be distinctive, verbatim.
            let fragment: String = message.text.chars().take(48).collect();
            Ok(procedure_output(&fragment, &message.source_ref))
        };
    fixture.pass(&mut model)
}

#[test]
fn single_session_observation_never_ripens() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    // Two runs in the SAME session both distill the procedure: session
    // corroboration, not run corroboration, is the bar.
    let session = SessionId::new();
    for _ in 0..2 {
        let run = fixture
            .store
            .start_run(session, JobId::new(), rove_foundation::types::RunId::new())
            .unwrap();
        run.trace_writer
            .append_history(&HistoryItem::Message(Message::user(WORKFLOW_TEXT)))
            .unwrap();
        fixture
            .store
            .index
            .record_report(
                run.run_id,
                &run.run_dir.join("report.json"),
                "success",
                "final",
            )
            .unwrap();
    }
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    let mut passes = 0;
    loop {
        let report = admit_one_pass(&fixture);
        passes += 1;
        if report.remaining == 0 || passes > 8 {
            break;
        }
    }
    let candidates = fixture.memory().list_procedure_candidates().unwrap();
    assert_eq!(candidates.len(), 1, "one slug, one row: {candidates:?}");
    let row = &candidates[0];
    assert_eq!(
        row.status,
        ProcedureCandidateStatus::Observation,
        "one session can never corroborate itself"
    );
    assert_eq!(row.contributing_sessions.len(), 1);
    assert!(
        row.evidence.len() >= 2,
        "both runs' evidence merged: {:?}",
        row.evidence
    );
}

#[test]
fn cross_session_corroboration_ripens_exactly_once() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    let first = admit_one_pass(&fixture);
    assert_eq!(first.procedures_observed, 1, "first sighting observes");
    assert_eq!(first.procedures_ripened, 0);
    // A second session distilling the same slug ripens the row.
    fixture.run_in_session(WORKFLOW_TEXT);
    let second = admit_one_pass(&fixture);
    assert_eq!(
        second.procedures_ripened, 1,
        "cross-session corroboration ripens"
    );
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .expect("the row exists");
    assert_eq!(row.status, ProcedureCandidateStatus::Candidate);
    assert_eq!(row.contributing_sessions.len(), 2);
    // A third session corroborates further without changing the status.
    fixture.run_in_session(WORKFLOW_TEXT);
    let third = admit_one_pass(&fixture);
    assert_eq!(third.procedures_corroborated, 1);
    assert_eq!(third.procedures_ripened, 0, "ripening is a one-time edge");
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(row.contributing_sessions.len(), 3);
}

#[test]
fn replayed_admission_is_a_true_noop() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(&fixture);
    let before = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    // Re-admit the byte-identical observation directly, simulating a worker
    // replay of the same job: nothing may change.
    let replay = fixture.with_memory(|memory| {
        memory
            .admit_procedure_observation(ProcedureObservationInput {
                session_id: &before.contributing_sessions[0],
                slug: "build.fix-clippy",
                title: "Fix clippy lints minimally",
                summary: "Read, fix small, re-verify.",
                body: PROCEDURE_BODY,
                mode: ProcedureMode::Remediate,
                risk_level: ProcedureRiskLevel::Low,
                evidence: before.evidence.clone(),
            })
            .unwrap()
    });
    assert_eq!(replay, ProcedureAdmission::Skipped, "replay admits nothing");
    let after = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(before.revision, after.revision, "no revision inflation");
    assert_eq!(before.updated_at, after.updated_at);
}

#[test]
fn unverifiable_and_identity_less_observations_skip() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    // A fragment the transcript never said: verbatim verification refuses.
    let mut forging =
        |prompt: &crate::memory::extraction::ExtractionPrompt| -> std::io::Result<String> {
            let message = prompt.transcript.first().unwrap();
            Ok(procedure_output(
                "the operator definitely said this exact sentence",
                &message.source_ref,
            ))
        };
    let report = fixture.pass(&mut forging);
    assert_eq!(report.procedures_observed, 0);
    assert_eq!(
        report.procedures_skipped, 1,
        "fabricated evidence never attests"
    );
    // An identity outside the slug alphabet is no procedure at all — a
    // fresh run, because the forging pass consumed the first one's job.
    fixture.run_in_session(WORKFLOW_TEXT);
    let mut bad_slug =
        |prompt: &crate::memory::extraction::ExtractionPrompt| -> std::io::Result<String> {
            let message = prompt.transcript.first().unwrap();
            let fragment: String = message.text.chars().take(48).collect();
            let output = procedure_output(&fragment, &message.source_ref)
                .replace("build.fix-clippy", "Build/Fix Clippy!");
            Ok(output)
        };
    let report = fixture.pass(&mut bad_slug);
    assert_eq!(report.procedures_skipped, 1);
    assert!(
        fixture
            .memory()
            .list_procedure_candidates()
            .unwrap()
            .is_empty()
    );
    // Slug normalization folds case and whitespace so the model cannot
    // corroborate against itself through typography.
    assert_eq!(
        normalize_procedure_slug("Build.Fix Clippy").as_deref(),
        Some("build.fix-clippy")
    );
    assert!(normalize_procedure_slug("a/b").is_none());
    assert!(normalize_procedure_slug("").is_none());
}

#[test]
fn deletion_exclusions_and_cascade_reach_procedure_candidates() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    // A memory the transcript procedure body echoes exactly.
    let memory_content = PROCEDURE_BODY.to_string();
    fixture.with_memory(|memory| {
        use crate::memory::durable::{MemoryScope, MemoryType};
        use crate::memory::management::ManagedMemoryTopicWrite;
        memory
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "the-method".into(),
                    title: "method".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.9,
                    description: String::new(),
                    content: memory_content,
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
    });
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(&fixture);
    assert_eq!(
        fixture.memory().list_procedure_candidates().unwrap().len(),
        1,
        "admitted while the memory lives"
    );
    // Delete the memory: the shingle cascade retires the candidate whose
    // body carries it, inside the deleting transaction.
    fixture.with_memory(|memory| {
        assert!(memory.delete("the-method").unwrap());
    });
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(
        row.status,
        ProcedureCandidateStatus::Retired,
        "the cascade retires carriers of erased memory"
    );
    assert!(
        row.status_note
            .as_deref()
            .is_some_and(|note| note.contains("the-method")),
        "the note names the cause: {:?}",
        row.status_note
    );
    // And the row stops learning: further observations skip terminally.
    fixture.run_in_session(WORKFLOW_TEXT);
    let report = admit_one_pass(&fixture);
    assert_eq!(report.procedures_observed, 0);
    assert_eq!(report.procedures_corroborated, 0);
}

#[test]
fn revocation_blocks_admission_inside_the_transaction() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    // Revoke after the scan: admission re-validates inside the commit
    // transaction, so the pending job's output cannot land.
    fixture.with_memory(|memory| {
        let revision = memory.permissions().unwrap().revision;
        memory
            .set_permissions(revision, false, false, false, None, Some(false))
            .unwrap();
    });
    // Revocation cancels uncommitted extraction jobs outright, so the pass
    // may not even run the model — either way nothing admits.
    let report = admit_one_pass(&fixture);
    assert_eq!(report.procedures_observed, 0);
    assert!(
        fixture
            .memory()
            .list_procedure_candidates()
            .unwrap()
            .is_empty()
    );
}

fn ripened_candidate(fixture: &Fixture) {
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(fixture);
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(fixture);
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(row.status, ProcedureCandidateStatus::Candidate);
}

#[test]
fn promotion_writes_a_trusted_document_and_closes_the_lifecycle() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    let promotion = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    assert!(!promotion.already_promoted);
    assert_eq!(promotion.path, "procedures/build.fix-clippy.md");
    let path = fixture.workspace.root.join(&promotion.path);
    let text = std::fs::read_to_string(&path).unwrap();
    // The document parses under workspace-root trust — the location confers
    // it, nothing in the file does — and carries what the operator reviewed.
    let document = rove_agents::procedure::document::ProcedureDocument::parse(
        &text,
        rove_agents::procedure::trust::ProcedureOrigin::WorkspaceRoot,
        &promotion.path,
    )
    .expect("the rendered document parses as a procedure");
    assert_eq!(document.metadata.id, "build.fix-clippy");
    assert!(
        document.is_selectable(),
        "workspace-root trust is selectable"
    );
    assert!(text.contains("## Steps"), "the distilled body is verbatim");
    assert!(
        text.contains("<!--\n"),
        "the evidence appendix rides in a comment"
    );
    assert!(text.contains("Contributing sessions (2)"), "{text}");
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(row.status, ProcedureCandidateStatus::Promoted);
    assert_eq!(
        row.promoted_path.as_deref(),
        Some("procedures/build.fix-clippy.md")
    );
    // Terminal: further observations skip, further promotion is idempotent.
    fixture.run_in_session(WORKFLOW_TEXT);
    let report = admit_one_pass(&fixture);
    assert_eq!(report.procedures_corroborated, 0);
    let again = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    assert!(again.already_promoted, "re-promotion converges");
}

#[test]
fn promotion_refuses_to_clobber_a_diverged_file() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    // Operator-authored content already lives at the target path.
    let directory = fixture.workspace.root.join("procedures");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("build.fix-clippy.md"),
        "---\nschema_version: 1\nid: build.fix-clippy\nversion: 1.0.0\nstatus: active\ntitle: Hand written\nmode: remediate\nrisk_level: low\n---\n\nOperator's own method.\n",
    )
    .unwrap();
    let error = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(
        error.to_string().contains("file authority"),
        "the refusal names the doctrine: {error}"
    );
    // The operator's file is untouched and the row stays a candidate.
    let text = std::fs::read_to_string(directory.join("build.fix-clippy.md")).unwrap();
    assert!(text.contains("Operator's own method."));
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(row.status, ProcedureCandidateStatus::Candidate);
}

#[test]
fn post_promotion_operator_edits_are_never_reverted() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    let edited = std::fs::read_to_string(&path)
        .unwrap()
        .replace("## Steps", "## Steps (operator revised)");
    std::fs::write(&path, edited).unwrap();
    let error = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(error.to_string().contains("diverged"), "{error}");
}

#[test]
fn observation_promotion_is_informed_operator_discretion() {
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(&fixture);
    let row = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(row.status, ProcedureCandidateStatus::Observation);
    // Corroboration gates machine visibility, never operator judgment: the
    // operator who reads the corroboration count of one and still promotes
    // is making exactly the informed decision the surface presents.
    let promotion = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    assert!(!promotion.already_promoted);
    // And retirement is the other terminal adjudication.
    let fixture2 = Fixture::new();
    fixture2.grant_extraction();
    fixture2
        .memory()
        .scan_for_extraction(&fixture2.index())
        .unwrap();
    fixture2.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(&fixture2);
    let retirement = fixture2
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.fix-clippy", &fixture2.workspace.root)
        })
        .unwrap();
    assert_eq!(retirement.outcome, ProcedureRetirementOutcome::Retired);
    let error = fixture2
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture2.workspace.root)
        })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}

/// Write then delete one confirmed memory whose content the procedure body
/// quotes, returning when the deletion committed.
fn write_and_delete_method_memory(fixture: &Fixture, content: &str) {
    fixture.with_memory(|memory| {
        use crate::memory::durable::{MemoryScope, MemoryType};
        use crate::memory::management::ManagedMemoryTopicWrite;
        memory
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "the-method".into(),
                    title: "method".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.9,
                    description: String::new(),
                    content: content.to_string(),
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
        assert!(memory.delete("the-method").unwrap());
    });
}

#[test]
fn deletion_before_extraction_blocks_erased_echoes_at_admission() {
    // Regression for the ordering the cascade cannot reach: the memory is
    // deleted BEFORE the extraction job runs, so no candidate row exists at
    // deletion time. Admission itself must refuse a body or summary carrying
    // the erased memory's verbatim spans, or the erased content distills
    // into an admissible — eventually promotable — row with no gate ever
    // noticing.
    let fixture = Fixture::new();
    fixture.grant_extraction();
    write_and_delete_method_memory(&fixture, PROCEDURE_BODY);
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    let report = admit_one_pass(&fixture);
    assert_eq!(report.procedures_observed, 0);
    assert_eq!(
        report.procedures_skipped, 1,
        "a body quoting erased memory never admits"
    );
    assert!(
        fixture
            .memory()
            .list_procedure_candidates()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn live_confirmed_coverage_shelters_admission_but_candidates_never_do() {
    // The admission-time echo check uses the coverage-sheltered active set:
    // spans a LIVE confirmed memory re-states are not erased, so distilling
    // them is legitimate. Machine-proposed candidates attest nothing and
    // never shelter.
    let fixture = Fixture::new();
    fixture.grant_extraction();
    // Delete the method memory, then re-attest overlapping content as a
    // confirmed restatement — coverage shelters the admission. The exact
    // byte-identical text can never re-enter (the exclusion refuses it by
    // design), so the restatement carries the same spans inside different
    // framing, exactly how an operator re-states a fact in practice.
    write_and_delete_method_memory(&fixture, &format!("first wording. {PROCEDURE_BODY}"));
    fixture.with_memory(|memory| {
        use crate::memory::durable::{MemoryScope, MemoryType};
        use crate::memory::management::ManagedMemoryTopicWrite;
        memory
            .write_user(
                ManagedMemoryTopicWrite {
                    slug: "the-method-restated".into(),
                    title: "method".into(),
                    memory_type: MemoryType::Project,
                    scope: MemoryScope::Project,
                    confidence: 0.9,
                    description: String::new(),
                    content: format!("restated differently. {PROCEDURE_BODY}"),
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
    });
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    let report = admit_one_pass(&fixture);
    assert_eq!(
        report.procedures_observed, 1,
        "live attested content is legitimate to distill"
    );

    // The same shape with only a machine-proposed candidate instead: the
    // unattested machine output shelters nothing.
    let fixture2 = Fixture::new();
    fixture2.grant_extraction();
    write_and_delete_method_memory(&fixture2, &format!("first wording. {PROCEDURE_BODY}"));
    fixture2.with_memory(|memory| {
        memory
            .propose(
                crate::memory::management::ManagedMemoryTopicWrite {
                    slug: "machine-echo".into(),
                    title: "m".into(),
                    memory_type: crate::memory::durable::MemoryType::Project,
                    scope: crate::memory::durable::MemoryScope::Project,
                    confidence: 0.5,
                    description: String::new(),
                    content: format!("machine framing. {PROCEDURE_BODY}"),
                    supersedes: None,
                    valid_from: None,
                    valid_until: None,
                    scope_session: None,
                    scope_agent: None,
                },
                format!("tool_call:{}", rove_foundation::types::CallId::new()),
            )
            .unwrap();
    });
    fixture2
        .memory()
        .scan_for_extraction(&fixture2.index())
        .unwrap();
    fixture2.run_in_session(WORKFLOW_TEXT);
    let report = admit_one_pass(&fixture2);
    assert_eq!(
        report.procedures_observed, 0,
        "a machine candidate never un-erases anything"
    );
}

#[cfg(unix)]
#[test]
fn promotion_refuses_a_symlinked_target_file() {
    // Regression: the divergence check reads through a dangling symlink as
    // NotFound while fs::write follows it, so a planted link made promotion
    // write outside the workspace entirely.
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    let outside = fixture.workspace.root.with_file_name("outside-victim.txt");
    let directory = fixture.workspace.root.join("procedures");
    std::fs::create_dir_all(&directory).unwrap();
    std::os::unix::fs::symlink(&outside, directory.join("build.fix-clippy.md")).unwrap();
    let error = fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap_err();
    assert_eq!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied,
        "a symlinked target refuses: {error}"
    );
    assert!(!outside.exists(), "nothing ever writes through the link");
    let _ = std::fs::remove_file(&outside);
}

#[test]
fn adversarial_titles_never_reach_the_document_and_valid_ones_round_trip() {
    // The promoted document's frontmatter normalizes \r to line feeds before
    // splitting, so a lone \r is a metadata-injection channel no line-count
    // check sees; quotes and backslashes round-trip corruptly through the
    // restricted unquoting; leading YAML-subset indicators break the grammar.
    // Admission rejects every shape, and valid titles — including ones
    // starting with indicator characters — render documents that parse with
    // the exact original title.
    for bad in [
        "innocent title\rvalid_until: 2020-01-01",
        "title with\ta tab",
        "title with a \"quote\"",
        "title with a \\backslash",
        " leading space",
        "trailing space ",
        &"x".repeat(201),
    ] {
        assert!(
            !is_valid_procedure_title(bad),
            "rejected: {}",
            &bad[..bad.len().min(40)]
        );
    }
    for good in [
        "Fix clippy lints minimally",
        "&anchor-looking title",
        "*alias-looking title",
        "[bracketed title",
        "!tagged title",
        "title: with a colon",
        &"x".repeat(200),
    ] {
        assert!(is_valid_procedure_title(good), "accepted: {good}");
    }
    // End to end: an indicator-leading title renders a document the catalog
    // parses with the exact original metadata.
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    let mut model =
        |prompt: &crate::memory::extraction::ExtractionPrompt| -> std::io::Result<String> {
            let message = prompt.transcript.first().unwrap();
            let fragment: String = message.text.chars().take(48).collect();
            Ok(procedure_output(&fragment, &message.source_ref)
                .replace("Fix clippy lints minimally", "&start with an ampersand"))
        };
    fixture.pass(&mut model);
    fixture.run_in_session(WORKFLOW_TEXT);
    let mut model2 =
        |prompt: &crate::memory::extraction::ExtractionPrompt| -> std::io::Result<String> {
            let message = prompt.transcript.first().unwrap();
            let fragment: String = message.text.chars().take(48).collect();
            Ok(procedure_output(&fragment, &message.source_ref)
                .replace("Fix clippy lints minimally", "&start with an ampersand"))
        };
    let report = fixture.pass(&mut model2);
    assert_eq!(report.procedures_ripened, 1);
    fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    let text = std::fs::read_to_string(
        fixture
            .workspace
            .root
            .join("procedures/build.fix-clippy.md"),
    )
    .unwrap();
    let document = rove_agents::procedure::document::ProcedureDocument::parse(
        &text,
        rove_agents::procedure::trust::ProcedureOrigin::WorkspaceRoot,
        "procedures/build.fix-clippy.md",
    )
    .expect("an indicator-leading title still parses");
    assert_eq!(document.metadata.title, "&start with an ampersand");
}

#[test]
fn retirement_withdraws_machine_published_files_and_spares_operator_content() {
    // A promoted file whose bytes are still the machine distillation —
    // including the crash-interrupted promotion whose row never flipped — is
    // machine content the retirement must withdraw, or the operator's
    // adjudication cannot reach what the machine published. A diverged file
    // is operator-owned and survives untouched; a missing file retires
    // cleanly, un-sticking the row.
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    fixture
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    assert!(path.exists());
    let retirement = fixture
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        })
        .unwrap();
    assert_eq!(retirement.outcome, ProcedureRetirementOutcome::Retired);
    assert!(
        retirement.file_withdrawn,
        "the byte-identical machine file is withdrawn with the retirement"
    );
    assert!(!path.exists());

    // Diverged operator content survives the retirement untouched.
    let fixture2 = Fixture::new();
    ripened_candidate(&fixture2);
    fixture2
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture2.workspace.root)
        })
        .unwrap();
    let path2 = fixture2
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    let edited = std::fs::read_to_string(&path2)
        .unwrap()
        .replace("## Steps", "## Steps (operator revised)");
    std::fs::write(&path2, &edited).unwrap();
    let retirement = fixture2
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.fix-clippy", &fixture2.workspace.root)
        })
        .unwrap();
    assert_eq!(retirement.outcome, ProcedureRetirementOutcome::Retired);
    assert!(
        !retirement.file_withdrawn,
        "operator-authored bytes are never unlinked"
    );
    assert_eq!(std::fs::read_to_string(&path2).unwrap(), edited);

    // The crash-interrupted shape — file present, row still a candidate —
    // retires and withdraws identically, and a repeated retirement of the
    // retired row is the convergence path for a crash between flip and
    // unlink.
    let fixture3 = Fixture::new();
    ripened_candidate(&fixture3);
    fixture3
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture3.workspace.root)
        })
        .unwrap();
    fixture3.with_memory(|memory| {
        memory
            .connection
            .execute(
                "UPDATE memory_procedure_candidates SET status='candidate' WHERE slug='build.fix-clippy'",
                [],
            )
            .unwrap();
    });
    let retirement = fixture3
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.fix-clippy", &fixture3.workspace.root)
        })
        .unwrap();
    assert_eq!(retirement.outcome, ProcedureRetirementOutcome::Retired);
    assert!(retirement.file_withdrawn);
    let again = fixture3
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.fix-clippy", &fixture3.workspace.root)
        })
        .unwrap();
    assert_eq!(again.outcome, ProcedureRetirementOutcome::AlreadyRetired);
    // Missing rows and files report exactly what they are.
    let missing = fixture3
        .with_memory(|memory| {
            memory.retire_procedure_candidate("build.nonexistent", &fixture3.workspace.root)
        })
        .unwrap();
    assert_eq!(missing.outcome, ProcedureRetirementOutcome::Missing);
}

#[test]
fn cap_saturated_replay_is_still_a_true_noop() {
    // Regression: past the evidence cap, a merge could churn inputs while
    // converging to the byte-identical row — revision inflation on nothing.
    // The no-op comparison is the whole effective state, not whether this
    // admission merged anything.
    let fixture = Fixture::new();
    fixture.grant_extraction();
    fixture
        .memory()
        .scan_for_extraction(&fixture.index())
        .unwrap();
    fixture.run_in_session(WORKFLOW_TEXT);
    admit_one_pass(&fixture);
    let before = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    // Ten identical replays: no movement at all.
    for _ in 0..10 {
        let outcome = fixture.with_memory(|memory| {
            memory
                .admit_procedure_observation(ProcedureObservationInput {
                    session_id: &before.contributing_sessions[0],
                    slug: "build.fix-clippy",
                    title: "Fix clippy lints minimally",
                    summary: "Read, fix small, re-verify.",
                    body: PROCEDURE_BODY,
                    mode: ProcedureMode::Remediate,
                    risk_level: ProcedureRiskLevel::Low,
                    evidence: before.evidence.clone(),
                })
                .unwrap()
        });
        assert_eq!(outcome, ProcedureAdmission::Skipped);
    }
    let after = fixture
        .memory()
        .read_procedure_candidate("build.fix-clippy")
        .unwrap()
        .unwrap();
    assert_eq!(before.revision, after.revision);
    assert_eq!(before.updated_at, after.updated_at);
}

#[test]
fn binary_operator_edits_survive_publication_and_retirement() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = [0xff, 0xfe, 0, 42];
    std::fs::write(&path, bytes).unwrap();
    assert!(
        fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    let result = fixture
        .memory()
        .retire_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        .unwrap();
    assert!(!result.file_withdrawn);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn even_identical_hardlinks_are_never_published_or_retired() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    fixture
        .memory()
        .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        .unwrap();
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    let other = fixture.workspace.root.join("operator-copy.md");
    std::fs::hard_link(&path, &other).unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(
        fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .is_err()
    );
    assert!(
        fixture
            .memory()
            .retire_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .is_err()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(std::fs::read(&other).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn fifo_procedure_target_is_refused_without_opening_it() {
    use std::os::unix::ffi::OsStrExt;
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the CString remains alive and mkfifo does not retain its pointer.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    assert!(
        fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .is_err()
    );
}

#[test]
fn exact_legacy_publications_support_retry_and_retirement() {
    for interrupted in [false, true] {
        let fixture = Fixture::new();
        ripened_candidate(&fixture);
        fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .unwrap();
        let path = fixture
            .workspace
            .root
            .join("procedures/build.fix-clippy.md");
        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.contains("intents: [build, clippy, fix]\n"));
        let legacy = current.replace("intents: [build, clippy, fix]\n", "");
        std::fs::write(&path, &legacy).unwrap();
        if interrupted {
            fixture.memory().connection.execute(
                "UPDATE memory_procedure_candidates SET status='candidate', promoted_path=NULL WHERE slug='build.fix-clippy'", [],
            ).unwrap();
        }
        let retry = fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .unwrap();
        assert_eq!(retry.already_promoted, !interrupted);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
        assert!(
            fixture
                .memory()
                .retire_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
                .unwrap()
                .file_withdrawn
        );
        assert!(!path.exists());
    }
}

#[test]
fn operator_routing_edits_are_not_mistaken_for_legacy_publications() {
    let fixture = Fixture::new();
    ripened_candidate(&fixture);
    fixture
        .memory()
        .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
        .unwrap();
    let path = fixture
        .workspace
        .root
        .join("procedures/build.fix-clippy.md");
    let edited = std::fs::read_to_string(&path)
        .unwrap()
        .replace("intents: [build, clippy, fix]", "intents: [release]");
    std::fs::write(&path, &edited).unwrap();
    assert!(
        fixture
            .memory()
            .promote_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .is_err()
    );
    assert!(
        !fixture
            .memory()
            .retire_procedure_candidate("build.fix-clippy", &fixture.workspace.root)
            .unwrap()
            .file_withdrawn
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
}
