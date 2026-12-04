# Stage 6 analysis: compaction-summary erasure and the residual memory surface

Date: 2026-12-01. Branch: `feature/memory-compaction-erasure`, stacked on
`feature/memory-skill-promotion`. Like stage 5 this is a design analysis
rather than an implementation — but unlike stage 5 the conclusion is that
implementation IS warranted, exactly one of the documented residual items
is implementable without reversing prior doctrine, and this document is the
design for it.

## What the nine-part article actually requires — and where the program stands

The source post's nine sections are now covered end to end: admission
(candidates, confirmation-stays-human), hierarchy (working/session/durable),
dual-path writing (sync CRUD plus operator-authorized async extraction),
active retrieval (bounded search/read, session evidence), dreaming
(worker queue, extraction producer), temporal/forgetting (valid-time,
supersession, derivation erasure), governance (purpose grants, scope
enforcement, in-flight projection), procedures (evaluated in stage 5), and
storage (SQLite authority, Markdown views, FTS5, leased queue). The
remaining items in `docs/memory-subsystem.md` are residual erosion the
program itself documented along the way, not article requirements:

1. **Compaction-summary erasure** — summaries embedded in run state quote
   memory content with no attributable link, and the erasure scan covers
   only session-note files.
2. **Paraphrase-level derivation handling** — the shingle scan recognizes
   verbatim copies only; paraphrases never match by design.
3. **Compaction-summary and assistant-quotation redaction in flight** —
   the active-invalidation correction notice is the mitigation, not
   redaction.

This analysis covers all three, because they share one architectural
question.

## The architectural conflict, stated precisely

Compaction summaries are prose derivations like session notes, and the
content-overlap shingle scan is the program's only mechanism that can
recognize their copies of deleted memory. But summaries differ from session
notes in the property that matters:

- **Session notes are write-once, read-never artifacts.** They are flushed
  at compaction boundaries and never re-enter a prompt. Rewriting them in
  place during erasure is safe because nothing reads them operationally.
- **Compaction summaries are operational state re-injected every turn.**
  They live in run checkpoints and trace events (`PromptCompacted`), feed
  prompt assembly on every subsequent turn, and are read back by resume.
  Traces are never rewritten — that is the invalidation doctrine's
  foundation, because projections must be exactly re-derivable after a
  crash. A scan that rewrote the checkpoint copy without touching the trace
  would be undone by any trace-driven recovery; a scan that rewrote both
  would violate trace immutability. Scan-rewrite is architecturally closed
  for this surface.

So summaries can only be handled by **projection** — the same machinery
that redacts memory tool results in flight. The erasure scan's file
rewriting and the projection share content recognition (shingles) but not
mechanism.

## The shingle-retention conflict, and the resolution

Projection at injection time needs the shingles to exist for as long as a
summary quoting them might be injected — potentially forever. Today the
erasure scan *consumes* the shingle rows when the job completes. That
consumption is a job-completion mechanism, not a retention doctrine: it
exists so a replayed or re-driven job does not rescan forever, and because
before this analysis nothing needed the shingles after the scan. Nothing in
the anti-revival machinery depends on it — anti-revival is the exclusion
hashes, which are already permanent.

The resolution is therefore doctrine-compatible: **shingles become
permanent erasure state, like the exclusion hashes.** Costs and what they
buy:

- Monotonic growth bounded by the 2048-per-memory cap and the memory
  catalog bound; hashes only, never content — the same posture the
  exclusion hashes already carry.
- Scan completion stops deleting rows; replay idempotence instead comes
  from redaction idempotence (the marker never matches), which was already
  the design's secondary guarantee.
- The projection needs shingles visible to the in-flight guard. The
  invalidation probe is epoch-driven and deletion already bumps the
  content epoch, so shingle additions are covered by the existing probe
  IF the snapshot carries them — the snapshot is the natural transport.
- Cost of projection: one normalization plus a byte-step scan over the
  summary text per turn *when memory state changed*, cached by
  (epoch, summary-hash). Summaries are bounded (~64 messages of prose);
  the scan is linear in summary length times a hash lookup — trivially
  cheap, and zero cost in steady state because the cache key is stable.

## Why projection is sufficient — the leakage analysis

A summary can contain deleted memory only if it was compacted before the
deletion. Cases:

1. **Summary compacted in a previous run.** Resume re-injects it; the
   projection redacts the matching spans at assembly time. The correction
   notice already warns that earlier prose may quote withdrawn content.
2. **Summary compacted mid-run before the deletion.** Same projection path
   — the injection point is uniform.
3. **Summary compacted AFTER the deletion.** History projection has
   already redacted the deleted memory's tool results before the summary
   model sees them, so the new summary never contains the verbatim copy in
   the first place — except content the model carried in its own earlier
   assistant prose, which the correction notice covers exactly as it does
   today.

There is no case requiring mutation of stored state. Projection is not a
compromise here; it is the only correct mechanism, and it happens to be
complete.

## The one honest residual: cross-run historical summaries in traces

Old runs' traces contain `PromptCompacted` events with verbatim summaries.
Those traces are historical records, never re-injected — their memory
content is already outside every erasure claim (traces have never been in
scope, documented since the first erasure stage). Projection covers exactly
the re-injected surface and no more. This is consistent, not a gap.

## Paraphrase-level derivation: the research boundary, stated honestly

Shingling is verbatim-overlap recognition; paraphrases share no 64-byte
window and never match. Closing this means semantic similarity — embedding
models or n-gram-overlap heuristics — and every option reverses a
documented decision:

- **Embeddings**: the program's standing decision is that semantic
  retrieval (and by extension semantic similarity) must be an optional
  external capability, never a runtime dependency. A paraphrase-erasure
  feature would be the first correctness-critical (not quality-critical)
  use of embeddings — a much stronger dependency than retrieval ranking,
  because erasure that depends on an optional component is erasure that
  silently does not happen.
- **Looser textual overlap** (shorter shingles, fuzzy matching): every
  step toward recall is a step toward false-positive redaction of the
  operator's own prose. The program documented from the first erasure
  stage that false-positive redaction of operator files is worse than
  missed paraphrases — precision-over-recall is the doctrine, not a
  temporary compromise.
- **Extraction-time dedup** (the other place paraphrases matter): exact
  and overlap dedup already prevent the worst feedback loops; semantic
  dedup of candidates is a quality improvement, not an erasure gap, and
  belongs to the same optional-embedding evaluation as retrieval.

Recommendation: paraphrase-level handling stays out of scope for the local
runtime. The honest mitigation is already in place — the standing
correction caveat in every prompt where memory was visible — plus the
operator's ability to delete affected session files. If optional embedding
support is ever evaluated (article section 9's sqlite-vec/RRF items, also
deferred), paraphrase detection should be part of that evaluation, not a
separate stage.

## In-flight assistant quotations: already at the doctrinal limit

The third residual — assistant prose quoting memory in the live
conversation — is handled exactly as far as attribution allows: the
correction notice tells the model the content is withdrawn, recomputed
every turn as a pure function of current facts plus the withdrawal latch.
Redacting assistant prose spans in flight would require the same
content-recognition projection as summaries, and here it IS technically
possible with permanent shingles — the projection scans history messages
rather than only the summary. Whether it is worth it: assistant prose is
the model's own words, the notice already names the withdrawal, and
rewriting the model's apparent utterances has its own coherence cost
(the model reading its own redacted output may disown or re-derive it).
The evaluation position: implement summary projection first; extend the
same projection to assistant-prose spans only if real usage shows the
notice insufficient. Do not build both speculatively.

## The implementation plan, when scheduled

In dependency order, each step independently mergeable:

1. **Permanent shingles.** Stop consuming shingle rows at scan completion;
  replay safety already comes from redaction idempotence. Update the scan
  comments, the subsystem doc, and the validation reports' geometry
  claims. Migration-free: the table schema is unchanged, and previously
  consumed rows are simply gone (those deletions' scans completed —
  correct behavior under the old doctrine).
2. **Snapshot transport.** The invalidation snapshot carries the erasure
  shingle set (bounded, hash-only) for the workspace store and the user
  store it composes. Probe coverage is free: deletion bumps the content
  epoch in both stores already.
3. **Summary projection at assembly.** `build_with_checkpoint` receives
  the compact summary through a projection hook: normalize, byte-scan
  against snapshot shingles, redact matching spans with the same marker
  and script-aware snapping the file scan uses. Cache on
  (snapshot-epoch, summary-hash) so steady-state cost is zero. The
  correction notice wording already covers the case — no new narrative
  surface needed, though the observability event should count summary
  redactions in the visible-state fingerprint so a deletion that reaches a
  summary emits exactly one event like any other.
4. **Tests**: summary compacted pre-deletion redacts at next turn;
  post-deletion compaction never contains the copy; cache stability (no
  re-scan in steady state); legacy stores without shingles degrade to
  no projection; the scan-completion no longer consumes rows; resume
  re-derives identical redactions from unchanged state.

Estimated scope: smaller than the temporal or scope stages — one schema-
less behavior change, one snapshot extension, one projection hook — but
real implementation work with the same validation, blind-review and
draft-PR protocol as every stage of this series.

## What this analysis deliberately does not change

- Trace immutability: untouched, reaffirmed.
- Precision-over-recall erasure: paraphrases stay out of scope.
- The correction-notice posture for assistant prose: unchanged until
  evidence says otherwise.
- Scan consumption of shingles is the only prior doctrine reversed, and
  the reversal is recorded here rather than edited into the earlier
  reports — their geometry claims described the doctrine as it was when
  written.
