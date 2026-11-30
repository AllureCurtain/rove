# Durable collaboration validation — 2026-11-30

Scope: the collaboration capability and provider model settings on `feature/agent-collaboration`, based on `6c3279e`. This is a targeted engineering validation record, not an aggregated `product-acceptance` report or a credentialed provider gate. The associated PR identifies the submitted commits.

Host: macOS 27.2.1, Rust 1.99.1, Node 24.22.1, pnpm 12.16.1, Python 3.15.2. Repository CI separately runs its configured Node 22/pnpm toolchain and Linux Rust workspace gates. Local Rust tests used `TMPDIR=/private/tmp` to avoid the macOS `/var` alias.

## Automated results

| Check | Result |
| --- | --- |
| `cargo fmt --all --check` | PASS |
| `cargo clippy --workspace --exclude rove-desktop --all-targets -- -D warnings` | PASS |
| Affected Rust unit tests | PASS: API 263, bootstrap 105, core 43, engine 116, ProductStore 193, tools 124 (844 total) |
| `cargo test -p rove-integration-tests --test api` | PASS: 211 contracts |
| `cargo test -p rove-integration-tests --test it workspace_architecture::` | PASS: 4 contracts |
| Final `ROVE_UPDATE_OPENAPI=1` snapshot test and TS regeneration | PASS |
| `pnpm test` | PASS: 1,255 tests in 137 files |
| `pnpm typecheck`, `pnpm lint:style-tokens`, `pnpm build:web` | PASS |
| Selected Playwright product regressions | PASS: 25 checks |
| `python3 tests/local-model-service/selftest.py` | PASS: workflow, deterministic material, read barrier, HTTP/SSE/error/control/concurrency checks |
| Isolated real HTTP regression | PASS: all scenarios and hard-kill/restart |

Playwright selection: `settings.spec.ts`, `work-panel.spec.ts`, `desktop-onboarding.spec.ts`, `runtime-result.spec.ts`, `smart-stop-snapshot.spec.ts`, `stop-transcript-refresh.spec.ts`. The tests use their existing product API mocks; they do not prove a packaged Desktop run. The Playwright configuration test also passed after removing an unnecessary temporary timeout increase.

The final isolated HTTP run used the current rebuilt Rust API binary and the static Web bundle:

```bash
TMPDIR=/private/tmp PYTHONDONTWRITEBYTECODE=1 python3 scripts/check-collaboration.py \
  --skip-build --output /private/tmp/rove-collaboration-final-http-v6 \
  --web-dist apps/web/web-dist --serve
```

The runner creates real ProductStore sessions, role revisions, child runs and workspace files. It checks concurrent model requests, result/usage/artifact attribution, retry of only the failed task, append and idempotency limits, cancelled successors with explicit recovery, single/group stop, parent/child plan gates, tool approval accept/reject, append while approval is pending, stale file-version rejection, immutable role history, and interrupted state plus explicit idempotent retry after hard process termination. [HTTP_REGRESSION.log](HTTP_REGRESSION.log) is the verbatim final runner output.

An earlier final run exposed a scheduling assumption in the conflict fixture: the second reader could observe the already changed file and receive an `old_text` mismatch instead of the specifically asserted stale-version error. The final fixture waits for two roles to read the same path/version before returning either edit. The barrier has bounded timeout and its own selftest; the final run exercised the actual stale-version rejection without relaxing the oracle.

## Browser observations

The existing Ego Browser task was used against the actual hosted Web bundle and isolated Rust API. Observed role creation/model selection, child details and real tool records, appended attempt completion and history after refresh. A button hover contrast defect was corrected with design tokens and visually rechecked. The final binary was also opened in the browser and the stopped/needs-attention/retried attempt history inspected. [attempt-history.png](attempt-history.png) shows the final child detail view. Pending approval after append is verified by the real HTTP scenario and source review; no additional claim of manually completing that specific browser flow is made.

## Independent review and limits

Fresh independent reviews covered permission filtering, provider configuration preservation, idempotency, canonical final outcomes, recovery and host ownership. All actionable findings were fixed and followed by regression checks. The last review found no additional high-confidence actionable defect; it was a source review and did not independently run the checks above.

The local service is deterministic and uses a fake fixture credential. These results do not establish real LLM answer quality, external provider authentication/billing/limits, third-party MCP interoperability, Windows/Linux UI behavior, or packaged Desktop acceptance. No new dependency or lint relaxation was introduced. Workspace write serialization is process-local; external editors remain outside its lease.
