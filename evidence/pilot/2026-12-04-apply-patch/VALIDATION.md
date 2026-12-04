# Multi-file patch validation — 2026-12-04

Scope: registered `apply_patch` through the existing ToolRegistry, approval, workspace lock, observations, environment and canonical mutation paths. No second execution loop or filesystem transaction is introduced.

## Verified locally (macOS arm64)

- `TMPDIR=/private/tmp cargo test -p rove-tools-text -p rove-foundation -p rove-tools --lib`: 275 passed.
- `TMPDIR=/private/tmp cargo test -p rove-engine --test apply_patch_contract`: 12 passed. Covers both local/in-memory adapters, add/update/move/delete, CRLF, stale observations, byte/work limits, portable aliases, special/symlink/hardlink paths, mixed endings, no writes before preflight, partial failures and approval/capability refusal.
- `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it tool_safety::apply_patch`: passed; canonical mutation records and Never policy checked.
- `cargo fmt --all --check` and affected foundation/tools-text/tools/engine/bootstrap `cargo clippy --all-targets -- -D warnings`: passed.

## Independent review

Fresh requirements-only review found (1) Windows hard links lacked a preflight check, and (2) mixed line terminators silently changed untouched bytes. Fixed both; the reviewer independently reproduced refusal of mixed endings and reported no remaining blockers in the fixes. Windows uses the existing transitive winapi-util safe file-information wrapper; inaccessible counts refuse execution. The hard-link regression references a file outside the workspace and is enabled on Windows.

## Windows verification boundary

The exact Windows link-count statements compiled in a minimal x86_64-pc-windows-msvc harness against winapi-util 0.1.11. Full foundation cross-compilation on macOS was blocked in aws-lc-sys by missing Windows SDK headers (`windows.h`), before this crate compiled. Native Windows workspace-boundary contracts passed in CI on `50be841` (Actions run `47298872409`), including hard-link and patch boundaries. This is native contract coverage, not installed Desktop acceptance.

## Recovery limits

Normal returned failures retain confirmed mutations and explicitly identify partial, cancelled or indeterminate results. Host death/dropped futures retain the existing interrupted-tool recovery; completed effects must not be replayed. This change does not claim atomic multi-file rollback or a new crash/restart test. Hostile concurrent same-user filesystem mutation remains outside the environment boundary guarantee.
