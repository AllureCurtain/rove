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
    assert!(
        fixture2
            .with_memory(|memory| memory.retire_procedure_candidate("build.fix-clippy"))
            .unwrap()
    );
    let error = fixture2
        .with_memory(|memory| {
            memory.promote_procedure_candidate("build.fix-clippy", &fixture2.workspace.root)
        })
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}
