# Bounded web retrieval validation — 2026-12-04

Scope: ToolRegistry/Executor-gated public HTTPS source retrieval, operator process policy, collaboration capability selection.

- `TMPDIR=/private/tmp cargo test -p rove-tools -p rove-app-bootstrap --lib`: 135 tools + 111 bootstrap tests passed. Includes private/reserved/mixed addresses, raw/encoded/canonical credential URLs, declared secret query fields, response validation/truncation, Never/cancel gates, resolver worker lifetime and configuration-free benchmark registry refusal.
- `TMPDIR=/private/tmp cargo test -p rove-api --lib collaboration::tests`: 7 passed; file-write and fetch grants remain separate.
- Affected tools/bootstrap/API `cargo clippy --all-targets -- -D warnings`, `cargo fmt --all --check`, `git diff --check`: passed.
- Web `pnpm test`: 1,262 passed. `pnpm typecheck`, `pnpm build`: passed.
- Production Playwright: 241 passed; 6 optional real-API cases skipped. No real-provider or hosted-API claim.
- Fresh blind review reproduced cancelled OS DNS workers accumulating beyond active fetch count, then verified the revised worker-owned semaphore caps them at four. Credential canonicalization and configuration-free benchmark policy findings were also fixed and independently rechecked. Final review: no remaining blockers.

All response fixtures are local loopback listeners calling the response reader directly; production address validation remains public-only. No public website request was made in automated tests. Production TLS/address pinning and Windows/Linux transport were inspected, not exercised locally. OS resolver jobs can outlive a cancelled tool and delay runtime shutdown; the four-worker bound is enforced until actual completion.

An existing bootstrap provider-options test lacked the process-global environment lock; the expanded parallel suite exposed that race. It now acquires the same lock and clears config environment as sibling tests. An initial credential test also caught the plain `token` query key omission; that key is explicitly refused.
