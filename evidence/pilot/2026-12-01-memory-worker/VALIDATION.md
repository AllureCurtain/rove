# Memory worker queue validation

Date: 2026-12-01. Branch: `feature/memory-worker`, stacked on
`feature/memory-evidence-links` / #145 at `e61ce66`.
Keep the experimental memory series isolated and in draft pending owner review.

## Delivered capability

Memory schema version 5 adds `memory_worker_jobs` (deterministic idempotency
keys, leased claiming, bounded retries with capped exponential backoff, dead
letters) and `memory_worker_cursors` (incremental-scan positions, schema-only
at this stage). The explicit v4 → v5 upgrade preserves all grants, their
revision, the memory epoch and record bytes, and backfills erasure jobs for
pre-existing tombstones.

Deletion commits the asynchronous half of erasure atomically: tombstone,
revision-payload erasure, FTS cleanup, exclusion hashes and the
`erasure_cleanup` job land in one transaction. The worker re-verifies the
tombstone before touching the file view, removes only a regular file or
symlink occupant, and dead-letters foreign directories instead of recursive
deletion. Claiming fences on the attempt counter; expired leases are redriven
exactly once; actions are idempotent across the crash window between the file
removal and the completion commit.

The API host drains the queue for up to 32 product workspaces every 30 seconds
(bounded 32-job passes); `rove memory worker` runs the same pass manually and
`memory status` reports queue counters. Commit-time inline materialization is
unchanged — the worker is the convergence path. The `extraction` kind is
schema-reserved without a producer; premature rows dead-letter without
touching content. No new purpose grant: the worker never exposes memory
content to a model.

## Design decisions recorded

- Worker timestamps use fixed-width UTC RFC 3339 (`SecondsFormat::Nanos`).
  chrono's default formatting drops fractional seconds for whole seconds,
  which would sort a same-second fraction *before* the whole second
  lexicographically and break lease-expiry comparisons.
- Completion/failure fencing matches on the post-claim attempt counter, so a
  stalled worker cannot complete or fail a job that a peer re-claimed.
- Erasure acts on the derived file only. Database content erasure already
  commits synchronously; the file is the last place partial memory content
  could survive a publication failure.

## Verification

Rust tests use `TMPDIR=/private/tmp` for this machine's canonical macOS
temporary root. CLI unit acceptance additionally uses disposable
`ROVE_CONFIG_ROOT` and `ROVE_PROJECT_TRUST_STORE` paths, with inherited
`ROVE_*` variables removed.

| Check | Result |
| --- | --- |
| `cargo test -p rove-state --lib` | **219 passed** (+10 worker queue tests: atomic enqueue, idempotent erasure, crash-window replay, lease expiry redrive, attempt fencing, backoff dead-lettering, non-tombstone/missing-target refusal, premature extraction dead-letter, v4→v5 preservation + tombstone backfill, view drain ordering) |
| `cargo test -p rove-state -p rove-tools -p rove-engine -p rove-app-bootstrap -p rove-product-store -p rove-api --lib --quiet` | passed |
| `cargo test -p rove-engine --tests --quiet` | **passed** (320 in the aggregated integration target) |
| `cargo test -p rove-integration-tests --test it memory_/session_evidence::` | **37 + 11 passed** |
| `cargo test -p rove-integration-tests --test api product_memory/openapi_snapshot` | **11 + 1 passed**, unchanged snapshot |
| `cargo test -p rove-cli cli:: --quiet` with isolated configuration | **60 passed** |
| `python3 scripts/memory-sqlite-smoke.py` against the built binary | **14 checks passed** including the new bounded-worker/bogus-erasure check |
| `cargo check --workspace --all-targets` | clean |
| `cargo fmt --all --check` / `cargo clippy --workspace --all-targets -- -D warnings` | both clean |

## Reviewed invariants (self-review pass, pre-blind-review)

- `fail_job` parameter count mismatch (dead path 3 params vs retry path 4)
  was caught by the dead-letter test, not by inspection — fixed before commit.
- Variable-width RFC 3339 ordering hazard found by reasoning before any test
  failure; fixed by fixed-width formatting and documented in code.
- Claim scan uses `ORDER BY id LIMIT 1`; SQLite write serialization makes the
  conditional claim update atomic across processes sharing the store barrier.

## Known limits at this stage

- Extraction/consolidation job kinds have no producer; cross-session consent,
  derivation-aware erasure and active-context invalidation remain future
  stages as documented in `docs/memory-subsystem.md`.
- A revoked or deleted purpose does not cancel already-completed erasure work
  (erasure is a cleanup obligation, not a controlled read).
- TUI/CLI sessions do not run a periodic tick; their commits drain inline and
  convergence completes on the next API run or `memory worker` invocation.
