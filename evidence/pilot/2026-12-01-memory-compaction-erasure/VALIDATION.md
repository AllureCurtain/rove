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
- The projection applies to the injected summary text; everything else in
  the prompt the scan already covers or the doctrine excludes.
