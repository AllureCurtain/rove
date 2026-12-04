# Memory admission foundation validation

Date: 2026-11-30. Base: `53e82a2` (`origin/main`). Branch: `feature/memory-subsystem`.
Scope: proposal → explicit review/confirmation → automatic recall → deletion → inaccessible on new memory reads. The nine-part architecture is not complete; see `docs/memory-subsystem.md`.

## Automated checks

All commands ran from the isolated worktree. `TMPDIR=/private/tmp` uses canonical macOS paths for the existing SQLite guard tests.

| Command | Result |
| --- | --- |
| `TMPDIR=/private/tmp cargo test -p rove-state -p rove-tools` | 163 state + 124 tool unit tests passed |
| `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it memory_tool::` | 17 passed |
| `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it tool_safety::` | 16 passed |
| `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it workspace_architecture::` | 4 passed |
| `TMPDIR=/private/tmp cargo test -p rove-engine --test memory_context_contract --test tool_contract` | 2 + 20 passed |
| `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test api product_memory_` | 7 passed |
| `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test api openapi_snapshot` | Passed; snapshot also regenerated with `ROVE_UPDATE_OPENAPI=1` |
| `cargo fmt --all --check` | Passed |
| `TMPDIR=/private/tmp cargo clippy -p rove-state -p rove-tools -p rove-engine -p rove-app-bootstrap -p rove-product-store -p rove-api -p rove-integration-tests --all-targets -- -D warnings` | Passed |
| `cd apps/web && pnpm test` | 1,255 passed, 137 files |
| `cd apps/web && pnpm typecheck && pnpm build` | Passed; production build rerun after type regeneration |
| `cd apps/web && ROVE_E2E_WORKERS=1 pnpm exec playwright test tests/e2e/settings.spec.ts --grep memory` | 3 passed |
| `cd apps/web && pnpm lint:style-tokens` | Passed |
| `cd apps/web && pnpm exec openapi-typescript ../api/openapi.json -o /private/tmp/rove-memory-api-types.ts && cmp generated/api-types.ts /private/tmp/rove-memory-api-types.ts` | Generated types match snapshot byte-for-byte |

The existing 14 memory-tool contracts were extended to 17, covering the confirmation/provenance/delete lifecycle, budget rejection and symlinked evidence. State tests include CRLF status handling, corrupt-body erasure, 257 retained tombstones and refusal before a 4,097th ordinary directory entry.

Initial API regression found two assertions that still expected file removal; they now verify minimal tombstones and absent old content. An initial new Playwright assertion matched both the product error and Next's route announcer; it was scoped to the product alert and reran successfully. Clippy found two derivable defaults in the previous unfinished code; both now derive Default without lint exemptions. No failing final gate remains.

## Live browser and API

Used the ego-browser skill with a new task space and synthetic fixture only. `rove-api` used the fake provider and isolated workspace/data/config/trust roots under `/private/tmp`; Next dev proxied to it with `ROVE_API_BASE=http://127.0.0.1:18791` on port 13091. The API was started without a hosted static bundle, so `/api/openapi.json` was the readiness check (`/health` is supplied by the hosted-console wrapper). No production services or credentials were used.

Seeded one candidate topic with a synthetic valid tool-call reference and Chinese body. The actual model-save path is covered by ToolRegistry/Executor integration tests; the browser fixture does not claim to be a model-generated run.

1. Settings → Memory showed “待确认” and the confirmation button. Opening loaded the expected body. Screenshot: `candidate.png`.
2. Clicking confirmation performed the real PUT. The topic displayed “已确认”; the confirmation button disappeared. Runtime `/debug/memory/recall` returned one confirmed `user_explicit` result with the expected snippet. Screenshot: `confirmed.png`.
3. Clicking Delete and Confirm Delete performed the real DELETE. The UI displayed “暂无持久记忆主题”; runtime recall returned zero hits. The retained file contained `status: tombstone` and no old title or body. Screenshot: `deleted.png`.
4. Inspected all three screenshots for visible layout issues. The UI uses existing tokens/classes. Loading, empty and normal states were observed live; conflict/error/retry is covered in the Playwright confirmation test.
5. Closed the browser space and gracefully stopped the isolated API/Next processes.

## Fresh blind review

An independent fresh review, required by `docs/development.md` for this safety-related cross-crate change, initially reproduced three blockers: CRLF metadata defaulted to confirmed; malformed/oversized files could no longer be deleted; 256 accumulated tombstones exhausted recovery scanning.

All three were fixed and regression-tested. On re-review the reviewer accepted the scoped foundation with no further blockers, independently passing 39 memory-state tests, 17 tool contracts and 7 HTTP contracts. Additional probes verified continued reads/updates/deletion at capacity and recovery with all 24 reserved artifact slots occupied. The reviewer did not edit repository files.

## Limits

This is local macOS validation, not a Windows/Linux or signed Desktop test. No real-provider quality/cost experiment or full-workspace suite is claimed. Existing CI retains repository-wide gates. The Playwright browser build uses this machine's documented local fallback; native browser verification also ran in Ego Lite.

This stage does not establish SQLite memory authority, automatic extraction/dreaming, bitemporal history, purpose consent/revocation, enforced session/team sharing, derivation-aware deletion, or removal of memories from already loaded run context. The research questions are hypotheses, not publication results.
