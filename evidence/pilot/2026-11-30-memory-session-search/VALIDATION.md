# Current-session evidence validation

Date: 2026-11-30 (Asia/Shanghai). Experimental branch: `feature/memory-session-search`, stacked on `feature/memory-permissions` at `0fe1a9e`. Keep the memory series isolated; this report does not authorize merging.

## Delivered boundary

- A fourth independent operator purpose, `session_retrieval`, defaults off. Explicit memory-schema-v3 upgrade preserves v2 grants/revision. Older API/CLI updates preserve an omitted session grant. Settings exposes the same committed permission with revision CAS.
- `session_search` and `session_read` use the existing Engine, registry and Executor. The host binds the current durable session/run; model arguments cannot select sessions, paths, grants or parent traversal. Inline delegates and embeddings without a durable source are refused.
- The runtime index selects identities only. Canonical trace headers and per-record SHA-256 are checked; only redacted user/assistant message text is returned. Tool/system/compaction/thinking/metadata bodies are excluded. References are data and confer no access.
- New reads recheck the grant under the memory store barrier. Scans, queries, result counts and UTF-8 read windows are bounded and partial retrieval is explicit. Exact IDs use a unique index seek; recent-run scans require the existing ordered session index. Non-regular files and symlinks are refused; Unix nonblocking/no-follow opens prevent FIFO substitution from pinning the worker/barrier.
- Shared credential-pattern and marker-safe truncation primitives now live in foundation, with ProductStore compatibility exports. Full credential-shaped tokens are removed, including suffixes beyond the former 512-byte cap. Messages exceeding 64 KiB after redaction are omitted with `partial=true`.

## Checks

All commands ran in the isolated worktree against disposable fixtures. Rust commands use `TMPDIR=/private/tmp` to avoid the repository's documented macOS `/var` versus `/private/var` SQLite path issue.

| Check | Result |
| --- | --- |
| `cargo test -p rove-foundation -p rove-state -p rove-tools -p rove-engine -p rove-app-bootstrap -p rove-product-store -p rove-api --lib` | 1,085 passed: 91 foundation, 198 state, 124 tools, 116 engine, 105 bootstrap, 188 product-store, 263 API |
| `cargo test -p rove-engine --tests` | 44 integration contracts passed, plus the same 116 engine unit tests |
| `cargo test -p rove-integration-tests --test it session_evidence::` | 5 passed: actual Engine binding, absent source, inline delegate denial, workspace mismatch, Executor validation and revocation |
| `cargo test -p rove-integration-tests --test it memory_` | 33 existing memory contracts passed |
| `cargo test -p rove-integration-tests --test it workspace_architecture::` | 4 passed |
| `cargo test -p rove-integration-tests --test it tool_safety::` | 16 passed |
| `cargo test -p rove-integration-tests --test api product_memory` | 11 passed, including purpose compatibility, authentication, malformed types and workspace isolation |
| `cargo test -p rove-integration-tests --test api openapi_snapshot` | Passed; runtime-generated snapshot updated with `ROVE_UPDATE_OPENAPI=1` |
| `cargo test -p rove-cli memory` | 2 focused CLI unit tests passed |
| `python3 scripts/memory-sqlite-smoke.py /absolute/path/to/target/debug/rove` | 11 actual-process scenarios passed; includes session grant/omission/revocation and v2 explicit upgrade, concurrent CAS, authority loss and path boundaries; fixtures removed |
| Affected-crate `cargo clippy ... --all-targets -- -D warnings`; `cargo fmt --all --check`; `git diff --check` | Passed |
| Web `pnpm test` | 138 files / 1,263 tests passed |
| Web `pnpm typecheck`, `pnpm build`, `pnpm lint:style-tokens` | Passed |
| Web `pnpm check:api-types` | Passed against staged generated types |
| `ROVE_WEB_PORT=13053 ROVE_E2E_WORKERS=2 pnpm exec playwright test tests/e2e/settings.spec.ts` | 14 passed, including enabling/revoking session evidence independently of memory purposes |

The final state suite also covers default deny, current-session versus other/fork sessions, changed/deleted sources, unknown/forged references, secret matching after redaction, long-token suffixes, redaction expansion, Unicode paging, query/result/run bounds, corrupt/torn tails, index/header disagreement, symlink refusal, FIFO refusal and legacy-storage refusal. The query-plan regression checks both exact and missing run IDs and refuses a missing ordered-session index.

## Fresh blind review

A fresh session received the requirements, acceptance criteria, base and repository path without an implementation outline. It made no source edits and reported no remaining actionable findings after four reproduced findings were fixed:

1. Long credential-shaped tokens exposed their suffix after the old 512-byte redaction cap. Full-token removal and negative search/read tests now cover this.
2. Redaction expansion produced continuation offsets above the read ceiling. Post-redaction omissions now retain explicit partial semantics.
3. Opening a FIFO before checking its type blocked a worker while holding the memory barrier. Prechecks, portable Unix nonblocking/no-follow flags, post-open handle checks and a FIFO/revocation regression now cover this.
4. Optional-OR exact-run lookup scanned the entire session for a missing ID. Separate parameterized SQL now uses a unique seek; EXPLAIN and missing-index regressions cover the access paths.

An existing product search test expected the leaked multi-byte credential suffix. It was strengthened to require complete removal while preserving its UTF-8 coverage.

## Failed attempts and limits

- An initial unnormalized macOS state-suite run reproduced the two documented SQLite canonicalization failures. The canonical temporary root passes all state tests without changing those tests or relaxing assertions.
- A cross-worktree `node_modules` symlink allowed unit/type checks but Turbopack rejected it during build. It was replaced with a normal offline installation; production build and all 14 browser checks then passed. No dependency manifest/lockfile change was needed for this recovery.
- The first inline-delegate fixture relied on immediate buffered child events being forwarded before synchronous completion. The final contract observes the real child tool's permission error directly. This branch does not repair that pre-existing child-event delivery race.
- Validation ran on macOS. Windows open flags were inspected, not executed; Linux/Windows, installed Desktop, credentialed external providers and the complete workspace suite were not claimed or run.
- Purpose grants constrain these controlled operations. Separately authorized filesystem/shell/HTTP tools are not sandboxed by them. Revocation does not remove prior quotes from histories, summaries, traces, provider contexts or already assembled prompts. Deleting a memory topic does not erase its independently retained session trace.
- Retrieval is a bounded lexical tail search, not a full-session absence proof, cross-session search, semantic retriever, autonomous extraction worker, derivation graph or loaded-context erasure mechanism. References can expire after source changes or tail eviction.

The sole new direct dependency edge is Unix-only `rove-state -> libc`, reusing the existing locked package for portable open flags that std does not define. No new resolved package, private agent loop or lifecycle event contract was introduced.
