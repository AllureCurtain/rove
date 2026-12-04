# Reliability and product completion

Date: 2026-12-04. This closes the implementation and integration work from the 2026-12-03 repository audit. Remaining external validation is explicit below; deterministic task completion is not a real-provider quality result.

## Integrated changes

| Capability | PRs |
| --- | --- |
| Credential-independent offline Fake execution | #149 |
| Loopback authority, default local authentication and browser/proxy boundaries | #155, #165, #172 |
| Redacted durable artifacts and canonical CLI JSONL/exit codes | #156–157 |
| Provider trust continuity and native shell/process boundaries | #158–159 |
| Historical forks, pending-input cancellation and direct execution | #160–162 |
| Production browser/hosted API CI, command hooks and aggregate delegated budgets | #163–166 |
| Bounded MCP schema evaluation and official-server interoperability | #167 |
| Bounded multi-file patches and policy-controlled HTTPS retrieval | #168–169 |
| Persistent operator-scoped approvals and durable whole-turn rollback | #170–171 |
| Governed memory and reviewed skill publication/retirement | #174, replacing drafts #141–148 and #150–154 |
| Attachment continuity, final transcript correction and committed drawer focus | #173, #175–176 |
| Server-confirmed theme persistence before hosted test reload | #177 |

The existing scheduled-task implementation was already merged as #129 on 2026-11-24. Its migration, store/API, scheduler and UI remain present; the old “in progress” TODO was stale. Historical design/evaluation reports remain available rather than being rewritten as current status.

## Combined validation

- Rust workspace excluding Desktop: 2,729 tests across 47 test/doc targets passed; workspace clippy/all targets with `-D warnings` and fmt passed. Canonical macOS temporary paths and an isolated Cargo target were used. Final Web-only fixes do not alter the Rust source validated by that run.
- Web: 1,303 unit tests, TypeScript, generated API contracts, style-token checks and production build passed on the memory integration. The isolated sidebar fix also passed all 1,278 tests on its earlier feature base.
- Final full combined production browser suite: **247 passed, 6 optional checks skipped** (`pnpm test:e2e:prod`). The memory completion report records its scope; optional real-API developer-workbench cases remain skipped in the mock suite.
- Hosted static Web plus isolated real API/Fake: 5 passed, 1 optional advanced case skipped. CLI migration/worker smoke: 15 passed.
- The actual Engine/SQLite/procedure four-arm task fixture passes in every arm. Model/tool request counts are 3/2, 2/1, 1/0 and 3/2 for no memory, memory, memory plus skill and revoked plus retired. These are synthetic message-content measurements, not representative token or monetary savings.
- Native Windows patch/checkpoint boundaries pass in CI. Desktop clippy/tests and Ubuntu, Windows and macOS package builds pass, including PR #168 at `50be841` (Actions runs `47298872409` and `47298872692`). Package builds do not prove installation behavior.
- Safety/shared-runtime changes received fresh independent reviews; confirmed findings were fixed and negative contracts retained. The final browser fixes also received independent review.

Detailed commands, evidence and limits: the sibling `2026-12-04-apply-patch`, `web-fetch`, `scoped-approval`, `durable-rollback` and `memory-completion` validation directories.

## Browser failures resolved during integration

Attachment reconciliation now keeps same-session message attachments mounted while the terminal ledger refreshes. The regression controls transcript/message response ordering and fails against the earlier hook.

Transcript anchoring used to discard a scheduled correction if a busy frame arrived after its 300ms deadline. A balanced layout shift plus 350ms main-thread stall produces 400.25px drift on the old build. The final frame now measures and corrects before ending bounded scheduling; a newer pointer/scroll gesture still wins. The regression retains the 1px limit. Route accessibility scans also wait for a nonempty title before invoking Axe.

The modal sidebar focus failure was separately reproduced on a production build at Chromium CPU throttling rate 6: 3 failures in 10 attempts. `sidebar-focus-before.json` records a title focus call while the main ancestor is still inert, followed by removal roughly 12–15ms later. A one-use intent now focuses the persistent heading in the drawer-close layout effect, after DOM mutation. Hover peeks set no focus intent. The regression checks both final focus and exactly one title focus attempt with no inert ancestor, under normal and throttled execution. Five sidebar repetitions passed (20 tests); the isolated fix's full production suite passed 243 tests with 6 optional skips.

The hosted API acceptance previously reloaded on optimistic theme paint before the preference write was confirmed. PR #177 waits for the matching PUT response, asserts its success and saved dark theme, then retains the reload assertion. The hosted real-API/Fake suite passes with this ordering (5 passed, 1 optional skip); no product assertion or timeout was relaxed.

## Remaining external gates

- The configured DeepSeek task in an isolated workspace timed out after 35 seconds. No successful real-provider collaboration/quality result or exact timeout cause is claimed. See `memory-completion/provider-attempt.json`.
- Installed Windows/Linux Desktop acceptance and Windows ConPTY real-use automation need the corresponding environments.
- Signing/notarization, clean-machine package acceptance and a formal release channel need certificates and release infrastructure. Existing macOS arm64 acceptance is single-machine/adhoc-signed evidence from 2026-11-14.
- MCP sampling and remote OAuth remain independent follow-up capabilities; bounded schema interoperability does not enable them.

## Independent backlog

ACP editor integration (#117) remains a separate feature request: a stdio adapter must reuse Engine and pass an editor-session acceptance test. It was not part of the five prioritized work areas in the 2026-12-03 audit continuation. MCP sampling and remote OAuth remain under #112. Historical pilot records are preserved; README and system/architecture/API documentation now distinguish the successful 2026-11-14 scratch-repo pilot from the still-unverified representative collaboration/memory quality.
