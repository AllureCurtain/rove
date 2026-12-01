# Validation: memory skill extraction

Date: 2026-12-01
Branch: `feature/memory-skill-extraction` (stacked on `feature/memory-compaction-erasure`; experimental, unmerged)
Stage analysis: `docs/proposal/stage7-skill-extraction-analysis.md`

## What this stage implements

The stage-5 evaluation (`docs/proposal/stage5-skill-promotion-analysis.md`)
found the Procedure Catalog already implements the article's
progressive-disclosure, lifecycle, applicability and trust claims, and that
the one genuine remaining gap is the producer: nothing distills reusable
methods from session experience. This stage implements that producer, on
the doctrine the evaluation prescribed — machine output never gains effect
on its own; operator promotion into trusted file space is the only path.

The design, restated against the implementation:

1. **Procedures ride the existing extraction pass.** The same worker job,
   the same projected transcript window, the same model call and the same
   consent grant that produce memory candidates now also carry a
   `procedures` array (at most 2 entries per run). No second scan, no
   second provider cost, no second consent decision — a method and a fact
   are two readings of one transcript, and splitting the pipeline would
   double the operator's consent surface for no authority gain.
2. **Corroboration is structural, not disciplinary.** Model output lands
   as an `observation` row — never a candidate — and ripens only when its
   evidence spans at least two *distinct sessions*. One session cannot
   corroborate itself no matter how many of its runs re-distill the
   pattern, because corroboration counts sessions, not sightings. There is
   no waiver path in the machine lifecycle; the operator's informed
   promotion of a single-session observation is the human override the
   lifecycle exists to inform, and the document states the corroboration
   count honestly.
3. **Admission never trusts the model.** Every evidence fragment verifies
   verbatim against the projected transcript exactly like memory
   candidates; the extraction and model-proposal grants revalidate inside
   the admission transaction; bodies echoing deleted memory exact-match
   refuse; erased linked evidence never attests. Frontmatter-carried
   fields (title, summary) are single-line by contract because they land
   verbatim in the promoted document. Slugs normalize case and whitespace
   so the model cannot corroborate against itself through typography.
4. **Replay is a true no-op.** Evidence dedups by identity, sessions by
   value, and a byte-identical re-admission changes nothing — no revision
   inflation — which is what makes worker retry harmless without a
   separate invocation ledger.
5. **Deletion cascade reaches procedures by content recognition.** A row
   whose body or summary matches the deleted memory's shingles carries
   erased memory inside it; the deleting transaction retires it with a
   machine-authored note. Retirement rather than dispute because procedure
   rows are immutable drafts — there is no edit path by which an operator
   could adjudicate the echo out, so the row's only honest end is terminal
   with the evidence of why. Promoted rows never cascade: their content is
   a file the operator owns.
6. **Promotion is operator publication into file authority.** The rendered
   document — frontmatter, distilled body, and an HTML-comment evidence
   appendix naming session, source reference and byte range per link,
   never quoted text — is written into the workspace `procedures/` root.
   The file goes first, then the row flips: a crash between the two leaves
   a convergent state (re-promotion rewrites the byte-identical file and
   completes the flip). A diverged pre-existing file refuses rather than
   clobbering — file authority wins. Symlinked procedure roots refuse.
   Post-promotion operator edits are never reverted; the admission ledger
   reports the path but the file is authority from the moment it exists.
   A promoted file is inert until an agent's `procedure_policy.roots`
   indexes the workspace procedure root — location confers trust, policy
   confers reach.

## Documented limits

- **Slug-stability brittleness.** Two sessions distilling the same method
  under genuinely different slugs never corroborate — the recall loss of
  exact matching. Precision is perfect; semantic corroboration belongs to
  the optional-embedding evaluation, not this pipeline. The extraction
  prompt instructs a stable dotted-slug convention (`build.fix-clippy`)
  precisely to pressure this failure mode.
- **Promoted files are outside erasure scan corpus — by design.** Evidence
  in the promoted document travels as links, never quoted text, so
  promotion adds zero new erasure surface *for the evidence*. The body
  itself is operator-reviewed text published into Git; the stage-5
  evaluation's sanitization requirement is discharged by the review act —
  the operator reads exactly what lands in version control, and deletion
  cascade reaching a pre-promotion echo is the last automated gate.
- **Terminal rows stop learning.** A promoted or retired row never merges
  again; silent re-opening would second-guess the operator's publish or
  judgment. A method that genuinely recurs after retirement distills under
  a fresh slug only if the model names it differently — the acceptable
  cost of making operator adjudication final.
- **The contributing-sessions cap (32) keeps the earliest sessions.**
  ULID ordering makes lexicographic sort chronological; corroboration
  needs only the count's crossing of two, and the audit trail keeps the
  first attestations.
- **Web settings panel deferred.** The CLI and product API expose
  list/show/promote/retire; the web candidates panel is a recorded gap,
  consistent with the extraction stage's operator surfaces.

## Verification matrix

| Surface | Tests | Result |
| --- | --- | --- |
| `rove-state` memory unit tests (incl. 16 procedure store tests after the review-response, 3 pipeline extraction tests, worker scan doctrine pin) | memory-filtered 167 | pass |
| `rove-state` full lib | 294 pass, 2 known-fail | pass except `external_commit_guard_*` (macOS `/var` canonicalization flake, CI-green, unrelated) |
| `rove-engine` all test targets | 158 | pass |
| Integration `it` suite (post-merge, incl. the notes-flush regression from the compaction-erasure verification round) | 343 | pass |
| Integration API suite (incl. 4 procedure endpoint tests, retire rewritten end-to-end for universal retirement: withdrawal, divergence survival, crash convergence) | 223 | pass |
| CLI tests (isolated `ROVE_CONFIG_ROOT`, incl. 9 procedure surface tests — the withdrawal surface test added) | 206 | pass |
| Web unit + typecheck | 1265 + tsc | pass |
| OpenAPI snapshot sync | in api suite | pass (regenerated, 4 endpoints + schemas) |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | — | clean |

A real-binary smoke exercised the full operator lifecycle against a scratch
workspace (migrated store, SQL-seeded candidate): list metadata, verbatim
show, promote writing `procedures/build.fix-clippy.md` with the evidence
appendix, idempotent re-promotion, divergence refusal carrying the
file-authority message — all through the compiled `rove` binary, not test
fixtures. After the review-response the smoke re-ran against the rebuilt
binary for the new retirement semantics: retiring a PROMOTED row succeeds
with `outcome: retired`, `file_withdrawn: true` and the byte-identical file
verified gone from `procedures/`; the repeated retire answers
`outcome: already_retired` with no withdrawal rather than erroring; a
missing slug reports `outcome: missing`.

Fixtures worth noting: the web mock contract test (`product-api-mock.contract.test.ts`)
enumerates the four procedure routes in `UNMOCKED_PRODUCT_PATHS` because the
web panel is the recorded deferred gap — no spec drives them yet; when the
panel lands the mock grows the handlers and the list shrinks.

## Blind review

The independent blind review live-reproduced six defects and three minor
items against the implementation. All six breaks confirmed and fixed:

- **BREAK-1 (high) — promotion wrote through symlinked targets.** A
  symlinked target file or procedure root redirected publication outside
  the workspace. Promotion now refuses `PermissionDenied` on any link in
  the target position, and retirement refuses to unlink through a
  symlinked procedure directory. Regression:
  `promotion_refuses_a_symlinked_target_file`.
- **BREAK-2 — adversarial titles corrupted the frontmatter.** Titles with
  quotes or backslashes round-tripped corruptly through the restricted
  parser's unquoting. Admission now validates titles (bounded length, no
  control characters, no quote/backslash, no edge whitespace) and the
  renderer double-quotes them, which round-trips byte-exactly given those
  rules. Regression: `adversarial_titles_never_reach_the_document_and_
  valid_ones_round_trip`.
- **BREAK-3 — `\r` was a metadata-injection channel.** The frontmatter
  parser normalizes `\r` to `\n` before splitting, so a carriage return
  invisible to line-oriented admission checks became a frontmatter line
  break in the rendered document. The admission validation rejects every
  control character, closing the whole class.
- **BREAK-4 — promoted rows could never retire.** The original contract
  conflicted with "the file is authority", but a byte-identical machine
  distillation is machine content, not operator authority: adjudicating
  against the row must not leave it live as trusted workspace content.
  Retirement is now universal — see BREAK-6 for the file rule.
- **BREAK-5 — deletion-before-extraction echoes admitted cleanly.** The
  extraction worker runs after the deletion stages shingles, so a
  procedure distilled from transcript spans quoting the just-deleted
  memory admitted with no gate: exact-echo covers whole-content copies
  only and the cascade reaches only already-admitted rows. Admission now
  refuses bodies or summaries matching the sheltered active shingle set —
  live confirmed coverage shelters legitimate overlap, candidates never
  do. Regressions: `deletion_before_extraction_blocks_erased_echoes_at_
  admission`, `live_confirmed_coverage_shelters_admission_but_candidates_
  never_do`.
- **BREAK-6 — crash-then-retire left machine content live.** A crash
  between promotion's file write and row flip, followed by retirement,
  left the byte-identical machine distillation selectable forever. The
  redesigned retirement compares file bytes regardless of row status:
  byte-identical machine-published files withdraw (including on repeated
  retirement of an already-retired row, which is the convergence path for
  the crash-orphaned shape), diverged operator-owned files survive
  untouched. Regression: `retirement_withdraws_machine_published_files_
  and_spares_operator_content`, plus the CLI surface test and the API
  integration test driving promote → retire → withdrawal, divergence
  survival, and crash convergence end to end.

Minor items resolved: the evidence cap keeps the NEWEST links (insertion
order is first-sighting order; draining the front stops freezing the
appendix at first impressions); procedure rows no longer bump the memory
epoch on any transition (they never enter prompt assembly, so the bump
bought one spurious capture per in-flight run for zero visible change);
replay no-op detection now compares the full row byte-for-byte. The one
deliberately documented rather than changed item: entries the extraction
parser drops before admission (malformed model output, e.g. missing slug)
never reach the admission ledger — they are malformed output, not
admission decisions; admission-time skips ARE counted in the ledger.

Surface contract changes: the CLI and API retire surfaces now report
`outcome` (`retired`/`already_retired`/`missing`) and `file_withdrawn`;
retirement is idempotent, so a repeated retire answers 200/OK rather than
conflict. The OpenAPI snapshot regenerated; the API integration test now
drives universal retirement end to end.
