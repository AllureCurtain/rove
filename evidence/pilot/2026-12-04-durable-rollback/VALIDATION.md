# Durable whole-turn rollback and CLI fork validation

Date: 2026-12-04. Platform: macOS arm64. Implementation is based on scoped approvals (`e29007c`). This record covers the durable checkpoint capability, not installed Desktop or real-provider acceptance.

## Behavior

First-party local Engine runs capture bounded external before/after manifests, including existing delete/move/apply_patch/shell and post-run hooks. Restoration is an operator operation with a preview fingerprint, whole-target conflict preflight, verified original objects, non-recursive removals and a durable intent journal. Restart never replays interrupted effects. Live/overlapping/unfinished turns refuse rollback. Secret paths/content, links and over-budget snapshots are excluded or explicitly unavailable. Retention/discard never deletes canonical run history.

CLI `revert`, `checkpoints list/discard` and `fork` share the runtime stores. Fork source validation is shared with API, preserves compacted context, and executes through the existing Engine in a fresh session/job/run.

## Automated results

All Rust commands used canonical `TMPDIR=/private/tmp`.

- `cargo fmt --all --check`: PASS.
- `cargo test -p rove-foundation -p rove-state -p rove-engine -p rove-app-bootstrap -p rove-cli -p rove-api --lib`: 987 PASS (91 foundation, 180 state, 122 Engine, 120 bootstrap, 202 CLI, 272 API).
- `cargo test -p rove-engine --test workspace_checkpoint_contract`: 4 PASS. Covers actual built-in tool mutations and restart restore; post-run hook coverage at terminal boundary; abandoned streams; native live background-process refusal. The last test is Unix-only; the first three also run in Windows CI.
- `cargo test -p rove-integration-tests --test api fork`: 7 PASS, including completed historical sources after successors, source refusal, child independence and compaction/message truncation.
- `cargo test -p rove-integration-tests --test it workspace_architecture`: 4 PASS.
- Affected-package `cargo clippy ... --all-targets -- -D warnings`: PASS. The added background test also passed targeted clippy.
- `cargo build -p rove-cli`: PASS.

An initial architecture command named a nonexistent test target; corrected to the `it` target with the `workspace_architecture` filter. No test was removed or relaxed.

## Real CLI process smoke

Used the built binary with isolated temporary workspace/config/trust/data roots and offline Fake. Executed source run, rollback preview, wrong-fingerprint refusal, apply, repeated apply, fork, list and discard. PASS: distinct child session/job/run identities; completed child; original source artifact bytes unchanged; repeat reports already-reverted; baseline workspace file remains intact. This process fixture has no file mutation; actual multi-tool mutation/restoration is independently covered by the Engine contract above. No provider credentials or production workspace were used.

## Independent review

A fresh reviewer independently ran all 18 storage checkpoint tests and synthetic probes. Findings fixed: readonly directory ordering, directory-to-file restoration, JSON-escaped and declared credential content, restartable discard intent, compacted fork history revival, readonly postimage directories, and Unix backslash aliases. Final review reported no remaining blockers for its assigned scope. Reviewer inspected shared source validation/CLI routing and Windows CI wiring, but did not independently run the full CLI/API/Engine suites.

## CI and limits

Native Windows workspace-boundary CI passed on PR #171 at `f7d7729`, including storage checkpoint tests (native readonly-file restoration), Engine checkpoint contracts and apply_patch. Linux Rust and Web gates also passed at that revision. Its browser job exposed attachment-refresh and pagination timing failures handled by the separate Web continuity fix; the integrated head `f808597` subsequently passed all four CI jobs, including the production browser and native Windows gates (Actions run `47297480333`). Desktop packaging jobs validate builds, not installed OS behavior.

Snapshots are bounded to 10,000 retained entries, 40,000 scanned entries, 8 MiB/file, 32 MiB/snapshot and 32 retained runs. An excluded file is never rewritten using redacted bytes. Multi-file restore is not atomic; an interrupted intent requires operator inspection and explicit discard, never automatic replay. Conflicts or incomplete checkpoint history prevent restores. Installed Windows/Linux Desktop acceptance and signing still require the corresponding environments and certificates.
