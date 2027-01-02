# Architecture

For a self-contained 10-minute description aimed at a reviewer, start with [docs/system-overview.md](system-overview.md); this file is the detailed reference. A rendered layer diagram lives at [docs/architecture.svg](architecture.svg).

## Overview

```
GPUI preview ──┐
Tauri Desktop ─┤
Next.js Web ───┴─ HTTP / SSE ─→ rove-api ──┐
CLI / TUI / REPL ──────────────────────────┤
rove-bench ────────────────────────────────┤
                                           ▼
                rove-app-bootstrap   config, Project Trust, Engine assembly
                                           ▼
                rove-engine          Engine, planning, delegate turn-driver, context
                                           ▼
                rove-tools           built-in tools, Executor pipeline, hooks, MCP client
                                           ▼
                rove-state           durable run state, trace, SQLite index, durable memory
                rove-review          read-only Review contracts, target snapshots, submission tools
                                           ▼
                rove-agents          AgentDefinition, run profiles, AGENTS.md discovery, procedure catalog
                                           ▼
                rove-foundation      serialized identity/lifecycle data, workspace boundary types
                                           ▼
                rove-core            Agent kernel, Tool contract and registry
                                           ▼
                rove-models          model protocols, provider adapters, routing, Fake model
```

Every product surface is a shell: it resolves the workspace, loads the config snapshot, assembles tools and providers, then consumes events from the same Engine. `rove-core::Agent` is only embedded by libraries and tests; the default product entry is `rove_engine::Engine`, assembled via `rove_app_bootstrap::build_engine`.

TUI saved history reads bounded canonical event snapshots from StateIndex and reuses the terminal projection. Resuming restores the selected run; an independent read-only browser moves between session-scoped run neighbors without changing execution state. Schema migration 6 adds the `(session_id, started_at, run_id)` index for these reads. Partial-history notices remain attached to restored transcript segments across subsequent turns; historical approvals never recreate interaction channels.

## Modules

| Module | Location | Responsibility |
| --- | --- | --- |
| rove-models | `crates/models/` | Normalized `Message`/`ModelToolSchema`/`Usage`/`ModelError`, `ModelClient`/`ModelEvent`, per-provider protocols, routing, health, Fake model. No local dependencies |
| rove-core | `crates/core/` | Runtime-agnostic multi-turn agent kernel: in-memory `Agent`, `AgentEvent`, action parsing, `Tool`/`ToolRegistry`/`ToolDescriptor`, cancel and steer control, the `tool_result.rs` tool-result envelope |
| rove-protocol | `crates/protocol/` | Lowest-level shared types, re-exported by upper layers |
| rove-foundation | `crates/foundation/` | Serialized identity/lifecycle data extracted from runtime: `RuntimeIdentity`/`RunModelSnapshot`, `StreamEvent`, `Session`, `types` (IDs, plans, providers), `secrets`, `capability`, workspace `boundary`/`root`, `prompt_metadata`, `hashing`, agent leaf identities (`AgentProfileIdentity`/`AgentDiagnostic`/`AgentSelector`/`ProcedureReference`/`RiskLevel`/`SideEffect`/`ProcedureTrust`), MCP snapshot records, environment records, planning/execution lifecycle records, registered user-input plumbing. Depends only on rove-core/models/protocol; no behaviour. `TaskState`/`PromptCheckpoint`/`RunRequest` live in rove-state (they embed `AgentRuntimeProfile`) |
| rove-state | `crates/state/` | Durable run state extracted from runtime: `state/` (StateStore, trace/`trace_reader`, `task_state` snapshots, `report`, SQLite `index`, `migration_lock`, repair/`reconcile`, `resume`, `initial_history`, `reverse_trace_scanner`, Tool Artifacts), `memory/` (durable/session/layered memory and paths), and the `TaskState`/`RunRequest`/`PromptCheckpoint`/`MessageDeliveryRecord` snapshot types plus the `inherits_session_breaker` session-breaker predicate. Depends on rove-foundation/agents/core/models/protocol; never on rove-engine |
| rove-review | `crates/review/` | Read-only Review domain extracted from runtime: `target` (ReviewTargetSpec/Entry/Snapshot/Summary, git capture plumbing, `resolve_external_state_root`, `descriptor_allowed`, `is_review_mode`), `finding` (ReviewFinding/input contracts, `sanitize_findings`), `result` (ReviewResult/Conclusion/Stats/Unchecked/RuntimeEvidence, `finalize_result*`, `apply_runtime_outcome`), `tool` (`ReviewSubmission`/`ReviewSubmissionStore` plus the snapshot-backed read/submit `Tool` impls). Depends on rove-foundation/core/models/protocol; never on rove-engine |
| rove-tools | `crates/tools/` | Built-in tools extracted from runtime: coding/fs/document/view_image/outline/diagnostics/git/search/shell/web_fetch/web_search/repository/memory/history/request_input/acp_client tools, the `Executor` pipeline, `hooks` (pre/post-tool and post-run incl. `SessionMemoryHook`), `runtime_context` (the `RuntimeToolServices` context extension), the MCP client (`mcp/` + `mcp_proxy`/`mcp_config`), and the delegation data half (`delegate`: `SubRunRequest`/`Outcome`/`Error`, built-in `SubagentRole`, `SubagentRegistry`, `SubUsageLedger`, `SubRunApprovalParts`, the `SubRunSpawn` trait, and `DelegateTool` itself). `ToolOutput.model_media` and the per-call `CallMediaCollector` extension carry inline images from `view_image` to image-capable provider adapters without enlarging `ToolResult`/`StreamEvent`, bloating `trace.jsonl`, or changing `/api/openapi.json`. The delegate turn-driver (`SubRunSpawner`/`SubagentKernelHost`) stays in rove-engine's `engine::subrun` because it must call the engine's turn primitives; `DelegateTool` reaches it through the `SubRunSpawn` trait-object `ToolContext` extension, keeping the edge one-directional. Depends on rove-foundation/agents/state/review/core/models/protocol/tools-text; never on rove-engine |
| rove-engine | `crates/engine/` | Context and compaction, planning and StepRunner, `Engine`, unified conversation message domain, and the delegate turn-driver (`engine::subrun`: `SubRunSpawner`/`SubagentKernelHost`, implementing `rove_tools::delegate::SubRunSpawn`). Renamed from `rove-runtime`; the compat re-export shims are gone, so downstream imports the extracted crates directly |
| rove-agents | `crates/agents/` | `AgentDefinition` manifest parsing/validation, `AgentRuntimeProfile` (the compiled run snapshot with `allows_capability`/`prompt_slot`/`identity()`), `AgentPackage` bounded loading, `AGENTS.md` instruction discovery (`InstructionBundle`/overlays), the typed procedure document/catalog/selection/hydration pipeline, `AgentActivation` prompt assembly. Re-exports foundation's agent leaf identities (`AgentProfileIdentity`/`AgentDiagnostic`/`AgentSelector`/`ProcedureReference`/`RiskLevel`/`SideEffect`/`ProcedureTrust`) and `hashing`/`selector` at their historic `rove_agents::*` paths. Depends only on rove-foundation/core/models/protocol; never on rove-engine |
| rove-app-bootstrap | `apps/bootstrap/` | `AppConfig` layered loading, user provider catalog `~/.rove/config.toml`, Project Trust store, user state directory and legacy `.rove/` migration, provider factories, product tool registry, Engine assembly |
| rove-cli | `apps/cli/` | The `rove` binary: full-screen TUI by default, plus `acp` (ACP v1 stdio server), `repl`, `exec`, `review`, `sessions`, `state`, `trust`, `provider` subcommands |
| rove-product-store | `apps/product-store/` | Product control-plane contract types (`/product/*` request/response, `ProductStore` trait, error codes) and the SQLite implementation (`product.sqlite` schema migrations and repositories), attachment path rules, pricing tables. No HTTP dependency |
| rove-api | `apps/api/` | Axum routes, job lifecycle and SSE, OpenAPI, auth/CORS/rate limiting, product routes and transcript projection, benchmark routes. With `--web-dist`/`ROVE_WEB_DIST` it also serves the built Web bundle on the same origin (API additionally mounted under `/api`, SPA fallback for browser navigation, `/health` for liveness). Re-exports rove-product-store via `rove_api::product` |
| rove-bench | `apps/bench/` | Runs deterministic, network-free benchmarks from JSON definitions |
| rove-desktop | `apps/desktop/` | Tauri 2 host: starts an embedded API on a random loopback port, injects the bearer token before page scripts run, loads the same Web static build, native folder picker, Windows native credential entry; macOS/Linux reuse the shared loopback form; credentials stored through the shared OS keyring service |
| rove-gpui | `apps/gpui/` | Opt-in GPUI Kit native client in a standalone Cargo workspace. Embeds `rove-api` with the Desktop state directory, an ephemeral process credential and the API ownership lock. |
| Web | `apps/web/` | Next.js product UI: workspace → session → chat, Inspector, Settings; the server-side `/api/*` proxy injects `ROVE_API_TOKEN` upstream |

## Frontend/backend boundary

- Web talks to `rove-api` over REST + SSE. The contract is the utoipa-generated `/api/openapi.json` at runtime; general conventions in docs/api.md.
- Web API types are generated from the OpenAPI snapshot into `apps/web/generated/api-types.ts`; `product-api-types.ts` and `rove-types.ts` expose aliases and boundary guards. API changes update Rust types and annotations first, then the snapshot and generated frontend types.
- The browser never retains raw provider keys: keys live in server-side or Desktop env vars and the OS credential store. The single exception is `POST /product/provider-onboarding`, a loopback-bind-only route whose body carries a pasted key transiently into the keyring — the Web form offers it only on a loopback-served page and never stores the value.
- The shared Web and Desktop shell derives active decisions from the focused job and run in `WorkbenchState`. The status row, pending form and inspector read that projection. Home and session drafts share a page-local store keyed by workspace and session. Session creation hands off a versioned draft, and only a confirmed send clears that version. A lost response triggers bounded reads of the runtime binding and message ledger. An explicit retry of the same submission reuses its idempotency key.
- GPUI replays transcript pages and live job snapshots on the Tokio blocking pool. The session merges each validated page and follows the job SSE cursor. A delegated approval prompts a fresh parent snapshot. Only that snapshot supplies pending actions. Per-session drafts retain an accepted message receipt across competing runs until a matching event or ledger record resolves it.
- Desktop depends on `rove-api` only within the local package; it does not own a second Engine or ProductStore.
- API startup ownership is held by the ProductStore directory lock and is propagated through runtime index/store workers. A cancelled async SQLite waiter leaves the ownership guard with its blocking database worker until that worker finishes. Embedders must drain before destroying their runtime; arbitrary runtime abortion is not a supported handoff between hosts.
- Desktop window-close requests enter Tauri's application-exit gate. It starts the embedded API cancellation/drain once and prevents further exit requests while pending. The final exit callback joins the same drain before Tauri cleanup, covering macOS native Quit which bypasses the request event. Completion or the existing five-second abort deadline permits process exit. This is host lifecycle coordination, not a second task-state contract; forced process termination is not intercepted.

## Durable completion and credential boundaries

Task snapshots are redacted before either the file or its SQLite projection is written. Legacy reads and repair imports use the same boundary. Immutable agent profiles and runtime identities are never silently rewritten: a known credential in an agent snapshot is rejected before model/tool execution, and persistence refuses an identity whose redaction would invalidate its digest. Live in-memory values are unchanged.

Snapshot serialization/redaction runs on the blocking pool to keep large serde frames off the nested TUI executor stack. Unique temporary files use exclusive creation, file synchronization, atomic rename and Unix parent-directory synchronization. Trace appends synchronize their bytes before indexing; report indexing commits the report, run and job projections in one SQLite transaction. The report remains a derived summary.

Final artifact errors propagate to CLI, API and benchmarks. Trace writers share a sticky failure flag across clones, including history and SQLite append failures; a later successful append cannot hide a lost record. Consumers drain the Engine before checking that flag and withhold the final report after a trace failure. CLI completion waits for Engine drainage and final persistence. API successful completion waits for both runtime artifacts and the product turn boundary; failed persistence interrupts SSE, marks the live job as Error, and leaves product work requiring attention. Replays and transcript projection validate the final checkpoint, report and indexed terminal before exposing completion. A raw report download is evidence, not proof of complete runtime state. The original trace terminal is retained exactly once; no replacement success or error event is fabricated for a storage failure.

SQLite remains a rebuildable index. If all authoritative artifacts were written and only their final indexing failed, `state repair` may restore a consistent completed projection from those artifacts. This does not rerun tools or claim that the original command succeeded. Missing evidence must remain incomplete; a report alone does not authorize recovery of side effects.

Terminal validation also scans the canonical trace with bounded per-record memory, checks run identity and contiguous sequences (including history), and compares its terminal to the index. Missing, corrupt, duplicated or reordered records cannot become a successful API replay after repair. Legacy bare events and envelopes without an identity header remain readable; unknown future UI event kinds retain their sequence positions and the transcript's existing partial-contract diagnostics. Records beyond the existing 8 MiB history-reader bound cannot prove complete evidence. Report-only transcript fallbacks remain partial evidence and expose an error run status.

Direct Engine runs persist tool-start events before polling the tool future. The API supervisor appends and synchronizes the trace, writes its index projection, then releases the Engine's single-use dispatch acknowledgement. The same barrier covers inline child tools and command hooks. An append or index error cancels the run before that dispatch. Embedders without a StateStore use a workspace-local run trace.

## Authentication and permissions

- The API binds `127.0.0.1:8787` and requires authentication by default, using an operator-configured bearer or a private generated `api-token`. Project configuration cannot choose or disable it. `ROVE_API_UNSAFE_REMOTE_WITHOUT_AUTH` applies only to an explicit non-loopback listener.
- Business routes authenticate the bearer or a bounded browser session with an origin/tab binding. Host/Origin authority validation also applies on loopback. Secrets are registered for redaction; session expiry or revocation closes existing streams. See the local authentication section below and `docs/api.md`.
- Project Trust is restricted by default and grants per exact root path and capability: project `.env`, `.rove/config.toml`, MCP processes, hooks, AgentDefinition packages, and external paths only take effect after the workspace and its capability summary are trusted. The trust store lives at `%LOCALAPPDATA%\rove\project-trust.sqlite` (overridable via `ROVE_PROJECT_TRUST_STORE`).
- Tool approval policy: `ask` / `auto` / `never`. Destructive tools always go through approval; a denied approval fails closed.

## Core data flow

One run:

1. `Workspace::detect` resolves the workspace root; the state directory comes from the user state contract.
2. `AppConfig::load` resolves Project Trust first, then merges config in the order "defaults → user directory → trusted project config → environment variables → CLI/API overrides".
3. The shell builds `ModelClient`, a validated `ToolRegistry`, `ContextManager`, and `StateStore`. Each tool's schema is pinned at registration, and the Engine derives an immutable capability snapshot from the registry. `rove-models::validate_tool_value` is the executable schema authority for both `ToolRegistry`/`Executor` input and MCP structured output. Before compilation it bounds the schema/reference graph and rejects external references; evaluation also bounds instance size and composition work. MCP binary fields duplicated in structured output are omitted after validating the received value, so only Tool Artifacts retain the bytes.
4. `StateStore::start_run` creates the run directory and writes session/job/run identities into SQLite.
5. `Engine::run` produces `StreamEvent`s. The event chain is `ModelEvent → AgentEvent → StreamEvent`; conversion happens in `crates/engine/src/engine/model_turn.rs`, and only `StreamEvent` is persisted or exposed externally.

The execution shape is "planning on the outside, ReAct on the inside":

- Without planning, `run_unplanned_loop` (`crates/engine/src/engine/run_loop.rs`) hands the model/tool loop to `rove_core::run_agent_kernel`.
- With planning, `run_planned_loop` (`crates/engine/src/engine/plan_loop.rs`) runs a StepRunner for each step: a step may contain multiple model/tool rounds and only completes when the model returns `Final`. Every terminal outcome writes an append-only `step_result`, followed by a rule-based `plan_decision`; replacing the plan produces a new immutable revision and emits `plan_revised`. A separate Finalizer then draws the conclusion from the evidence.
- Ordinary work, inline children, compaction and model-backed planning call Core through `ModelTurnRequest`. Provider adapters emit normalized `Usage`. Prompt tokens include uncached input, cache reads and cache creation. A run report derives segment-local tokens from the cumulative budget snapshot and subsequent canonical events.
- New runs default to React with 80 model turns across CLI, API, Web, Desktop, and GPUI unless `[runtime.execution].strategy = "plan_react"` or an Agent/Bench definition explicitly selects `plan_react` (which retains its independent planned step-attempt budget). In legacy `plan_loop`, the pre-execution plan-approval gate fires only under `ApprovalPolicy::Ask` so `Auto` and `Never` runs do not pause or escalate even when a `PlanApprovalProvider` is mounted for shared-loop `/plan`. An execution resume inherits its saved policy and cumulative usage under tighter current operator limits, including runs created before the default switch. A new conversation task resolves its own limits. Each executing segment adds its elapsed wall time to the restored baseline, and the remaining wall-time deadline cancels model, retry and tool work.
- Budgets are managed centrally by `ExecutionPolicy` (`[runtime.execution]`). The retry budget for model calls lives in `crates/engine/src/engine/recovery.rs`.
- Parent kernels and their inline `task` children share `SharedToolBudget` pre-dispatch reservations. Each complete tool batch includes its configured command hooks; a plan step shares the minimum of its own limit and the run's remaining allowance. The owning loop publishes `ExecutionBudgetUpdated` before tool starts, and child dispatch waits for the parent's acknowledgement of that canonical event. The recorder and recovery retain reservations even if a run stops before finalization. Final accounting charges shared tool reservations once, while the child ledger supplies model/token/repair counters separately.

One product turn (Web/Desktop): `POST /jobs` carries `product_session_id`; the API resolves the server-held workspace and the exact previous runtime identity, preempts the single active turn, and starts the job through the API supervisor. Messages sent during a run are persisted before delivery: they enter a FIFO and are promoted or withdrawn at safe points; when idle, the earliest pending message is claimed atomically and starts a successor turn. Transcripts read the canonical event projection from each workspace's StateStore.

The Engine binds the cache anchor to the session ID, activated profile hash and sorted tool signature. It passes the digest with each model request, including summary generation. The shared client keeps request-specific state on the call. Native protocols translate the anchor and cache policy into wire fields.

V1 and V2 benchmark runners restore a checkpoint only when its run, session and job match the cancelled segment. A failed restore ends the case with the first segment's evidence so completed tools cannot run again.

Both runners follow the resume link in each run identity header or legacy link record. They deduplicate by run ID and sequence and derive totals from cumulative snapshots and observed tail events. Each predecessor contributes through its recorded cutoff, so a torn write beyond that point cannot invalidate the aggregate. Missing segments, gaps in the selected sequence range and inherited usage without a predecessor set `incomplete_segment_chain`. Each raw trace and report remains available.

Recovery: API construction first takes exclusive OS file ownership of the ProductStore directory. A second host fails before recovery, even when it uses another port or workspace. Jobs in `init`/`running` are then marked `interrupted`, and approval and input channels are not rebuilt. An explicit resume creates a new run; an in-flight step with no terminal record gets an `interrupted` record and errors out — it is never re-run. Every API state/router clone and tracked maintenance writer retains ownership; embedders call `ApiState::shutdown()` and drop their clones before opening a new host. The OS releases ownership when the process dies; the empty lock file is intentionally retained.

## Core entities

- Runtime (one `state.sqlite` per workspace): session, job, run, event, report, task_state, plus pending approval/input rows. Schema is authoritative in `crates/state/src/state/index.rs` migrations.
- ProductStore (one global `product.sqlite`): workspaces, product sessions, preferences, provider selection, exact product-session→runtime bindings, messages and control, fork lineage, Review, attachment metadata, the `product_events` journal. Schema is authoritative in `apps/product-store/src/store/schema.rs` migrations. ProductStore holds product control state and does not duplicate canonical events.

## State directories

```
<data_root>/                          Windows %LOCALAPPDATA%\rove, macOS ~/Library/Application Support/rove,
  .rove-api.lock                     OS-held API ownership; existence alone never means busy
  product.sqlite                      Linux $XDG_DATA_HOME/rove; ROVE_DATA_ROOT overrides (must be absolute)
  attachments/<product_session_id>/<attachment_id>
  delivery/worktrees/<worktree_id>/checkout/       managed Git branch and isolated execution root
  delivery/worktrees/<worktree_id>/integration/    temporary detached checkout for approved merges
  delivery/scratch/                               temporary Git indexes for content previews
  workspaces/<storage_key>/           storage_key = first 16 chars of a stable hash of canonical root path + kind (repo/folder)
    workspace.json  state.sqlite  mcp_servers.json  circuit_breakers.json  repl_history
    runs/<run_id>/{trace.jsonl, task_state.json, report.json, tool_artifacts/}
    memory/{MEMORY.md, topics/, sessions/}  # plus memory.sqlite and SQLITE_AUTHORITY after conversion
    workspace-checkpoints/  approval-rules.json
    session-model-selections/  tasks/<name>/  .migration/
<platform Desktop config/state/log roots>  ROVE_DESKTOP_ROOT optionally groups these under config/, state/, logs/
~/.rove/config.toml                   user provider catalog + `[runtime.execution]` budgets (ROVE_CONFIG_ROOT override); stores credential references only, never literal secrets
```

- Project directories only carry Trust-gated project config: `.rove/config.toml`, `.env`, `AGENTS.md`, AgentDefinition packages.
- Moving or renaming a workspace produces a new key and is treated as a new workspace.
- API ownership coordinates cooperating API hosts, including Desktop. It does not serialize external editors, CLI task execution, or custom runtime paths deliberately shared across different data roots.
- `rove state paths` shows the resolved layout; `rove state migrate [--apply] [--on-conflict backup-target] [--prune-legacy]` migrates a legacy `.rove/`. Dry-run by default with zero writes; idempotency is judged by per-file sha256; SQLite is snapshotted via `VACUUM INTO` with paths rewritten; conflicts are never silently overwritten.

## Local Git delivery

ProductStore migration 031 adds worktree bindings, immutable previews, merge intents, versioned plans, batch items, attempts, validation reports and idempotency records. An isolated session owns a registered execution workspace and stores the origin workspace ID for navigation. Its StateStore uses the checkout's canonical identity. Removing a checkout retains that identity for historical reads. The workspace catalog groups these sessions under the original project.

The API dispatcher claims eligible items within the batch concurrency limit. Each attempt enters the existing product message queue and runs through the shared Engine and supervisor. Session, job and run identities connect the attempt to the durable terminal event. A retry gets a new session and artifact baseline on the same checkout. The host rechecks project authority and executes local check commands through the session's tool registry and Executor. Acceptance binds file and command evidence to a target commit, worktree HEAD and Git tree. Recovery preserves unknown outcomes for review.

Previews build a temporary index, hash the reviewed state and detect overlapping changes at the origin. Each explicit confirmation persists a merge intent. A detached integration checkout prepares the merge commit, whose tree must match the review. Publication uses an expected-old-commit ref update and reconciles the checked-out index and files with Git. Restart recovery recognizes delivered commits, including commits already followed by newer target work. Divergent target history requires synchronization and a fresh review. Cleanup and discard retain the product history.

## Memory and context

Multi-file `apply_patch` reuses the pure `rove-tools-text` parser/apply kernel and the existing ToolRegistry/Executor/Engine path. Runtime file observations, environment write-path preflight and the shared workspace write lease bound its authority. It validates the whole request before mutations, then returns canonical mutation evidence with explicit incomplete outcomes if execution stops. It adds no second event stream or persistent snapshot format.

- SQLite authority is opt-in through `rove memory migrate --apply`, with explicit upgrades through schema v8 in `crates/state/src/memory/schema.rs`. Each converted workspace and the independent user store own their records, revisions, grants, FTS5 entries, worker jobs and procedure candidates. `SQLITE_AUTHORITY` prevents fallback when the database is missing or unsafe. Markdown topics and navigation become repairable views; unconverted stores retain legacy file authority.
- Five operator-owned, default-off purpose grants independently gate automatic recall, tool retrieval, model proposals, current-session evidence and background extraction. Workspace and user grants are separate. CAS updates advance the grant revision and memory epoch under a cross-process store barrier; model tools cannot grant themselves access. Human CRUD is independent of model-use grants.
- Model writes remain candidates until operator confirmation. Session/agent bindings come from runtime identity and filter candidates before ranking in both backends. User-store recall composes after workspace-local results. SQL search uses bounded CJK tokenization/FTS5 and current admission, revision and valid-time predicates; legacy recall uses bounded lexical scoring. No vector RAG is introduced.
- Session evidence is bound to the current durable run/session. Canonical trace identity and exact redacted windows validate links; model arguments never select another session or source path. The host-driven worker uses the configured model only after claiming authorized extraction work, with bounded transcript projection, verbatim evidence checks and commit-time grant revalidation. Revocation cancels uncommitted extraction and resets the forward-only consent watermark. There is no second interactive agent loop.
- Deletion atomically clears current/revision payloads and FTS, retains exclusion hashes and enqueues cleanup. Global cleanup stays pending without spending retries when the host cannot establish a complete bounded workspace corpus. File publication and erasure are convergent, with partial/unsafe inputs remaining explicit rather than being reported as complete.
- Before each model request, epoch and exact-content attestations withdraw stale attributed memory/tool quotations and project verbatim deletion redactions into injected summaries. Canonical traces, stored conversation history and operator-edited files remain authoritative. Assistant paraphrases, provider-held content and arbitrary general filesystem/shell access remain outside the erasure guarantee; precise limits are in `docs/memory-subsystem.md`.
- Extracted procedures are observations/candidates, not automatically recalled facts. Operator revision-CAS publication uses the existing Procedure Catalog and trusted root; retirement removes only exact generated current/legacy documents. Edited, binary, linked or raced files are preserved or refused. Web review shows content, evidence, risk and cleanup status; publication never grants tool capability or Project Trust.
- Prompt order: stable static system prefix → working memory → optional compaction summary → append-only chronological history (keeping the original user goal in place, with recent atomic tool transactions retained across compaction) → trailing turn notices. A native tool call and its result are selected as one unit.
- Compaction: triggers when over budget; can be model-generated (`rove.compaction.v3`, seven fields), falls back to a deterministic summary marked as degraded on failure, and consecutive failures trip a circuit breaker. Worth-persisting content is flushed to session memory before compaction.
- `ModelClient` is a stateless request boundary; the stable prefix must be sent in full on every request.

## Deployment

- Local single user only: no hosted service, accounts, or billing.
- Desktop: Ubuntu, Windows and macOS package CI passes; the macOS arm64 installed pilot passed on 2026-11-14. Windows/Linux installed acceptance, release signing/notarization and clean-machine validation remain open; see `docs/desktop-plan.md`.
- CLI: `cargo install --path apps/cli` installs `rove`.
- Config sources: defaults → `~/.rove/config.toml` → trusted project `.rove/config.toml` → `ROVE_*` environment variables → CLI/API overrides.

## Verified file rollback

Built-in file writes and edits add optional SHA-256 `before_version` / `after_version` fields to canonical `ToolMutation` records. Old events and snapshots decode with absent fields and serialize unchanged. Diff rendering retains CRLF and final-newline boundaries. Product rollback holds a cancellation-safe session maintenance claim; it checks exact current bytes, reconstructs a bounded single-file reverse patch in memory, verifies original bytes, and publishes only the requested ordinary file. Display diffs can be truncated or redacted, so they alone cannot authorize restoration. Legacy incomplete evidence stays viewable but cannot drive rollback. External concurrent writers remain outside the session claim.

## Durable collaboration groups

The `create_subtask_group` / `wait_subtasks` / `get_subtask` tools provide independent, durable child work alongside the original inline `task` delegation. ProductStore migration 026 adds `product_agent_roles`, `product_task_groups`, `product_subtasks`, and `product_subtask_attempts`; migration 027 marks child product sessions and backfills existing attempt sessions. Each logical subtask is bound to a hidden child product session; every initial run, append, or conservative retry has its own attempt row and reuses the ordinary turn claim, job supervisor, Engine, approval/input channels, trace, report, usage aggregation, and run-chain recovery. Child sessions are excluded from the ordinary session list but remain directly addressable by their stable IDs. A marked child without its task attribution fails assembly; deleting a parent is refused while child attempts, turn claims, or controls remain active.

Role instructions and the resolved provider/model are copied into an immutable task snapshot. The child registry is detached from shared MCP publishers and filtered to the role's capability groups before model schemas are published, and collaboration-creation tools are not exposed recursively. Destructive tools take a process-wide per-workspace write lease; collaboration overwrites of existing files require a fresh read observation/version, so stale writers fail explicitly instead of silently replacing another task's changes. Nested delegation inherits these collaboration write guards.

On API startup, active attempts are marked `interrupted` (or `stopped` when a stop was already requested). They are never automatically replayed. Retry creates a new child context with the original task, previous error/result, user correction, and an instruction to inspect existing files before acting. Appends after a completed or stopped run continue in the same child session; append/retry completion notifies the parent session unless a live `wait_subtasks` call is already collecting the result.

Attempt reconciliation runs after the ordinary product terminal boundary. An abandoned successor or a message that could not start becomes `needs_attention`, allowing explicit retry instead of leaving a false queued state. An append does not replace the active job's approval/input interaction. Mutating collaboration operations run in the host's tracked start tasks so cancelling the requesting HTTP handler or parent tool cannot abandon a partly persisted launch sequence. Blocking collaboration database workers retain host ownership until they finish, including after their async waiter is cancelled. Collaboration text and results are redacted on persistence and read.

### Local shell write boundary

Shell tools pass the trusted operator policy into the shared local process host (or, when `ROVE_CONTAINER_ID` is explicitly set, `ContainerExecutionEnvironment`, which keeps native host filesystem reads/writes, maps workspace `cwd` into `<runtime_bin> exec`, and declines durable workspace checkpoints). The local host clears inherited environment, applies the safe toolchain allowlist, validates workspace/cwd, allocates a private per-command scratch `TMPDIR` (cleaned up on exit/cancel/timeout), and wraps execution in the native workspace write sandbox on macOS/Linux. Background children have an owned async waiter for normal exit, cancellation and timeout; polling only reads bounded retained output and terminal status. Process-group cleanup and bounded reader drainage prevent ordinary descendants or inherited pipes from keeping a completed run active. Protected metadata paths (`.git`, `.rove`) are refused for both native filesystem mutations (`resolve_local_write_path`) and sandboxed subprocesses (symlink/reparse and hard-link checks scoped to `.git`/`.rove`, so ordinary `pnpm`/`uv` hard-linked packages and >100k-entry repositories run normally); read/network isolation and complete hostile-process containment are outside this boundary.

Historical product forks validate the immutable run binding and the chosen run’s trace, checkpoint and report. The job row’s current run pointer is a mutable latest-run projection and does not determine whether an earlier bound run is a valid fork source. Source history is cut at the selected boundary and is revalidated when the child starts.

## Command hook execution

Bootstrap loads project command hook configuration only under its independent Project Trust capability and attaches the validated definitions to the Engine's HookRegistry. The shared tool-turn driver invokes matching commands as ordinary `run_shell` turns, emits canonical approval/start/completion/failure events, and disables recursive command dispatch. The original tool is validated and authorized before pre-hooks. Post-hooks follow its published completion so cancellation cannot erase known side effects. The kernel reserves a conservative invocation count including matching hooks before dispatch; direct, planned and delegated hosts share that budget extension. Hook start events carry their parent call and pre/post phase; persistence and trace history exclude their results from the provider conversation while retaining audit events, artifacts and mutations. Delegated runs inherit the parent Agent capability profile and a filtered registry; buffered child events are drained before publishing the parent result. Review has no command hooks. The existing Executor's in-process hooks also run only after the permission boundary.

## Local API authentication

The API ownership lock precedes reading/creating the private `api-token` next to ProductStore. Host credentials come only from operator configuration or this private file. Ephemeral browser sessions are bounded in `ApiState`: only hashes of the cookie and origin/tab binding are retained, with expiry and cancellation controlling open streams. They are intentionally not product records or canonical run events; restart revokes them. Desktop keeps using its host bearer. The Web login and development proxy share the ordinary API middleware and Engine.

### Public web tool boundary

`rove-tools::web_fetch` owns public HTTPS address validation, pinned transport, resource bounds and untrusted text projection. `rove-app-bootstrap` loads the operator-owned process policy and registers the same tool for CLI/API/Desktop assembly. Configuration-free registry helpers used by deterministic benchmarks keep web retrieval disabled. Collaboration roles expose the `network.http.fetch` capability independently of file writes and shell. No new event stream or provider-specific execution path is introduced.


### Operator approval rules

`rove-foundation::approval_rules` owns the shared scope/choice/rule contracts and pending-request grant handle. Bootstrap wraps each configured approval provider with `RuleApprovalProvider`, using `<user-data>/workspaces/<storage-key>/approval-rules.json` (version 1, ≤256 rules/256 KiB) and an exclusive lock plus atomic replacement. It binds rules to the workspace filesystem identity, effective tool/hook configuration and effective MCP/hook capability digests. This operator store is outside the writable workspace; links, invalid documents and busy storage fail closed.

A pending interface receives only a handle to stage a validated choice. The wrapper's response future exclusively owns the staged choice, so dropping even an unpolled pending approval expires the handle. After a live `Approve`, the wrapper commits synchronously before returning approval; persistence failure yields rejection. API SQLite failure, stale UI responses and cancellation cannot independently publish a rule. Session identity flows through the same Engine tool-turn context into inline delegates; durable child sessions retain their own identity. Matched rules emit an existing `ModelStatus` with `approval_rule_applied`, while execution still passes through the shared Executor and its Never/capability/safety gates. Product API routes only inspect/revoke this shared store and never create a parallel authorization mechanism.

### Durable whole-turn workspace checkpoints

`rove-state::state::workspace_checkpoints` owns versioned bounded manifests and content-addressed file objects in external user state. Bootstrap attaches it to local Engine instances; the Engine holds a shared OS activity lease from baseline capture through post-run hooks and final capture. Capture and restore use the blocking pool. Catalog locks serialize checkpoint publication; rollback takes exclusive activity ownership and verifies all postimages and saved originals before recording a durable intent. Interrupted restores never replay; completed restores are idempotent. Separate discard intents make snapshot retention restartable without touching workspace files or canonical runtime artifacts.

Concurrent runs advance a persisted epoch and overlapping snapshots are ineligible for rollback. Missing postimages block older rollbacks until explicitly inspected and discarded; active background processes cannot produce a complete postimage. Existing `ModelStatus` events report checkpoint availability before the single `RunCompleted` fact. This store is an optional bounded file-restoration facility: `trace.jsonl`, `task_state.json` and their derived report keep their existing authoritative roles. CLI and product forks now share `rove-state::state::fork` validation of completed canonical source boundaries.

## Prompt and tool transactions

A run keeps the user goal at its original history position. Prompt estimates include tool schemas and a calibrated suffix. Automatic summaries project withdrawn memory before sending a cache-sharing request or a bounded transcript. A compaction event retains the recent transaction count, and trace projection derives the covered sequence. Attachments travel with the accepted user turn. Context-limit repair drops complete old transactions or shortens a large tool result twice at most.

The kernel reserves batches and refunds confirmed unused slots. Up to eight consecutive independent reads execute together. Approval and pre-hook checks precede the target dispatch fence. Each kernel owns a file observation map. Only read results and validated writes produce byte ranges, and patch spans use the text matcher’s actual coordinates. Checkpoints restore those facts for a resumed job. StateIndex migration 10 records optional approval feedback.
