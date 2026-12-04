# Integrated memory completion validation

Date: 2026-12-04. Local platform: macOS arm64. This replaces the isolated 13-stage branch validation as the combined implementation record; older reports remain historical evidence.

## Delivered behavior

- Explicit SQLite migration through memory schema v8; independent default-off purpose grants, scope-bound reads, current-session evidence, revision provenance, leased extraction/erasure jobs and temporal/supersession rules.
- Extraction credentials/models resolve only inside an authorized claimed model call. Nested declared credential JSON fields are refused even without a registered provider key.
- Workspace and user-store grants are independent. Before each model request, exact rendered document/search-line hashes withdraw stale tool quotations, including same-slug cross-store deletion and edited content. Canonical history is unchanged. Legacy index rendering and unreadable neighboring files are covered.
- Global erasure stays pending on partial CLI/TUI or unresolved API fleet scans without consuming retries. Only a fully resolved host corpus may complete the job, within documented scan bounds.
- Candidate skills can be reviewed as plain text, published with revision CAS, retired, and checked again for file cleanup. Exact current and legacy generated files converge; modified, binary, linked, unreadable and raced files are never overwritten as if generated.

## Automated validation

Rust commands used `TMPDIR=/private/tmp CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0` and the worktree's isolated Cargo target.

- Workspace tests excluding Desktop: **2,729 passed**, 47 test/doc targets, no failures.
- Workspace clippy excluding Desktop, all targets, `-D warnings`: **PASS** after removing two needless references; no lint suppression.
- Format and diff checks: **PASS**.
- Focused exact-content invalidation: 26 Engine units + 8 actual Engine integration contracts passed. Procedure compatibility/safety: 25 filtered state tests passed. Secret-field regressions passed.
- Web: **1,303 unit tests**, TypeScript, style tokens and production build passed. OpenAPI/TypeScript types are generated from the Rust contracts.
- Final complete production mock browser suite after the integration fixes: **247 passed, 6 optional cases skipped** (`pnpm test:e2e:prod`). Earlier runs exposed an attachment refresh race, a missed final transcript correction and modal sidebar focus before `inert` removal; each received a regression and an independent review. The earlier transient missing `document-title` is addressed by awaiting nonempty route metadata before Axe without suppressing its rule. The final complete run passed all these cases together. See the sibling reliability-completion report for old/new evidence and stress repetitions.
- Hosted static bundle + real isolated API/Fake: **5 passed, 1 optional advanced case skipped**. Covers login/revocation, state migration, A/B continuity and refresh, real file approval, input/cancel, settings, message controls and fork independence. The new Memory permissions heading required an exact main-heading selector; no product assertion was removed.
- CLI migration/worker process smoke: **15 checks passed**, all disposable fixtures removed; see `cli-smoke.json`.

## Manual browser verification

The production Next server at loopback connected to a separate real API with a process-only random bearer and isolated data/config/trust/workspace roots. A synthetic two-session method was reviewed, published, retired and cleanup retried. The UI confirmed publication and generated-file removal. Repeating cleanup correctly states that no file was deleted in that attempt and that it may already be absent or modified. `published.png` and `retired.png` were visually inspected: no overflow or secret data. All model-use grants remained off. This is not real-provider quality evidence.

## Task quality/cost fixture

`cargo test -p rove-integration-tests --test it memory_quality -- --nocapture` runs the actual shared Engine, file tool, SQLite memory and published-procedure hydration against one synthetic deployment-guidance task. Every arm uses the same fake model, which responds only to visible prompt contents.

| Arm | Task pass | Model calls | Tool calls | Input/output content bytes |
| --- | --- | --- | --- | --- |
| No memory | yes | 3 | 2 | 3,407 / 79 |
| Memory | yes | 2 | 1 | 2,324 / 55 |
| Memory + published skill | yes | 1 | 0 | 1,705 / 35 |
| Revoked + retired | yes | 3 | 2 | 3,407 / 79 |

`task-cost-fixture.json` contains the measured output. Bytes count message content only, not serialized request/schema overhead. Real-provider tokens and cost are zero. This fixture verifies routing, withdrawal and deterministic task completion; it does not establish representative model quality, latency or monetary savings.

## Review and remaining gates

Fresh independent review covered erasure completeness, purpose separation, same-slug invalidation, credential admission, promotion paths/legacy compatibility and Web race handling. Confirmed findings were fixed and focused regressions rerun; no confirmed blocker remained in that scope. The reviewer independently ran secret-detector and Web component tests, not the full Rust suite.

A normal CLI task using the configured DeepSeek profile in a disposable workspace timed out after 35 seconds; the process was stopped. `provider-attempt.json` records only sanitized status. No successful provider validation or specific timeout cause is claimed. Real-provider durable collaboration/quality remains unverified. Installed Windows/Linux Desktop acceptance, signing and notarization still require their environments/certificates; packaging CI does not satisfy those gates.
