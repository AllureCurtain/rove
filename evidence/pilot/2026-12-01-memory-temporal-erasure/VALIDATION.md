# Memory temporal facts, supersession and derivation erasure validation

Date: 2026-12-01. Branch: `feature/memory-temporal-erasure`, stacked on
`feature/memory-context-invalidation` at `3299eff` (merged in at `dded876`).
Keep the experimental memory series isolated and in draft pending owner review.

## Blind-review response (2026-12-01, post-review revision)

The independent adversarial review of this stage (35 purpose-built
reproductions) confirmed the temporal/supersession core but found twelve
defects — four of them undermining the erasure headline — plus five false
claims in the original text of this report. The body below is updated to
post-fix truth, with inline *(corrected: see review response)* markers where
the original text was refuted — the pre-review committed revision preserves
the original claims as written.

**Fixed in the review-response commit:**

- **D1 — `history_at` errored on pre-deletion instants.** Erasure blanks
  pre-deletion version payloads by design; the decode failure propagated as
  a spurious corruption error for exactly the question the feature exists
  to answer. Pre-deletion instants now resolve to an erased marker revision
  (identity and interval intact, content absent, explanatory status note).
- **D2 — one unreadable session note permanently aborted erasure.** A
  non-UTF-8 `.md` file failed the whole scan job, which dead-lettered after
  retries and left verbatim copies in every healthy file forever. The scan
  now isolates per-file errors: unreadable/binary files skip with a
  warning, healthy files redact, and the job completes.
- **D3 — the shingle cap filled oldest-first.** The cap of 2048 was
  consumed in primary-key order, starving the newest (most quoted)
  revision. The shingle scan now reads revisions newest-first, and a test
  saturating the cap with two 64 KiB revisions pins the geometry.
- **D4 — verbatim copies leaked their tail.** Stride-only generation never
  covered the content's final up-to-stride bytes, so even a perfect copy
  kept tail words verbatim. Generation now adds one end-aligned window; a
  regression test reproduces the review's exact escape shape. The sub-64
  byte gap (short memories yield no shingles) is a deliberate
  false-positive trade, now documented plainly below rather than implied.
- **D5 — disputed records bypassed first-application strictness.** The
  leniency computation keyed on the prior revision's *status*, so a
  disputed record's first supersession application could skip silently and
  leave two conflicting facts current. Leniency is now computed only from
  the target's own mark — an edge either applied once (carried edits may
  skip) or never did (strict failure), independent of lifecycle path.
- **D6 — CLI/TUI-only users got no prose scanning.** The worker pass ran
  only inside the API host's tick or the manual command. Launching the TUI
  now drains one bounded pass over the workspace store in a detached
  background task — erasure convergence for hosts that never run the API.
  Extraction stays host-driven: it needs a provider call.
- **D8 — legacy product writes destroyed temporal claims.** The legacy
  renderer emitted no temporal frontmatter, so confirming a candidate in a
  Markdown workspace silently dropped every temporal claim, and the write
  equality check ignored the fields, making temporal-only edits silent
  no-ops. Both fixed; legacy now round-trips the claims (enforcement
  remains SQLite-only, as documented).
- **D9 — spaceless scripts were wholesale-redacted.** Word snapping treated
  an entire CJK note as one word. Snapping is now script-aware: characters
  of spaceless scripts (CJK ideographs, kana, hangul) are word units, so
  over-redaction bounds at a few glyphs; alphabetic scripts keep
  space-delimited words (multi-byte letters like `é` stay inside words).
- **D10 — scan-cap semantics.** Files beyond the cap are permanently
  unscanned (completion consumes shingles); the cap is now sized as a fleet
  bound (4,096 newest files) rather than implying per-pass paging, and the
  semantics are documented.
- **D11 — extraction silently dropped unparseable bounds.** A candidate
  with an unparseable valid-time bound is now skipped wholesale
  (canonicalize-or-skip); migration import drops unparseable legacy bounds
  with a loud trace instead of silence.
- **D12 — minor:** the supersession error message no longer says
  "unconfirmed" for targets that may legitimately be disputed; redaction
  rewrites preserve the original file's permission bits instead of widening
  to the umask default.

**Refuted claims corrected in the original text below:** normalization is
whitespace-only, never case-folded (a lowercase copy of an uppercase memory
does not match — see the test pinning this); the cascade test is exact
whitespace-normalized content equality, not substring containment; the
legacy write path did not round-trip temporal fields until D8; extraction
did not carry temporal fields unchanged until D11.

**Review observations accepted as design, documented here rather than
"fixed":** an exact-echo disputed candidate cannot be re-confirmed
unchanged, because content exclusion is what deletion means — the override
is editing the content, and the cascade comment now says so; `superseded_by`
is un-removable by design (anti-revival); erasure of content under 64
normalized bytes is impossible by overlap without false positives — the
floor is documented, not hidden.

## Report body (updated to post-fix truth)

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
  can answer "what did memory claim at time T". Pre-deletion instants of a
  deleted record resolve to an erased marker revision: identity and time
  interval intact, content absent by design, with an explanatory status note
  *(corrected: the original implementation errored on exactly these instants
  because erasure blanks the pre-deletion version payloads — see review
  response)*. The CLI exposes it as `rove memory provenance <slug> --as-of
  <instant>`, still metadata-only and content-free.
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
  (whitespace-collapsed with a byte-indexed position map back to the
  original — case is never folded, so a case-shifted copy does not match;
  *(corrected: the original text claimed case folding that never existed,
  see review response)*) and hashed in 64-byte windows at stride 32 —
  SHA-256 hex, stored in `memory_erasure_shingles` (schema v7), capped at
  2048 shingles per memory collected newest-revision-first so the
  most-quoted revision is always fully covered *(corrected: the original
  implementation filled the cap oldest-first, starving the newest revision —
  see review response)*. Hashes only: the deleted content itself is never
  retained. Generation tiles the fixed-stride windows plus one end-aligned
  tail window, so a full verbatim copy matches edge to edge *(corrected:
  stride-only generation never covered the content's tail — see review
  response)*. The stride-32 generation guarantees any copied run of 96
  normalized bytes fully contains one generation window, so verbatim
  paragraphs are always detectable while phrase-scale overlap is not
  (deliberate precision-over-recall). Content shorter than 64 normalized
  bytes yields no shingles at all — erasure by overlap is impossible at that
  scale without false positives; the floor is stated, not hidden.
- **Worker scan.** The existing deletion worker pass scans workspace files
  (bounded at 256 KiB and 4,096 newest files — files beyond the cap are
  permanently unscanned because completion consumes shingles; the cap is a
  fleet bound, not per-pass paging) with a byte-step scan over the
  normalized text; unreadable or non-UTF-8 files skip with a warning while
  the rest of the scan completes *(corrected: the original implementation
  aborted the whole scan job on the first unreadable file, dead-lettering
  it and leaving every healthy file's copies in place — see review
  response)*. Matches snap to word boundaries — script-aware: characters of
  spaceless scripts (CJK ideographs, kana, hangul) are their own word units,
  bounding over-redaction to a few glyphs, while space-delimited scripts
  snap on spaces *(corrected: pure space-snapping treated an entire
  spaceless-script file as one word and redacted it wholesale for a single
  embedded copy — see review response)* — and the rewrite replaces matched
  spans with `[memory-derived content redacted]`, preserving the file's
  permission bits. Idempotent: the marker itself contains no shingles, so a
  second pass is a no-op. Unrelated content around the match is preserved
  byte-exactly (word-boundary snapping extends the redaction to whole words,
  never into neighboring lines).
- **Candidate cascade.** Deletion also disputes *candidate* memories whose
  content echoes the deleted record — exact whitespace-normalized content
  equality only *(corrected: the original text said "substring/normalized
  containment"; the test never was a containment test — see review
  response)*, never evidence-overlap (two memories quoting the same session
  is not derivation), never confirmed memories (a human confirmed them; the
  cascade must not override that judgment), and never the deleted record's
  own id (the original self-match bug). Disputed candidates surface in the
  review queue instead of being silently confirmed later — and an
  exact-echo disputed candidate cannot be re-confirmed unchanged, because
  content exclusion is what deletion means; the operator override is editing
  the content first.

### Surface wiring

- **Tool**: `save_memory` accepts `valid_from` / `valid_until` / `supersedes`
  with the same canonicalization and rejection rules; unparseable input is
  rejected outright because silently dropping a bound would recall a
  time-limited fact forever.
- **Extraction**: candidates produced by background extraction carry the
  temporal fields through the pipeline — a candidate with an unparseable
  valid-time bound is skipped wholesale (canonicalize-or-skip, never drop)
  *(corrected: the original implementation silently dropped the unparseable
  bound and admitted the candidate windowless — see review response)*.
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
- **Legacy file backend**: temporal fields round-trip through frontmatter —
  enforcement (shingles, cascade, window-aware recall) is SQLite-only;
  legacy mode records and preserves the temporal metadata without enforcing
  it (documented in the user guide) *(corrected: until the review-response
  fixes, the legacy write path emitted no temporal frontmatter at all, so
  confirming a candidate in a Markdown workspace silently destroyed its
  temporal claims, and the write equality check ignored the fields, making
  temporal-only edits silent no-ops — see review response)*.

## Design decisions recorded

See `docs/decisions.md` entry "2026-12-01 Temporal facts live in the payload;
supersession is orthogonal to status; erasure recognizes content, not
provenance". In short: derivations table rejected (unverifiable completeness,
false confidence), fifth status rejected (supersession is a fact about the
world, not about admission), input canonicalization over rejection (fail
toward precision, never toward silently widening recall), hashes-only erasure
state (the erasure mechanism must not itself become a copy of the secret).

## Verification

Numbers below are the post-review-response runs; the pre-review matrix is in
the original committed revision. The review-response additions pin every fix:
the unreadable-file scan isolation, the tail-window coverage regression
shaped exactly like the review's escape, the spaceless-script snapping bound,
the cap saturation geometry (newest fully covered, oldest spillover only),
the erased-marker `history_at` resolution, the strict-first-application
supersession from a cascade-disputed record, the extraction
canonicalize-or-skip path (offset canonicalization probed with its own run
because extraction jobs are one-shot), the whitespace-only normalization
semantics, and the legacy temporal round-trip through the product write path.

| Check | Result |
| --- | --- |
| `cargo test -p rove-state memory` | 132 passed, 0 failed — the original temporal tests plus the review-response pinning tests above |
| `cargo test -p rove-engine` | 129 passed, 0 failed (lib) |
| `cargo test -p rove-integration-tests` | 216 + 330 passed, 0 failed — `memory_temporal` including the legacy temporal round-trip test |
| `cargo test -p rove-api -p rove-app-bootstrap --lib` | 263 + 105 passed, 0 failed |
| `ROVE_CONFIG_ROOT=<isolated> cargo test -p rove-cli` | 197 passed, 0 failed |
| `cd apps/web && pnpm test && pnpm typecheck` | 1264 passed (138 files), typecheck clean |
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
  from the invalidation stage. Content under 64 normalized bytes produces no
  shingles at all — erasure by overlap is impossible at that scale without
  false positives. Normalization never folds case, so a copy re-cased by an
  editor or the model also escapes. This is the deliberate
  precision-over-recall trade: false-positive redaction of operator files
  would be worse than missed paraphrases.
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
- **The scan budget is a fleet bound, not paging.** At most the 4,096 newest
  workspace files under 256 KiB are scanned per pass; because deletion
  completion consumes the record's shingles, files beyond the cap are never
  scanned at all — not deferred, absent. The cap is sized well beyond any
  plausible workspace prose corpus, but the semantics are a limit, not a
  queue.
- **Scan drainage is host-driven.** The erasure scan runs inside the API
  host's memory worker tick, once per TUI launch (a detached background
  pass), or via `rove memory worker`. A host that only ever runs one-shot
  non-TUI CLI invocations (`rove exec`) does not drain; extraction and
  deletion completion likewise remain host-driven. Erasure is convergent
  maintenance, not synchronous deletion — that doctrine is unchanged.
