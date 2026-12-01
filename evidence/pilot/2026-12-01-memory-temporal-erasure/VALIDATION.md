# Memory temporal facts, supersession and derivation erasure validation

Date: 2026-12-01. Branch: `feature/memory-temporal-erasure`, stacked on
`feature/memory-context-invalidation` at `3299eff` (merged in at `dded876`).
Keep the experimental memory series isolated and in draft pending owner review.

## Delivered capability

Memory records now carry temporal claims and lineage, deletion reaches
derivative copies in workspace files, and candidates echoing deleted content
are flagged automatically. Three mechanisms, one stage:

### Temporal facts and supersession

- **Payload fields, not a status.** Every record revision carries optional
  `valid_from` / `valid_until` (the time window the fact is true in the
  world) and `supersedes` (the revision this one replaces). Supersession is
  orthogonal to admission status — a candidate may *declare* that it
  supersedes another memory, but the superseding mark is only *applied* when
  the candidate is confirmed; no fifth status was added (rejected design,
  see `docs/decisions.md`).
- **Write-time application.** When a confirmed write declares `supersedes`,
  the target is marked exactly once with `superseded_by` — strict on first
  application (the target must exist and be unmarked; applying twice fails),
  lenient when a carried-forward revision re-declares a supersession already
  applied (idempotent re-assertion, required for edits of the successor).
  The mark survives tombstone scrubbing precisely so a re-written old fact
  cannot silently revive a superseded one.
- **Current recall is window-aware.** A record whose `valid_until` has
  passed or whose `valid_from` is still in the future — or which carries a
  `superseded_by` mark — leaves automatic recall and search hits. The
  history is never destroyed: supersession hides the old fact from the
  present, it does not erase the past.
- **Canonical valid-time.** Stored forms are fixed-width RFC3339 UTC with
  microsecond precision and the `Z` designator, because range scans compare
  lexicographically in SQL. Input boundaries *canonicalize* any parseable
  input — including offset forms like `+08:00`, which are converted to the
  equivalent `Z` instant — rather than rejecting them (rejection was the
  earlier position; it was reversed because dropping a bound silently would
  recall a time-limited fact forever, the worst failure direction). The
  store itself still rejects non-canonical stored forms, and `next_timestamp`
  now produces canonical form for new revisions. `history_at` therefore
  *parses* timestamps rather than comparing strings, because rows written
  before this stage may carry variable-width forms.
- **Point-in-time readback.** `MemoryStore::history_at(slug, as_of)` returns
  the revision covering an instant — including tombstones — so the operator
  can answer "what did memory claim at time T". The CLI exposes it as
  `rove memory provenance <slug> --as-of <instant>`, still metadata-only and
  content-free.
- **Inverted intervals and self-supersession are rejected at every input
  boundary** (tool arguments, product API, store): `valid_from` must precede
  `valid_until`, and a record may not supersede itself.

### Derivation erasure (schema v7)

- **Content recognition, not provenance tracking.** A derivations table —
  recording which workspace file copied which memory — was designed and then
  rejected (`docs/decisions.md`): it can only ever know about copies made
  through the runtime, while the dangerous copies are the ones it cannot see
  (model output pasted by hand, compaction prose, clipboard). Instead the
  store records *what was deleted* and recognizes its content anywhere.
- **Shingles.** On deletion, every revision of the record is normalized
  (whitespace/case-folded with a byte-indexed position map back to the
  original) and hashed in 64-byte windows at stride 32 — SHA-256 hex, stored
  in `memory_erasure_shingles` (schema v7), capped at 2048 shingles per
  memory. Hashes only: the deleted content itself is never retained. The
  stride-32 generation guarantees any copied run of 96 normalized bytes
  fully contains one shingle, so verbatim paragraphs are always detectable
  while phrase-scale overlap is not (deliberate precision-over-recall).
- **Worker scan.** The existing deletion worker pass scans workspace files
  (bounded at 256 KiB, skipping binary-ish and unreadable files) with a
  byte-step scan over the normalized text, snaps matches to word boundaries,
  and rewrites the file replacing matched spans with
  `[memory-derived content redacted]`. Idempotent: the marker itself contains
  no shingles, so a second pass is a no-op. Unrelated content around the
  match is preserved byte-exactly (word-boundary snapping extends the
  redaction to whole words, never into neighboring lines).
- **Candidate cascade.** Deletion also disputes *candidate* memories whose
  content echoes the deleted record — content-echo only (substring/normalized
  containment), never evidence-overlap (two memories quoting the same session
  is not derivation), never confirmed memories (a human confirmed them; the
  cascade must not override that judgment), and never the deleted record's
  own id (the original self-match bug). Disputed candidates surface in the
  review queue instead of being silently confirmed later.

### Surface wiring

- **Tool**: `save_memory` accepts `valid_from` / `valid_until` / `supersedes`
  with the same canonicalization and rejection rules; unparseable input is
  rejected outright because silently dropping a bound would recall a
  time-limited fact forever.
- **Extraction**: candidates produced by background extraction carry the
  temporal fields through the pipeline unchanged.
- **Product write path / API**: `ProductMemoryTopic` and the create/update
  requests carry the temporal fields; inverted intervals and non-canonical
  input are rejected as `ProductInvalidInput` at the boundary; OpenAPI
  snapshot regenerated (`apps/api/openapi.json`).
- **Web**: the memory editor exposes supersession and validity-window inputs
  with explanatory copy in both locales; the detail view shows temporal
  metadata rows conditionally; superseded topics carry a list badge.
  Critically, the confirmation flow builds its write from the detail draft,
  so confirming a candidate *carries its temporal claims* rather than
  dropping them.
- **Legacy file backend**: temporal fields round-trip through frontmatter;
  shingles, cascade and window-aware recall are SQLite-only — legacy mode
  degrades to ignoring the temporal metadata (documented in the user guide).

## Design decisions recorded

See `docs/decisions.md` entry "2026-12-01 Temporal facts live in the payload;
supersession is orthogonal to status; erasure recognizes content, not
provenance". In short: derivations table rejected (unverifiable completeness,
false confidence), fifth status rejected (supersession is a fact about the
world, not about admission), input canonicalization over rejection (fail
toward precision, never toward silently widening recall), hashes-only erasure
state (the erasure mechanism must not itself become a copy of the secret).

## Verification

| Check | Result |
| --- | --- |
| `cargo test -p rove-state memory` | 125 passed, 0 failed — including 9 new store tests (supersession marks and recall exclusion, strict-vs-lenient application, candidate defers until confirmation, valid-window exclusion, inverted/non-canonical rejection, cascade disputes echoes not evidence-sharers, cascade never disputes confirmed, shingle capture at deletion, tombstone scrub preserving shingles, `history_at` resolution across revisions and tombstones) and 2 new worker tests (end-to-end verbatim-prose redaction with idempotence and shingle consumption; non-echoing prose and short files untouched) |
| `cargo test -p rove-engine` | 129 passed, 0 failed (lib) — invalidation tests updated for the temporal record shape |
| `cargo test -p rove-integration-tests` | 216 + 329 + 1 passed, 0 failed — including the new `memory_temporal` module: tool temporal arguments land in the record and survive confirmation; inverted/unparseable/self-superseding input rejected at the tool boundary; confirmation-time supersession applied through the product write path |
| `cargo test -p rove-api -p rove-app-bootstrap --lib` | 263 + 105 passed, 0 failed |
| `ROVE_CONFIG_ROOT=<isolated> cargo test -p rove-cli` | 197 passed, 0 failed |
| `cd apps/web && pnpm test && pnpm typecheck` | 1264 passed (138 files), typecheck clean — memory settings coverage updated for the temporal editor fields |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | clean |

All Rust numbers were produced in this worktree's isolated `target/`
directory — the shared-target contamination trap documented in the
context-invalidation report applies to every stage of this series.

### Notable false alarm during validation

`the superseded fact leaves current recall` initially failed and was
investigated as a possible recall-exclusion defect. Root cause was the FTS
query itself: search terms join with OR semantics, so the probe query
"established arrangement" matched the successor record on "arrangement"
alone. Recall exclusion of superseded records was correct all along; the
test now probes with a term unique to the superseded fact. This is worth
recording because OR-semantics will surprise any future test author probing
recall exclusion with multi-word queries.

## Known limits

- **Prose derivations remain unattributable.** Shingling catches verbatim
  copies of 96+ normalized bytes; paraphrases, summaries and short quotes
  fall below the coverage theorem and rely on the standing correction caveat
  from the invalidation stage. This is the deliberate precision-over-recall
  trade: false-positive redaction of operator files would be worse than
  missed paraphrases.
- **The scan is workspace-scoped.** Files outside the workspace, editor
  swap/backup files, and provider-side conversation history are outside
  erasure reach — deletion can never retract bytes already transmitted.
- **Shingles accumulate per deletion.** A memory edited many times before
  deletion contributes shingles for every revision (bounded by the 2048
  cap); the table grows monotonically with deletions. Scrubbing tombstones
  intentionally keeps shingles — they are the anti-revival mechanism.
- **Cascade is one-shot at deletion time.** A candidate created *after* the
  deletion that echoes the deleted content is not retroactively flagged —
  but its content is still shingled in the workspace scan sense only if it
  lands in files; candidates quoting deleted content wholesale are caught
  by the extraction-time overlap checks instead.
- **Legacy degradation.** The file backend carries temporal frontmatter but
  cannot enforce windows, supersession exclusion, cascade or shingling;
  mixed-mode workspaces get the SQLite behavior only.
- **`history_at` cost** is linear in the slug's revision count with per-row
  timestamp parsing; revision counts are small in practice, and the CLI
  provenance path is operator-interactive, not hot.
