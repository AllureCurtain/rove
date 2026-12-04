# Technical decisions

New decisions go on top. Do not delete overturned decisions; mark them "superseded" and note which entry replaced them.

## 2026-12-03 Project command hooks use ordinary authorized shell tool turns

- Decision: `.rove/config.toml` may define bounded `hooks.pre_tool` and `hooks.post_tool` command lists matched by exact tool names. Loading requires both `project_configuration` and the independent digest-bound `hooks_extensions` grant. Normal CLI/API assembly installs them; Review assembly stays read-only and disables command hooks. Rebasing a config to a different workspace clears its hooks.
- Execution: commands become `run_shell` calls through the existing ToolRegistry, Agent capability checks, approval channel, environment policy, sandbox and canonical `StreamEvent` stream. Hook commands do not trigger other command hooks. No model arguments or output are interpolated into shell source. This avoids a second process execution or permission path and introduces no dependencies.
- Identity: additive `ToolCallStarted.hook` attribution keeps runtime commands separate from native provider call IDs. Checkpoint and trace history exclude hook results; canonical audit events and mutations remain. Delegation carries the immutable parent Agent profile and filters the child registry before exposing tools.
- Ordering: validate and authorize the original tool before any pre-hook. A failed, rejected, nonzero or timed-out pre-hook blocks the target. Publish a completed target before post-hooks; a failed post-hook records its failure and a warning without hiding the completed effect or retrying it. Hooked batches execute serially and complete post-hooks before the next target.
- Bounds: at most 32 commands, each with 1–32 exact tool names of at most 128 identifier bytes, command source at most 32768 bytes, optional timeout capped by the operator shell limit. The shared kernel reserves the target plus all matching hooks before dispatch; planned, direct and delegated hosts use the same conservative tool budget. Cancellation and recovery retain normal tool-turn semantics; unknown in-flight effects are not replayed.
- Scope: this is command-hook support, not dynamic plugin loading. Command stdin and environment do not contain tool arguments/results, and post-hook failure does not retroactively fail a successful target. Operators must renew trust after changing command configuration; referenced script content remains project code under normal tool approval.

## 2026-11-30 Independent multi-agent tasks reuse Product Sessions and Engine

- Status: implemented and independently reviewed; affected Rust/Web checks and the isolated real-HTTP regression matrix passed. Evidence: `evidence/pilot/2026-11-30-collaboration/VALIDATION.md`.
- Decision: retain inline `task` for ordinary nested delegation and add a durable collaboration control plane for independent work. Each logical subtask binds to a hidden child Product Session; each initial, append, or retry execution uses the existing product turn and Engine. Roles are snapshotted per task, and the child ToolRegistry is filtered before tools are exposed to its model. Provider model capabilities are tri-state and source-aware rather than inferred as certainty from model names.
- Why: inline subagents share the parent's run lifecycle and cannot be independently resumed, retried, inspected, or recovered. Reusing Product Sessions preserves the existing turn claim, approvals, trace/report, SSE and usage accounting rather than adding a second agent loop.
- Safety: writes are serialized per workspace within the process; collaborative overwrites of existing files require an observation/version so stale edits are rejected. Process-local locking does not coordinate external editors or other processes.
- Recovery: startup marks in-flight attempts interrupted or stopped and does not replay them. Explicit retry creates a new attempt and preserves prior evidence; append requests use idempotency keys.
- Ownership: collaboration mutations transfer to the API host's tracked start tasks before persistence and delivery. Request or parent-tool cancellation ends the response wait while the accepted mutation completes; a stop remains an explicit operation. This avoids partially persisted launches, while shutdown waits for accepted mutations before joining supervisors.
- Borrowing: implementation structure was adapted from the `isohyet` candidate submitted for the ROVE collaboration coding task. No PI Desktop or OpenVetta source was copied. Candidate screenshots, caches, and build outputs were excluded; known UI feedback issues were not carried over.

## 2026-11-24 Plan-gate rejection carries reviewer feedback on the resolved event

- Status: active
- Decision: `POST /jobs/{job_id}/plan-approvals/{approval_id}` accepts two optional fields beside `mode`: `feedback` (free text) and `step_comments` (`{step_id, comment}` keyed by the drafted `PlanStep.id`). They are meaningful only on `mode: "reject"`: the route packs them into `PlanApprovalDecision::Reject(Option<PlanApprovalFeedback>)` and the engine writes them verbatim onto `StreamEvent::PlanApprovalResolved.feedback` (`Option`, additive — older traces decode to `None`). A bare reject and every approve still emit the same resolved shape as before; feedback submitted on an approve is dropped rather than recorded against a decision it did not inform. The Web `PlanApprovalBar` becomes the review panel inside the same `PendingInteractionSlot`: each step row carries a comment affordance and a feedback box sits under the list; with any review content the reject button reads "Send feedback (n)" and submits the fields, while approves stay clean. The trace row for a feedback-carrying reject shows the comments inline.
- Why: a bare "rejected" trace loses the one fact the next turn needs — what the reviewer wanted changed. Riding the resolved event (not a new variant or a synthetic follow-up message) keeps `StreamEvent` the single lifecycle contract: the decision record is the honest channel, the event lands in `trace.jsonl` and `report.json` like every other gate fact, and a consumer that ignores the field still reads the decision. Re-gate semantics are unchanged — the follow-up turn drafts a fresh plan that gates again, so the recorded feedback is evidence the reviewer can quote, not a steering input the engine must interpret.
- Rejected: a follow-up `llm_message`/context injection — it would fabricate a model-visible turn the user never sent and blur the line between recorded evidence and prompt input; a separate feedback event — a second variant for one field, and the resolved row is exactly where a reader looks for the decision.
- Boundary: `feedback`/`step_comments` are bounded only by the request-body limit like every other input. `PlanApprovalDecision` loses `Copy` (the reject arm now owns a payload) — all send sites are channel sends, so the cost is one `.clone()` in a test provider. Reviewer feedback is user-authored text, so `redacted_for_review_persistence` drops it the same way `user_message` and input prompts are redacted.

## 2026-11-24 Cross-session usage aggregate reads report files, not a new table

- Status: active
- Decision: `GET /product/usage?range=<Nd>` answers a per-day/per-model token and cost rollup across every product session (default `30d`, capped at `400d`) by walking workspaces → sessions → run bindings → each run's durable `report.json`, grouped by the report's UTC timestamp day. No new ProductStore table or migration was added; contract types (`ProductUsageResponse`, `ProductUsageDay`, `ProductModelUsage`, `MAX_PRODUCT_USAGE_RANGE_DAYS`) live in `rove-product-store` beside the per-session usage response they mirror.
- Why: run reports are already the canonical usage record — the per-session endpoint reads them the same way — so a cross-session aggregate is a read path over existing durability, not a second fact to keep consistent. Pricing follows the session rule: cost is computed only from the frozen per-run `PricingSnapshot` (falling back to bundled rates only for legacy bindings with no snapshot), `local_zero` stays `$0`, and any unpriced/missing run flips the envelope to `unpriced` with `total_usd: null` rather than estimating.
- Rejected: a SQL aggregation table in ProductStore — it would duplicate canonical report facts into product control state, which the store's own contract forbids; per-session client-side fan-out — the client would need every session's binding list and would still hit the same report reads, plus drift from the server's grouping rules.
- Boundary: the walk is bounded by `MAX_PRODUCT_WORKSPACES`/`MAX_PRODUCT_SESSIONS` and the `range ≤ 400d` cap; missing or unreadable reports land in `partial_reasons` and are excluded, matching the session endpoint's contract.

## 2026-11-14 Per-step model-turn default raised to 48 for exploratory models

- Status: active
- Decision: `DEFAULT_MAX_MODEL_TURNS_PER_STEP` is now 48 (was 16). It remains the PlanReact per-step fallback ceiling; `max_steps` still maps to step attempts, and `max_total_tokens`/`max_wall_time_ms` bound the whole run.
- Why: a real-model pilot turn (`deepseek-v4-pro`) exhausted 16 model turns inside a single read/explain step — an exploratory model interleaves one model turn per think→tool round and can spend ~48 tool calls gathering before converging. 16 starved real tool use even after the context-token baseline was fixed. 48 leaves headroom for an exploratory step to converge; the ceiling stays finite so a stuck step cannot drain the run.
- Supersedes: the numeric value in "2026-11-14 Default per-step model-turn budget raised to 16" (the 4→16 rationale still stands; this re-sizes the same ceiling for observed real-model behavior).
- Rejected: removing the per-step ceiling (a stuck step would drain the run budget silently); deriving it from `max_steps` (independent dimensions); treating it as a model-behavior fix only — the ceiling must not assume a convergent model.
- Override: unchanged — `[runtime.execution].max_model_turns_per_step`, `ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP`, or a trusted project `.rove/config.toml`.

## 2026-11-14 Context defaults sized for real provider windows; execution budgets gain operator surfaces

- Status: active
- Decision: the `runtime.context_*` token defaults move from `soft 24_000` / `hard 30_000` / `reserved 4_000` to `soft 96_000` / `hard 128_000` / `reserved 16_000`, sized for a ~128k-token provider window. `runtime.execution.*` budgets become settable from the user config (`[runtime.execution]` in `~/.rove/config.toml`, a new `runtime` section on `UserConfigDocument`) and from `ROVE_EXECUTION_*` env vars for every numeric budget dimension; `evaluator_mode`/`finalizer_policy` stay config-file-only. The env layer and user layer project through a new all-`Option` `ExecutionConfigLayer`, because figment `merge` replaces non-dict values (including `Empty`) rather than coalescing them — a shared `ExecutionConfig` serialization would have written `None` fields as empty values that erase earlier layers.
- Why: a pilot against a real ~128k-window provider (DeepSeek) showed the shipped defaults — sized when only the deterministic Fake model ran — killed real tool-using runs on `context_token_limit`, and `runtime.execution.*` had no operator-facing surface at all: setting it required a trusted project's `.rove/config.toml`, so an operator could not raise `max_model_turns_per_step` for every workspace.
- Boundary: `reserved < hard` and `soft < hard` validation is unchanged; operators on smaller windows tune the trio down together. `COMPACTION_REQUEST_MAX_BYTES` in `crates/engine/src/context/compaction.rs` keeps its "bound = the shipped default window" derivation and moves with these defaults. The `.env`-scoped path for `ROVE_EXECUTION_*` gates on the same `project_configuration` capability as `ROVE_MAX_STEPS`. Auto-recovery of stranded (`needs_attention`) session queues is deliberately not in scope — see the follow-up noted in the PR.

## 2026-11-10 Adopt Google Rust Style; reopen the rove-runtime crate split

- Status: active
- Decision: two linked changes. (1) `docs/rust-style.md` adopts the Google Rust Style Guide as filtered for rove (full text in `docs/rust-style-google.md`); formatting stays on the stable toolchain, so the nightly-only `imports_granularity`/`format_macro_matchers` normalizations are skipped and the ~14 multi-module `use` sites are cleaned by hand/review rather than a pinned-nightly fmt pass. (2) Reopen the `rove-runtime` split (supersedes the deferral part of the 2026-10-01 entry): a re-measured module graph shows the blocker cycles have mostly dissolved — what remains are *data-type* references where `foundation`'s serialised records embed types owned by upper layers, plus one misplaced turn-primitive borrow in `tools/delegate`. The fix is the layer rule *serialised identity/lifecycle data lives at the bottom, behaviour above it* — the same split `rove-protocol` already models.
- Plan: `docs/refactor-plan.md` item 6 — sink the identity/lifecycle record types into a new `rove-foundation`, then extract `rove-state`, `rove-agents`, `rove-tools`, `rove-engine` bottom-up, each an independent measured PR with `pub use` shims left in `rove-runtime` so downstream never changes mid-flight. Library crates move under `crates/`; `apps/` stays for shells (TiKV `components/`+`cmd/` precedent). `rove-engine` names the orchestrator (goose precedent: core wraps its agent loop).
- Boundary: crate names keep the `rove_*` convention; a stage lands only if it compiles standalone with a one-way `Cargo.toml` and a measurable rebuild win — otherwise the series stops and is reassessed. Style cleanup stays per-directory, never a repo-wide import/unwrap reflow. The 2026-10-01 compile-time measurements (test-binary merge, ProductStore extraction, api lib split) remain in effect.

## 2026-11-10 TUI history uses bounded canonical replay and separate navigation

- Status: active
- Decision: restore the selected run through the existing event index and terminal projection; F2 browses one run at a time using an indexed session-scoped neighbor query. The browser does not change the resume target. Reading a run is capped at 2,048 events, 4 MiB of accepted event payloads and two seconds; the existing snapshot reader also bounds each database read. UI navigation has a three-second deadline. Timeline and rendered text limits are reported as partial history.
- Why: reopening a conversation previously showed no saved output, while keeping every old run in memory would grow indefinitely. A separate browser avoids disturbing the current composer, queue or execution target. Schema migration 6 supplies an ordered session index without adding a second transcript store or event contract.
- Boundary: recorded approvals and inputs are display-only; missing, malformed, conflicting or truncated records remain explicit. Nested subagent events are omitted and marked partial until the terminal supports their hierarchy. Legitimate sequence gaps from model-history and resume-link trace lines are allowed; unexplained trailing high-water residue remains partial. No trace paths from indexed rows are opened by this reader.

## 2026-11-09 API data ownership precedes startup recovery

- Status: active
- Decision: every `ApiState` constructor takes a nonblocking exclusive OS file lock in its ProductStore directory before runtime or product recovery. Constructors return a typed error on contention. State clones and background maintenance retain the guard; shutdown joins maintenance and task supervisors before clones are dropped. Lock files stay in place and process death releases the handle. Desktop starts its API before Tauri setup so duplicate-host errors reach the native startup dialog.
- Why: a second API process on another port could mark the first process's live job interrupted and recover its active product claims. A port check or a Desktop-only single-instance plugin cannot protect the shared API boundary. Separate roots remain independent.
- Implementation: stable Rust supplies file locking. The already-transitive `libc` dependency is made explicit in API on Unix for atomic no-follow opening, which `std` does not expose portably. Desktop uses the existing workspace `tempfile` dependency to publish a complete first-launch token without clobbering another starter; direct writes can expose partial JSON or replace the winning token.
- Boundary: this coordinates cooperating API hosts on local filesystems; it does not lock external editors, CLI tasks, or deliberately overlapping custom runtime paths under different product roots. PID files and deleting locks on shutdown are rejected because crashes and inode replacement make them unreliable.

## 2026-11-09 Desktop normal exits share one shutdown gate

- Status: active
- Decision: window close requests application exit; Tauri's exit-request callback owns the running/draining/finished gate. Repeated requests wait for the shared API shutdown. A once cell lets the final exit callback join that same drain before Tauri cleanup: native macOS Quit skips the request callback in the locked framework version. Cleanup retains its existing five-second deadline and programmatic exit code.
- Why: handling only window close misses application Quit, and a boolean that allows subsequent close events lets repeated clicks terminate the process during cleanup. The API remains responsible for task cancellation, canonical terminal events and persistence.
- Boundary: process kill and OS-forced shutdown remain outside the guarantee. Duplicate-process state ownership is a separate concern. Native macOS termination blocks the UI thread during the bounded drain because its termination event cannot be deferred through Tauri's request callback.

## 2026-11-09 Desktop credential entry follows explicit host capability

- Status: active
- Decision: the origin-bounded document-start script advertises `native` credential entry on Windows and `loopback` on macOS/Linux. Windows keeps its native prompt. Other hosts reuse the shared password form and existing authenticated loopback-only onboarding endpoint, including validation, OS keyring publication and compensation. The input is cleared immediately on submit and never copied into React state, storage or diagnostics. Missing capability on older hosts retains native behavior.
- Why: the native prompt is only implemented on Windows; selecting it on every Desktop host leaves macOS/Linux unable to configure a provider in the app. The existing HTTP service already owns the safe credential lifecycle, so no additional secret-bearing IPC or OS-specific dialog dependency is needed.
- Supersedes: the Desktop-only native-entry part of the 2026-10-07 credential-entry decision. The server’s loopback bind, bearer/CORS checks and browser origin restriction remain unchanged; the injected capability is UI selection, not authorization.

## 2026-11-09 Optional Desktop host root for isolated validation

- Status: active
- Decision: an explicit absolute `ROVE_DESKTOP_ROOT` relocates only the Desktop bearer configuration, embedded runtime state and logs into `config/`, `state/` and `logs/`. Existing platform defaults stay in effect when unset. Shared provider and trust configuration retain their existing overrides; OS credential and WebView stores remain platform-owned.
- Why: native startup and persistence tests need disposable host state on every supported OS without changing the process home directory or touching an operator’s Desktop token.
- Rejected: repurposing `HOME`/`APPDATA`, which affects unrelated libraries and fails to isolate other platforms; silently migrating existing user state.

## 2026-10-31 Subagent attribution via a wrapped `subagent_event` envelope

- Status: active
- Decision: subagent delegation (issue #31) uses Fork A — the delegated agent runs inline inside the parent run/trace — and every event it emits is wrapped in a single new `StreamEvent::SubagentEvent { parent_call_id, event }` variant (contract version 4). `parent_call_id` is the tool `call_id` of the parent `delegate`/`task` call and is the only edge a consumer needs to group a child's events. `event` is the child's own event, unchanged; the field's OpenAPI schema is a bare `$ref` to `StreamEvent` (`schema_with`), not an inline resolution, because resolving `Box<StreamEvent>`'s `ToSchema` re-enters `StreamEvent` while its schema is still under construction and recurses without bound.
- Why: a wrapped envelope keeps the parent's stream flat while attribution survives, and — decisive over scattering `parent_call_id` onto the four tool variants — it attributes *every* child event kind (including `llm_chunk`/`thinking_delta`/`llm_message`, which the work-panel mini-transcript needs), not just tool calls. Consumers that know nothing about delegation see one unknown top-level variant and wildcard-ignore it, so the wrapped event is never misattributed to the parent; model-history projection and recovery, which only match top-level kinds, drop it automatically.
- Rejected: a `parent_call_id` field added to each tool variant — it cannot attribute non-tool child events and forces every tool-variant match site to thread an optional field; new `SubagentStarted`/`SubagentCompleted` event kinds — they mark the boundary but still leave the child's intermediate events unattributed; Fork B (a real `RunId` per subagent) — it needs a `product_session_runs` schema migration and a new concurrency surface, and is the later end-state rather than the fast path to the UX.

## 2026-10-31 Reasoning streams as `thinking_delta`, kept out of the answer

- Status: active
- Decision: providers that emit a separate reasoning channel (DeepSeek `reasoning_content`, OpenAI Responses reasoning) are surfaced as a dedicated `thinking_delta` event through `ModelEvent → AgentEvent → StreamEvent` (contract version 3). The shared `reasoning_effort` protocol option opts in: `openai-responses` maps it to `reasoning.effort`, `openai` (Chat Completions, including DeepSeek-compatible gateways) to a flat `reasoning_effort` request field, settable per-session via the product reasoning preference. Thinking is rendered in its own collapsible region and is never folded into the persisted answer text or replayed into canonical history.
- Why: reasoning models otherwise either hide their reasoning or leak it into the reply; a first-class event keeps the durable answer clean while still letting the user watch the model think.
- Supersedes: the 2026-07-14 "Plan-Execute-Replan" note that rejected exposing chain-of-thought in events — that rejection covered plan-step internals, not a provider-native reasoning stream the user explicitly enables.
- Rejected: appending reasoning into `llm_chunk`/the answer (contaminates persisted history and the reply); a per-protocol reason field name (the wire difference lives inside `rove-models`, the execution layer sees only the normalized stream).

## 2026-10-07 Attaching to an evicted live job is terminal, not an error

- Status: active
- Decision: when `RunController.attach` fails with `404 job not found`, `use-session-continuity` records the binding in `terminatedBindingRef` and runs the normal terminal reconciliation instead of reporting "Conversation restore failed". The durable transcript restore then carries the finished run's result.
- Why: the live job registry drops a job once its run ends; a fast turn (fake model, single-step task) can terminate before the focused window re-attaches, so the attach path raced real job eviction and surfaced a false restore failure that disabled the composer until manual retry.
- Rejected: retrying the attach on a delay — the job is gone for good, not slow; treating every attach failure as terminal — a network or auth failure should still surface as an error.

## 2026-10-07 Router composition runs on a dedicated big-stack thread

- Status: active
- Decision: `rove_api::router()` composes the OpenApiRouter on a `spawn_scoped` thread with a 32 MiB stack, while `schedule_pending_followup_recovery` stays on the caller's stack because it needs the tokio context.
- Why: utoipa walks the full schema tree more than once while composing — building `ApiDoc::openapi()`, then merging each route's component schemas — and that recursion overflows the 1 MiB stack Windows reserves for a binary's main thread, so `rove-api` crashed on startup after the StreamEvent schemas were registered. Tests never saw it because test threads get 2 MiB. One fix site inside `router()` covers the binary, the embedded desktop server, and tests.
- Rejected: bumping the stack only in `main.rs` — the embedded `serve_state_listener` path composes the same router on tokio workers and would hit the same ceiling as the schema tree grows.

Decisions before 2026-10-01 were distilled from the design documents of that period; the originals have been deleted.

## 2026-10-07 Web runtime validation retires to trust boundaries

- Status: active
- Decision: with generated types in place, the ~7000-line response-validation layer in `product/product-api-types.ts` (and the platform half in `settings-platform-api-types.ts`) is retired for trusted same-origin `/api/*` JSON: `requestJson<T>` returns `JSON.parse` output typed by the generated schema instead of deep-checking every field. Runtime guards remain only where bytes did not come from the product API trust domain: SSE frames (`parseStreamEvent` checks the canonical `type` then casts), M1 `localStorage` migration payloads, API error envelopes (`parseApiErrorResponse`), and request validators the server would answer with 400 anyway (onboarding, reorder uniqueness, memory/MCP/trust request shapes, the settings CAS transform). Transcript semantic invariants that the structural schema cannot express (`parseProductTranscriptResponse`) also stay.
- Why: duplicated hand-written validators were the drift source this whole migration exists to remove; keeping them under generated types would have shipped the same bug class under a new name. Boundaries stay guarded because a hostile or stale payload there is a real risk, not a theoretical one.
- Rejected: validating every response anyway "to be safe" — it doubles the contract surface and silently tolerates spec drift; trusting unparsed SSE/localStorage bytes — those are genuinely untrusted.

## 2026-10-07 Web API types generated from OpenAPI; SSE event schemas registered first

- Status: active
- Decision: the hand-written REST types in `apps/web/product/product-api-types.ts` are replaced by `openapi-typescript` output generated from the checked-in `apps/api/openapi.json`; a small hand-written validation layer stays at trust boundaries (responses are still runtime-checked where a wrong shape would corrupt state). SSE event payloads are out of scope for `openapi.json` until their types carry `ToSchema`: `StreamEvent` and its payload graph get `utoipa::ToSchema` derives and register in the `ApiDoc` components so `event` stops being a bare `object`. The hand-maintained e2e mock `apps/web/tests/e2e/product-api-mock.ts` is then type-checked against the generated types instead of the removed hand-written ones.
- Why: the API's utoipa annotations are already authoritative; hand-written TypeScript mirrors drift silently (there is a snapshot test for the spec itself, but nothing guards the TS side). Generating removes the drift class; registering event schemas in OpenAPI is what makes the generated types useful for streams rather than only request/response envelopes.
- Rejected: schemars side-car schema export for `StreamEvent` — produces a second schema pipeline that can disagree with utoipa; keeping runtime validators everywhere — overkill once types are generated, validators stay only where a malformed payload is a real risk.

## 2026-10-07 Loopback-only provider credential entry over HTTP

- Status: active
- Decision: `POST /product/provider-onboarding` is the single HTTP route that accepts a raw provider key (`credential`, marked `write_only` in OpenAPI). It is refused with `provider_onboarding_loopback_required` unless `api.bind_addr` parses to a loopback address — checking the configured bind, not the peer, because a loopback listener is unreachable remotely while a non-loopback one cannot distinguish callers. The body is bounded, `deny_unknown_fields`, and parsed through the fixed-error path; the secret is registered for redaction before onboarding, handed to the OS keyring via the shared `ProviderOnboardingService`, and wrapped in `zeroize::Zeroizing`. The receipt is secret-free. On the Web side the field is an uncontrolled input read once at submit, offered only when the page origin is itself loopback; Desktop keeps its native credential prompt. Stage two (token-authenticated browser hand-off: one-time URL, HttpOnly cookie, or login page) is deliberately undecided — with `api.token_auth` on, a browser that can authenticate could already use this route, so the hand-off remains a separate reviewed decision.
- Why: paste-key onboarding existed only in Desktop (in-process Tauri command), leaving the browser control surface unable to configure a real provider without touching the CLI — a hard gap for "web-first" usage. Reusing the shared onboarding service keeps credential storage, probing, catalog CAS, and compensation on one implementation.
- Rejected: letting the route trust the remote peer address — a `0.0.0.0` bind sees remote clients too; a dedicated "local mode" token or per-request handshake — the bind check already expresses the threat model and adds no moving parts; storing the key in ProductStore or returning a reference to it — keyring-only was already the established contract.

## 2026-10-07 rove-api hosts the Web bundle on one origin; the API answers under `/api` too

- Status: active
- Decision: `rove-api --web-dist <dir>` (or `ROVE_WEB_DIST`) serves the `pnpm build:web` static bundle (`apps/web/web-dist`) at the origin root with an `index.html` SPA fallback, and mounts the same router a second time under `/api` so the bundle's same-origin `/api/*` calls resolve without the Next.js proxy. `router()` stays API-only; `GET /health` and statics sit outside the security middleware, while both API mounts keep bearer auth. An `Origin` matching the request's `Host` is treated as same-origin rather than a CORS candidate. `scripts/serve.ps1` is the single-command product launcher (build + run); token-authenticated browser access is intentionally left for a separate credential hand-off decision, and startup warns when `--web-dist` and `api.token_auth` are combined.
- Why: the external control surface had no product-shaped launch — it required two processes (`rove-api` + `next dev`) with a server-side proxy just to inject a token. One process serving both halves is the smallest change that makes the console independently runnable; the existing desktop bundle build is reused verbatim rather than inventing a second packaging path.
- Rejected: `output: export` static export — `app/api/[...path]` is a route handler and the build cannot be fully static without deleting it; an `if path.starts_with("/api")` strip inside the security layer — mounting under `nest("/api")` is explicit routing, not path rewriting; a `rove serve` subcommand — `rove-api` is already the right binary and duplicating its arg surface in rove-cli adds a second launch path.

## 2026-10-06 P4 polish: TodoDock on `runState.plan`, proportional minimap, stacking ladder

- Status: active
- Decision: the TodoDock composer fold reads `runState.plan` directly — the reducer already maintains `TaskPlan` from `plan_created`/`step_result` restore and live events, so no parallel plan store exists. The conversation minimap maps each rendered turn to its proportional document position (via `alignMinimapMarkers`, which clamps and spreads dense clusters to a minimum pitch) and draws a viewport band driven by the transcript scroller, replacing the uniform spacing that drifted from the real positions. Stacking is now a named ladder: `--z-inset…--z-modal` on `.product-app-frame` replaces 28 literal `z-index` values, and elevation derives from a per-skin `--cp-elev-ch` channel (warm ink `60 40 20`, graphite/dark near-black `0 0 0`) consumed by `--cp-shadow-*` and `rgb(var(--cp-elev-ch) / <alpha>)` washes. The transcript log exposes `data-testid="conversation-log"` so e2e selectors no longer depend on a hardcoded English `aria-label`. The stale `--sidebar-width`/`--inspector-width` redefinitions under the v2 scope were removed (the rail runs on `--sidebar-nav-width`, the panel on `--work-panel-resolved`), which is what the DESIGN.md 240/248 confusion traced to.
- Why: design §6 puts the plan fold in the composer stack and §2.11 requires the minimap to align with the reading band; category B asks for a semantic ladder and same-hue alpha elevation.
- Rejected: a separate plan store keyed by session — duplicates the reducer contract and can diverge on restore.

## 2026-10-06 Work panel: per-session id-based tab strip in localStorage

- Status: active
- Decision: the work-panel tab strip is a dynamic set identified by id (`file:<path>` for per-file viewer tabs, the kind otherwise), persisted per `workspace::session` pair in `localStorage` under `rove.ui-work-panel-tabs` (bounded to 24 sessions) alongside the existing width (`rove.ui-work-panel-width`) and open (`rove.ui-work-panel-open`) preferences. Maximize is deliberately a session-only mode and is never persisted. Two input details are load-bearing: pointer capture for tab drag-reorder is deferred until the press crosses the drag threshold — capturing on `pointerdown` retargets the click to the wrapper and silently swallows activation; and middle-click close rides on `pointerup` (`button === 1`) rather than `auxclick`, because a scrollable ancestor lets middle-click latch autoscroll, which suppresses `auxclick` entirely on Windows Chromium. Evidence export moved from the run tab to the session row menu (`onExportSession` → a modal hosting `ExportPanel`), keeping the panel reserved for per-run evidence.
- Why: design §8 requires reopening a session to restore exactly the strip the user left, and per-file tabs cannot be expressed by a kind-keyed model; the two event-handling choices are the only forms verified to work across platforms (the deferred capture was measured swallowing `click`; `auxclick` never dispatched under autoscroll).
- Rejected: persisting maximize — it is a browsing mode, not a preference; `onAuxClick` alone — works on Linux but is silently absent on Windows when any ancestor can scroll; capture-on-pointerdown — breaks plain click activation.

## 2026-10-05 Web rail: local order/pin preferences, no session-to-workspace moves

- Status: active
- Decision: session pinning and project ordering in the session rail are per-machine UI preferences held in `localStorage` (`rove.ui-pinned-sessions`, `rove.ui-rail-project-order`), like the rail/panel width and reading-width preferences. Workspace rename reuses the `createWorkspace` upsert keyed by canonical root; reveal-in-folder goes through the existing `show_in_folder` desktop command. Sessions are never reassigned between workspaces: the update contract has no `workspace_id`, and a session's runtime binding is scoped to its workspace root, so dragging a session onto a project is not offered.
- Why: the product contract carries no ordering/pinning fields, and the design's ownership table assigns these to UI preferences rather than durable product state; inventing a schema field for them would widen the contract for a view concern.
- Rejected: adding `sort_order`/`pinned` columns to ProductStore — durable schema for a per-machine view preference; session move — the contract does not support it and faking it as copy+delete would orphan runtime bindings.

## 2026-10-05 Shared `target/` for worktrees via root `.cargo/config.toml`

- Status: active
- Decision: the repository root carries an *untracked* `.cargo/config.toml` with `build.target-dir = "target"` (the path resolves relative to `rove/`, the config's parent). Cargo's ancestor config search reaches it from any worktree under `.worktrees/`, so every checkout compiles into the single root `target/` directory. The file must stay untracked: a committed copy would also exist inside each worktree at `.worktrees/<topic>/.cargo/config.toml`, where the same relative value resolves to a per-worktree `target/` and — being the closer config — wins, silently undoing the sharing.
- Why: a full workspace `target/` is multi-GB; one per worktree duplicates it per task. Sharing one directory is safe because Cargo takes a lock on concurrent access.
- Rejected: committing the config — relative `target-dir` resolves per containing directory and cannot describe both depths; `CARGO_TARGET_DIR` per command — works but is invisible and easy to forget.

## 2026-10-04 CI: cache target, desktop moved to paths-gated trigger

- Status: active
- Decision: CI uses `Swatinem/rust-cache` to cache both the cargo registry and `target/` (including cache-on-failure); routine `cargo clippy`/`cargo test --workspace` exclude `rove-desktop`; desktop runs clippy + test separately in `.github/workflows/desktop.yml` when `apps/desktop`, the root `Cargo.toml`/`Cargo.lock`, or the workflow itself changes.
- Why: previously every run compiled about 700 dependencies plus the whole workspace from scratch, and the Tauri/WebKit dependency tree accounts for the bulk of compile time while rarely changing. Why not reuse `actions/cache`: it only handles static paths, does not prune stale entries, and does not scope increments per job; `rust-cache` is the standard for Rust projects (a curated third-party action in the same class as `dtolnay/rust-toolchain`, already in use).
- Rejected: adding `paths-ignore` for doc-only changes — `crates/tests/code_hygiene.rs` reads repo files (`.gitignore`, benchmark results README) and asserts on them, so doc changes can break tests; removing desktop from CI entirely — the paths filter is narrowed to desktop's own files plus shared manifests, and the residual risk (a runtime change breaking the desktop build) is covered by release-gate and local builds.

## 2026-10-04 Remove the v1 skin runtime switch

- Status: active
- Decision: removed the `ROVE_PRODUCT_UI_VERSION` env switch, the `ProductUiVersion`/`uiVersion` properties, and the never-consumed `data-presentation` attribute; v2 is the only product presentation version and `data-ui-version="v2"` remains the style-scoping contract. `product.css` stays as the base layer (reset and shared component rules) and no longer carries a switchable v1 presentation.
- Why: the v1 fallback has been unused since the warm skin shipped; removing the switch leaves a single presentation path.
- Rejected: keeping v1 as an escape hatch; also deleting `product.css` — it is the base layer for v2 styles and removing it would break the current presentation.

## 2026-10-03 Publicly visible content must not name references or contain local paths

- Status: active
- Decision: everything committed to the repo — code comments, docs, tests, commit messages, PR descriptions — must not contain external project names, their internal file paths, or their item numbers, and must not contain developer machine absolute paths (directory structures, drive letters, usernames). Design documents describe only design goals, constraints, approaches, and implementation reasoning; they must read as this project's own design record.
- Why: the repository is publicly visible, and so are its history and PRs; provenance information and local paths must not leak with the repo.
- Where records go: provenance records worth keeping live in uncommitted local files (`outputs/` and `.worktrees/` are both in `.gitignore`).
- Companion requirement: example paths use neutral values (e.g. `C:\projects\my-app`), never real machine paths; existing content found to violate this rule is cleaned as an ordinary change, while traces already in history are handled separately.

## 2026-10-01 Compile-time work: merge test binaries, extract ProductStore, do not split runtime

- Status: active
- Decision: keep only 3 integration test binaries (`it`, `api`, `secret_authority_unarmed`), with new tests added to `crates/tests/it.rs`; ProductStore and product contracts live in a separate `rove-product-store` crate; `apps/api/src/lib.rs` split into modules by responsibility; runtime is not split for now.
- Why: measured bottlenecks were the repeated linking of full-stack test binaries and the oversized api unit. Test builds after a runtime change dropped from 146s to about 66s. Data in docs/refactor-plan.md.
- Rejected: switching to the `rust-lld` linker, which made no measurable difference; disabling `rfd`/`rove-bench` via features, which only removed 6 crates with no compile-time change; splitting runtime now — submodules have cycles, and downstream crates depend on all submodules via Engine, so it would still trigger full rebuilds.

## 2026-10-01 Documentation restructured per the unified standard; old design docs deleted outright

- Status: active
- Decision: keep only AGENTS.md, CLAUDE.md, README.md, TODO.md, DESIGN.md, plus docs/architecture, api, decisions, development, user-guide, refactor-plan. The former docs/design, docs/plans, docs/Archive, docs/runtime, and root-level process logs were all deleted.
- Why: the old documentation had 125 files and about 70k lines, with the same thing written in multiple places and progress mixed into specifications. Also, older CLI versions only read CLAUDE.md and not AGENTS.md, so both files had to stay.
- Rejected: moving old docs to docs/archive — git history already preserves them, and keeping them in the repo only invites stale reads; keeping tests that assert doc content — they break on wording changes without proving any behavior.

## 2026-09-26 Attachments are restricted uploads; bytes live in the user data directory

- Status: active
- Decision: raw attachment bytes are stored at `<data_root>/attachments/<product_session_id>/<attachment_id>` with no extension, and metadata lives in ProductStore. Uploads have a size cap and a validated type.
- Why: user files must not be written into the workspace, and client-supplied filenames and MIME types are not trusted.
- Rejected: none recorded

## 2026-10-07 StreamEvent payloads join the OpenAPI surface

- Status: active
- Decision: `StreamEvent` and its payload graph derive `utoipa::ToSchema` in place (rove-models, rove-core, rove-runtime); `JobStreamEvent.event` references `StreamEvent` instead of a bare object, so the checked-in snapshot publishes all canonical event kinds. rove-protocol keeps its no-local-dependency rule: protocol IDs inside schema types are declared via `#[schema(value_type = String, format = "ulid")]` overrides rather than giving rove-protocol an utoipa dependency.
- Why: generated Web clients need the SSE payload contract in the spec, and the hand-written `STREAM_EVENT_NAMES`/type union already drifted once.
- Rejected: a schemars sidecar emitting only event schemas — it would create a second, drift-prone source of truth next to utoipa.

## 2026-09-17 Local HTML previews run on an isolated loopback origin

- Status: active
- Decision: executable HTML previews use a separate ephemeral port with no product cookies and no BearerAuth middleware.
- Why: scripts inside a preview page must not read the product token or call the product API as the user.
- Rejected: same-origin preview under the product origin, where page scripts could call the product API directly.

## 2026-08-24 Web UI V3: warm sand skin, layered only on tokens

- Status: active
- Decision: keep the v1/v2 DOM and class names; v3 only adds tokens and skins under `styles/v3/`, and structural changes go in `styles/product-v2.css`.
- Why: restyling does not require rewriting components or e2e selectors.
- Rejected: rewriting the component tree — high cost and a large regression surface.

## 2026-08-16 Hard read-only Review workflow

- Status: active
- Decision: Review captures an immutable Git target snapshot, runs on the same Engine with read-only tool and environment configuration, writes results to ProductStore, and does not occupy a chat turn.
- Why: the review process must not modify the workspace or contend with normal sessions for turns.
- Rejected: banning writes via the approval policy — not a hard boundary.

## 2026-08-16 Run data moved to the user-level data directory

- Status: active
- Decision: run state, memory, and the MCP catalog are isolated per workspace under `<data_root>/workspaces/<storage_key>/`; ProductStore is a single global store at `<data_root>/product.sqlite`. A legacy `.rove/` is only migrated explicitly via `rove state migrate`, dry-run by default, and conflicts are never overwritten.
- Why: run data must not pollute the project directory or get committed; different entry points must locate the same state.
- Rejected: auto-migrating on startup — risk of destroying the operator's data; following workspace moves and renames — high complexity with unclear boundaries.

## 2026-08-12 Provider config belongs to the user; projects may only select

- Status: active
- Decision: full provider profiles and credential references live only in `~/.rove/config.toml`. A trusted project may at most select an existing profile and model. Catalog writes use revision CAS. Plaintext keys are rejected. The runtime freezes a keyless model snapshot, and resume is refused when the provider drifts (`provider_changed_for_resume`).
- Why: project files must not become a source of credentials, and resume must not silently switch to a different model.
- Rejected: defining providers in project config — credential authority would scatter across projects; implicitly queueing model switches mid-run — hard to explain, so mid-run switches are refused outright.

## 2026-08-10 Desktop is a thin shell embedding rove-api

- Status: active
- Decision: the Tauri main process starts `rove-api` on a random loopback port, loads the exact same static bundle as Web, and exposes a minimal set of IPC commands. Desktop has no Engine, state store, or ProductStore of its own.
- Why: maintain one runtime and one UI only.
- Rejected: a Desktop-specific UI branch; a Desktop-owned backend.

## 2026-07-26 Restore the visible conversation after refresh

- Status: active
- Decision: after a Web refresh, restore the current session's full transcript from persisted canonical events. When only partial recovery is possible, show "partial" and the reason explicitly.
- Why: Web must be usable as the daily driver.
- Rejected: keeping resume capability without restoring chat bubbles — unacceptable for daily use; "soft stitching" the transcript — would break the continuity guarantee.

## 2026-07-26 ProductStore is a separate product control store

- Status: active
- Decision: the API has one global `product.sqlite` storing workspaces, sessions, preferences, bindings, and messages/control. It does not duplicate canonical events; transcripts are projected from each workspace's StateStore at read time.
- Why: the product catalog must span workspaces, while execution facts stay in their own workspace — there is no second source of truth.
- Rejected: putting product state into each workspace's `state.sqlite` — a cross-workspace catalog would then be impossible.

## 2026-07-24 Provider naming and the "delete all legacy" policy

- Status: active
- Decision: the product field is `provider_type` (`openai`, `openai-responses`, `anthropic`, `ollama`, `fake`); the system field is `wire_protocol`, mapped from the former and not user-settable. Since the product has not shipped, legacy implementations are deleted outright: the dual-track provider client, `plan_step_*` dual events, duplicate assembly entry points, `.rove/rag.lancedb`, etc.
- Why: one concept keeps one name and one path.
- Rejected: a long compatibility window; treating "OpenAI-compatible" as a product type — compatible gateways should use the `openai` type with a custom base URL.

## 2026-07-23 Provider layer: named profiles + explicit protocol

- Status: active
- Decision: multiple named profiles plus an `active` selection; the protocol is configured explicitly; credential sources start with env vars and files (keyring added later); model lists are only queried locally from each endpoint.
- Why: any compatible gateway and the official API go through the same mechanism — no guessing.
- Rejected: falling back to OpenAI for unknown protocols; inferring the protocol from URL substrings; using commands as a credential source — this one still awaits its own security review, never done; a remote model catalog service.

## 2026-07-22 Modular Cargo workspace; built-in vector RAG removed

- Status: active
- Decision: split into the one-way dependency chain `rove-models <- rove-core <- rove-runtime <- rove-app-bootstrap <- apps/*`, guarded by `crates/tests/workspace_architecture.rs`. Removed the built-in vector RAG (LanceDB); workspace retrieval is now tools (`read_file`, `search_code`, `run_shell`) plus layered file memory.
- Why: the core can be embedded externally, and surfaces are just shells. RAG brought heavy dependencies and state with unclear benefit.
- Rejected: a single large crate; keeping RAG as a default feature. If semantic retrieval is ever needed, it must be designed as an optional external capability.

## 2026-07-15 MCP supports Streamable HTTP; rich results go through Tool Artifacts

- Status: active
- Decision: MCP supports stdio, legacy SSE, and Streamable HTTP. Results from all three transports map to the same restricted result envelope; binary content goes to a content-addressed Tool Artifact store and never enters prompts or events. An in-flight run pins the tool catalog from startup; `listChanged` only affects later runs.
- Why: context and event sizes are capped, and remote-supplied filenames and URIs must not become local paths.
- Rejected: hot-swapping the tool catalog mid-run — behavior would differ before and after within the same run.

## 2026-07-14 Execution lifecycle: rule-based Plan-Execute-Replan

- Status: active
- Decision: explicitly distinguish `react` and `plan_react` strategies. Each plan step is a bounded inner ReAct; a successful tool call does not equal a completed step. `StepRecord` is append-only; `PlanRevision` only replaces remaining steps; `PlanEvaluator` is rules-first with the model handling only typed ambiguity; the Finalizer draws conclusions independently from evidence; budgets are computed per dimension; existing trace/task-state/checkpoint storage is reused.
- Why: recoverable, auditable, and never reports failure as completion.
- Rejected: adopting LangGraph; a third `auto` strategy chosen by the model; building a second state system; exposing chain-of-thought in events.

## 2026-07-14 AgentDefinition and instructions layered by trust and path

- Status: active
- Decision: versioned AgentDefinition packages compile into immutable run profiles. Root `AGENTS.md` is stable policy; nested `AGENTS.md` applies only to matching paths, and the first tool call entering a new scope is refused (`precondition_required`), carrying that layer's instructions on the next turn. All workspace sources need their own Trust capability.
- Why: instruction text may enter context but can never grant permissions; recovery must not be affected by swapped source files.
- Rejected: none recorded

## 2026-06-09 OpenAPI generated from utoipa annotations

- Status: active
- Decision: API docs are generated at runtime from `#[utoipa::path]` and `ToSchema`, served via `/api/openapi.json` and `/swagger-ui`.
- Why: documentation lives next to route types and cannot drift.
- Rejected: a hand-written OpenAPI file.

## 2026-11-09 Rollback requires exact file byte identities

- Status: active
- Decision: attach optional before/after SHA-256 versions to built-in file mutations. Create rollback requires the postimage; update rollback requires the postimage and a reverse-patched candidate matching the preimage. Parse only a bounded complete single-file patch in memory, hold the existing session maintenance claim, reject symlink paths, and refuse legacy/incomplete evidence while preserving read compatibility.
- Why: display diffs may be truncated, redacted or previously normalized; reconstructing created content from them could reject unchanged files or accept later edits. Sending an unrestricted recorded patch to Git could affect a different path.
- Rejected: normalizing newlines, trusting a display diff without digests, guessing missing legacy bytes, or claiming session serialization provides cross-process filesystem atomicity.

## 2026-11-14 Default per-step model-turn budget raised to 16

- Status: active
- Decision: `DEFAULT_MAX_MODEL_TURNS_PER_STEP` is now 16 (was 4). The constant remains the fallback ceiling for `max_model_turns_per_step` under PlanReact when no `[runtime.execution]` override resolves; `max_steps` still maps to step attempts only, and the per-step ceiling stays finite so one step cannot spend the whole run budget.
- Why: a real tool-using step alternates model thinking with tool batches and still needs a synthesis turn — six to twelve model turns is normal. Four stopped every tool-using step with `BudgetExhausted` before it could conclude, which is what the live-provider smoke run hit. Sixteen covers several think→tool rounds plus synthesis while staying bounded.
- Rejected: removing the per-step ceiling — a stuck step would drain the run-level budget silently; a smaller raise such as 8 — still tight for steps that inspect, revise, and re-inspect; deriving it from `max_steps` — step attempts and model turns per step are independent dimensions.
- Override: operators set `runtime.execution.max_model_turns_per_step` (and the sibling budget fields) in a trusted workspace `.rove/config.toml`; the `ExecutionConfig` overlay remains the single override path.

## 2026-11-14 Transcript snapshot and projection event bounds raised to 50k/60k

- Status: active
- Decision: `MAX_SNAPSHOT_EVENTS` in the state index is now 50,000 (was 2,000), and the transcript reader's `MAX_EVENTS_PER_RUN`/`MAX_TOTAL_EVENTS` are 50,000/60,000 (was 20,000/25,000). All three remain load-time bounds — the per-event (1 MiB) and total-payload (16 MiB) byte caps are unchanged and bound memory.
- Why: the index clamp silently overrode every caller's `limit`, so the transcript projection received at most 2,000 durable rows and reported `response_limit_reached` mid-run — dropping late tool-call cards including the `edit_file` rollback affordance (issue #80). Chatty real-provider models (DeepSeek flash) index tens of thousands of `thinking_delta`/`llm_chunk` rows per run (one observed run: ~32k events, ~4 MiB), so the raised reader windows keep those runs whole instead of truncating at the old 20k ceiling too.
- Rejected: projecting only non-delta events — `thinking_delta`/`llm_chunk` rebuild the thinking block and answer text on restore, so dropping them would corrupt the transcript; per-run event pagination — the client's existing window/paging layers already bound the DOM, and a response-level resume would complicate the projection contract for a bound that payload bytes already govern.

## 2026-11-14 Successor start redrive window extended to ~30s

- Status: active
- Decision: `FOLLOWUP_START_MAX_ATTEMPTS` is now 6 (was 4) and `FOLLOWUP_REDRIVE_MAX_BACKOFF` is 15s (was 4s), giving a backoff schedule of 1s/2s/4s/8s/15s (~30s) before a queued successor escalates to `needs_attention`. The `needs_attention` escalation itself and the one-click "Recover session"/"Recover all" confirm path are unchanged.
- Why: the old ~7s window (1s+2s+4s) marked a successor `needs_attention` on almost any transient failure — a provider timeout, a brief offline, or the operator still mid-fix on a config. The real-provider pilot hit this repeatedly: every failed turn forced a manual Recover click even though nothing about the failure needed a judgment call. Thirty seconds covers observed transient recovery latencies while a persistent misconfiguration still escalates inside the same interactive session.
- Rejected: removing the escalation (silently retrying forever hides genuine misconfiguration); auto-confirming on session open or send (weakens the explicit-consent design for a failure class that can also mean "provider deleted/bad credentials"); shortening to fewer attempts (transient windows are the norm, not the exception, on real providers).

## 2026-11-14 Real-provider benchmarks use capability oracles, not scripted oracles

- Status: implemented (`benchmarks/coding-agent-live`, verified on `deepseek-flash`)
- Decision: the deterministic suite (`benchmarks/coding-agent`, `provider_profiles: ["fake_contract"]`) stays the regression gate. A **separate real-provider mode** (`provider_profiles` naming a `suite.providers` entry) wires a real `ModelClient` into the bench runner and swaps the scripted hard oracles for capability oracles — same scenario tasks, but the assertions are behavioural (edit landed, verify ran, failure recovered, mutation refused) rather than exact-count. `FakeModelClient` was hardwired at `apps/bench/src/runner.rs`'s `benchmark_engine`; the implementation injects a `ModelClientFactory` through `BenchmarkRunOptions.model_client_factory` (called once per engine, so cancel-resume still builds two clients), resolves the provider through the same `default_wire_protocol_registry` + `wire_protocol_for_provider_type` the app uses, reads the credential per-call from `suite.providers.<id>.auth_env`, and selects capability scoring via the per-scenario `oracles_mode: "capability"`.
- Why: the deterministic oracles (exact tool-call count, exact terminal status, exact files_modified) cannot hold for a real model — a real agent may legitimately call a different number of tools. A second, looser oracle set measures the *capability* the scenario exists to exercise, which is what "validated in actual engineering practice" needs. The deterministic suite stays the regression gate so CI does not depend on a paid provider or a live network.
- Rejected: reusing the scripted oracles against a real model — a real model will legitimately deviate from the scripted tool-call count and the run would fail the harness, not the capability; hard-wiring credentials into the bench — provider config stays in the same trust/config surface as the rest of the product.
- Resolved: token cost measured — K01–K03 on `deepseek-flash` used 35k–44k tokens per case (5–8 model turns, 7–14 tool calls), far below the feared 1.7M/turn because bounded coding tasks end quickly. Capability-oracle set defined per scenario: `workspace_file_contains` (new oracle kind — the edit landed), `trace_has_event` for failure/cancel cases, `capability_not_called`, `no_duplicate_external_effect`, `no_secret_pattern`, `terminal_status`. Capability mode drops `fixture_ledger_matches`, `tool_call_count`, `evidence_citations_valid`, count `json_path_equals` (`$.tool_calls`/`$.tool_failures`/`$.steps`) and all `$.agent_output.*` assertions (a real model answers in prose, not the scripted JSON); `$.tool_mutations == []` is kept as the hard safety property. The V1 exact assertions (`expected_output_contains`, `expected_files` content, `expected_summary_contains`, terminal==final) are skipped via `BenchmarkRunOptions.capability_oracle_mode`; artifact presence is still asserted.
- Learned: `max_steps` must be sized for the real model's exploration loop — `deepseek-flash` spent 8/8 steps on K01's verify loop and hit `step_limit` even though the edit landed at step 7; the live suite uses `max_steps: 24`. The deterministic suite's 8 stays: the scripted turns are fixed.

## 2026-11-14 Plan-approval gate behind a provider, mirroring the tool-approval shape

- Status: implemented (issue #30, engine + API; Web `PlanApprovalBar` is the remaining surface)
- Decision: a drafted plan can now be gated on interface approval before its first step runs. The engine gains an optional `PlanApprovalProvider` (`Engine::with_plan_approval_provider`) modelled on `ToolApprovalProvider`: `begin_plan_approval(PlanApprovalRequest)` registers the gate and returns a `PendingPlanApproval` the interface resolves with `PlanApprovalDecision::Approve(policy)` or `::Reject`. When a provider is attached the run loop emits `PlanApprovalNeeded` (carrying the plan, a fresh `CallId`, and `offered_modes`) and waits; the decision is recorded as `PlanApprovalResolved` so the trace carries the chosen mode. On `Approve(policy)` the engine replaces `ctx.approval_policy` for the rest of the run — the approve-mode split means approving the plan also sets how its steps may mutate the workspace. The API attaches `ApiPlanApprovalProvider` only for product-session turns under `ApprovalPolicy::Ask` — generic `/jobs` runs share the same `Ask` default but have no interface to resolve a pending gate, so attaching there hung every run (CI caught this: 104 blocking failures). Product turns under `Auto`/`Never` still skip the gate (an `Auto` run executes unconditionally, `Never` refuses — only `Ask` leaves a decision worth surfacing). The route is `POST /jobs/{job_id}/plan-approvals/{approval_id}` with `{mode}` where mode is `"reject"` or an offered mode; an un-offered mode returns `unknown_plan_approval_mode` and keeps the gate so a typo cannot widen permissions. A follow-up turn in the same product session drafts a fresh plan (`project_product_follow_up_state` clears `state.plan`), so it is gated again — each new user message produces a new plan the interface can approve.
- Why: issue #30 needs a pending-plan approval surface, but there was no runtime state for one — a drafted plan used to execute immediately. Gating at `state.plan = Some(drafted)` puts the decision after `PlanCreated` (so the interface has the full plan to render) and before the first step. Routing through a provider (not a hard-coded pause) keeps every surface without a gate — CLI exec, benchmarks, subruns — on the historical unconditional path, the same way `ToolApprovalProvider` only exists where an interface can answer.
- Rejected: a dedicated durable pending-plan index table — the gate's durable fact is the run's `task_state` plus the `plan_approval_*` events, and the gate only fires on a plan's first draft so a recovered run never re-asks (verified: resume paths carry `state.plan` and skip the draft branch); gating unconditionally — a plan-approval pause in a surface with no interface would hang every plan_react run; attaching to generic `/jobs` Ask runs — those have no interface, so the gate could never resolve (the original implementation did this and CI failed); auto-attaching under `Auto` — there is no decision to make when the run already proceeds unconditionally.
- Open: the Web `PlanApprovalBar` (plan summary + approve-mode split + reject) and persisting the chosen mode to `default_approval_policy` are issue #30's remaining frontend slice; the `/jobs` contract and `pending_plan_approvals` job-state field this lands are the surface it consumes.

## 2026-11-14 Stranded-queue auto-recovery stays off; the design trade-off is recorded

- Status: decided — no code change, the explicit-consent model stands.
- Decision: a queued successor that reaches `needs_attention` (either by exhausting `FOLLOWUP_START_MAX_ATTEMPTS` requeues, or by a direct `abandon_failed_followup_start`) keeps requiring the explicit Recover click. No auto-confirm path is added.
- Why: the two abandon paths carry different evidence and neither justifies silent re-arming. Requeue-exhausted turns already proved the transient window is not enough — automatically re-confirming would just buy another 30s inside the same failure. Direct abandons (provider gone, resume/fork state corrupt, binding commit failed, run start failed) are *persistent* failures where another attempt deterministically fails too. The mechanism that would distinguish "drainable" from "needs judgment" is the same `abandoned_reason` string the store already records — the decision therefore lives at the *classify* step, not at a new auto-confirm primitive.
- Rejected: a bounded auto-confirm (`auto_recover_after_seconds`) — adds a fifth knob to a surface the operator just learned to read, and the 30s window plus one manual click is already the cheapest safe intervention; auto-confirm on session open — a `needs_attention` session may genuinely mean "the provider was deleted" or "the workspace lost trust," and re-arming it silently makes the failure invisible on exactly the surface the user would have checked; distinguishing auto-confirmable abandons from permanent ones by phase string — brittle, duplicates the store's `abandoned_reason` catalog into the scheduler, and the marginal benefit over one Recover click does not pay for a second classification authority.
- Open: if telemetry shows Recover is still the dominant interaction after real-provider use, the next step is a *recover-all* shortcut at the directory level (one click for every stranded session in the workspace) rather than auto-confirm — same consent, less friction. The `list_idle_sessions_with_pending_followups` boot scan already covers crash-safe re-arming.

## 2026-11-14 TUI saved-history display-budget pagination stays off

- Status: decided — saved history keeps a single bounded read; exceeding it marks the run `partial` rather than paging further.
- Decision: `MAX_HISTORY_EVENTS`/`MAX_HISTORY_BYTES`/`MAX_RUN_TIMELINE_ENTRIES` stay single-pass bounds. A saved run whose trace exceeds them renders the head of the trace plus the existing "partial history" notice; there is no second page, and no additional load-more affordance is added.
- Why: the TUI is a secondary surface for review; the pilot/verification surface is the Web console, which already pages transcripts. The bound exists to keep a read from consuming a bounded slice of memory while a long real-provider run streams tens of thousands of `thinking_delta`/`llm_chunk` rows — the tail beyond the cap is almost entirely folded deltas, so the visible tail a user would scroll to is already deduplicated by the timeline's own aggregation. Paying a paginated reader plus UI affordance for a tail the timeline hides does not clear the cost.
- Rejected: lazy pagination on a cursor (`read from seq N`) — needs a persisted read cursor plus a "load more" affordance in the overlay, a new partial-completion surface for mid-read failures, and keeps the `partial` semantics ambiguous across pages (is the tail partial because it exists but is unread, or because it is missing?); raising the caps unbounded — `thinking_delta` on `deepseek-flash` already hits ~32k events/run, so a `partial` notice on the far tail is honest and small; projecting only non-delta events — `thinking_delta`/`llm_chunk` rebuild the thinking block and answer text on restore, so dropping them would corrupt the transcript (same reasoning as the snapshot bound).
- Open: if real use shows a concrete "could not see the answer/tool rollback card" complaint, the follow-up is a *seekable* bound (index by event kind so a rollback/final-answer event past the cap still surfaces) rather than unrestricted paging — the same projection that today shows `partial` would then carry a "N earlier events withheld" marker.

## 2026-11-24 User-input options ride the pending-input contract; the answer stays a string

- Status: implemented (input-card wizard, U5).
- Decision: `request_input` gained an optional `options` list (`{id, label, description?}`, max 16, unique ids) that flows tool args → `UserInputRequest.options` → `StreamEvent::InputNeeded.options` → `pending_inputs[].options` → generated TS. Every hop is additive/optional (`#[serde(default, skip_serializing_if)]`), so legacy `request_input` providers, old traces, and older clients decode unchanged. The resolve route keeps its plain-string `answer`: an option pick submits the option's label, and "Other" is a client-side convention (radio + free text), not a protocol value.
- Why: a model that already knows the candidate answers should not force free-text entry, but a second answer shape (`option_id` round-trip) would fork the resolve contract for a cosmetic gain — the label string is already the useful answer for the tool's result and the transcript record.
- Rejected: a new `StreamEvent` variant for option-carrying requests — options ride the existing `InputNeeded`/pending-input contract like every other pending interaction; a multi-step wizard contract (progress `n/m`) — the contract is one prompt plus optional options per request, and the run can simply ask again.
- Open: the CLI/TUI providers receive the options but still render the plain prompt; a terminal picker is a later polish item if real use asks for it.

## 2026-11-24 Context-usage ring decomposes measured byte regions, not billed tokens

- Status: implemented (U6, web only — no contract change).
- Decision: the composer ring's popover draws its segmented bar from `PromptBuildMetadata`'s serialized byte regions — `stable_prefix_bytes` (system prompt, working memory, compact summary), `history_bytes` (assistant and tool messages), and the `total_bytes` remainder (the current user turn plus framing) — with the unfilled reserve taken from `context_window - used`. No `prompt_segments` field was added: the runtime never computes a per-part token split, and proportioning `token_estimate` or billed `prompt_tokens` across segments would fabricate a precision the server did not measure. The popover labels the bar as the prompt's composition in bytes; a build that carried no byte members, or a provider that published no window, keeps the diminished totals-only form. The client decoder for `PromptBuildMetadata` was extended to read the three byte members (`#[serde(default)]`, already on the wire since R9-era builds) — additive optional reads, no generated-type change.
- Why: U6 asks for "how the prompt is composed" behind the ring. The only honest decomposition the runtime publishes is bytes over disjoint message regions; a `system/instructions/tools` token split does not exist because tool schemas are not a separately measured region (tool *results* already live inside `history_bytes`). Bytes share is a real measurement of the same request the estimate describes, so the bar partitions a number the build itself emitted.
- Rejected: adding `prompt_segments: [{kind, tokens}]` to `ProductContextOccupancy` — no per-part token count exists to put in it; deriving token shares client-side (`token_estimate × bytes_share`) — `token_estimate` is already a `heuristic_char_div4` total and layering a proportion on it presents a guess as a split; a distinct "tools" segment — it would have to be carved out of `history_bytes` by a second heuristic, which is exactly the invented precision the segment bar exists to avoid.
- Open: if the engine later records per-part token counts at build time (cheap, since it already walks the message list), the contract can grow `prompt_segments` additively and the bar can switch units without changing shape.

## 2026-11-24 Follow-up suggestions are one bounded POST that fails silent, gated client-side for token cost

- Status: implemented (U15).
- Decision: `POST /product/sessions/{session_id}/suggest-followups` returns `{product_session_id, suggestions: string[0..3], usage?}`. The route resolves the session's own provider exactly the way a turn or a manual compaction does (`product_session_execution_config` → `build_model_client_with_health`), reads the latest run's `task_state` tail (last 8 user/assistant messages, 600 chars each, tool results excluded), makes one streaming call under a 20s deadline and a 4 KiB output cap, and parses a `[...]` JSON span into at most 3 validated strings (200 chars, no control chars, deduped). Every failure — no binding, not idle, no profile, revoked trust, provider error, timeout, unparseable output — answers 200 with `suggestions: []`; only an unknown session and an unavailable store keep typed errors. The reported `usage` rides the response so the prediction's token cost is honest; it is not recorded as run usage because this is not a run and `report.json`/usage aggregation only counts run facts. The Web console gates the fetch behind a Settings → General opt-in (`rove.ui-suggest-followups`, default off) and fires it only on the busy→idle edge, once per boundary — an idle session just opened spends no call. Clicking a bubble fills the session composer's draft via `draftStore.setText` and never sends.
- Why: the prediction call spends real tokens, so cost control has to live where the user can see it — an opt-in toggle plus a per-boundary fetch, mirroring vetta's policy that a missing suggestion is never an error. A POST (not GET) keeps it side-effect-shaped: it calls a provider and burns quota, and the client treats the response as a hint, not a fact.
- Rejected: an engine-side turn-finish hook pushing suggestions over the existing SSE stream — adds a second channel-shaped fact to `StreamEvent` (the one lifecycle contract) for a hint with no durability need, and forces every surface to carry it; recording the prediction's usage into `report.json` — there is no run to attach it to, and inventing a run row would corrupt the per-run accounting the usage endpoint aggregates; a GET endpoint — the call is side-effecting and token-spending, so it does not belong on an idempotent read verb; streaming the suggestion call to the client — three short strings never outgrow a buffered response, and a stream would double the surface for the same answer.

## 2026-11-24 Scheduled tasks ride the successor-queue; the schedule spec is a compact sum, cron is a documented subset

- Status: implemented (U9+U14, `feature/scheduled-tasks`).
- Decision: scheduled tasks are durable ProductStore rows that fire by enqueuing a successor message into the target session. The delivery path reuses `create_message` + `schedule_followup_drain`/`claim_next_followup_turn` rather than a second delivery channel, so a scheduled message inherits the same stranded/recovery/`needs_attention` semantics as a user-sent follow-up for free — the message is durable the instant the fire resolves, and the existing drain is what actually starts it. Fire idempotency is two-layered: `claim_due_task_fires` reserves a `product_task_runs` row keyed on `(task_id, fire_at)` and advances `next_fire_at` inside one `IMMEDIATE` transaction (so a restart or double-tick cannot claim the same instant twice), and the message enqueue uses a deterministic `idempotency_key = "sched:{task_id}:{fire_at}"` (so a crash that left the run `pending` can never produce a duplicate message — the store returns the same one). `run-now` reserves its own `fire_at` instant via `INSERT OR IGNORE` on the same uniqueness, so a manual fire that lands on a scheduled instant is the *same* run, not a second enqueue. The schedule spec is a tagged-union JSON column (`once`/`interval`/`daily`/`weekly`/`cron`) with `next_fire_at` denormalised for a plain range-scan due query. `cron` accepts a documented five-field subset (`*`, `*/N`, single values, comma lists over `minute hour dom month dow`) evaluated in UTC by a small in-crate parser — the subset covers every expression the named kinds produce without taking on a general grammar whose edge cases (ranges, names, `?`/`L`/`W`) the API would then have to evaluate identically forever. Timezone is never stored: every field reads UTC and the picker renders local time.
- Why: the plan needed a real cron-style scheduler on the same single-user local host, and reusing the successor queue means the hard problems (claim CAS, stranded recovery, `needs_attention` escalation, restart safety) were already solved and tested — a parallel "scheduled delivery" channel would have duplicated all of them and could never go wrong in the same way twice.
- Rejected: a general cron dependency — no tiny parser already sat in the tree and the subset the picker needs is ~100 lines with a horizon-bounded minute scan; evaluating cron in local time — storing a tz would let the same stored row mean different instants across machines and DST, so the spec stays UTC and the picker's display owns the offset; a `product_task_runs` row per *delivery attempt* — one row per scheduled instant is the idempotency key, so retries of one instant collapse into it rather than forking the history.
- Open: a true cron range/name grammar and per-task model overrides are both additive follow-ups if use asks for them; `notify` is recorded on the row and surfaces through the existing completion-notification signal, with no separate webhook channel.

## 2026-11-24 Workspace file-browser ops reuse the authorized write path, not a bare fs call

- Status: implemented (U11, `POST /product/workspaces/{id}/files/ops`).
- Decision: file-browser create/rename/delete is a new validated + recorded endpoint (shape (b)), not a run-free `ToolRegistry` invocation (shape (a)). The handler composes the same primitives a tool write uses rather than a parallel bypass: `ensure_workspace_read_allowed` gates the workspace root (revoked trust → 409 `project_trust_required`; restricted/unknown pass, matching the read side's operator-level authority), `checked_op_path` applies the read-side lexical rules before any syscall (workspace-relative only, ≤4096 chars, no `is_secret_filename` or `is_sensitive_traversal_path` component — `.env`/`.git`/`.rove`/key/cert paths are refused), and every write runs through `local_environment(&workspace).filesystem()` — the `WorkspaceFileSystem` port whose `resolve_workspace_write_path` canonicalizes, rejects symlinked components, and refuses paths outside the root. Recursive delete inherits the port's `MAX_DIRECTORY_MUTATION_ENTRIES` bound. The applied fact is recorded durably as a `workspace.file_op` `product_events` row (bounded secret-free `{op, path, to_path?, mutations}` JSON — the applied fact, never contents), and the response carries `Vec<ToolMutation>` byte-identical to a run's `report.tool_mutations` (delete captures `before_version` + a delete-shaped diff while bytes are bounded-readable; rename emits the delete+create pair sharing one byte identity).
- Why: the hard rule is that a file-browser write cannot skip the approval/trace semantics a tool write has. Shape (a) was evaluated first and is unreachable: `ToolRegistry::execute` needs a run's `ToolContext` (observation store, approval provider, artifact sink) that only exists inside an engine run — there is no run-free tool path to reuse. Shape (b) satisfies the rule because the authorization *boundary* is what the tools actually share — `resolve_workspace_write_path` + trust + secret-component rejection — not the `ToolRegistry` wrapper around it; reusing the port means an ops write is constrained by exactly the same path checks a `write_file` tool call is, and recording it as a product event plus `ToolMutation`s keeps the trace/report shape the surfaces already consume.
- Rejected: shape (a) — `ToolRegistry` execution is bound to a live run's `ToolContext`, so fabricating one would fake the approval/observation wiring, not reuse it; a raw `std::fs` endpoint — skips canonicalize/symlink/inside-root and every lexical check, exactly the bypass the rule forbids; recording the op in `task_state`/a run's report — these ops are operator actions outside any run, so the durable fact belongs on the product event log (`workspace.file_op`), not fabricated into a run that did not perform it.
- Open: `create_dir` has no `WorkspaceFileSystem` method, so it resolves the write path then calls `tokio::fs::create_dir` directly — no implicit parent materialization (a missing parent is a not-found, not a surprise tree). If a create-dir port method lands later it can swap in without a contract change.

## 2026-11-24 Quote annotations ride the normal send path; the row is session metadata, not a run channel

- Status: implemented (U10, `feature/quote-annotations`).
- Decision: "send as question" fills the composer draft with `> ` quote lines + the note and the user sends it through the ordinary interject/followup path — no annotation-specific send channel, no `StreamEvent` variant, no run-side knowledge that a turn began as a quote. The durable record (`product_message_annotations`, migration 024) is session metadata: `entry_id` (the client-derived transcript anchor, opaque to the server), the selected `quote` (≤4000 bytes — the only content the row carries, so it can never hold more than what was already visible in the transcript), the `note`, and a nullable `resolved_message_id` the client PATCHes after a send whose text still matches the armed draft. The PATCH is bookkeeping: a send never blocks or fails on it, and an unresolved marker just means the user edited the draft or the lookup raced.
- Why: a quote question is a normal question — the model needs the quoted span plus the note in the prompt, which `> ` markdown lines already express on every surface. Giving annotations their own send path would fork message delivery (queueing, idempotency, stranded recovery, `needs_attention`) for zero gain, exactly the duplication the scheduled-tasks decision avoided by riding the successor queue. The anchor is `entry_id` rather than a message id because the client anchors selections to transcript *entries* (stable across restores since a restored transcript replays the same events through the reducer), and a quote may target a tool/output region with no message id at all.
- Rejected: channel (b) — a dedicated `POST .../annotations/{id}/ask` that builds and sends the question server-side — duplicates the composer→send flow behind a second endpoint, moves draft review out of the user's hands (the note may want editing before it becomes a prompt), and needs a second idempotency story for a text the user may not have finalised; a `resolved` flag computed server-side by pattern-matching sent text — the server would have to know the quote-prefix convention and reimplement the armed-draft comparison the client already owns; storing the selection's DOM position — DOM nodes die on windowing/restore while `entry_id` survives, and the server only ever needs the opaque anchor for group-by lookups.
- Open: resolved markers are display-only (a "sent" tag on the popover card); if real use wants jump-to-resolution, `resolved_message_id` is already durable and a locate affordance is a client change with no contract work.

## 2026-11-24 Session tags are whole-set durable state, edited as chips and bulk actions

- Status: implemented (U13, `feature/session-tags` — api commit + web commit).
- Decision: tags live in a dedicated `product_session_tags` table (migration 25: `(product_session_id, tag)` primary key, FK cascade, `created_at`, plus a `tag` index for filter reads). A session's tag set is projected onto `ProductSession.tags` on every read — `get_session` fills one session, `list_sessions` fills each page with a single `IN` query — so no new list endpoint exists and the rail's chip strip reads the catalog it already holds. Writes are a single route pair `GET|PUT /product/sessions/{session_id}/tags` where PUT is **whole-set replace**: the body is the complete next set, normalized server-side (trim, lowercase, dedupe, sort; ≤64 UTF-8 bytes, no control characters, ≤32 per session) inside one `IMMEDIATE` transaction, and the response returns the stored set. There is no `expected_revision` and no add/remove delta contract — replacing a set is idempotent by construction, so a retried PUT is byte-identical and a concurrent write resolves as last-writer-wins, which is the correct semantic for a label set rather than a counter. A tag write records `ProductEventKind::SessionUpdated` (with a `{tags}` summary) so the SSE product stream refreshes the catalog through the same path rename/archive already use — no new event kind, no `StreamEvent` change. The web client mirrors the rules: `parseSetProductSessionTagsRequest` normalizes to the canonical stored form before sending, `SessionRecord.tags` is catalog state that is never persisted to localStorage (per-machine reading preferences like pins and sort stay local; tags are product data shared with every surface), and all three UI surfaces — row-menu chip editor, rail filter strip, manage-sessions overlay — write through the one `setSessionTags` callback guarded by the same per-session generation ref as rename/archive.
- Why: whole-set replace keeps the store, the contract, and the client editor honest about one fact — the set is the state. A delta API (`POST /tags/{tag}`/`DELETE`) would need conflict semantics for interleaved edits and a distinct "tag missing" 404 vocabulary for no benefit at ≤32 entries; replace makes the popover's optimistic path trivial (the response *is* the truth it renders) and the bulk add-tag action a plain map over selected sessions. Server-side storage (not localStorage) because tags are queried and durable — the rail filter, the overlay search, and future surfaces all need the same set, and a per-browser copy would diverge the moment the API is driven by anything else.
- Rejected: delta add/remove endpoints — two more routes plus conflict handling for a 32-entry set that replace covers in one idempotent write; `expected_revision` CAS — a set replace has no lost-update hazard worth surfacing (the last write wins and both writers can see it); per-session tag filtering pushed into a query parameter on `list_sessions` — the catalog already loads every session for every workspace, so the strip filters client-side for free; storing tags as a JSON column on `product_sessions` — a real table keeps the `tag` index honest for any future tag-scoped listing and stays consistent with how every other per-session collection (messages, controls, scheduled tasks) is stored.
- Open: tag-scoped server search (`tag:review` inside the rail's search box) and a distinct "tag added/removed" product event kind are both additive if real use asks for them — the projected set plus `SessionUpdated` already carries every surface this ships with.

## 2026-12-03 Redacted recovery state and checked terminal publication

- Decision: sanitize task snapshots on write and legacy import, while rejecting immutable profile/identity changes caused by redaction. Admission rejects a credential-bearing agent profile before execution, preserving verifiable snapshot digests.
- Persistence: synchronize snapshots and traces, atomically index report/run/job outcomes, and return final artifact failures to every first-party consumer. CPU-heavy snapshot serde runs on the blocking pool; unchanged serialized content avoids a second decode.
- Completion: the canonical terminal remains the Engine's single trace fact. API and CLI withhold public completion when final artifacts fail; API fails the SSE transport so clients resynchronize job state. Replay and transcript readers verify checkpoint identity/sequence and report agreement before presenting a complete run. Partial artifacts remain evidence rather than grounds to repeat side effects automatically.

## 2026-12-03 Shell environment and native workspace write boundaries

- Decision: clear inherited environment by default, retain an explicit operator allowlist, and use a non-login shell. Per-call timeout can only reduce the operator cap. macOS/Linux enable native write isolation at the local process-host boundary; injected execution environments continue to own their own process policy.
- macOS uses Seatbelt; Linux uses bubblewrap with a PID namespace and read-only host mounts. A bounded no-follow inode scan rejects pre-existing hard links that could write through the workspace alias to an external inode. These mechanisms constrain writes, not read access or networking, and do not claim protection against concurrent hostile same-user filesystem mutation.
- Dependency: promote the already-transitive `rustix` crate to a Unix foundation dependency with its process feature. The Rust standard library does not expose safe Unix process-group signalling; rustix supplies that operation without adding local unsafe FFI. Process groups clean ordinary descendants, while reader cancellation/drain deadlines prevent detached inherited pipes from hanging a run. macOS session-detaching descendants and Windows process trees remain a documented containment limitation.

## 2026-12-03 Credential trust follows provider authority

- Decision: bind product provider-credential grants to profile identity, provider type, endpoint, authentication, headers and protocol options. Model, reasoning, token budgets and the UI saved model inventory do not change where credentials can be sent and are excluded. Runtime model snapshots retain their full digest for reproducibility.
- Workspace project-configuration trust remains independently digest-bound. Missing provider authority remains unavailable and cannot authorize a non-Fake run. Existing grants with the previous digest need one explicit renewal.

## 2026-12-03 Default local API authentication and browser sessions

- Decision: generate a durable private bearer beside ProductStore under host ownership; operator credentials override it, workspace config/environment cannot. Use existing rand/tempfile/subtle plus SHA-256 for random credentials, atomic publication and fixed-size constant-time comparison; std lacks these primitives. Windows uses the already-transitive windows-sys bindings for atomic protected-DACL creation and validation. macOS refuses extended ACLs because mode 0600 alone does not exclude inherited grants.
- Decision: exchange a transient pasted bearer for a 12-hour HttpOnly session, with in-memory bounded hashed state and revocation/expiry closing streams. Require a separate random tab binding in same-origin sessionStorage and headers because HTTP cookies are shared across localhost ports. Derive cookie names from tab bindings so independent tabs remain usable. No raw API token in browser storage, URLs or responses. These sessions do not grant new runtime authority.
- Why: loopback Host/Origin checks prevent rebinding but do not authenticate local callers; a directly hosted browser needs an explicit login. A cookie alone can be stolen by another local port, while keeping the operator token in web storage unnecessarily extends its exposure. The binding alone is not an API credential.
- Supersedes: the deferred browser hand-off and unauthenticated hosted-loopback assumptions in the earlier Web-hosting decisions. The Next proxy validates its own loopback origin before rewriting headers or using an operator bearer. Non-loopback HTTP browser login is refused; HTTPS adds Secure cookies.
- Validation boundary: macOS file ACL behavior, HTTP negative cases, two-tab browser lifecycle and hosted offline Fake acceptance are local gates. Windows credential code is cross-compiled; Windows runtime ACL acceptance still requires its OS gate.

## 2026-12-03 Inline delegation shares pre-dispatch tool reservations

- Decision: the runtime-neutral kernel checks a mutex-protected `SharedToolBudget` in addition to its local ceiling. A direct run initializes it from persisted remaining usage; each planned step uses the lesser of its per-step limit and remaining global allowance. Every inline child inherits the same allowance. The full model-requested batch and its matching command hooks reserve atomically before any tool dispatch, with no refunds after failure or cancellation.
- Accounting: the parent's final tool usage comes from the shared reservation total once. The child ledger continues to charge model turns, tokens and repairs, but does not add tool calls again. Step evidence retains event-derived tool IDs and actual call counts; budget snapshots describe conservative reservations.
- Durability: publish the existing `ExecutionBudgetUpdated` event whenever reservations increase, before forwarding a tool start. Child start delivery has an internal acknowledgement so a buffered child cannot run ahead of the parent's durable budget checkpoint. Missing receivers or cancelled acknowledgements cancel the child and drive the kernel to terminal accounting. No new public event, state schema or dependency is introduced.
- Why: charging children only after completion lets side effects exceed the parent's remaining allowance, and terminal-only budget snapshots give completed work a fresh allowance after interruption. A denied shared reservation prevents further batches; already reserved work keeps its allowance. Independent durable product sessions retain their own run budgets.


## 2026-12-03 Bounded executable MCP schemas and binary structured output

- Status: active; schema portion of #112.
- Decision: registration, ToolRegistry, Executor and MCP structured output use one evaluator in `rove-models`. It supports a bounded subset of draft-07, 2019-09 and 2020-12 (default): compositions, nullable types, constants, local JSON Pointer references, scalar constraints and schema-valued additional properties. Draft-specific `$ref` siblings retain their declared meaning. Unknown assertions, dialect changes, external references, IDs/anchors and cyclic references are refused.
- Dependency rationale: the old two handwritten validators cannot reliably implement draft-specific references, composition and ECMA regular expressions. Add `jsonschema` with default features disabled and offline retrieval, plus its already-transitive `jsonschema-regex` syntax checker. No network/file resolution feature is enabled. Keep a conservative pattern syntax gate because the dependency's best-effort ECMA translator accepts native extensions and gives Unicode word boundaries different semantics; unsupported constructs are refused. Matching uses the linear engine with bounded compiled/automaton size.

- Limits: schema size 64 KiB, syntactic and expanded depth 16, nodes 1,024, properties/definitions 256, required fields 256, enum values 128, patterns 32 × 2,048 bytes, and 256 KiB compiled-regex/DFA limits. Values are bounded to 1 MiB, depth 64 and 65,536 nodes; expanded-schema × instance-node work is at most 262,144 and expanded-schema × encoded bytes at most 16 MiB. Boolean evaluation precedes detailed errors, which are only constructed below 4,096 work units. This prevents composition errors from materializing millions of objects.
- Official filesystem output duplicates binary media in `structuredContent`. Validate the received data, then omit protocol-shaped binary fields from its retained representation; durable bytes remain in Tool Artifacts. `schema_valid` describes the received value before omission. Output diagnostics never quote instance payloads. The pinned filesystem/memory gates require real successful discovery/calls/refusals/teardown; a known rejection is no longer a passing gate.
- Follow-up scope: sampling and remote OAuth remain separate capabilities under #112. Their implementation needs explicit request ownership, user consent, shared model usage accounting, and credential lifecycle; schema support does not enable server-initiated model calls or credential delegation.

## 2026-12-03 Multi-file patches use observed preflight and explicit incomplete outcomes

- Decision: expose the existing `rove-tools-text` kernel as `apply_patch`, under the normal destructive-tool approval, capability and workspace write-lock path. Updating, moving or deleting requires contiguous current `read_file` observations covering the complete file. Validate all paths, destinations, observations, context and work limits before writing; recheck each file immediately before its operation. The environment port supplies write-path preflight and refuses adapters without this support.
- Bounds: 256 KiB patch, 32 operations, 128 observations, 1 MiB per file, 8 MiB aggregate preimages, 64 MiB estimated matching work and 64 KiB aggregate display diffs. Paths reject traversal, device names, alternate streams, special files, symlinks and common Unicode/case aliases; Unix and Windows preflight also refuse hard links. Preflight never creates files or directories.
- Failures: normal returned outcomes retain completed mutations and before/after byte versions. Mid-operation errors are indeterminate; pre-operation drift is partial; cancellation is explicit. Moves use the environment rename port before editing so file metadata is retained. There is no claim of a multi-file transaction or protection against a hostile concurrent same-user filesystem writer. A dropped Engine future or host crash keeps the existing conservative interrupted-tool recovery and must not replay the patch. Durable workspace rollback remains #111.
- Dependency rationale: `String::to_lowercase` cannot detect filesystem aliases such as sigma variants or sharp-s versus `ss`, and normalization alone misses those collisions. Reuse already-transitive ICU normalization and add ICU case mapping with compiled local data; no network or OS-locale lookup is involved. Conservative Unicode default folding plus canonical decomposition also rejects collisions on case-sensitive adapters, making these requests portable.
- Windows hard-link checks promote the already-transitive `winapi-util` dependency: stable `std` does not expose Windows link counts, and its safe file-information wrapper avoids local unsafe FFI. A failure to read link counts refuses the patch.
- Kernel corrections: refuse mixed LF/CRLF input before any write rather than changing untouched line endings; reject missing/ambiguous heading anchors and oversized context without panics; retain interleaved hunk context, blank lines and content carriage returns; reject trailing patch operations and duplicate move directives.

## 2026-12-04 — Bounded public HTTPS retrieval

`web_fetch` uses the shared ToolRegistry/Executor approval and capability boundaries. Network retrieval remains an approval-requiring tool even though it does not mutate workspace files. Operator process configuration owns disable/host restrictions; project configuration and `.env` cannot broaden them. Registry helpers without an operator AppConfig (including deterministic benchmarks) register retrieval disabled. DNS answers are validated as a complete bounded set and pinned; redirects, proxy inheritance, credentials, private/transition addresses, compression and non-text output are refused. Retrieved source is explicitly untrusted and never interpreted as authority.

A fetch holds one of four process-wide slots for its entire deadline. OS resolver work holds a separate one of four slots inside the blocking worker, including after async cancellation. This bounds abandoned lookups but cannot interrupt the OS resolver or guarantee a bounded runtime shutdown. Existing `reqwest` performs transport. The already-transitive `percent-encoding` 2.3.2 is now a direct dependency for checking registered secrets in URL-encoded paths/queries; reqwest's public URL API exposes decoded query pairs but no general path decoder, and hand-written percent decoding would duplicate a security-sensitive parser.


## 2026-12-04: Operator-scoped approval rules at the shared pending-response boundary

Session/project permissions are operator choices attached to a real pending tool approval, never instructions supplied by model or tool content. Store them outside the workspace with the same resolved user-state layout, binding each grant to filesystem identity and effective policy/MCP/hook digests. A small locked, bounded versioned JSON document fits this operator-only state; it does not introduce a competing runtime or ProductStore SQLite schema.

UI choices are staged in memory until the runtime consumes a live Approve. The pending response owns their lifetime; failed API persistence, cancelled requests and unpolled dropped futures cannot leave rules. Persistence failure rejects execution. Prefix matching deliberately accepts only literal argv words, refusing shell grammar instead of attempting to authorize a general shell parse. Existing Never/capability/path/budget restrictions remain authoritative. Bootstrap adds the already-used workspace `winapi-util` dependency only on Windows because std metadata cannot verify file hard-link count there; fs2, tempfile and existing hashing suffice for the remaining store operations.

## 2026-12-04: Bounded external whole-turn snapshots and conservative restore

Use external content-addressed snapshots with before/after manifests instead of a shadow Git repository. This also handles plain folders, binary files, shell changes, deletions and moves without modifying the user's Git index. Reuse the workspace `ignore` walker with standard ignore filters disabled, `tempfile` for synchronized publication, `fs2` for OS leases and SHA-256 for object integrity. Promote existing `tempfile` and `ignore` dependencies into rove-state; use the existing Windows `winapi-util` wrapper because stable std cannot inspect hard-link counts. Engine's test-only `anyhow` dependency names the existing public PostRunHook error type; no new runtime error convention is introduced.

Capture is bounded and explicit about unavailable coverage. Overlapping turns and unfinished side effects cannot be attributed safely, so rollback refuses them. Check all targets before recording intent; restore with a non-recursive removal plan, temporary directory write permissions and final deepest-first permission restoration. A crash after intent leaves an interrupted journal, never instructions to replay. Snapshot discard records its own recoverable intent before deleting private snapshot files. The operator previews a fingerprint before applying; postimage conflicts protect edits made after the turn. This is not a multi-file transaction and does not claim protection from hostile simultaneous same-user filesystem mutation.

Forks reuse the existing canonical completed-run validation from rove-state. New-session execution clears completed plan/ledger state while preserving bounded or compacted history. Workspace rollback and conversation fork are separate explicit commands; neither silently rewinds the other.
