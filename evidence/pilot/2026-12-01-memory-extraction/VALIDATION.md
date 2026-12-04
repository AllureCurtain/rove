# Memory background extraction validation

Date: 2026-12-01. Branch: `feature/memory-extraction`, stacked on
`feature/memory-worker` at `6032616`; stage commit `3e44a3b`.
Keep the experimental memory series isolated and in draft pending owner review.

## Delivered capability

Memory schema version 6 adds the `background_extraction` purpose grant
(default deny on upgrade, every pre-existing grant byte preserved) and
`content_hash` on memory records (backfilled for live content). Extraction is
the asynchronous half of dual-path writing:

- **Forward-only consent.** The first scan after enabling seeds a watermark at
  the newest run and never sweeps pre-existing history — including runs still
  in flight at that moment, a deliberate accept. From then on a cursor scans
  terminal runs (`done`/`error`/`cancelled`/`interrupted`) in identifier
  order, 64 per pass. The cursor advances contiguously past terminal runs
  only: an in-flight run halts the advance without halting the window, and
  `extraction:{run_id}` idempotency keys make rescanning free. Enqueue and
  cursor advance commit in one transaction with the grant re-read inside it.
- **Host-driven execution.** rove-state cannot depend on a model runtime, so
  the API tick (now rotating through at most 32 workspaces per tick so larger
  fleets cannot starve) and `rove memory worker` inject the workspace's
  configured model as a closure. Each model call runs on its own scoped
  thread with its own current-thread runtime because `block_on` panics in
  every async context these hosts use — verified empirically.
- **Distrustful admission.** Every evidence fragment must copy one window of
  one projected redacted transcript message (≤24 user/assistant messages,
  ≤16 KiB, end-of-run preferred) verbatim and uniquely; paraphrases and
  repeated fragments attest nothing. Byte-identical live content is refused
  through `content_hash` (exact-echo feedback-loop closure); fragments
  overlapping any existing revision's source messages are skipped as
  dependent evidence; both grants are re-validated inside the commit
  transaction; revocation deletes uncommitted jobs in the revocation
  transaction. Candidates always stay `status: candidate` — human
  confirmation. Malformed model output retries within the normal backoff
  budget; individually unverifiable candidates skip without failing the job;
  a run that never terminates requeues on a fixed delay and dead-letters
  after ~36 h in flight instead of pinning the queue.

Worker-stage blind-review fixes land in this commit: erasure now converges to
absence through the view pipeline (inline drain, worker job and `memory
repair` all end at a missing file — no tombstone-stub resurrection), the
erasure removal validates the `topics` parent layout against symlink escape,
the claim scan uses fixed-width timestamps like every stored value, and
`rove memory worker --redrive-dead` implements the documented dead-letter
recovery path.

## Design decisions recorded

- **Consent watermark semantics**: pre-enablement history is never extracted,
  even runs in flight at the seed moment. Runs at or below the watermark are
  permanently out of scope; there is no operator opt-in for retrospective
  sweeps at this stage.
- **Extraction is its own consent scope**: it is runtime admission, not an
  interactive session read, so `session_retrieval` does not gate it; the
  interactive evidence tools remain session-bound.
- **`source: extraction`** joins the record provenance vocabulary with
  `source_ref: extraction:{run_id}:{slug}` invocation identity, so a retried
  job can neither double-commit nor roll a topic back (same rule as
  interactive invocations).
- **Fragment uniqueness**: a fragment must occur exactly once in its cited
  message. Repetition attests no single window, so ambiguous evidence is
  refused even though either offset would verify.
- **Residual risks documented in `docs/memory-subsystem.md`**: prompt
  injection through transcript content (mitigated, not eliminated, by the
  fixed output contract and verbatim verification), paraphrase-level recall
  echo (exact dedup cannot catch it), trace forgery by a write-capable model
  (the `.rove` directory is already fully corruptible by any shell-capable
  model; evidence links attest content knowledge, not observation).

## Verification

Rust tests use this machine's shared cargo target at
`/Users/yao/dev/projects/rove/target`. Web tests ran against an offline
`pnpm install` inside the worktree (the store was warm).

| Check | Result |
| --- | --- |
| `cargo test -p rove-state --lib` | 232 passed, 2 failed — both are `state::index::tests::external_commit_guard_*`, unchanged pre-existing environment failures that fail identically on the main checkout (`SQLITE_CANTOPEN_SYMLINK` through macOS `/var`→`/private/var`); verified by running the same tests in `/Users/yao/dev/projects/rove` |
| `cargo test -p rove-integration-tests` | 216 + 320 + 1 passed, 0 failed (includes session-evidence, memory, API-contract, OpenAPI-snapshot and workspace-architecture contracts) |
| `cargo test -p rove-api -p rove-cli -p rove-app-bootstrap -p rove-state` | all memory-relevant suites pass; two TUI redrive tests (`tui_launch_starts_a_successor_claim_*`, `tui_launch_drains_a_queued_successor_*`) fail identically on the unmodified main checkout at `53e82a2` — pre-existing failures unrelated to the memory series, verified by reproduction in `/Users/yao/dev/projects/rove` |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `python3 scripts/memory-sqlite-smoke.py` (built CLI) | all checks pass, including updated v6 migration fixtures: v3 upgrade preserves pre-existing grants while new purposes default deny, v1/v2 fixtures reconstruct columns correctly |
| `pnpm typecheck` + `pnpm test` (apps/web) | typecheck clean; 1264/1264 tests pass |
| `pnpm playwright test tests/e2e/settings.spec.ts` | 14/14 pass (memory permissions UI with the fifth grant) |
| OpenAPI snapshot | regenerated with `ROVE_UPDATE_OPENAPI=1`; `background_extraction` present in both permission schema and update request |
| 19 extraction regression tests (expanded after review) | forward-only watermark, in-flight enqueue + no window starvation across a 70-run backlog, verbatim commit, forged/paraphrased/repeated fragment refusal (ASCII and CJK), malformed-output retry-then-dead-letter, grant revocation cascade + execution-time fence, revoke-reseed re-enables forward-only, proposals-off never spends the model, whitespace-normalized dedup, overlap refusal (cross-run and same-batch), in-flight requeue without budget spend, empty-transcript completion, provider-failure backoff, input-inherent permanent settlement, serialized-budget projection |

## Live-environment validation (real traces, fake model)

Against a disposable DeepSeek-profile workspace the full pipeline ran on real
terminal-run traces produced by `rove exec`: the first scan seeded the
forward-only watermark exactly as designed (3 pre-existing runs skipped);
after fixing the CLI's unrebased state directory — `memory worker` read the
legacy `.rove` index instead of the contract-layout one, a real defect caught
only by this end-to-end pass — the scan enqueued all 3 terminal runs and the
extraction pass completed all 3 jobs with the deterministic fake model
(zero candidates, correct shape). A forged run row whose trace header carries
a mismatched run identity was scanned, refused at trace verification, and
dead-lettered without any candidate or model output mattering — the
`untrusted_session_evidence` boundary holds end to end.

A real-provider extraction run is blocked on funding, not implementation:
the supplied DeepSeek account answers HTTP 402 insufficient balance, and no
local Ollama is installed on this machine. Semantic extraction quality
therefore remains unmeasured; the structural pipeline, consent watermark,
trace verification and queue lifecycle are validated.

## Independent review

A fresh adversarial review of the stage diff ran against ten invariants
(consent watermark, cursor skip analysis, grant lifecycle windows, verbatim
verification soundness, dedup soundness, invocation identity, the four
worker-fix claims, host-driver threading, SQL bindings, projection bounds).
It returned nine CONFIRMED findings, six PLAUSIBLE findings, and verified
twelve invariants correct (scan SQL and bindings, cursor arithmetic, empty-
workspace seeding, revocation transaction ordering, cross-message citation
refusal, verbatim match positions, invocation identity, erasure convergence,
rotation arithmetic, host threading, parse/admission caps, fixed-width
timestamps). All nine confirmed findings are fixed in this branch's
follow-up commit; the plausible findings are either fixed as defense in
depth or carried as documented residual risk:

- **C1 (fixed)**: fragment uniqueness scanning stepped one byte, so a
  multi-byte leading character ended the scan after the first hit and
  repeated non-ASCII fragments were silently admitted — exactly the CJK
  content this subsystem is built for. The scan now advances one character
  (UTF-8 width from the lead byte). Regression test covers repeated and
  unique CJK fragments.
- **C2 (fixed, design change)**: the scan enqueued only terminal runs, so a
  parked in-flight run halted the cursor forever and terminal runs beyond
  the 64-run window behind it were never enqueued — a permanent skip the
  design explicitly promised impossible — while the not-ready/requeue
  machinery was unreachable dead code. Every scanned run is now enqueued;
  in-flight jobs requeue with fixed delay and dead-letters after the
  documented ~36h patience (`--redrive-dead` is the recovery path). The
  cursor advances past everything it hands to the queue. Regression test:
  one parked run plus a 70-run backlog drains fully in two passes.
- **C3 (fixed, two layers)**: the 16 KiB raw-text cap could not defend the
  host's 32 KiB provider budget because JSON escaping expands control
  characters up to six times, so legitimate transcripts deterministically
  burned all eight retries and dead-lettered. Projection now enforces a
  serialized-size budget (30 KiB) measured on the actual JSON per message,
  so selection stops before exceeding the envelope; and an oversize
  rejection at the host boundary is classified input-inherent
  (`InvalidInput`), settling permanently on the first attempt rather than
  burning the retry budget. Regression test: quote-dense transcripts project
  within budget and keep their extractable tail.
- **C4 (fixed, architectural)**: the extraction pass held the store — and
  with it the cross-process flock — across up to ~6 minutes of sequential
  model calls per workspace per tick, which structurally prevented the
  revocation transaction it was supposed to cooperate with and stalled all
  interactive memory operations on that workspace. `extraction_pass` is now
  a free function that opens a fresh short-lived store handle per queue
  phase (claim/prepare, finish); no handle crosses a model call. This also
  makes the in-transaction grant re-validation meaningful instead of dead
  code: the race it defends against can now actually occur. The CLI and API
  hosts pass the memory directory rather than an open store.
- **C5 (fixed, design change)**: revoking the grant deleted pending/running
  jobs but left the scan cursor, so re-enabling swept every run created
  during the revocation window — unconsented history — and resurrected the
  cancelled jobs. The revocation transaction now deletes the scan watermark
  with the jobs; re-enabling re-seeds forward-only at the newest run.
  Regression test covers revoke → new runs → re-enable → no sweep.
- **C6 (fixed)**: with `model_proposals` denied, extraction still projected
  transcripts, paid the provider, and produced output admission could only
  refuse. Execution now re-checks both grants before any model work and
  settles permanently without spending the model; revoking either grant
  cancels uncommitted extraction work in the revocation transaction, since
  extraction is impossible without both.
- **C7 (fixed)**: any error from candidate commit — including transient IO
  and corruption — was swallowed as a per-candidate skip, permanently losing
  extraction output. Admission outcomes (permission, deletion exclusions,
  identity collisions) still skip; genuine store errors now fail the job
  into the backoff budget.
- **C8 (fixed)**: `redrive_dead_jobs` reset `attempts=0`, breaking the
  monotonicity completion fencing depends on — a worker stalled since before
  the redrive could complete over re-claimed work when the counters
  collided. Redrive no longer rewinds the counter; a redriven job is a
  documented second chance whose next failure settles it again.
- **C9 (accepted, documented)**: dedup identity is whitespace-normalized,
  not byte-identical. The direction is safe — reformatting variants count as
  echoes, which *improves* feedback-loop closure — and the cost (refusing
  whitespace-only-distinct content) is now documented in the design doc, the
  module contract and user-facing text. Regression test pins the behavior.

Plausible findings: **P1** (clock regression can place new runs below the
watermark permanently — ULID ordering is the scan order) is documented as
residual risk in `docs/memory-subsystem.md`. **P2** (nominal tick cadence
under model latency) documented likewise. **P3** (TOCTOU between
`ensure_memory_layout` and the file removal) is inherent to path-based
removal without `openat2`-style resolution and minimal-impact as analyzed;
carried. **P4** (overlap-check cost grows with revision history) is a
scaling note, bounded in practice by the candidate/link caps; carried. **P5**
(transient trace-read failures dead-lettered) is fixed alongside C7:
structurally invalid traces still dead-letter, but other scan errors spend
the retry budget. **P6** is a non-issue at current caps (8 × 1 KiB fragments
fit inside the interactive 16 KiB total) and needs no code.

Assertion gaps the review named are closed in this commit: CJK repeated-
fragment uniqueness, in-flight window starvation, revoke-reseed reseed,
proposals-off execution refusal, serialized-budget projection, input-
inherent permanent settlement, and the smoke script's v6 `content_hash`
backfill verification (recomputing the whitespace-normalized SHA-256 in
Python against the upgraded fixture).

## Known limits carried forward

- No live-provider semantic run yet: the supplied DeepSeek account answers
  HTTP 402 (insufficient balance) and no local Ollama exists on this machine.
  Structural end-to-end validation against real traces passed; semantic
  extraction quality is queued as follow-up evidence once a funded key or
  local model is available.
- Paraphrase-level feedback prevention, temporal facts, derivation-aware
  erasure and active-context invalidation remain future stages per
  `docs/memory-subsystem.md`.
- Extraction cost is bounded (≤4 jobs/pass, ≤4 candidates/run, ≤16 KiB
  transcripts) but not yet measured against a real provider.
