# Validation: memory compaction-summary erasure

Date: 2026-12-01
Branch: `feature/memory-compaction-erasure` (stacked on `feature/memory-skill-promotion`; experimental, unmerged)
Stage analysis: `docs/proposal/stage6-residual-erasure-analysis.md`

## What this stage implements

The analysis concluded that exactly one of the three documented residual
erasure items is implementable without reversing prior doctrine, and this
stage implements it: verbatim copies of deleted memory inside compaction
summaries redact out of what the model sees, by projection at prompt
assembly rather than rewriting. The two design reversals the analysis
prescribed both landed:

1. **Erasure shingles are permanent state** — scan completion never
   consumes the rows. Consumption was a job-completion mechanism, not a
   retention doctrine; replay safety already came from redaction
   idempotence, and the projection needs the shingles for as long as a
   quoting summary can be injected — potentially forever. The rows are
   hashes only, bounded by the same 2048-per-memory cap, the same posture
   the permanent exclusion hashes already carry.
2. **Projection is the only correct mechanism for summaries.** They are
   operational state re-injected every turn: stored in trace events
   (`PromptCompacted`) and checkpoints, read back by resume. Traces are
   never rewritten, and trace-driven recovery must re-derive every
   projection byte-identically — so scan-rewrite is architecturally closed
   for this surface, and the projection is not a compromise but the
   complete answer for the re-injected surface.

The mechanism: the invalidation snapshot carries the shingle set (loaded
per store, unioned in user-store composition); deletion already bumps the
content epoch the probe watches, so transport is free. At prompt assembly
the injected summary passes through `erasure::find_redaction_spans` /
`apply_redactions` — the exact content-recognition the file scan uses —
cached per guard on (capture generation, summary content hash) so steady
state costs nothing, and redacted summaries fold into the invalidation
visible-state fingerprint so a deletion reaching a summary emits exactly
one `memory_invalidation` event. Wiring covers both loops' injection
points: the pre-turn build and the post-compaction rebuild in the
unplanned loop and the step runner alike. Delegated subruns compact
nothing, so they need and receive no projection.

## Leakage cases, closed

Per the analysis, restated against the implementation:

1. **Summary compacted in a previous run.** Resume re-injects the stored
   text; the projection redacts matching spans at assembly. Proven by
   `summary_projection_re_derives_identically_across_guard_instances` — a
   fresh guard over the same store reproduces the byte-identical
   projection, which is the resume case exactly.
2. **Summary compacted mid-run before the deletion.** Same injection
   path. Proven by `summary_compacted_pre_deletion_redacts_at_the_next_turn`,
   which also pins that the projection cache keys on capture generation —
   the identical summary string yields unredacted output before the
   deletion and redacted output after it.
3. **Summary compacted after the deletion.** The compaction input is the
   already-projected history — the deleted memory's tool results redact
   before the summary model ever sees them, so the new summary contains
   no verbatim copy to redact. Covered by composition of the existing
   history-projection tests (the compaction input in both loops is the
   projected history slice, visible at both compaction call sites) with
   the cache-key pinning above; content the model carries in its own
   assistant prose remains the correction notice's case, unchanged.

## Verification matrix

| Surface | Tests | Result |
| --- | --- | --- |
| `rove-state` memory unit tests (incl. permanent-shingle and coverage-gap pins) | 134 | pass |
| `rove-engine` memory invalidation tests (incl. 4 new projection pins) | 17 of 129 lib | pass |
| `rove-engine` full lib + contract suites | 129 + 16 | pass |
| Integration `memory_scope` suite | 12 | pass |
| Integration API suite | 219 | pass |
| CLI tests (isolated `ROVE_CONFIG_ROOT`) | 197 | pass |
| Web unit + typecheck | 1265 + tsc | pass (byte-identical content validated in the scope-enforcement worktree; re-verified here) |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | — | clean |

New pinning tests in `crates/engine/src/context/memory_invalidation.rs`:

- `summary_compacted_pre_deletion_redacts_at_the_next_turn` — the copy
  redacts out of the injected summary, unrelated prose survives, the
  report flags `summary_redacted`, the visible-change event fires on the
  deletion edge, and the stored input is never mutated.
- `summary_projection_is_byte_stable_in_steady_state` — identical output
  across turns, no repeated observability event.
- `summary_projection_re_derives_identically_across_guard_instances` —
  resume re-derivation is exact.
- `summary_projection_degrades_to_identity_without_shingles` — legacy
  captures and pre-erasure stores project nothing.

Merged-forward permanence assertions in `crates/state`: completion leaves
shingles in place with a stable count across replays; coverage gaps still
fail the job into retry and dead-letter with their reason recorded;
`require_nonempty_corpus` still refuses vacuous completion. Scan
completion with no shingle consumption is thereby pinned from both sides.

## Honest limits, restated

- Paraphrases never match: verbatim-overlap recognition only. This is
  doctrine (precision-over-recall; embeddings would be the first
  correctness-critical use of an optional component), not a gap.
- Assistant-prose quotations in the live conversation are covered by the
  standing correction notice only; in-flight redaction of the model's own
  utterances is deferred until usage shows the notice insufficient.
- Historical traces of old runs keep their embedded summaries verbatim —
  records, never re-injected, never in erasure scope.
- Fragment-edge coverage follows the script-aware margin geometry of the
  temporal stage: multi-word Latin fragment edges still leak, documented.
- Independently authored prose that collides with a staged shingle (96+
  normalized verbatim bytes) redacts permanently with no eviction path:
  rare by the width argument, accepted because consuming shingles would
  re-admit verbatim copies forever. Cross-store overlap likewise
  over-redacts — stores are independent authorities.

## Delta-review response (2026-12-01, adversarial review of 5187814)

The blind review ran live end-to-end probes and found the feature
incomplete on its mainline path. All seven findings processed; five
produced code changes, one produced a doctrinal decision with mechanism,
one was comment debt. Decisions recorded in `docs/decisions.md` under
"Compaction-erasure delta review".

- **F1 CRITICAL — the `Session summary:` channel bypassed projection
  entirely** (live-reproduced: redacted and unredacted copies of the same
  bytes side by side in one prompt). `TaskState.summary` carries the
  compaction summary verbatim, the resume path prefers it over the
  session file, and nothing projected that message. Fixed: the pristine
  text travels in run state beside the working memory it seeded (both
  loops, plan loop included), and `apply_memory_invalidation` rewrites
  the prompt-visible message from that pristine every turn — recognized
  by exact pristine match or the repair's own redaction marker, never by
  the prefix alone, so impostor instructions survive byte-identically.
  The channel covers every resumed session, compacted or not, because
  end-of-run truncated output rides the same field. Regression:
  `session_summary_redacts_in_place_and_explains_itself`,
  `session_summary_rewrite_never_touches_impostor_messages`.
- **F2 — manual compaction fed the raw prior summary (and unprojected
  history) to the summary model.** Fixed: `compact_resume_state`
  constructs a capture guard for the one transmission it makes, projects
  the previous summary through the shingle lens and the replayed history
  through the invalidation lens with session-only, agent-less visibility
  (documented: compacted histories span agents; erasure beats
  availability).
- **F3 — permanent shingles permanently censored live and independently
  authored content** (recreation incoherence live-reproduced). Fixed as
  doctrine: deletion-time coverage filtering never stages windows a
  surviving confirmed memory already states, and operator attestation
  (write or confirmation, never machine proposals) evicts the shingles
  its content covers. Both are position-independent — byte-by-byte
  coverage exactly like the scan — because generation windows land at
  arbitrary offsets inside copies; the first delta implementation hashed
  stride-aligned positions and the regression test caught it missing
  exactly the tail window. Independent-authorship false positives have no
  eviction path and are documented as the accepted cost of permanence.
  Regression: `operator_attestation_evicts_and_live_coverage_filter_skips_shingles`
  (including machine-candidate non-eviction, confirm-time eviction and
  re-deletion re-staging), plus the engine-level restore assertion in the
  F1 test.
- **F4 — compaction turnover refired the observability event** because
  the fingerprint hashed the original summary. Fixed: the fingerprint
  mixes the withdrawn fragment set, namespaced per surface (compact vs
  session), so reworded prose with the same redactions is no event,
  lifting fires exactly once, and identical fragments on two surfaces
  cannot XOR-cancel. Regression:
  `summary_redaction_fingerprint_tracks_withdrawn_fragments_not_prose`,
  `summary_fingerprints_are_namespaced_per_surface`.
- **F5 — the correction notice never mentioned summary redaction** on
  exactly the path where it is the only visible evidence. Fixed: a
  summary-redaction fact composes into the notice while redaction is
  present.
- **F6 — merge-resolution comment debt** (permanence wording) corrected.
- **F7 — silent partial shingle loads** now degrade all-or-nothing to
  identity with a warning instead of enforcing halves.

Validation of the delta (this worktree, same toolchain):

| Suite | Count | Result |
| --- | --- | --- |
| `rove-state` full lib | 280 pass, 2 known-fail | pass except `external_commit_guard_*` (macOS `/var` canonicalization, CI-green, unchanged by this delta) |
| `rove-engine` full lib + contracts | 137 + 14 + 2 + 4 + 1 | pass |
| memory invalidation tests incl. 6 new | 21 | pass |
| Integration API suite | 219 | pass |
| Integration full second suite | 342 | pass |
| CLI tests (isolated `ROVE_CONFIG_ROOT`) | 197 | pass |
| Web unit + typecheck | 1265 + tsc | pass |
| `cargo fmt --all --check` / clippy `-D warnings` | — | clean |

## Second adversarial review and response

The verification pass over the delta-fix commit live-reproduced three
defects; all three are fixed in the follow-up commit on this branch, two of
them by reversing the delta review's own decision 2:

- **R1 — the compaction input transmitted prose copies verbatim.** The
  delta projected memory tool results structurally and the injected
  summaries through shingles, but assistant and operator prose quoting
  deleted memory is plain text nothing structural recognizes — so the
  manual path, the in-run automatic paths and the resume fold all fed
  verbatim copies to the summary model, which could re-copy them into
  fresh prose on every compaction. Fixed: both loops and the manual path
  project every compaction-input message's text through the guard's
  shingle lens before the summary model reads it. This is not the
  live-context rewriting the correction notice defers — nothing the
  conversation model sees changes; the compaction transcript is a
  one-shot serialization to a separate summarizer, and erased content
  must never reach any model. Regression:
  `compaction_input_projection_redacts_prose_copies_the_summary_model_would_see`.
- **R2 — `project_text_through_erasure_shingles` was dead code.** Written
  for exactly the R1 use and never wired. Deleted: every real compaction
  path has a guard in scope, and dead scaffolding contradicting its own
  documentation is worse than no helper.
- **R3 — mutable coverage defeated permanent erasure (the doctrinal
  finding).** The delta's own attestation eviction and deletion-time
  coverage filtering were both static suppressions of shingle rows, and
  suppression is irreversible: the tombstone no longer carries the content
  needed to re-stage. The reviewer reproduced it live — delete the victim
  while an overlapping confirmed memory lives, then EDIT the survivor to
  disjoint content: erased bytes attested by nothing anywhere never redact
  again. Fixed by reversing the design: rows stage in full at deletion and
  never mutate; the active set is computed at read time as
  staged-minus-currently-confirmed-coverage (position-independent, exactly
  like the scan), so redaction follows the live attested state in both
  directions — covering content pauses it, editing or deleting the cover
  resumes it, re-attestation pauses it again. Eviction and the
  deletion-time filter are removed entirely. The one deliberate asymmetry:
  the session-note scan reads RAW staged rows, never the sheltered set —
  it is a one-shot derivation cleanup nothing re-runs, so sheltering it
  would leak file copies forever once a post-scan edit removes the cover,
  while a pre-existing note's span byte-identical to live content is
  un-knowably either copy or independent quotation, and the deletion's
  erasure intent wins there. Regression:
  `dynamic_coverage_shelters_attestation_and_follows_edits_in_both_directions`
  (including the edit-away reactivation case),
  `the_scan_redacts_copies_even_while_a_live_memory_shelters_them`.
  Decision reversal recorded in `docs/decisions.md`.

Validation of the second-delta commit (this worktree, same toolchain):

| Suite | Count | Result |
| --- | --- | --- |
| `rove-state` full lib | 281 pass, 2 known-fail | pass except `external_commit_guard_*` (macOS `/var` canonicalization, CI-green, unchanged) |
| `rove-engine` full lib | 138 | pass |
| memory invalidation tests incl. 1 new | 22 | pass |
| Integration `it` suite | 342 (60 memory-filtered) | pass |
| Integration API suite | 219 | pass |
| `cargo fmt --all --check` / clippy `-D warnings` | — | clean |

## Third round: independent adversarial verification of the second-delta commit

An independent verification agent live-tested commit `dc06fa7` with 17
probe scenarios driving real `MemoryStore`s, `ActiveMemoryGuard`s and full
fake-model engine runs. **All seven mechanism claims verified** — dynamic
coverage both directions, re-attestation shelter, scan raw-rows asymmetry,
compaction-input projection on all three production paths (manual, run
loop, step runner), cross-store independence, the empty-outstanding fast
path, and cache-generation correctness. Zero defects in the core mechanism.

Two system-composition defects adjacent to the mechanism were reproduced
live and fixed in this series:

- **V1 — post-scan notes-flush hole (medium).** Assistant prose quoting
  deleted memory was written verbatim into the session-notes file by the
  compaction pre-flush on post-deletion turns: notes extracted from the
  structurally-projected history, which never covers prose, and the
  one-shot scan had already completed — nothing ever re-scans the file.
  Fixed in both loops: notes extract from the shingle-projected compaction
  input, the same slice the summary model reads. Regression:
  `compaction_notes_flush_never_persists_verbatim_deleted_memory`
  (integration, real engine run: seed → delete → forced compaction → read
  the notes file the run wrote).
- **V2 — scan corpus hardcoded to `<durable>/sessions` (medium-low,
  pre-existing).** Hosts derived the scan corpus from the durable path,
  but notes land where `memory.session_dir` resolves; a custom session
  directory (or a custom durable directory without matching override)
  meant erasure scans ran against a directory no notes ever land in and
  completed having erased nothing. The API host tick, CLI worker command
  and TUI launch pass now pass `config.memory_session_dir()` explicitly.

Two low findings accepted with corrections rather than mechanism changes:

- **V3 — coverage cost comment misplaced.** Measured ~127 ms per capture
  (release) for a pathological 50×8.5 KiB confirmed catalog; coverage is
  computed at capture time once any deletion is outstanding, not at write
  time. Accepted as the price of reversibility (realistic catalogs cost
  microseconds; the zero-outstanding fast path never computes coverage);
  the comment in `erasure.rs` now states the truth. Memoization was
  rejected: caching coverage against store mutation reintroduces the
  invalidation complexity dynamic coverage exists to avoid.
- **V4 — recall-visibility justification was factually wrong.** Recall
  excludes superseded records; the corrected justification is that
  coverage follows the attested readable state, and superseded-but-
  confirmed records remain readable operator-confirmed content. Fixed in
  `docs/memory-subsystem.md` and `docs/decisions.md`; also corrected the
  store comment that wrongly described the exact-echo cascade as
  shingle-subtracting (it is content-hash addressed and coverage-
  independent by nature).

Verification matrix for the verification-response commit (this worktree):

| Suite | Count | Result |
| --- | --- | --- |
| `rove-engine` all targets | 138 + 14 + 2 + 4 | pass |
| `rove-state` full lib | 281 pass, 2 known-fail | pass except `external_commit_guard_*` (macOS `/var` canonicalization flake, CI-green, unchanged) |
| Integration `it` suite (incl. the new notes-flush regression) | 343 | pass |
| Integration API suite | 219 | pass |
| CLI tests | 197 | pass |
| `cargo fmt --all --check` / clippy `-D warnings` | — | clean |
