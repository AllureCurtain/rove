# Opt-in SQLite memory authority — validation

Date: 2026-11-30, macOS arm64. Branch: `feature/memory-sqlite`, stacked on
`b2d26b5` / `feature/memory-subsystem` (PR #141). This is the storage stage,
not acceptance of every mechanism in the nine-part source article.

## Accepted behavior

- Existing workspaces keep file memory until an operator explicitly applies
  migration. Preview does not create directories or change source files.
- Converted workspace tool, product/API, debug and automatic-recall reads use
  the authoritative SQLite record, even if topic Markdown is edited or missing.
- Identity/revisions, FTS5 entries and latest-revision view repair jobs commit
  together. Timestamp CAS and invocation retry checks preserve newer revisions.
- Confirmed-only automatic recall, labelled candidate search and model overwrite
  protection remain consistent across the two backends.
- Deletion clears current/prior bodies and search entries, reserves the slug,
  and excludes exact normalized prior bodies/invocation references from replay.
- Missing, corrupt, foreign and newer databases fail conservatively. Incomplete
  import transactions can resume. Derived-view failures retain repair jobs.
- CJK FTS5 search reaches topics beyond the 200-line navigation. Stale indexed
  revisions cannot supply current facts. Repair rebuilds FTS and file views.

## Commands and observations

All Rust commands used `TMPDIR=/private/tmp` on this host. Counts in this table
overlap for filtered integration suites; do not sum them as unique tests.

| Check | Command | Result |
| --- | --- | --- |
| State/tools unit suites | `cargo test -p rove-state -p rove-tools --lib` | 175 state + 124 tools passed; includes 12 new store regressions |
| CLI commands, configuration and maintenance | `cargo test -p rove-cli --lib cli::` | 59 passed, including argument and missing-target boundary cases |
| Memory + Engine contracts | `cargo test -p rove-integration-tests --test it memory_` | 32 passed |
| Memory HTTP contracts | `cargo test -p rove-integration-tests --test api product_memory_` | 8 passed, including the same CRUD/filter/CAS flow on SQLite and Markdown |
| Dependency architecture | `cargo test -p rove-integration-tests --test it workspace_architecture::` | 4 passed |
| Tool safety | `cargo test -p rove-integration-tests --test it tool_safety::` | 16 passed |
| OpenAPI consistency | `cargo test -p rove-integration-tests --test api openapi_snapshot` | 1 passed; no API schema changes |
| Formatting | `cargo fmt --all --check` | passed |
| Affected Clippy targets | `cargo clippy -p rove-state -p rove-tools -p rove-cli -p rove-integration-tests --all-targets -- -D warnings` | passed |
| Actual CLI build | `cargo build -p rove-cli` | passed |
| CLI process acceptance | `python3 scripts/memory-sqlite-smoke.py /absolute/path/to/target/debug/rove` | all six checks passed, including symlinks on this host |

The CLI acceptance script creates disposable workspace/data/config/trust roots,
selects `fake`, does not use provider credentials, and removes its fixtures. It
verifies read-only preview, two simultaneous migration processes (one apply,
one already-enabled result), status/repair, missing authority refusal, explicit
project trust and missing-target symlink escape rejection. No real user memory
was converted. An earlier manual run observed the same base lifecycle.

Store regressions additionally cover LF/CRLF legacy admission, unknown states,
tombstone imports, source-body and invocation replay, stale user CAS, old model
invocation retries after later edits, damaged derived files, durable latest-view
retry, FTS repair, Chinese/English queries, FTS syntax inputs, multiline/long
automatic task recall, UTF-8 boundaries, 64 KiB JSON escaping, source budgets,
interrupted transaction rollback, and database/sidecar symlink and hardlink
rejection. They are deterministic tests, not a search-quality benchmark.

## Fresh review

The independent review required by `docs/development.md` found four concrete
problems and reproduced them with separate disposable probes:

1. **P1:** a missing configured directory could follow a workspace symlink
   ancestor outside the workspace. CLI maintenance now calls the existing
   foundation write-boundary resolver before creating anything.
2. **P2:** applying explicit-search query rejection to full user tasks lost
   automatic recall for multiline/long inputs. Automatic recall now normalizes
   control characters and bounds UTF-8 task text; explicit search stays strict.
3. **P2:** CLI maintenance dropped `--trust-project`, selecting a different
   directory from the runtime. It now forwards that configuration override.

4. **P2:** normalizing `uncreated/../memory` only in maintenance could activate
   a different usable path from the runtime. Maintenance now rejects parent-dir
   components before normalization, including with external paths enabled.

All four have regression coverage and were independently accepted on recheck.
The final reviewer ran 16 separate CLI probes for relative/absolute parent-dir
paths, preview/apply/status/repair and both external-path settings; each refused
without creating an authority or intermediate directory. Original independent
multiline/long-task recall, project trust and symlink probes also passed after
fixes. No remaining actionable issue was reported in the reviewed fixes. The
reviewer did not repeat the entire API/tool suite or a cross-platform matrix.

## Verification limits and baseline failures

The full CLI library suite was also attempted: 193 of 195 tests passed. Two
unmodified TUI successor-launch tests failed locally:

- `tui_launch_drains_a_queued_successor_left_by_a_prior_final_turn`: timeout.
- `tui_launch_starts_a_successor_claim_whose_reserved_run_never_started`: run
  status `error` instead of `done`.

Both failures reproduced with `cargo test -p rove-cli --lib tui_launch_ --
--test-threads=1` on the **clean original `b2d26b5` worktree**, with the same
failure sites. They are not attributed to this storage diff. No test was removed,
ignored or weakened; the full CLI suite is not claimed green locally. The
foundation PR's Linux Rust and Web CI checks passed before this continuation.

This validation is local macOS. Windows/Linux filesystem/crash behavior,
installed Desktop, real-provider quality and search latency/accuracy were not
measured. No Web UI changed in this stage; HTTP contracts exercise the current
Settings data path, and prior-stage browser evidence remains separate.

There is no autonomous extraction/consolidation worker, embedding/RRF backend,
bitemporal fact selection, purpose revocation or removal from already loaded
messages/contexts. Exact-body/source exclusion is not semantic or derivation
erasure. File views can lag if blocked; arbitrary file reads, other artifacts,
backups, summaries, traces and provider caches remain outside this boundary.
