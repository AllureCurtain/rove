//! Skill extraction: machine-distilled procedure candidates with cross-run
//! corroboration, operator promotion to file authority.
//!
//! A procedure is a method, not a fact — so these rows never enter recall,
//! search, FTS or the memory catalog, and nothing in the memory pipeline
//! treats them as facts. They live in the memory store because they are
//! machine-written state needing transactions, verified evidence links and a
//! lifecycle, which is exactly the SQLite-authority case; the *promoted*
//! procedure is a file in a trusted location, where file authority takes
//! over and Git versions it from then on.
//!
//! The lifecycle encodes the corroboration doctrine structurally:
//!
//! - model output lands as an `observation`, never a candidate: one run's
//!   transcript can attest that a sequence happened once, never that it is
//!   a reusable method;
//! - observations with the same normalized slug merge inside the admission
//!   transaction, accumulating evidence and distinct contributing sessions;
//! - at evidence spanning at least two distinct sessions the row ripens to
//!   `candidate` — a single-session "procedure" can never ripen, which is
//!   the corroboration requirement enforced structurally rather than left
//!   to confirmation-time discipline;
//! - `promoted` is the operator act of publishing: the rendered document is
//!   written into the workspace procedure root, where its location confers
//!   trust (never anything the machine wrote), and the row records the path
//!   so the admission ledger and the file stay linked;
//! - `retired` is terminal, whether the operator judged the candidate wrong
//!   or deletion cascade found erased memory inside it.
//!
//! Slug-stability is the corroboration mechanism's known brittleness: two
//! runs distilling the same procedure under different slugs never
//! corroborate. Exact matching keeps precision perfect; the recall loss is
//! documented, and semantic corroboration belongs to the optional-embedding
//! evaluation rather than this pipeline.

use std::io::{Error, ErrorKind, Read, Write};
use std::path::Path;

use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::evidence::{self, MemoryEvidenceLink};
use super::store::{self, MemoryStore};

/// Largest distilled body admitted. A procedure is a method summary; the
/// schema budget mirrors this.
pub const MAX_PROCEDURE_BODY_BYTES: usize = 8 * 1024;
/// Sessions required before an observation ripens into a candidate.
pub const MIN_CORROBORATING_SESSIONS: usize = 2;
/// Evidence links retained per candidate row, bounded like memory evidence.
pub const MAX_PROCEDURE_EVIDENCE_LINKS: usize = evidence::MAX_EVIDENCE_LINKS;
/// Distinct contributing sessions retained per row. The count is what
/// corroboration needs; the cap keeps the row bounded against a procedure
/// the fleet re-distills forever.
pub const MAX_CONTRIBUTING_SESSIONS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcedureCandidateStatus {
    Observation,
    Candidate,
    Promoted,
    Retired,
}

impl ProcedureCandidateStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Observation => "observation",
            Self::Candidate => "candidate",
            Self::Promoted => "promoted",
            Self::Retired => "retired",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "observation" => Some(Self::Observation),
            "candidate" => Some(Self::Candidate),
            "promoted" => Some(Self::Promoted),
            "retired" => Some(Self::Retired),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcedureMode {
    Diagnose,
    Remediate,
    Verify,
    General,
}

impl ProcedureMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Diagnose => "diagnose",
            Self::Remediate => "remediate",
            Self::Verify => "verify",
            Self::General => "general",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "diagnose" => Some(Self::Diagnose),
            "remediate" => Some(Self::Remediate),
            "verify" => Some(Self::Verify),
            "general" => Some(Self::General),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcedureRiskLevel {
    Low,
    Medium,
    High,
}

impl ProcedureRiskLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// One procedure-candidate row, decoded for operator surfaces and promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcedureCandidate {
    pub slug: String,
    pub status: ProcedureCandidateStatus,
    pub revision: u64,
    pub title: String,
    /// One-line method summary, rendered into the promoted document's
    /// frontmatter-adjacent prose.
    pub summary: String,
    /// The distilled method body — Markdown the operator reviews verbatim.
    pub body: String,
    pub mode: ProcedureMode,
    pub risk_level: ProcedureRiskLevel,
    pub evidence: Vec<MemoryEvidenceLink>,
    /// Session ids whose runs contributed accepted evidence. Corroboration
    /// counts these, never raw observations: one session cannot corroborate
    /// itself no matter how many of its runs re-distill the pattern.
    pub contributing_sessions: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub status_note: Option<String>,
    pub promoted_path: Option<String>,
}

/// What one admitted observation changed, for the extraction finish report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcedureAdmission {
    /// A new observation row appeared.
    Observed,
    /// Evidence merged into an existing row without a status change.
    Corroborated,
    /// The row crossed the corroboration threshold into candidate.
    Ripened,
    /// Nothing changed: duplicate evidence, terminal row, exclusion, or an
    /// observation invalid on its face.
    Skipped,
}

/// Normalize one model-declared procedure identity into the corroboration
/// key. Whitespace separates words into hyphens and case folds, because the
/// model should not corroborate against itself through typography; what
/// normalization cannot fix — genuinely different names for one method — is
/// the documented recall loss of exact matching. Anything outside the memory
/// slug alphabet is no identity at all.
pub fn normalize_procedure_slug(raw: &str) -> Option<String> {
    if raw.len() > 96 {
        return None;
    }
    let mut slug = String::new();
    let mut pending_hyphen = false;
    for character in raw.trim().chars() {
        if character.is_whitespace() || character == '_' {
            if !slug.is_empty() {
                pending_hyphen = true;
            }
            continue;
        }
        let lowercase: Vec<char> = character.to_lowercase().collect();
        let valid = lowercase
            .iter()
            .all(|c| c.is_alphanumeric() || *c == '.' || *c == '-');
        if !valid {
            return None;
        }
        if pending_hyphen {
            slug.push('-');
            pending_hyphen = false;
        }
        for c in lowercase {
            slug.push(c);
        }
    }
    if is_valid_procedure_slug(&slug) {
        Some(slug)
    } else {
        None
    }
}

/// The procedure-identity alphabet: dot-separated lowercase segments of
/// alphanumerics and hyphens, matching the catalog's id conventions
/// (`build.fix-clippy`, not the memory-topic alphabet, which forbids dots).
/// Structure is strict because this identity is the corroboration key AND
/// the promoted file name AND the frontmatter id — one grammar, three
/// consumers, no drift.
pub fn is_valid_procedure_slug(slug: &str) -> bool {
    if slug.is_empty() || slug.len() > 96 {
        return false;
    }
    slug.split('.').all(|segment| {
        !segment.is_empty()
            && !segment.starts_with('-')
            && !segment.ends_with('-')
            && !segment.contains("--")
            && segment
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// The document-schema title cap the promotion target enforces, mirrored
/// here so admission never accepts what publication cannot render. Kept in
/// sync with `rove-agents`' `MAX_TITLE_CHARS` — a value larger than the
/// schema's fails the promoted document's parse, which the regression tests
/// pin end to end.
pub const MAX_PROCEDURE_TITLE_CHARS: usize = 200;

/// Whether one title survives the round trip through the promoted document's
/// frontmatter exactly. The contract is precise because the failure modes
/// are precise:
///
/// - control characters are rejected entirely: the frontmatter parser
///   normalizes `\r` (and `\r\n`) to line feeds BEFORE splitting lines, so a
///   lone `\r` inside a title becomes a new frontmatter line — a metadata
///   injection channel that bypasses any line-count check (`str::lines`
///   does not count embedded `\r` as a break);
/// - double quotes and backslashes are rejected: the renderer quotes the
///   title for exact YAML-subset safety, and the restricted parser's
///   unquoting strips the quotes without unescaping, so either character
///   would round-trip into visibly corrupted metadata;
/// - leading/trailing whitespace is rejected: the parser trims scalar
///   values, so it could never survive the round trip;
/// - the character count respects the document schema's cap, because a
///   longer title renders a document the catalog can never load.
pub fn is_valid_procedure_title(title: &str) -> bool {
    !title.is_empty()
        && title.chars().count() <= MAX_PROCEDURE_TITLE_CHARS
        && title.len() <= 256
        && !title
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
        && title.trim() == title
}

/// One verified observation ready for admission. Evidence is pre-verified
/// verbatim by the extraction finish path; everything else is validated
/// inside the admission transaction.
pub struct ProcedureObservationInput<'a> {
    pub session_id: &'a str,
    pub slug: &'a str,
    pub title: &'a str,
    pub summary: &'a str,
    pub body: &'a str,
    pub mode: ProcedureMode,
    pub risk_level: ProcedureRiskLevel,
    pub evidence: Vec<MemoryEvidenceLink>,
}

impl MemoryStore {
    /// Admit one verified procedure observation inside its own transaction.
    /// `evidence` is already verified verbatim against the projected
    /// transcript by the extraction finish path; admission re-checks the
    /// deletion exclusions exactly like memory candidates, merges by
    /// normalized slug, and ripens at cross-session corroboration. Errors
    /// propagate as store failures; refusals are admission outcomes.
    pub(crate) fn admit_procedure_observation(
        &mut self,
        input: ProcedureObservationInput<'_>,
    ) -> std::io::Result<ProcedureAdmission> {
        let ProcedureObservationInput {
            session_id,
            slug,
            title,
            summary,
            body,
            mode,
            risk_level,
            evidence,
        } = input;
        if [slug, title, summary, body]
            .iter()
            .any(|value| super::admission::contains_sensitive_text(value))
            || !is_valid_procedure_title(title)
            || summary.len() > 1_024
            || summary.chars().any(char::is_control)
            || body.trim().is_empty()
            || body.len() > MAX_PROCEDURE_BODY_BYTES
            || evidence.is_empty()
        {
            return Ok(ProcedureAdmission::Skipped);
        }
        // Grant re-validation inside the commit transaction, exactly like
        // memory candidates: revocation between job claim and commit must
        // not admit anything.
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        let granted: (bool, bool) = tx
            .query_row(
                "SELECT background_extraction, model_proposals FROM memory_permissions WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(store::database_error)?;
        if !granted.0 || !granted.1 {
            return Ok(ProcedureAdmission::Skipped);
        }
        // Deletion exclusions apply unchanged: exact echoes of erased memory
        // never become procedures, and erased linked evidence never attests.
        let body_echo: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memory_exclusions WHERE value=?1)",
                [store::content_identity(body)],
                |row| row.get(0),
            )
            .map_err(store::database_error)?;
        if body_echo {
            return Ok(ProcedureAdmission::Skipped);
        }
        // Partial verbatim echoes of erased memory never admit either. The
        // deletion cascade reaches only rows that already exist at deletion
        // time; in the normal async ordering the deletion lands BEFORE the
        // extraction job runs, and without this check the distilled body
        // would carry the erased spans into an admissible — eventually
        // promotable — row with no gate ever noticing. The check uses the
        // coverage-sheltered active set rather than raw staged shingles:
        // admission is a continuing gate re-evaluated at every future
        // distillation, not a one-shot cleanup, so shelter semantics are
        // exactly right — content a live confirmed memory re-states is not
        // erased, and what is filtered today can distill again when the
        // covering memory legitimately re-attests it.
        let shingles = store::active_erasure_shingles(&tx, None)?;
        if !shingles.is_empty()
            && (!super::erasure::find_redaction_spans(body, &shingles).is_empty()
                || !super::erasure::find_redaction_spans(summary, &shingles).is_empty())
        {
            return Ok(ProcedureAdmission::Skipped);
        }
        for link in &evidence {
            let excluded: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM memory_evidence_exclusions WHERE value=?1)",
                    [link.exclusion_key()],
                    |row| row.get(0),
                )
                .map_err(store::database_error)?;
            if excluded {
                return Ok(ProcedureAdmission::Skipped);
            }
        }
        let existing = tx
            .query_row(
                "SELECT status, revision, evidence, contributing_sessions FROM memory_procedure_candidates WHERE slug=?1",
                [slug],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(store::database_error)?;
        let now = super::worker::now_string();
        let evidence_json = serde_json::to_string(&evidence).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "procedure evidence serialization failed",
            )
        })?;
        let sessions = vec![session_id.to_string()];
        let sessions_json = serde_json::to_string(&sessions).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "procedure session serialization failed",
            )
        })?;
        let Some((status_raw, _revision, existing_evidence, existing_sessions)) = existing else {
            // First sighting: always an observation, never more. Corroboration
            // cannot exist inside one admission.
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO memory_procedure_candidates
                     (slug, status, revision, title, summary, body, mode, risk_level, evidence,
                      contributing_sessions, created_at, updated_at)
                     VALUES (?1, 'observation', 1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                    params![
                        slug,
                        title,
                        summary,
                        body,
                        mode.as_str(),
                        risk_level.as_str(),
                        evidence_json,
                        sessions_json,
                        now
                    ],
                )
                .map_err(store::database_error)?;
            if inserted == 1 {
                // No epoch bump: procedure rows never enter prompt assembly,
                // so the invalidation probe has nothing to refresh.
                tx.commit().map_err(store::database_error)?;
                return Ok(ProcedureAdmission::Observed);
            }
            // A concurrent admission won the insert; treat this as a merge by
            // re-reading — the retry-safe shape of INSERT OR IGNORE.
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "procedure candidate appeared concurrently; retry the admission",
            ));
        };
        let status = ProcedureCandidateStatus::parse(&status_raw).ok_or_else(|| {
            Error::new(
                ErrorKind::InvalidData,
                "procedure candidate status is corrupt",
            )
        })?;
        if matches!(
            status,
            ProcedureCandidateStatus::Promoted | ProcedureCandidateStatus::Retired
        ) {
            // Terminal rows stop learning: the operator's publish or judgment
            // is the end of the machine lifecycle, and silent re-opening
            // would second-guess it.
            return Ok(ProcedureAdmission::Skipped);
        }
        // Merge: evidence dedups by identity, sessions by value. A replayed
        // extraction job re-admits byte-identical evidence, so the merge is
        // naturally idempotent — the safety that makes worker replay
        // harmless without a separate invocation ledger.
        let mut links: Vec<MemoryEvidenceLink> =
            serde_json::from_str(&existing_evidence).unwrap_or_default();
        for link in evidence {
            if !links.contains(&link) {
                links.push(link);
            }
        }
        // The cap keeps the NEWEST evidence: links accumulate in insertion
        // order (deduped first-sighting order), so dropping from the front
        // retains what the most recent corroborations attested. Keeping the
        // earliest evidence instead would freeze the audit appendix at the
        // first sightings forever — the promoted document's evidence would
        // contradict its own newest distillation.
        if links.len() > MAX_PROCEDURE_EVIDENCE_LINKS {
            let overflow = links.len() - MAX_PROCEDURE_EVIDENCE_LINKS;
            links.drain(..overflow);
        }
        let mut sessions: Vec<String> =
            serde_json::from_str(&existing_sessions).unwrap_or_default();
        if !sessions.iter().any(|s| s == session_id) {
            sessions.push(session_id.to_string());
            sessions.sort();
            sessions.truncate(MAX_CONTRIBUTING_SESSIONS);
        }
        // The effective new state is compared as a whole, not just whether
        // this admission merged anything: replayed jobs re-admit
        // byte-identical observations, and cap-saturated merges can churn
        // inputs while converging to the identical row — revision inflation
        // on either would make the operator surface report movement that
        // never happened. Skipped admissions write nothing, so worker replay
        // is harmless without a separate invocation ledger.
        let merged_evidence_json = serde_json::to_string(&links).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "procedure evidence serialization failed",
            )
        })?;
        let merged_sessions_json = serde_json::to_string(&sessions).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                "procedure session serialization failed",
            )
        })?;
        let corroborated = sessions.len() >= MIN_CORROBORATING_SESSIONS;
        let new_status = if corroborated {
            ProcedureCandidateStatus::Candidate
        } else {
            ProcedureCandidateStatus::Observation
        };
        let ripened = new_status == ProcedureCandidateStatus::Candidate
            && status == ProcedureCandidateStatus::Observation;
        let row_unchanged = tx
            .query_row(
                "SELECT status=?2 AND title=?3 AND summary=?4 AND body=?5 AND mode=?6
                     AND risk_level=?7 AND evidence=?8 AND contributing_sessions=?9
                 FROM memory_procedure_candidates WHERE slug=?1",
                params![
                    slug,
                    new_status.as_str(),
                    title,
                    summary,
                    body,
                    mode.as_str(),
                    risk_level.as_str(),
                    merged_evidence_json,
                    merged_sessions_json
                ],
                |row| row.get::<_, bool>(0),
            )
            .map_err(store::database_error)?;
        if row_unchanged && !ripened {
            return Ok(ProcedureAdmission::Skipped);
        }
        // The newest observation's distillation replaces the row's content:
        // later runs see more of the pattern's use, and the operator reviews
        // one coherent method rather than a diff of drafts. Revision counts
        // admissions so the operator surface can tell a row moved.
        tx.execute(
            "UPDATE memory_procedure_candidates
             SET status=?2, revision=revision+1, title=?3, summary=?4, body=?5, mode=?6,
                 risk_level=?7, evidence=?8, contributing_sessions=?9, updated_at=?10
             WHERE slug=?1",
            params![
                slug,
                new_status.as_str(),
                title,
                summary,
                body,
                mode.as_str(),
                risk_level.as_str(),
                merged_evidence_json,
                merged_sessions_json,
                now
            ],
        )
        .map_err(store::database_error)?;
        // Procedure rows never enter prompt assembly — they are not memory,
        // and nothing the model sees derives from them — so mutations do not
        // bump the memory epoch: an epoch bump buys one spurious capture per
        // in-flight run for zero visible change. Operator surfaces poll or
        // read on demand instead.
        tx.commit().map_err(store::database_error)?;
        Ok(if ripened {
            ProcedureAdmission::Ripened
        } else {
            ProcedureAdmission::Corroborated
        })
    }

    /// List procedure candidates for operator surfaces, candidates first —
    /// they are the actionable rows — then observations by recency. Retired
    /// rows trail; promoted rows are reported for the audit trail because
    /// the admission ledger is the link between file and evidence.
    pub fn list_procedure_candidates(&self) -> std::io::Result<Vec<ProcedureCandidate>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT slug, status, revision, title, summary, body, mode, risk_level,
                        evidence, contributing_sessions, created_at, updated_at, status_note, promoted_path
                 FROM memory_procedure_candidates
                 ORDER BY CASE status
                     WHEN 'candidate' THEN 0 WHEN 'observation' THEN 1
                     WHEN 'promoted' THEN 2 ELSE 3 END,
                     updated_at DESC",
            )
            .map_err(store::database_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                    row.get::<_, String>(10)?,
                    row.get::<_, String>(11)?,
                    row.get::<_, Option<String>>(12)?,
                    row.get::<_, Option<String>>(13)?,
                ))
            })
            .map_err(store::database_error)?;
        let mut candidates = Vec::new();
        for row in rows {
            let row = row.map_err(store::database_error)?;
            candidates.push(decode_procedure_row(row)?);
        }
        Ok(candidates)
    }

    /// One procedure candidate by slug, for detail views and promotion.
    pub fn read_procedure_candidate(
        &self,
        slug: &str,
    ) -> std::io::Result<Option<ProcedureCandidate>> {
        let row = self
            .connection
            .query_row(
                "SELECT slug, status, revision, title, summary, body, mode, risk_level,
                        evidence, contributing_sessions, created_at, updated_at, status_note, promoted_path
                 FROM memory_procedure_candidates WHERE slug=?1",
                [slug],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, String>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, Option<String>>(13)?,
                    ))
                },
            )
            .optional()
            .map_err(store::database_error)?;
        row.map(decode_procedure_row).transpose()
    }

    /// Operator adjudication: the row goes terminal. Retirement reaches the
    /// promoted file in exactly one case — when its bytes are still the
    /// byte-identical machine distillation (including the crash-interrupted
    /// promotion, where the file exists while the row never flipped): that
    /// file is machine content nothing operator-authored, and retiring the
    /// row without withdrawing it would leave a procedure the operator just
    /// adjudicated against live as trusted, selectable workspace content
    /// forever. A diverged file — operator edits or an independent document
    /// of the same name — is file authority and survives untouched; a
    /// missing file retires cleanly. The update is deliberately not
    /// transactional with the ledger for the same crash-tolerance reason as
    /// promotion, inverted: the row flips first, then the unlink — a crash
    /// between them leaves a retired row beside a byte-identical orphan
    /// file, which a repeated retirement removes, converging without any
    /// rollback machinery.
    pub fn retire_procedure_candidate(
        &mut self,
        slug: &str,
        workspace_root: &Path,
    ) -> std::io::Result<ProcedureRetirement> {
        if !is_valid_procedure_slug(slug) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid procedure slug",
            ));
        }
        let Some(candidate) = self.read_procedure_candidate(slug)? else {
            return Ok(ProcedureRetirement {
                outcome: ProcedureRetirementOutcome::Missing,
                file_withdrawn: false,
            });
        };
        // File disposition is decided before the flip. Byte-identical means
        // the machine distillation itself; anything else means an operator
        // or third party owns those bytes now. The check runs even for an
        // already-retired row: a crash between the row flip and the unlink
        // leaves exactly this byte-identical orphan, and repeating the
        // retirement is the convergence path that withdraws it.
        let relative = format!("procedures/{slug}.md");
        let path = procedure_path(workspace_root, &relative)?;
        let withdraw = procedure_file_matches(&path, &candidate)? == Some(true);
        let outcome = if candidate.status != ProcedureCandidateStatus::Retired {
            let tx = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(store::database_error)?;
            tx.execute(
                "UPDATE memory_procedure_candidates
                 SET status='retired', revision=revision+1, updated_at=?2,
                     status_note=COALESCE(status_note, 'retired by the operator')
                 WHERE slug=?1",
                params![slug, super::worker::now_string()],
            )
            .map_err(store::database_error)?;
            // No epoch bump: procedure rows never enter prompt assembly.
            tx.commit().map_err(store::database_error)?;
            ProcedureRetirementOutcome::Retired
        } else {
            ProcedureRetirementOutcome::AlreadyRetired
        };
        let mut file_withdrawn = false;
        if withdraw && procedure_file_matches(&path, &candidate)? == Some(true) {
            match std::fs::remove_file(&path) {
                Ok(()) => file_withdrawn = true,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    // The row is terminal; the orphan file is byte-identical
                    // machine content a repeated retirement can still
                    // withdraw. Surfacing the failure beats hiding it, but
                    // failing the whole act would contradict the committed
                    // flip — the operator retries the unlink.
                    tracing::warn!(
                        path = %path.display(),
                        error = %error,
                        "procedure retirement committed but the machine-published file could not be withdrawn"
                    );
                }
            }
        }
        Ok(ProcedureRetirement {
            outcome,
            file_withdrawn,
        })
    }

    /// The operator act of publication: render the candidate into a
    /// procedure document and write it into the workspace procedure root,
    /// where file authority takes over. The document carries frontmatter
    /// with `status: active` — trust comes from the location, never from
    /// anything the machine wrote — plus the distilled body and, inside an
    /// HTML comment the hydration never treats as instructions, the evidence
    /// appendix naming session and source reference per link. What the
    /// operator confirms is exactly what lands in Git.
    ///
    /// Writes are deliberately crash-tolerant rather than transactional with
    /// the ledger: the file goes first, then the row flips to `promoted`.
    /// A crash between the two leaves the file in place and the row a
    /// candidate; re-promoting the unchanged candidate rewrites the
    /// byte-identical file and completes the flip, so the retry converges
    /// without any rollback machinery. A diverged pre-existing file —
    /// operator edits, or a different procedure of the same name — refuses
    /// rather than clobbering: file authority means the file wins ties.
    ///
    /// The path is confined to `procedures/` directly under the workspace
    /// root — the conventional root workspace agents index. The slug is the
    /// file name; the id in frontmatter is the slug, so catalog identity and
    /// admission identity can never drift apart.
    pub fn promote_procedure_candidate(
        &mut self,
        slug: &str,
        workspace_root: &Path,
    ) -> std::io::Result<ProcedurePromotion> {
        if !is_valid_procedure_slug(slug) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "invalid procedure slug",
            ));
        }
        let Some(candidate) = self.read_procedure_candidate(slug)? else {
            return Err(Error::new(
                ErrorKind::NotFound,
                "procedure candidate does not exist",
            ));
        };
        if candidate.status == ProcedureCandidateStatus::Promoted {
            // Idempotent completion: verify the file still matches, report
            // the existing promotion.
            let relative = format!("procedures/{slug}.md");
            let path = procedure_path(workspace_root, &relative)?;
            match procedure_file_matches(&path, &candidate)? {
                Some(true) => {
                    return Ok(ProcedurePromotion {
                        path: relative,
                        already_promoted: true,
                    });
                }
                Some(false) => {
                    return Err(Error::new(
                        ErrorKind::AlreadyExists,
                        "the promoted procedure file diverged from the candidate; file authority wins — reconcile by hand",
                    ));
                }
                None => {
                    return Err(Error::new(
                        ErrorKind::NotFound,
                        "the promoted procedure file is missing; restore it by hand, or retire the candidate — retirement of a promoted row is supported exactly for this case",
                    ));
                }
            }
        }
        if candidate.status == ProcedureCandidateStatus::Retired {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                "a retired procedure candidate cannot be promoted",
            ));
        }
        // Observation promotion is not forbidden: corroboration gates
        // machine visibility, never operator judgment. The operator promoting
        // a single-session observation is exactly the informed-human override
        // the lifecycle exists to inform — the row is honest about what it
        // is, and the operator sees the corroboration count in the document.
        let rendered = render_procedure_document(&candidate);
        let relative = format!("procedures/{slug}.md");
        let path = procedure_path(workspace_root, &relative)?;
        let directory = path
            .parent()
            .ok_or_else(|| Error::other("missing procedure root"))?;
        std::fs::create_dir_all(directory)?;
        // Resolve again after creating the parent; never publish through links.
        let path = procedure_path(workspace_root, &relative)?;
        match procedure_file_matches(&path, &candidate)? {
            Some(false) => {
                return Err(Error::new(
                    ErrorKind::AlreadyExists,
                    "a diverged procedure file already exists; file authority wins — reconcile by hand",
                ));
            }
            Some(true) => {} // Crash recovery: preserve the identical file.
            None => {
                let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
                temporary.write_all(rendered.as_bytes())?;
                temporary.as_file().sync_all()?;
                // An intervening creator wins; publication never truncates it.
                temporary
                    .persist_noclobber(&path)
                    .map_err(|error| error.error)?;
                #[cfg(unix)]
                std::fs::File::open(directory)?.sync_all()?;
            }
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(store::database_error)?;
        tx.execute(
            "UPDATE memory_procedure_candidates
             SET status='promoted', revision=revision+1, updated_at=?2, promoted_path=?3
             WHERE slug=?1 AND status IN ('observation','candidate')",
            params![slug, super::worker::now_string(), relative],
        )
        .map_err(store::database_error)?;
        // No epoch bump: procedure rows never enter prompt assembly.
        tx.commit().map_err(store::database_error)?;
        Ok(ProcedurePromotion {
            path: relative,
            already_promoted: false,
        })
    }
}

fn procedure_path(root: &Path, relative: &str) -> std::io::Result<std::path::PathBuf> {
    rove_foundation::boundary::resolve_workspace_write_path(root, relative).map_err(|_| {
        Error::new(
            ErrorKind::PermissionDenied,
            "unsafe workspace procedure path",
        )
    })
}

/// Only absence permits publication. Compare bounded bytes so binary operator
/// edits, unreadable occupants and special files can never fall through to a write.
fn procedure_file_matches(
    path: &Path,
    candidate: &ProcedureCandidate,
) -> std::io::Result<Option<bool>> {
    let rendered = render_procedure_document(candidate);
    // Older releases published the same document without routing intents.
    // Accept only that exact renderer, never arbitrary metadata differences.
    let legacy = render_procedure_document_with_intents(candidate, false);
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let refuse = || {
        Error::new(
            ErrorKind::PermissionDenied,
            "procedure must be an unlinked regular file",
        )
    };
    if !metadata.is_file() || rove_foundation::boundary::is_symlink_or_reparse(&metadata) {
        return Err(refuse());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || rove_foundation::boundary::is_symlink_or_reparse(&opened) {
        return Err(refuse());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if opened.nlink() != 1 {
            return Err(refuse());
        }
    }
    #[cfg(windows)]
    if winapi_util::file::information(&file)?.number_of_links() != 1 {
        return Err(refuse());
    }
    if opened.len() != rendered.len() as u64 && opened.len() != legacy.len() as u64 {
        return Ok(Some(false));
    }
    let mut bytes = Vec::new();
    file.take(rendered.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(Some(
        bytes == rendered.as_bytes() || bytes == legacy.as_bytes(),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcedurePromotion {
    /// Workspace-relative path the document was written to.
    pub path: String,
    /// True when the promotion was already complete — a retried call, not a
    /// new act.
    pub already_promoted: bool,
}

/// What one retirement act resolved to, for operator surfaces that must
/// distinguish "nothing existed" from "already terminal" from "done".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcedureRetirementOutcome {
    /// No such row exists.
    Missing,
    /// The row was already terminal.
    AlreadyRetired,
    /// The row is now terminal.
    Retired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcedureRetirement {
    pub outcome: ProcedureRetirementOutcome,
    /// True when the machine-published file was byte-identical to the
    /// distillation and was withdrawn with the retirement. False means either
    /// no file existed, or a diverged — operator-owned — file survived
    /// untouched, as file authority requires.
    pub file_withdrawn: bool,
}

type ProcedureRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn decode_procedure_row(row: ProcedureRow) -> std::io::Result<ProcedureCandidate> {
    let corrupt = || Error::new(ErrorKind::InvalidData, "procedure candidate row is corrupt");
    let evidence: Vec<MemoryEvidenceLink> = serde_json::from_str(&row.8).map_err(|_| corrupt())?;
    let contributing_sessions: Vec<String> = serde_json::from_str(&row.9).map_err(|_| corrupt())?;
    Ok(ProcedureCandidate {
        slug: row.0.clone(),
        status: ProcedureCandidateStatus::parse(&row.1).ok_or_else(corrupt)?,
        revision: row.2 as u64,
        title: row.3,
        summary: row.4,
        body: row.5,
        mode: ProcedureMode::parse(&row.6).ok_or_else(corrupt)?,
        risk_level: ProcedureRiskLevel::parse(&row.7).ok_or_else(corrupt)?,
        evidence,
        contributing_sessions,
        created_at: row.10,
        updated_at: row.11,
        status_note: row.12,
        promoted_path: row.13,
    })
}

/// Render the promoted document. Frontmatter fields are constrained by
/// admission so they can never break the fence structure: titles and slugs
/// are single-line alphanumeric-plus-punctuation by validation, and the body
/// is verbatim-reviewed Markdown. The evidence appendix rides inside an
/// HTML comment — the hydration never treats comments as instructions, and
/// Git diffs show the operator exactly which sessions attest the method.
fn render_procedure_document(candidate: &ProcedureCandidate) -> String {
    render_procedure_document_with_intents(candidate, true)
}

fn render_procedure_document_with_intents(
    candidate: &ProcedureCandidate,
    include_intents: bool,
) -> String {
    let mut evidence_lines = String::new();
    for link in &candidate.evidence {
        evidence_lines.push_str(&format!(
            "  - session {} · {} · bytes {}..{}\n",
            link.session_id(),
            link.source_ref(),
            link.offset(),
            link.end()
        ));
    }
    let sessions = candidate.contributing_sessions.join(", ");
    // Selection requires explicit relevance metadata. Slug tokens provide
    // bounded routing hints; they never alter a procedure's trust or authority.
    let intents: std::collections::BTreeSet<_> = candidate
        .slug
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| (2..=64).contains(&token.len()))
        .take(16)
        .collect();
    let intents = intents.into_iter().collect::<Vec<_>>().join(", ");
    let routing = if include_intents {
        format!("intents: [{intents}]\n")
    } else {
        String::new()
    };
    // The title renders double-quoted: admission validation guarantees it
    // contains no quote, backslash or control character, so the quoted form
    // round-trips byte-exactly through the restricted parser's unquoting,
    // and titles leading with YAML-subset indicators (`&`, `*`, `[`, `!`)
    // or carrying colons can never corrupt the frontmatter grammar.
    format!(
        "---\nschema_version: 1\nid: {id}\nversion: 1.0.0\nstatus: active\ntitle: \"{title}\"\nmode: {mode}\nrisk_level: {risk}\n{routing}---\n\n{summary}\n\n{body}\n\n<!--\nDistilled by memory skill extraction and promoted by the operator.\nContributing sessions ({count}): {sessions}\nEvidence:\n{evidence}-->\n",
        id = candidate.slug,
        title = candidate.title,
        mode = candidate.mode.as_str(),
        risk = candidate.risk_level.as_str(),
        summary = candidate.summary,
        body = candidate.body,
        count = candidate.contributing_sessions.len(),
        sessions = sessions,
        evidence = evidence_lines,
    )
}

/// Extend the deletion cascade to procedure candidates: a row whose body or
/// summary matches the deleted content's shingles carries erased memory
/// inside it. Exact-echo exclusion covers whole-body copies at admission;
/// this catches the PARTIAL quotation, which is the shape procedure
/// distillation actually produces. Matches retire the row with a
/// machine-authored note inside the deleting transaction — retirement
/// rather than dispute because procedure candidates are immutable drafts:
/// there is no edit path by which an operator could adjudicate the echo
/// out, so the row's only honest end is terminal with the evidence of why.
/// Promoted rows never cascade: their content is a file the operator owns.
pub(crate) fn cascade_deletion_to_procedure_candidates(
    tx: &rusqlite::Transaction<'_>,
    shingles: &std::collections::HashSet<String>,
    deleted_slug: &str,
) -> std::io::Result<()> {
    if shingles.is_empty() {
        return Ok(());
    }
    let rows = {
        let mut statement = tx
            .prepare(
                "SELECT slug, summary, body FROM memory_procedure_candidates
                 WHERE status IN ('observation','candidate')",
            )
            .map_err(store::database_error)?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(store::database_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(store::database_error)?
    };
    for (slug, summary, body) in rows {
        let carries = !super::erasure::find_redaction_spans(&body, shingles).is_empty()
            || !super::erasure::find_redaction_spans(&summary, shingles).is_empty();
        if !carries {
            continue;
        }
        tx.execute(
            "UPDATE memory_procedure_candidates
             SET status='retired', revision=revision+1, updated_at=?2,
                 status_note=?3
             WHERE slug=?1 AND status IN ('observation','candidate')",
            params![
                slug,
                super::worker::now_string(),
                format!("derivation cascade: content carries deleted memory '{deleted_slug}'"),
            ],
        )
        .map_err(store::database_error)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "procedure_tests.rs"]
mod tests;
