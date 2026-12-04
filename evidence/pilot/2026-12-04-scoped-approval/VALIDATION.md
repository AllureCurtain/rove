# Scoped operator approvals — 2026-12-04

Implementation: shared session/project tool rules and literal shell prefixes, CLI/TUI/Web decisions, workspace rule inspection/revocation. Rules are stored outside the workspace and bound to workspace filesystem identity and effective policy/MCP/hook digests. Staged choices commit only when a live approval response reaches the shared runtime.

## Passed

- `TMPDIR=/private/tmp cargo test -p rove-engine --lib`: 122 tests.
- `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it scoped_rules`: 1 end-to-end shared Engine contract covering Ask, Never, session isolation and outside-workspace refusal; canonical rule application evidence without a redundant pending prompt.
- `TMPDIR=/private/tmp cargo test -p rove-api -p rove-cli -p rove-app-bootstrap --lib`: API 271, CLI 200, bootstrap 120 tests. Additional final rule endpoint test passed after addition (API total 272).
- Negative contracts cover command injection syntax/token confusion, restart/revoke, missing/invalid/bounded storage, effective default MCP user-state and legacy catalog changes, same-path workspace replacement, maximum legal MCP tool identity, staged choice drop before any poll, closed/rejected responses, storage failure, cancellation while API SQLite is blocked and cancelled armed TUI controls.
- Affected foundation/bootstrap/engine/CLI/API `cargo clippy --all-targets -- -D warnings`; final API rerun after endpoint tests. `cargo fmt --all --check`, `git diff --check`.
- Runtime-generated OpenAPI snapshot check and Web regeneration.
- Web: 1,271 unit tests, TypeScript, production Next build, **243 Playwright tests passed, 6 optional live-API cases skipped**. Live top-level/inline approval snapshots, selected rule forwarding, scope reset, expired availability, management loading/empty/error/retry and workspace-switch isolation are covered.
- Fresh independent review: no remaining blockers after fixing effective MCP binding, workspace replacement, cancellation lifetime, live SSE capabilities and child rule forwarding. Reviewer independently ran 84 controller/reducer tests and inspected inline snapshot projection.

## Browser observation

Ego Lite rendered the actual ApprovalCard and ApprovalRulesSettings components in a temporary local development fixture. Project + `cargo test` prefix submitted `{decision:"approve", rule:{scope:"project", command_prefix:"cargo test"}}`; revoke changed the list to its empty state. Screenshot: `approval-and-revocation.png`. Corrected contradictory once-only explanatory copy and reused the existing checkbox layout. The temporary fixture was removed. Full product interaction forwarding is independently covered by production Playwright.

## Limits and preserved failures

No real provider, installed Desktop or native Windows approval-rule execution was claimed by this local run. Windows hard-link inspection reuses the existing `winapi-util` workspace dependency; remote CI supplies cross-platform coverage.

The first full Web pass caught missing new endpoints in the mock coverage manifest; fixed with explicit unit/API coverage entries and rerun green. Typecheck after removing the temporary browser fixture caught stale generated development route types; moved those generated types aside and regenerated through the production build before the final passing typecheck. An early CLI clippy failure for an item after the test module was fixed by moving the command handler above tests. These failures did not require weakening checks.
