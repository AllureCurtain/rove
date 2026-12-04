# Memory purpose grants — validation

Date: 2026-11-30, macOS arm64. Branch: `feature/memory-permissions`, stacked
on `a22b0ee` / `feature/memory-sqlite` (draft PR #142). The admission foundation
is draft PR #141. This stage remains isolated from `main`.

## Accepted behavior

- SQLite workspace grants separately control automatic prompt recall, model
  `memory_search`/`read_memory`, and model `save_memory` proposals. Fresh stores
  and explicit upgrades from schema version 1 start with every purpose off.
- Topic confirmation, model-use permission and tool approvals remain separate.
  Human topic CRUD remains available with all model purposes off. Memory tools
  cannot mutate grants through their arguments or topic metadata.
- Whole-set operator writes require the current revision. Changed sets advance
  the revision and memory epoch transactionally; matching no-ops advance neither.
  Stale writes cannot restore revoked purposes, including across processes.
- Fresh controlled operations check purpose grants while holding the existing
  memory store barrier. A completed revocation precedes later controlled reads
  and proposals. CLI, Product API and Settings expose the committed state.
- Legacy Markdown is explicitly unmanaged. Reading or trying to update its
  permission settings never converts it. Normal access to version-1 SQLite
  refuses until an explicit migration; preview reports the upgrade read-only.
- Explicit apply recovers an empty database left before the first schema
  transaction. Preview and ordinary access refuse that incomplete database;
  foreign, corrupt, missing-authority, negative-version and future stores fail
  conservatively instead of falling back to files.
- The Settings panel waits for server confirmation, disables concurrent saves,
  ignores stale workspace results and requires a refresh after failure. Error
  details are fixed copy rather than untrusted response bodies.

## Final checks

Rust commands used `TMPDIR=/private/tmp`. The final state/tools, memory-contract
and memory-API suites were rerun after the review fixes. Counts for filtered
suites can overlap; do not sum them as unique coverage. CLI `cli::`, architecture,
tool-safety and OpenAPI results were retained after the later changes because
their relevant code/contracts did not change; all affected targets were then
rebuilt and checked by Clippy and the actual CLI build/process acceptance.

| Check | Command | Result |
| --- | --- | --- |
| State/tools units | `cargo test -p rove-state -p rove-tools --lib` | 183 state + 124 tools passed; includes 8 purpose/migration regressions |
| Memory and Engine contracts | `cargo test -p rove-integration-tests --test it memory_` | 33 passed |
| Memory HTTP contracts | `cargo test -p rove-integration-tests --test api product_memory_` | 11 passed |
| Dependency architecture | `cargo test -p rove-integration-tests --test it workspace_architecture::` | 4 passed |
| Tool safety | `cargo test -p rove-integration-tests --test it tool_safety::` | 16 passed |
| OpenAPI snapshot | `cargo test -p rove-integration-tests --test api openapi_snapshot` | 1 passed |
| Generated API types | `cd apps/web && pnpm check:api-types` | passed against the staged generated contract |
| CLI commands/configuration | `cargo test -p rove-cli --lib cli::` | 59 passed |
| Formatting | `cargo fmt --all --check` | passed |
| Affected Clippy targets | `cargo clippy -p rove-state -p rove-tools -p rove-cli -p rove-api -p rove-product-store -p rove-integration-tests --all-targets -- -D warnings` | passed |
| Actual CLI build | `cargo build -p rove-cli` | passed |
| CLI process acceptance | `python3 scripts/memory-sqlite-smoke.py /absolute/path/to/target/debug/rove` | 10 checks passed; disposable fixtures removed |
| Web units | `cd apps/web && pnpm test` | 138 files, 1,262 tests passed |
| Web typecheck | `cd apps/web && pnpm typecheck` | passed |
| Style tokens | `cd apps/web && pnpm lint:style-tokens` | passed; 14 checker tests, existing documented exemptions only |
| Production build | `cd apps/web && pnpm build` | passed |
| Settings browser suite | `cd apps/web && ROVE_WEB_PORT=13107 ROVE_E2E_WORKERS=1 pnpm exec playwright test tests/e2e/settings.spec.ts` | 14 passed |

The HTTP cases use real routers, stores and disposable workspace paths. They
exercise default-off and CAS responses, unmanaged storage refusal, workspace
separation, bearer authentication, malformed/unknown fields, invalid revisions
and queries, sanitized errors, and corrupt/missing-authority refusal. Existing
human CRUD/filter/confirmation/deletion cases continue to run on both backends.
Tool contracts check distinct proposal/retrieval permissions and typed denials.

The six new mounted React tests cover loading/legacy states, committed grant
updates, late workspace reads and saves, disabled concurrent operations, failed
update refresh, failed read recovery and non-disclosure of error details. The
existing Settings E2E memory flow additionally exercises default-off switches,
independent grants, revocation, monotonic expected revisions and human topic
management. It uses the product mock API, not a real HTTP backend.

The CLI script executes the built binary with isolated workspace/data/config/
trust roots and `fake`, without provider credentials or network access. It checks
preview/apply, concurrent migration and grant CAS, revocation/no-op epochs,
status/repair, authority loss, trusted configuration, version-1 upgrade, empty
pre-schema recovery, parent-directory paths and symlink escape. See
`cli-smoke.json` for its content-free result. No real operator memory was read,
migrated or granted permission.

## Review and fixes

The fresh blind review required by `docs/development.md` received the requirements,
acceptance boundaries and repository path without an implementation walkthrough.
It identified and reproduced a P2 migration recovery regression: an interruption
after SQLite file creation but before schema commit left a version-0 empty store
that the new compatibility check rejected even for explicit apply. The reviewer
compared a baseline CLI that recovered it with the changed CLI that refused it.

A new state regression failed before the fix. Explicit apply now delegates
unrecognized pre-schema recovery to the existing schema migration validation;
preview and ordinary access remain conservative. Review of that fallback exposed
the need to reject negative schema versions as well. That guard and a no-change
negative/future-version regression are included. The reviewer independently reran
all eight purpose/migration tests and the missing/corrupt/foreign/future-store
regression successfully. No actionable finding remained in the final source.

The reviewer also independently exercised CLI concurrent CAS, normal version-1
refusal, read-only upgrade preview and explicit default-off upgrade. The final
CLI rebuild and expanded ten-case process script were run by the parent session;
the reviewer did not repeat that entire final process matrix.

Separately, a mounted component regression reproduced a stale pending-save latch
across workspace generations (five tests passed and one failed before the fix).
New generations reset the latch and only their own completion may release it.
All six component tests and the full Web suite passed afterward.

## Limits

- This validates local deterministic behavior on macOS, not external-provider
  quality, installed Desktop or Windows/Linux filesystem/crash acceptance.
- Settings browser tests use Playwright's locally available Chromium setup. The
  repository TODO records a local fallback for its missing pinned headless shell;
  this run does not claim clean-machine or exact-browser-build acceptance.
- The complete workspace/CLI suites were not rerun. The prior storage-stage report
  records two unmodified TUI successor failures reproduced on its clean baseline;
  no test was removed, ignored or weakened here.
- The stacked PR targets `feature/memory-sqlite`; the current CI workflow only
  auto-runs for PRs targeting `main`. Local results above are separate from remote
  checks; an empty check list must not be presented as green CI.
- Purpose grants do not sandbox general filesystem, shell or HTTP tools. Derived
  files, prior messages, summaries, traces, backups and provider caches may retain
  content. Revocation prevents subsequent controlled memory operations; it does
  not remove content from already assembled prompts or loaded contexts.
- Enforced per-agent/session/team identities, evidence/session retrieval,
  autonomous extraction/consolidation, derivation-aware erasure, bitemporal facts
  and optional semantic retrieval remain later stages.
