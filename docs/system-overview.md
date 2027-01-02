# System overview

A self-contained description of rove for a reviewer: what it is, how the parts fit, how a task executes, where state lives, and what is verified. Reading time ~10 minutes. Implementation detail lives in [architecture.md](architecture.md); user-facing behavior in [user-guide.md](user-guide.md).

## What rove is

Rove is a **local-first coding agent** for a single user on their own machine. The user picks a workspace (a repo or folder), describes a task, watches the agent work in real time, approves sensitive operations, and reviews the resulting files and diffs. Sessions survive disconnects and restarts.

The defining property is **one runtime, many surfaces**: a single persistent Rust engine (`rove-engine`) drives a Desktop app, a Web console, a CLI/TUI, an HTTP/SSE/OpenAPI API, and deterministic benchmarks. No surface owns a second agent loop; each is a shell that resolves the workspace, loads config, assembles tools and providers, and consumes events from the same Engine.

![Layered architecture](architecture.svg)

## Scope and supported surfaces

| Surface | Technology | Role |
| --- | --- | --- |
| Web console | Next.js 16 + React 19 (`apps/web`) | Graphical console: workspace → session → chat, Inspector, Settings. Served by `rove-api --web-dist` on one origin, or via a dev proxy |
| CLI / TUI | Rust, ratatui (`apps/cli`) | Full-screen agent session; also `repl`, `exec`, `review`, `sessions`, `state`, `trust`, `provider`, `memory`, `approval-rules`, `checkpoints`, `revert`, and `fork` subcommands |
| HTTP API | Axum + utoipa (`apps/api`) | REST + SSE + OpenAPI for any external client; hosts the Web bundle; embeds the runtime |
| Desktop | Tauri 2 (`apps/desktop`) | Local app embedding `rove-api` and the Web static build; native folder picker and credential entry |
| Benchmarks | `apps/bench` | Deterministic, network-free benchmark runner |

Model providers (OpenAI Chat/Responses, Anthropic, Ollama, OpenAI-compatible gateways, and a deterministic Fake model) live behind one normalized client boundary inside `rove-models`.

## Layered architecture

Dependencies flow one way, top to bottom. Each crate has a single responsibility; the authoritative module table is in [architecture.md](architecture.md#modules).

| Layer | Crate | One-line responsibility |
| --- | --- | --- |
| Assembly | `rove-app-bootstrap` | Layered `AppConfig`, Project Trust store, provider catalog, Engine assembly |
| Orchestration | `rove-engine` | `Engine`, planning and StepRunner, delegate turn-driver, context and compaction |
| Domain | `rove-tools` | Built-in tools, `Executor` pipeline, hooks, MCP client, delegation data half |
| Domain | `rove-state` | Durable run state, `trace.jsonl`, SQLite StateIndex, durable memory |
| Domain | `rove-review` | Read-only Review contracts, target snapshots, submission tools |
| Domain | `rove-agents` | `AgentDefinition` manifests, run profiles, `AGENTS.md` discovery, procedure catalog |
| Base | `rove-foundation` | Serialized identity/lifecycle data, `StreamEvent`, workspace boundary types |
| Base | `rove-core` | In-memory agent kernel, `Tool`/`ToolRegistry` contract |
| Base | `rove-models` | Provider protocols, adapters, routing, Fake model (no local deps) |
| Base | `rove-protocol` | Lowest-level shared types |

Every product surface is a shell: it resolves the workspace, loads the config snapshot, builds a `ModelClient` plus a validated `ToolRegistry` and `StateStore`, then consumes `StreamEvent`s from the Engine. The contract is enforced by `crates/tests/workspace_architecture.rs`, which forbids back-edges.

## Execution model

New runs default to the **shared ReAct loop** (80 model turns) through `rove-core`'s agent kernel, with opt-in shared-loop hosted Plan Mode (`/plan`, `enter_plan_mode`, `update_plan_draft`, `update_plan_todos`, `submit_plan`, and three-action review: approve with optional notes, revise with feedback, or end discussion). During active Plan Mode, non-managed writes are blocked at the executor layer across parent and inline child runs while tool schemas stay stable for prompt caching.

Operators, Agent definitions, and benchmarks can explicitly opt back into `plan_react` (`[runtime.execution].strategy = "plan_react"` or `ROVE_EXECUTION_STRATEGY=plan_react`), which keeps `StepRunner`, `PlanEvaluator`, and immutable `plan_revised` revisions for compatibility and resuming historical `plan_react` runs. A Finalizer draws the final summary from the recorded `RunEvidenceLedger` and execution records.

`StreamEvent` is the **single lifecycle contract**. The chain is `ModelEvent → AgentEvent → StreamEvent`; only `StreamEvent` is persisted, streamed over SSE, rendered by the UI, and asserted by tests. Subagent events are wrapped in a `SubagentEvent { parent_call_id, event }` envelope so a child's whole stream stays attributed to the parent's `task` call.

Each run writes three artifacts under `runs/<run_id>/`:

- `trace.jsonl` — the append-only event record (authoritative)
- `task_state.json` — recoverable state for resume
- `report.json` — a derived summary only

`report.json` never replaces the trace; recovery reconstructs from `trace.jsonl` + `task_state.json`.

### Approvals and trust boundaries

Tool execution goes through `ToolRegistry` and the Executor pipeline only. Tool approval policy is `ask` / `auto` / `never`; destructive tools always pass through the approval boundary, and a denied approval fails closed. On a live request, the operator can retain a tool or literal command-prefix rule for the session or workspace. Matching rules remain bound to workspace identity and effective tool configuration, and do not override capability, safety or Never gates. Tool descriptions, MCP annotations, prompts, and model output cannot grant permissions.

### Subagent delegation

A parent agent can delegate through the `task` tool. The delegated agent runs inline inside the parent run (`SubRunSpawner`/`SubagentKernelHost` in `rove-engine`), streams back as `SubagentEvent`s, and can be stopped individually via `POST /jobs/{id}/subagents/{call_id}/stop`. The Web UI shows the delegation as a topology card plus a per-child transcript.

Durable collaboration also supports independent subtasks in hidden child product sessions. Each attempt uses the same Engine, approvals, events, usage and recovery as an ordinary session. Roles, append/retry/stop controls and parent notifications are persistent; startup marks unfinished attempts interrupted and never replays their side effects automatically.

## Data and state

Two runtime/product SQLite stores are created and migrated on first open; memory has its own explicit migration boundary:

- **StateIndex** (`state.sqlite`, one per workspace): sessions, jobs, runs, canonical events, reports, task states, pending approval/input rows. Schema is authoritative in `crates/state/src/state/index.rs` migrations.
- **ProductStore** (`product.sqlite`, one global): workspaces, product sessions, preferences, provider selection, session→runtime bindings, message queue, fork lineage, Review, attachments, the `product_events` journal. Schema is authoritative in `apps/product-store/src/store/schema.rs`. It holds control-plane state and does not duplicate canonical events.
- **Memory** (`memory/memory.sqlite`, per converted workspace plus an independent user store): schema v8 records, revisions, purpose grants, evidence, worker obligations and procedure candidates. Explicit `rove memory migrate --apply` activates or upgrades the workspace store; ordinary reads never silently replace missing authority with legacy files.

Run artifacts live under the user data root (`%LOCALAPPDATA%\rove` on Windows, `~/Library/Application Support/rove` on macOS, `$XDG_DATA_HOME/rove` on Linux; `ROVE_DATA_ROOT` overrides). Each workspace gets a `workspaces/<storage_key>/` directory holding `workspace.json`, `state.sqlite`, `runs/<run_id>/`, `memory/`, and MCP/circuit-breaker state. `rove state paths` prints the resolved layout.

**Memory** has working, session-note and persistent layers. Converted stores treat SQLite as authority and Markdown as repairable views; unconverted stores retain file authority. Model writes are candidates requiring operator confirmation, and five default-off purpose grants independently control recall, retrieval, proposals, session evidence and background extraction. Scope and current-content checks apply before recall; deletion and revocation withdraw attributed content before the next model request while preserving canonical history. Candidate skills require operator review before publication into the existing Procedure Catalog. Search is lexical/FTS5; there is no vector RAG. See [memory-subsystem.md](memory-subsystem.md) for bounded erasure and legacy-mode limits.

**Workspace checkpoints** capture bounded before/after file snapshots outside the project around shared Engine turns, including shell, delete/move and hook changes. `rove revert` previews conflicts and requires the resulting fingerprint before applying; incomplete or overlapping turns refuse restoration. Interrupted restores require operator inspection, never automatic replay.

**Recovery** is conservative. On startup the API takes an exclusive OS lock on the ProductStore directory, then marks jobs `init`/`running` as `interrupted`; approval and input channels are not rebuilt. An explicit resume creates a new run — an in-flight step with no terminal record gets an `interrupted` record and is never re-run, so completed side effects are not replayed.

## Security and trust model

- **Workspace boundary**: tool paths must resolve inside the resolved workspace; paths from a provider or server are never trusted. Symlink components are refused where they would escape.
- **Project Trust**: restricted by default and granted per exact root path plus capability. Project `.env`, `.rove/config.toml`, MCP processes, hooks, and `AgentDefinition` packages take effect only after the workspace and its capability summary are trusted. Provider grants bind destination/authentication authority; changing only model, reasoning or budget keeps the existing credential grant.
- **Provider credentials**: keys live in server-side env vars and the OS credential store, never in the browser or in files. The single HTTP route that accepts a raw key, `POST /product/provider-onboarding`, is loopback-bind-only; the key is verified, stored in the keyring, and zeroized — it never reaches ProductStore, a response body, or logs.
- **API auth**: enabled by default, including the default `127.0.0.1:8787` listener, using an operator bearer or private generated `api-token`. Hosted Web exchanges a transient bearer for an expiring, revocable HttpOnly session paired with a tab binding; Desktop uses its host bearer. Loopback Host/Origin validation rejects foreign authority. Credentials never appear in SSE frames or error bodies.
- **Host ownership**: one API host owns each ProductStore directory via an OS file lock; a second host is refused before recovery, which protects a live pending approval from being interrupted by a duplicate process.

## Validation status

Honest status, per [engineering-validation.md](engineering-validation.md) and `evidence/`:

**Verified**

- Deterministic execution end-to-end on the Fake model (no provider key, no network): TUI, exec, Web console, hosted bundle.
- Aggregated acceptance has a committed PASS at `evidence/acceptance/2026-11-09-38c0525/` (12 required gates, external MCP not run); the earlier 2026-10-31 local Playwright failure remains historical evidence.
- The 2026-12-04 combined reliability/memory validation passed 2,729 Rust tests, 1,303 Web unit tests, 247 production browser checks (6 optional skips), and hosted real-API/Fake acceptance (5 passed, 1 optional skip), plus clippy, format, type/build and generated API checks. See `evidence/pilot/2026-12-04-reliability-completion/VALIDATION.md`.
- Subagent delegation verified live in the browser against a real provider on one occasion (DeepSeek): nested kernel streamed as `subagent_event`s, per-child stop worked.
- A supervised DeepSeek scratch-repo pilot passed all 12 task/control scenarios on 2026-11-14, including a bounded code fix and tests; see `evidence/pilot/PILOT2_REPORT.md`. This is a limited pilot, not a representative quality benchmark.
- Three-OS package CI and the 2026-11-14 macOS arm64 installed pilot pass. Native Windows filesystem/checkpoint contracts also pass; package CI does not prove installed behavior.
- Recovery, duplicate-host refusal, and verified byte-exact file rollback covered by tests and acceptance gates.

**Not yet validated**

- Representative real-provider durable collaboration and memory quality/cost. The configured DeepSeek attempt on 2026-12-04 timed out after 35 seconds; the exact cause is unverified. The four-arm memory fixture measures deterministic routing and content bytes only.
- Windows/Linux installed Desktop acceptance, Windows ConPTY real use, release signing/notarization and clean-machine validation.

## Where to go next

| Question | Doc |
| --- | --- |
| How do I use it? | [user-guide.md](user-guide.md) |
| Module details, data flow, state dirs | [architecture.md](architecture.md) |
| Build, test, release, Git process | [development.md](development.md) |
| API routes and contracts | [api.md](api.md) + `/api/openapi.json` |
| Why a decision was made | [decisions.md](decisions.md) |
| Validation plan and evidence | [engineering-validation.md](engineering-validation.md), `evidence/` |
