# Development guide

## Requirements

- Git; on Windows, run `git config core.longpaths true` once inside the repo
- Rust stable (`rust-toolchain.toml`)
- Node.js 22, pnpm 10 (Web and Desktop)
- Desktop packaging: Tauri 2 platform dependencies; Windows needs WebView2 and MSVC build tools
- Linux shell execution: install `bubblewrap` (`bwrap`); sandboxed shell calls fail closed when it is unavailable
- Optional: Python 3 (`scripts/tui-pty-smoke.py`)

## First-time setup

```bash
git clone https://github.com/AllureCurtain/rove.git && cd rove
cargo build -p rove-cli
cargo run -p rove-cli -- --model fake acp   # offline ACP v1 stdio server
cd apps/web && pnpm install --frozen-lockfile && cd ../..
cp .env.example .env    # only needed for real-provider integration runs
```

Run-index and ProductStore databases are created and migrated on first open. Experimental durable-memory SQLite authority requires explicit operator migration.

## Experimental memory storage maintenance

Use the selected workspace's resolved `memory_durable_dir` (`rove state paths`) and stop other rove processes before converting. Preserve an offline copy of that memory directory if rollback to an older binary may be needed. Commands honor the runtime's `--trust-project` configuration override and require no provider key or network:

```bash
rove -C /path/to/workspace memory status
rove -C /path/to/workspace memory migrate          # read-only preview
rove -C /path/to/workspace memory migrate --apply  # explicit one-way activation
rove -C /path/to/workspace memory repair           # re-publish derived Markdown
rove -C /path/to/workspace memory worker           # drain erasure jobs and execute due extraction once
rove -C /path/to/workspace memory worker --redrive-dead   # return dead-lettered jobs to pending first
rove -C /path/to/workspace memory provenance database --limit 20  # revision/source metadata only
rove -C /path/to/workspace memory permissions      # inspect operator-managed purposes
rove -C /path/to/workspace memory set-permissions --expected-revision 0 --automatic-recall true --tool-retrieval false --model-proposals false --session-retrieval false
```

Pass `--user` to any `memory` subcommand to operate on the operator's user-level memory store (shared across all workspaces, at the user data root) instead of the selected workspace's store: `rove memory --user status`, `rove memory --user permissions`, `rove memory --user worker`. The user-store worker drains erasure jobs only — extraction is workspace-scoped by definition. `memory --user migrate --apply` initializes the store explicitly; the first global-scoped write otherwise initializes it automatically, which is safe because no legacy user-memory format exists.

Build `rove-cli`, then run `python3 scripts/memory-sqlite-smoke.py /absolute/path/to/target/debug/rove` to verify preview/apply, concurrent-process idempotency, authority loss, explicit project trust and symlink escape rejection in disposable roots.

The migration scans regular `topics/*.md` files rather than the truncated navigation index (4,096 topics, 32 MiB aggregate, 72 KiB/document and 64 KiB/body). Invalid metadata/UTF-8, unsafe paths or unsupported databases fail explicitly. Memory maintenance rejects configured `..` path components before normalization; use a normalized path so maintenance and runtime resolve the same store. A preview requiring legacy replacement recovery fails without modifying files; use the existing `reindex_memory` operation to recover first. An interrupted import is transactional and can resume with `--apply`. Existing unknown, corrupt or newer databases are never overwritten. Ready imports are idempotent.

After activation, SQLite schema version 8 stores five separate, default-deny purposes: automatic recall into new prompts, model-initiated search/read, model proposals, current-session evidence search/read, and background extraction. Update them only through Settings → Memory, the operator API, or `memory set-permissions` with the current revision from `memory permissions`; stale writes fail. An existing version-1 store reports that an explicit schema upgrade is required during `memory migrate` preview; rerun `memory migrate --apply` to upgrade it, which begins with all purposes off. Version-2 upgrades preserve their existing three grants and add session retrieval disabled. Version-3 upgrades add linked-message exclusions, and version-4 upgrades add the worker queue, neither changing grants, their revision, the memory epoch or record bytes; all require explicit `memory migrate --apply`. The version-4 upgrade also enqueues retroactive erasure cleanup for every pre-existing tombstone. Omitting `--session-retrieval` from an old operator command preserves its stored value. The upgrade from version 5 adds background extraction disabled; later migrations add temporal and procedure data without granting model use. Omitting `--background-extraction` preserves its stored value. When all five purposes are off, people can still inspect, create, edit, and delete topics through Settings and the Product API. Legacy Markdown storage is shown as unmanaged and keeps its prior behavior until explicitly converted; the permissions API cannot silently activate storage.

Deletion has been two-phase since schema version 5: the tombstone, content/revision erasure and exclusion hashes commit in one transaction together with a durable erasure job, and the worker later removes the derived topic file. The API host runs a bounded worker pass every 30 seconds, rotating through at most 32 product workspaces per tick so larger fleets cannot starve; `memory worker` runs the same pass manually. Jobs lease for 120 seconds, retry with capped exponential backoff (5 seconds doubling to at most 600), fence completion on their claim attempt, and dead-letter after 8 attempts — inspect the queue through `memory status`, clear filesystem obstructions, then `memory worker --redrive-dead` (redriving never rewinds the attempt counter, so a redriven job's next failure settles it again). Erasure removes only the regular derived file or a symlink occupant; a foreign directory dead-letters for operator intervention instead of recursive deletion, and both the inline drain and repair converge on absence rather than republishing a tombstone stub. A kill mid-pass replays idempotent work. A partial global workspace scan stays pending without consuming the ordinary retry budget; only a complete bounded host corpus may finish global cleanup.

Schema version 6 adds operator-authorized background extraction. Enabling the `background_extraction` purpose (Settings or `memory set-permissions --background-extraction true`) lets the worker scan runs created after the grant, project bounded redacted transcripts, and invoke the workspace's configured model once per run to propose memory candidates. Enabling is forward-only consent per consent period: pre-existing history is never swept, and revoking either the extraction or the model-proposals purpose deletes uncommitted jobs and the scan watermark in the revocation transaction, so re-enabling re-seeds forward-only rather than sweeping the revoked window. Runs still in flight when scanned are enqueued and requeued until they terminate (dead-lettering after roughly a day and a half); nothing is ever stranded behind a parked run. Candidates keep `status: candidate` and always need human confirmation; evidence fragments are verified verbatim against the redacted transcript before admission, duplicates equal after whitespace normalization are refused, and execution re-checks both grants so the model is never spent when admission is impossible. The model send has real provider cost: at most 4 jobs per pass and 4 candidates per run. Extraction opens a fresh store handle per queue phase, so the memory barrier never outlives a provider call. The `fake` model answers the empty shape, so offline runs exercise the pipeline without a provider.

After activation, do not remove `memory.sqlite`/`SQLITE_AUTHORITY` or edit Markdown to change facts. Reads use SQLite, and `memory repair`/`reindex_memory` overwrites views from it. Automatic reads never revert to files on a database error. `memory status` returns only counters and backend metadata. Publication failures retain durable jobs and return committed writes successfully; inspect `pending_views`, remove the filesystem obstruction, then repair. Revisions are capped at 128 per identity (deletion remains available at the cap); slugs including tombstones are capped at 4,096. Revoking a purpose blocks subsequent controlled operations and reprojects attributed memory before the next model request. Canonical conversations, traces, artifacts, provider caches and backups remain unchanged; already transmitted requests cannot be retracted.

There is no live downgrade. Restore the **whole pre-migration directory** from an offline backup with every rove process stopped to return to the pre-migration state; this loses subsequent SQLite changes and restores that backup's deletion state. Never mix a snapshot's Markdown with another database or run an older binary against the converted directory. Tests use disposable synthetic directories; this task does not migrate the operator's real memory.

## Environment variables

Config options are authoritative in the environment layer of `apps/bootstrap/src/config.rs`. The root `.env.example` covers only the integration-run variables loaded by the scripts. Provider keys are only referenced by variable name (e.g. `OPENAI_API_KEY`) and never written to any file.

| Variable | Purpose |
| --- | --- |
| `ROVE_DATA_ROOT` | User data root; must be an absolute path. Tests and integration scripts should point at a disposable directory |
| `ROVE_DESKTOP_ROOT` | Optional absolute root for Desktop token config, runtime state and logs (`config/`, `state/`, `logs/`). Provider catalog and trust-store isolation still use `ROVE_CONFIG_ROOT` and `ROVE_PROJECT_TRUST_STORE`; WebView preferences remain OS-managed |
| `ROVE_CONFIG_ROOT` | Location of the user provider catalog, default `~/.rove` |
| `ROVE_PROJECT_TRUST_STORE` | Project Trust store path |
| `ROVE_PROVIDER` / `ROVE_MODEL` | Provider and model for this process, e.g. `fake` |
| `ROVE_API_BIND_ADDR` / `ROVE_API_TOKEN` | API bind address and optional operator bearer override; without a token the API generates `<data-root>/api-token`. The Web proxy also reads `ROVE_API_TOKEN` |
| `ROVE_API_CORS_ORIGINS` / `ROVE_API_RATE_LIMIT_PER_MINUTE` | CORS allowlist and per-minute request cap |
| `ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH` | Allow binding a non-loopback address without auth; never disables loopback authentication |
| `ROVE_API_BASE` | Upstream API address for the Web proxy |
| `ROVE_WEB_DIST` | Web bundle directory for `rove-api` to serve (same effect as `--web-dist`) |
| `ROVE_MCP_CONFIG` | Explicit MCP catalog file |
| `ROVE_DISABLE_NATIVE_FOLDER_PICKER` | Disable the native folder picker, for headless environments |
| `ROVE_STATE_*` / `ROVE_MEMORY_*` / `ROVE_CONTEXT_*` / `ROVE_SHELL_*` / `ROVE_ROUTING_*` | Overrides for the corresponding config sections; semantics in `config.rs` |
| `ROVE_SHELL_ENVIRONMENT_ALLOWLIST` | Comma-separated environment variable names retained by shell tools (replaces the default list) |
| `ROVE_SHELL_SANDBOX` | Workspace write sandbox; defaults to true on macOS/Linux and false on unsupported platforms |
| `ROVE_SHELL_INHERIT_ENVIRONMENT` | Explicit full environment inheritance; defaults to false |
| `ROVE_EXECUTION_*` | Execution strategy and budget overrides: `ROVE_EXECUTION_STRATEGY` (`react` or `plan_react`), `ROVE_EXECUTION_MAX_PLAN_STEPS`, `ROVE_EXECUTION_MAX_STEP_ATTEMPTS`, `ROVE_EXECUTION_MAX_MODEL_TURNS`, `ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP`, `ROVE_EXECUTION_MAX_TOOL_CALLS`, `ROVE_EXECUTION_MAX_TOOL_CALLS_PER_STEP`, `ROVE_EXECUTION_MAX_PLAN_REVISIONS`, `ROVE_EXECUTION_MAX_MODEL_REPAIRS`, `ROVE_EXECUTION_MAX_FINALIZATION_TURNS`, `ROVE_EXECUTION_MAX_WALL_TIME_MS`, `ROVE_EXECUTION_MAX_ACTIVE_TIME_MS`, `ROVE_EXECUTION_MAX_TOTAL_TOKENS`, `ROVE_EXECUTION_MAX_COST_MICROUNITS` |
| `ROVE_CONTAINER_ID` / `ROVE_CONTAINER_WORKDIR` / `ROVE_CONTAINER_BIN` / `ROVE_DOCKER_HOST` | Optional container-backed shell execution: keeps host filesystem operations while running shell commands inside the named bind-mounted container (defaults: `/testbed`, `docker`) and disables durable workspace checkpoints |

Execution budgets (`[runtime.execution]`) are settable in the user config (`~/.rove/config.toml`), a trusted workspace `.rove/config.toml`, or through the `ROVE_EXECUTION_*` env vars above; precedence is user < project < env. Fields: `strategy` (`react` default, `plan_react` opt-in), `max_plan_steps`, `max_step_attempts`, `max_model_turns`, `max_model_turns_per_step` (default 48), `max_tool_calls`, `max_tool_calls_per_step`, `max_plan_revisions`, `max_model_repairs`, `max_finalization_turns`, `max_wall_time_ms`, `max_active_time_ms`, `max_total_tokens`, `max_cost_microunits`. `evaluator_mode`/`finalizer_policy` are config-file-only (no env mapping). Semantics live in `ExecutionConfig`/`ExecutionPolicy`.

## Shell policy

`[tool.shell]` defaults to a 30,000 ms timeout, 64 KiB output, `inherit_environment = false`, and `environment_allowlist = ["PATH", "HOME", "USER", "LOGNAME", "CARGO_HOME", "RUSTUP_HOME", "PNPM_HOME", "UV_CACHE_DIR", "GOPATH", "NPM_CONFIG_CACHE", "XDG_CACHE_HOME", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "COLORTERM", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"]`. The shell is non-login (`sh -c` on Unix), so startup files do not repopulate omitted credentials. Add only required build variables in trusted operator configuration. A tool call may shorten `timeout_ms` but cannot exceed the configured cap. Configuration bounds are 1–3,600,000 ms, 1 byte–16 MiB output and at most 128 valid variable names of at most 256 bytes each.

On macOS the default write boundary uses Seatbelt; Linux uses bubblewrap with the filesystem read-only outside the workspace and an isolated PID namespace. Each sandboxed command receives a private, lifecycle-bound writable scratch directory via `TMPDIR`/`TMP`/`TEMP` (removed when the command finishes) so temporary compiler/test files never pollute the workspace root. `.git` and `.rove` paths are protected against both native filesystem mutations and sandboxed subprocess writes; the preflight scopes symlink/reparse and hard-link rejection strictly to `.git`/`.rove` (capped at 100,000 metadata entries), allowing ordinary `pnpm`/`uv` hard-linked packages and >100k-entry workspaces. Reads and network access are not isolated. Unsupported platforms refuse an explicitly enabled sandbox. `sandbox = false` is an explicit trusted-configuration opt-out from write isolation.

Timeout, cancellation, dropped futures and normal exit clean up ordinary Unix process groups and bound output-pipe drainage. A macOS child that creates a new session can outlive that group while retaining its write sandbox; Windows currently kills only the direct child. These are not complete hostile-process containment guarantees. Tests cover external/symlink/hardlink writes, environment isolation, operator timeout caps, ordinary descendants and detached pipes. Linux and Windows behavior must also pass their platform gates.

## Commands

| Purpose | Command |
| --- | --- |
| Keyless TUI | `cargo run -p rove-cli -- --model fake` |
| REPL / one-shot | `cargo run -p rove-cli -- repl --model fake` / `cargo run -p rove-cli -- exec --model fake "<task>"` |
| ACP stdio server | `cargo run -p rove-cli -- --model fake acp` |
| Product mode (one process) | `bash scripts/serve.sh` on macOS/Linux; `powershell -ExecutionPolicy Bypass -File scripts/serve.ps1` — builds `apps/web` (`pnpm build:web` → `web-dist/`), then runs `rove-api --web-dist`; add `-Provider` for a real provider, `-SkipWebBuild` to reuse an existing bundle. POSIX options: `--workspace DIR` (existing directory), `--addr HOST:PORT`, `--provider`, `--skip-web-build`; environment must be exported by the caller (the script does not source `.env`). Liveness: `GET /health` |
| Start API + Web (fake) | `powershell -ExecutionPolicy Bypass -File scripts/dev.ps1` (add `-Provider` for a real provider) |
| API only | `cargo run -p rove-api` (add `--web-dist apps/web/web-dist` to also serve the built console on the same origin) |
| Web dev | `cd apps/web && pnpm dev` |
| Desktop dev / package | `cd apps/desktop && pnpm dlx @tauri-apps/cli@2 dev` / `... build` (native formats for the current platform; `--bundles app` for a macOS app only) |
| Format & lint | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` |
| Targeted Rust tests | `cargo test -p <crate>`; integration tests `cargo test -p rove-integration-tests --test it <module>::` (e.g. `e2e::`); API contract `--test api` |
| Local Git delivery | `cargo test -p rove-product-store -p rove-api delivery` exercises local Git in disposable repositories, durable batch controls and approval checks. Use `bash scripts/serve-acceptance.sh` for the browser review and merge flow. |
| Full Rust tests | `cargo test --workspace` (broader regression when warranted; CI runs its configured gates) |
| Update OpenAPI snapshot | After API changes: `$env:ROVE_UPDATE_OPENAPI=1; cargo test -p rove-integration-tests --test api openapi_snapshot` (in Git Bash: `ROVE_UPDATE_OPENAPI=1 cargo test ...`); rewrites `apps/api/openapi.json` |
| Web tests | `cd apps/web && pnpm test && pnpm typecheck && pnpm build` |
| Web E2E | `pnpm test:e2e` (mocked backend), `pnpm test:e2e:prod <spec>` |
| Web style-token check | `pnpm lint:style-tokens` (local gate; CI does not run it) |
| Benchmarks | `cargo run -p rove-bench -- <suite>` — deterministic V2 suites via `--suite-v2 <path>` (`benchmarks/coding-agent` and `benchmarks/security-redteam` run on `fake_contract` with zero network); `benchmarks/coding-agent-live` runs the coding scenarios against a real provider named in `suite.providers` (capability oracles, not CI; needs the profile's `auth_env` credential set, e.g. `DEEPSEEK_API_KEY`); `benchmarks/swebench/run_swebench.py` runs optional container-backed SWE-bench samples |
| Local full-stack smoke | `scripts/integration-smoke.ps1` |
| Hosted-bundle acceptance | `scripts/serve-acceptance.ps1` (Windows) or `scripts/serve-acceptance.sh` (POSIX) — builds `apps/web/web-dist`, runs `rove-api --web-dist` against an isolated scratch state root, and drives the `real-api.spec.ts` Playwright suite against it (`--skip-web-build`/`--skip-cargo-build`, or `-SkipWebBuild`/`-SkipCargoBuild` on Windows, to reuse artifacts; `ROVE_SERVE_ACCEPTANCE_ADDR` to move the bind address) |
| Aggregated acceptance | `scripts/product-acceptance.ps1 -IncludeBrowser` or `bash scripts/product-acceptance.sh --include-browser`; browser checks are required for PASS, and skipping them records FAIL. Writes `PRODUCT_ACCEPTANCE_REPORT.json`, never edit by hand. A completed run's report plus a hand-written record land under `evidence/acceptance/<date>-<sha>/` (see `evidence/README.md`) |
| Real-provider integration | `scripts/provider-integration.ps1 -Provider <type> -Model <id> -ApiBase <url> -ApiKeyEnv <VAR>` |
| State migration smoke | `scripts/state-migration-smoke.ps1` |
| TUI PTY smoke (Unix) | `python scripts/tui-pty-smoke.py --run` |
| Fix MSVC linker env | In PowerShell, `. scripts/msvc-env.ps1` first, then run cargo (use when cargo reports missing `link.exe` or link failures) |

On macOS, SQLite's no-follow guard rejects the system `/var` temporary-directory alias. For the full test suite, use a canonical temporary directory, for example `TMPDIR=/private/tmp cargo test --workspace`; keep the no-follow protection enabled. The external-commit guard tests exercise this boundary.

For hosted Web or `pnpm dev` without `ROVE_API_TOKEN`, paste the generated private token into the login form. The Next.js proxy must remain loopback-only. Script clients can read the file into their credential header, or set a random process-only `ROVE_API_TOKEN` for their isolated host and clients. Never print credentials or put them in URLs, fixtures or shell command arguments. The integration runners generate an ephemeral process token when none is supplied; hosted acceptance instead tests the generated-token login. `ROVE_E2E_TOKEN_FILE` is a test-only path used by hosted Playwright; auth tests disable trace capture to avoid storing credentials in artifacts.

API hosts acquire `.rove-api.lock` in the ProductStore directory before recovery. Do not remove this file while a host is running: the OS-held file handle, not the file's existence or a PID, determines ownership. Use independent data roots for concurrent instances. Library callers handle the fallible `ApiState` constructor, await `shutdown()`, and drop all state/router clones before reopening. Restart tests must stop the prior runtime; constructing a second state over a live host is now correctly refused.

When compiles are slow: use `cargo check -p <crate>` and targeted tests day to day instead of `--workspace`; desktop (Tauri) makes `--workspace` noticeably slower. Use `cargo clean` to reclaim space when `target/` grows large.

## GPUI native conversation client

The standalone `apps/gpui` workspace builds the native client with the `desktop` feature. Run these commands from the checkout root. On macOS, set `TMPDIR=/private/tmp` for tests so SQLite opens a canonical path.

```bash
cargo fmt --manifest-path apps/gpui/Cargo.toml --check
cargo clippy --locked --manifest-path apps/gpui/Cargo.toml --target-dir target/gpui --features desktop --all-targets -- -D warnings
cargo test --locked --manifest-path apps/gpui/Cargo.toml --target-dir target/gpui --features desktop --all-targets
node apps/gpui/check-contracts.mjs --check
ROVE_MODEL=fake ROVE_PROVIDER=fake cargo run --locked --manifest-path apps/gpui/Cargo.toml --target-dir target/gpui --features desktop --bin rove-gpui
```

For an isolated manual run, set `ROVE_DESKTOP_ROOT` to an absolute scratch directory and open a disposable workspace. The default store shares Desktop's ownership lock. The embedded test supplies its own roots, starts the real API in a child process, drives a headless GPUI window and verifies competing submissions, approval, rejection, cancellation, attachments and restart. Run `node apps/gpui/check-contracts.mjs --write` after a schema change and review the generated diff.

## GPUI feasibility probe

`apps/gpui` has its own Cargo workspace and lockfile. Use a worktree-local `target` directory. The browser checks use the Web project's Playwright installation, its pinned Chromium, Google Chrome and a temporary Fake `rove-api`. The Node scripts use `module.registerHooks` and `stripTypeScriptTypes` (tested on Node 24.22.1). Install `wasm-bindgen-cli` matching the probe lockfile (0.2.130) and put its executable on `PATH`.

From the checkout root, after Web dependency installation, run the following commands. The native `--measure` mode closes its window after the input and scroll checks. Omit `-- --measure` for an interactive window.

```bash
rustup target add wasm32-unknown-unknown
cargo build --locked --target-dir target -p rove-api
cargo run --locked --manifest-path apps/gpui/Cargo.toml --target-dir target --release -- --measure
node apps/gpui/build-web.mjs
node apps/gpui/verify.mjs --chrome
node apps/gpui/verify.mjs
node apps/gpui/check-contracts.mjs
```

The two browser checks assert Chrome WebGPU and Chromium WebGL2 respectively on the measured Mac. `check-contracts.mjs` generates a temporary Rust crate in `target/gpui-contracts`, using Serde from the probe lockfile and the local Cargo cache. Build the native and Web probes first.

For the performance comparison, run `pnpm build:web` and `pnpm build:desktop` in `apps/web`. From the checkout root, run `node apps/gpui/compare.mjs` and repeat with `--gpui-first` to reverse launch order. On macOS, `node apps/gpui/desktop.mjs` builds a separate instrumented Tauri executable in `target/gpui-tauri` and opens three temporary windows in sequence. See the [measurement record and platform prerequisites](../evidence/pilot/2026-12-15-gpui-p0/VALIDATION.md).

## Scripted CLI output

`rove exec --json "<task>"` writes flushed JSONL `StreamEvent` records to stdout, using the same secret redaction as durable trace output. Human diagnostics remain on stderr. Consumers must check the exit status after draining stdout: `0` final, `1` execution/provider/artifact/output failure, `2` clap argument error, `3` step/token budget, `124` wall-time budget, `130` SIGINT and `143` SIGTERM. Only a fully finalized run publishes its terminal JSON record; missing completion requires inspecting saved artifacts before retrying side effects.

## Test strategy

- Unit tests: `#[cfg(test)]` in each crate's sources, testing per-module invariants.
- Per-package integration tests: `crates/engine/tests/` (tools, state, MCP, hooks, memory contracts), `apps/bootstrap/tests/` (state migration, etc.).
- Cross-package contracts: `crates/tests/` (`rove-integration-tests`). Most modules (`e2e`, `mcp`, `recovery`, `tool_safety`, `event_contract`, `workspace_architecture`, etc.) share a single `it` binary (`crates/tests/it.rs`); shared helpers live in `crates/tests/support/`. Only tests that need exclusive process-global state get their own binary: `api` (mutates env vars) and `secret_authority_unarmed` (requires the secret registry to have never been activated). New test files go into `crates/tests/it.rs`; do not add new `[[test]]` targets.
- Web: `vitest` unit tests colocated with sources (`*.test.ts(x)`); Playwright in `apps/web/tests/e2e/`, mostly using `product-api-mock.ts` to mock the backend, while `real-api.spec.ts` is the `local-full` scenario against a real API.
- Gates that must be enabled explicitly — a skipped run only proves the "skipped" path, not interop:
  - `ROVE_LOCAL_STRESS=1`: `--test it stress::`, local stress and soak
  - `ROVE_MCP_MEMORY_SMOKE=1` / `ROVE_MCP_FILESYSTEM_SMOKE=1`: real MCP servers. Run `ROVE_MCP_MEMORY_SMOKE=1 ROVE_MCP_FILESYSTEM_SMOKE=1 cargo test -p rove-integration-tests --test it mcp_official -- --nocapture` (macOS: also `TMPDIR=/private/tmp`). The fixed npm package revisions are `@modelcontextprotocol/server-{filesystem,memory}@2026.8.31`; `npx` and npm access/cache are required. Discovery refusal fails the gate. Both services passed locally on 2026-12-03, including schema validation, outside-root refusals, media artifact bytes, and child-process teardown. The filesystem schemas are also captured in an offline catalog regression fixture.
  - Real providers: `provider_smoke` tests and `scripts/provider-integration.ps1`, credentials read from `.env`
  - `ROVE_TUI_REAL_USE_GATE`: installed-TUI real-use gate
- Changes to safety or approval behavior must add negative tests. Tests must never point at production services.

## Regression checklist

Before committing:

- [ ] `cargo fmt --all --check` and `cargo clippy -p <affected-crate> --all-targets -- -D warnings` pass; include affected consumers when a shared interface changes
- [ ] Run tests for the changed behavior and affected crates first. For shared events, state, approval, MCP, providers or artifacts, add the relevant integration contracts; expand to workspace tests when the dependency impact or unresolved failures justify it. A small isolated fix does not require a local workspace rebuild/test. Reuse valid results until code changes or failures justify another run; CI retains its repository-wide gates
- [ ] Web changed: `pnpm test`, `pnpm typecheck`, `pnpm build`; also `pnpm test:e2e` when browser-visible flows, SSE, approval/input/cancel/resume, or the API proxy changed
- [ ] API changed: utoipa annotations, `apps/api/openapi.json` snapshot, `pnpm check:api-types` (generated `apps/web/generated/api-types.ts`), and both implementations are in sync
- [ ] Schema changed: a new schema migration exists and an old database upgrades cleanly
- [ ] UI changed: loading, empty, and error states were all checked
- [ ] Touching tools, API, providers, state, MCP, artifacts, or Web: input size/path/timeout/concurrency have limits; untrusted content cannot become instructions or permissions; secrets are sanitized; approvals sit at the right boundary; retries are safe for side effects; recovery does not replay completed work
- [ ] Relevant docs updated (see the doc update rules in AGENTS.md)

## Git process

- Never commit directly to `main`; all changes (including docs) go through PRs.
- Branch from latest `origin/main` under `.worktrees/<topic>`, named `<type>/<topic>`:

  ```bash
  git fetch origin main
  git worktree add .worktrees/<topic> -b feature/<topic> origin/main
  ```

- Commit message format `type(scope): subject`, where type is `feat|fix|docs|refactor|test|build|ci|chore` and scope is `runtime|api|web|cli|...`. The subject states the observable outcome; one commit does one thing.
- One PR delivers one independently verifiable capability; describe scope and non-goals in the body (template `.github/PULL_REQUEST_TEMPLATE.md`). Merge with rebase merge — it is the only merge method enabled on the repository and keeps main linear; a PR's commits must therefore be split by logical step, not left as WIP/fixup noise. If a branch accumulated cleanup commits, squash them into place with `git rebase -i main` before pushing — whatever remains lands verbatim on main.
- Review: small changes may be self-reviewed; safety-related changes, shared runtime boundaries, or cross-package behavior with uncertainty require a blind review by a fresh session — give it the requirements, acceptance criteria, and repo location, but not the implementation approach.
- Worktree Rust builds: **target directories must not be shared across
  checkouts whose workspace crates diverge in content.** Cargo keys workspace
  path-dependencies by crate name and version, not by checkout path, so two
  worktrees produce colliding artifact hashes; the freshness check then reads
  dep-info files whose paths are relative to the *building* package, so a
  stale artifact written by checkout A passes as fresh in checkout B whenever
  A's rebuild is newer than B's sources — and the build silently links the
  wrong crate content. Observed in practice as phantom `unresolved import`
  errors and, worse, as tests passing against another branch's code. This is
  not a theoretical hazard.

  The correct protocol:

  - A worktree that only builds code identical to the main checkout (a pure
    docs branch, or a branch whose every Rust crate matches main byte for
    byte) may share the root `target/` through the untracked root
    `.cargo/config.toml` mechanism — an absolute `build.target-dir` naming the
    root `target/`, exactly as before.
  - Any worktree whose Rust crate content diverges from other active
    checkouts **must** carry its own closer `.cargo/config.toml` pointing at
    its own target directory:

    ```toml
    # .worktrees/<topic>/.cargo/config.toml (untracked; worktrees are gitignored)
    [build]
    target-dir = "/absolute/path/to/rove/.worktrees/<topic>/target"
    ```

    A closer config always wins over the root one. The first build recompiles
    dependencies (tens of minutes, a few hundred MB); that is the price of
    correctness. When the worktree is removed its target directory goes with
    it, so the disk cost is bounded by the number of *active* diverging
    worktrees.
  - When in doubt, isolate. Sharing that cross-links one artifact can invert
    a validation result without any visible error.
  - On a fresh machine, recreate the root config or set `CARGO_TARGET_DIR` to
    the root `target/`. A committed `.cargo/config.toml` inside a worktree
    would resolve per-worktree and silently undo sharing for non-diverging
    branches, so both configs stay untracked.

- Immediately after merging, clean up the branch and worktree:

  ```bash
  git worktree remove --force .worktrees/<topic>
  git branch -d feature/<topic>
  git push origin --delete feature/<topic>
  ```

- Code comments are omitted by default; write one only when the "why" is not obvious. Code, comments, and commit messages are in English.

## Browser regression gate

CI also runs `cargo test -p rove-engine --test apply_patch_contract` on Windows to exercise native hard-link refusal and multi-file preflight. macOS cross-compilation of an isolated helper verifies types only; it does not replace the Windows test.

Pull requests (including stacked branches) run a dedicated Ubuntu 24.04 browser job using Node 22, pnpm’s frozen lockfile and the Chromium revision pinned by Playwright. `pnpm test:e2e:prod` builds and exercises the real production UI with the deterministic mock backend and two workers. `bash scripts/serve-acceptance.sh` then builds the static bundle, starts an isolated real API with the offline Fake provider and runs the real-API suite serially. The runner loads Ubuntu’s packaged bubblewrap AppArmor profile and verifies a sandboxed process can start before hosted acceptance. Both commands must succeed; optional developer-workbench checks remain explicitly skipped. Failed runs upload Playwright traces and test results for seven days.

Locally, run `cd apps/web && pnpm exec playwright install chromium && pnpm test:e2e:prod`, then run `TMPDIR=/private/tmp bash scripts/serve-acceptance.sh` from the repository root on macOS (Linux can use its normal temporary directory). The hosted suite covers persistent conversation/refresh, tool approval, waiting-input cancellation, queued controls and forks. No real provider key is required.

## Release

- CI (`.github/workflows/ci.yml`, ubuntu): on PRs and pushes to main, runs Rust fmt/clippy/test plus Web test/typecheck/build; pushes to ordinary branches do not trigger, avoiding double runs per PR. Rust uses `Swatinem/rust-cache` for the registry and `target/`; routine clippy/test exclude `rove-desktop`, which is covered separately by `.github/workflows/desktop.yml` when `apps/desktop`, the root `Cargo.toml`/`Cargo.lock`, or the workflow itself changes (with the WebKit dependency install). The routine job installs `libwayland-dev` + `wayland-protocols` because `rove-api`'s `rfd` dependency builds `wayland-sys` crates through its ashpd backend; full Tauri/WebKit stays desktop-only.
- Release gate (`.github/workflows/release-gate.yml`, manual trigger, windows): deterministic `local-full` integration; also runs the real-provider gate when credentials are configured.
- Desktop packaging: in `apps/desktop`, `pnpm dlx @tauri-apps/cli@2 build` produces the native bundle for the current platform (`--bundles app` for a macOS `.app` only; `--target x86_64-pc-windows-msvc` for Windows MSI/NSIS). The Web static bundle comes from `pnpm build:desktop` in `apps/web`. The `package` job in `.github/workflows/desktop.yml` runs `cargo tauri build` on ubuntu/windows/macos for every `apps/desktop` change and uploads unsigned bundles as artifacts. The full universality plan — capability parity matrix, three-OS CI build matrix, and per-OS acceptance matrix — is in `docs/desktop-plan.md`.
- macOS acceptance: a release `.app` passed the full six-cell matrix on Apple Silicon (2026-11-14, evidence `evidence/desktop/2026-11-14-macos-acceptance/PILOT.md`) — install→onboard→trust→real-model turn, approve and deny paths, graceful close mid-run and hard-kill restart with state intact, second-instance refusal, and uninstall leaving the data dir. This is adhoc-signed and single-machine, not a clean-machine or signed release validation.
- Not yet done: code signing, a formal release channel, clean-machine macOS/Linux package validation. Rollback means reinstalling the previous installer; the user data directory is not removed on uninstall.

## Local multi-agent regression fixture

The deterministic OpenAI-compatible service and synthetic materials live in `tests/local-model-service/` and `scripts/regenerate-collab-fixtures.py`. It needs only Python 3.10+ and binds loopback.

The automated runner builds `rove-api`, generates a disposable workspace, starts both local services on free ports, installs an isolated provider/trust configuration, and runs the real HTTP collaboration scenarios plus a hard-kill/restart check:

```bash
PYTHONDONTWRITEBYTECODE=1 python3 scripts/check-collaboration.py
# Serve the existing static Web bundle after all checks for manual browser verification:
PYTHONDONTWRITEBYTECODE=1 python3 scripts/check-collaboration.py \
  --output /tmp/rove-collaboration-check \
  --web-dist apps/web/web-dist --serve
```

`--output` must name a new directory; it holds isolated data, service logs, per-scenario output and `environment.json`. `--serve` keeps the services running after PASS until Ctrl-C. `--skip-build` reuses the current API binary, and `--scenarios` selects comma-separated scenarios (restart checks always follow). The default checks cover concurrent child work and real files, failure-only retry, append/idempotency boundaries, single/group stop, approval accept/reject, append during approval, write conflict, role history and conservative recovery. This fixture proves runtime behavior with a deterministic local model; it does not measure real model quality or external provider interoperability.

To run the fixture components manually:

```bash
python3 tests/local-model-service/server.py --port 18080
python3 scripts/regenerate-collab-fixtures.py /tmp/rove-collab-workspace
python3 tests/local-model-service/selftest.py
```

Configure the resulting `http://127.0.0.1:18080/v1` as an OpenAI-compatible profile with the fake key `local-fixture-not-a-secret`. Browser onboarding requires an available OS credential store, including Secret Service on Linux.

With an API already running and a configured workspace/profile, the HTTP regression driver covers real role creation, two child runs, usage/artifacts, failure-only retry, single/group stop, approval accept/reject, conflict, and role revision history:

```bash
export ROVE_BASE_URL=http://127.0.0.1:18788
export ROVE_WORKSPACE_ID=<product-workspace-id>
export ROVE_PROFILE_ID=<product-profile-id>
export ROVE_WORKSPACE_PATH=/tmp/rove-collab-workspace
python3 tests/collab-e2e/api_regression.py --scenario main
python3 tests/collab-e2e/api_regression.py --scenario failure-retry
python3 tests/collab-e2e/api_regression.py --scenario append
python3 tests/collab-e2e/api_regression.py --scenario append-boundaries
python3 tests/collab-e2e/api_regression.py --scenario stop-single
python3 tests/collab-e2e/api_regression.py --scenario stop-group
python3 tests/collab-e2e/api_regression.py --scenario approval
python3 tests/collab-e2e/api_regression.py --scenario approval-append
python3 tests/collab-e2e/api_regression.py --scenario conflict
python3 tests/collab-e2e/api_regression.py --scenario history
```

For restart recovery, run `restart-prepare`, kill and restart the API process, then run `restart-check`. The prepare step writes `/tmp/rove-collab-restart-state.json` (override with `ROVE_RESTART_STATE`). The check asserts the persisted `interrupted` state and performs an idempotent explicit retry.

## Execution strategy regression

New runs default to `react` (80 model turns) when `[runtime.execution].strategy` is unset; setting `[runtime.execution].strategy = "plan_react"` or `AgentDefinition.execution_defaults.strategy = "plan_react"` opts into the legacy planned loop while retaining operator budgets and tool authorization. Execution resumes always preserve their saved strategy under tighter current operator caps. `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it first_party_default_uses_react_and_explicit_plan_react_keeps_legacy_routing` and `interrupted_plan_react_execution_resumes_with_saved_strategy_after_default_switch` verify one model request/no `PlanCreated` for default `react`, two requests/one plan for explicit `plan_react`, and persisted-strategy recovery after the default switch. No heuristic task classifier or additional execution loop is needed.

## Provider cache routing

Named provider profiles accept the following protocol_options in TOML. OpenAI Responses uses a stable key on anchored requests. Set prompt_cache_enabled to false for incompatible endpoints. Set prompt_cache_retention to a retention value supported by the target. `OpenAiCompletionsProtocol` (`chat/completions`) also accepts opt-in `prompt_cache_enabled = true` (default `false`) and `prompt_cache_retention` for compatible gateways. Anthropic Messages marks the last static system block, last tool and penultimate conversation message. Its prompt_cache_ttl accepts 5m (default) or 1h. Set the profile max_tokens to constrain the 16,384-token default on smaller models.

For a gateway that routes on x-session-affinity, set session_affinity = true in protocol_options. Direct OpenAI and Anthropic endpoints omit this header. A configured header takes precedence.

## Engine foundation regression

On macOS, run the architecture guard with `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it workspace_architecture::`. The architecture module is registered in the `it` target, together with `event_contract`, `history_resume`, `recovery` and `bench`. The `agent_react_strategy` fixture checks that a 20-step operator cap leaves a default React run with 80 turns.

Run the `delegated_budget_contract` target in `rove-engine` for trace-write fault injection on direct writes, child tools and hooks. The `wall_time` integration tests exercise pending model streams, retry sleeps, tools and children, including an already exhausted resume. Run the `rove-models` tests for the Anthropic tool batch and cache accounting fixtures.

`TMPDIR=/private/tmp cargo test -p rove-bench --lib runner::tests` covers three linked segments, duplicate records, torn writes after a cutoff, missing sequences, unlinked usage and failed checkpoint loads. The V1 and V2 integration cases exercise cancellation followed by checkpoint restoration with Fake.

## Command hook regression

Project command hooks are exercised by `cargo test -p rove-engine command_hooks --lib`, `cargo test -p rove-app-bootstrap command_hooks --lib`, and `cargo test -p rove-integration-tests --test it command_hooks`. The native process fixture requires the platform shell sandbox (Seatbelt on macOS, bubblewrap on Linux); it does not bypass a sandbox that cannot start. Use canonical `TMPDIR=/private/tmp` on macOS. Commands, approval refusal, pre/post ordering, failure, timeout, cancellation, configuration trust, per-kernel tool budget reservation, native batch identity, trace/checkpoint recovery and delegated Agent permissions are covered without provider credentials. Parent/child aggregate budgets are reserved before dispatch; `cargo test -p rove-engine concurrent_children_share_the_parent_remaining_tool_budget --lib` covers concurrent child sharing.

## Web retrieval checks

`TMPDIR=/private/tmp cargo test -p rove-tools web_fetch --lib` exercises hostile URLs, reserved/mixed DNS answers, credentials, response bounds, content validation and cancellation without public network requests. `cargo test -p rove-app-bootstrap web_fetch --lib` verifies trusted project files cannot broaden operator policy. Collaboration role tests cover write versus fetch capability separation. Loopback response fixtures test the response reader only; production transport still requires pinned public HTTPS. The OS resolver uses bounded blocking jobs whose permits survive cancellation, so a stalled OS lookup can delay shutdown, but cannot create unbounded resolver workers.

The process-only variables `ROVE_WEB_FETCH_ENABLED` (default `true`), `ROVE_WEB_FETCH_ALLOWED_HOSTS` (comma-separated exact hosts, default unrestricted public HTTPS), and `ROVE_WEB_SEARCH_URL` (optional public HTTPS search endpoint override for `web_search`, default DuckDuckGo HTML Lite) configure retrieval for all surfaces assembled from that configuration. No project-file override is accepted.

Operator-owned external ACP delegation (`delegate_external_acp`) is disabled by default and configured only through process-only environment variables: `ROVE_EXTERNAL_ACP_ENABLED` (default `false`), `ROVE_EXTERNAL_ACP_AGENTS` (JSON map of `{ "<name>": { "command": "...", "args": [...], "env_allowlist": [...] } }`), and `ROVE_EXTERNAL_ACP_TIMEOUT_MS` (1–600,000 ms, default 120,000). Project `.rove/config.toml` and `.env` overrides are rejected.


## Inspecting operator approval rules

Run `rove --cwd /path/to/project approval-rules list` to print the current workspace's active and invalidated rules as JSON, or `rove --cwd /path/to/project approval-rules revoke <id>` to remove one. These commands cannot create rules: creation requires a live operator approval. Deterministic library configurations without user-state roots keep scoped rules disabled.

## Durable workspace checkpoint validation

Run `TMPDIR=/private/tmp cargo test -p rove-state workspace_checkpoints --lib`, `cargo test -p rove-engine --test workspace_checkpoint_contract`, and `cargo test -p rove-cli checkpoints --lib` on macOS with canonical temporary storage. The Engine contract executes the existing delete/move/patch/shell tools and verifies restart rollback, post-run hook coverage, dropped-stream refusal and live background-process refusal. Storage checks cover conflict preflight, directory replacement and permission ordering, credential exclusion, linked paths, retention, and restartable discard. API historical-fork tests also cover the shared completed-source validator now used by CLI.

Checkpoint data lives at `<user-data>/workspaces/<workspace-key>/workspace-checkpoints/`, outside model-writable workspace paths. `rove --cwd /project revert <run-id>` previews JSON; `--apply <fingerprint>` applies that preview. `checkpoints list` and `checkpoints discard <run-id> [--acknowledge-incomplete]` maintain snapshots; `fork <run-id> "next task" [--json]` executes a new session from verified history. Deterministic embedders with no user-state roots keep snapshots disabled unless they explicitly attach a store.

## Memory completion validation

Run `TMPDIR=/private/tmp cargo test -p rove-integration-tests --test it memory_quality -- --nocapture` for the four-arm deterministic task fixture. It uses the real Engine, SQLite memory tools and published-procedure hydration with the same visible-content-driven fake model. Reported input/output bytes cover message contents, not the full provider request or tool schemas; provider tokens and charges are zero. This fixture checks context routing and task completion, not real-model quality or monetary savings. The sanitized results and process-smoke evidence are in `evidence/pilot/2026-12-04-memory-completion/`.


## Next.js loopback proxy validation

The development/production Next server may normalize its internal request URL to `localhost` even when the browser opens `127.0.0.1` or `[::1]`. The proxy validates the original Host as an exact loopback authority on the same listening port, then compares Origin to that authority. Forwarded headers cannot supply this authority. `pnpm exec vitest run lib/rove-api-proxy.test.ts` covers aliases, malformed authorities and same-site cross-origin requests. Real browser acceptance must use the actual Next host in addition to direct Request fixtures.
