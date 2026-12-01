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
| `cargo test -p rove-api -p rove-cli -p rove-app-bootstrap -p rove-state` | all suites pass; one flaky `config::tests::project_config_rejects_provider_options` failure under parallel batch load passed on isolated and full-suite re-run (environment-variable contention, unchanged test) |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | clean |
| `python3 scripts/memory-sqlite-smoke.py` (built CLI) | all checks pass, including updated v6 migration fixtures: v3 upgrade preserves pre-existing grants while new purposes default deny, v1/v2 fixtures reconstruct columns correctly |
| `pnpm typecheck` + `pnpm test` (apps/web) | typecheck clean; 1264/1264 tests pass |
| `pnpm playwright test tests/e2e/settings.spec.ts` | 14/14 pass (memory permissions UI with the fifth grant) |
| OpenAPI snapshot | regenerated with `ROVE_UPDATE_OPENAPI=1`; `background_extraction` present in both permission schema and update request |
| 13 new extraction regression tests | forward-only watermark, cursor halt/catch-up across in-flight blockers, verbatim commit, forged/paraphrased/repeated fragment refusal, malformed-output retry-then-dead-letter, grant revocation cascade + execution-time fence, exact-content dedup, overlap refusal (cross-run and same-batch), in-flight requeue without budget spend, empty-transcript completion, provider-failure backoff |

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
Findings and their resolution: see the review section appended below after
the review completed.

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
