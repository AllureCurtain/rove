# API conventions

Per-endpoint fields are authoritative in the runtime-generated OpenAPI: `GET /api/openapi.json`, Swagger UI at `/swagger-ui`. The spec is generated from utoipa annotations in `apps/api/src` (`#[utoipa::path]`, `ToSchema`); the checked-in `apps/api/openapi.json` is its snapshot, and a consistency test in `crates/tests/api.rs` keeps them from drifting (regenerate after API changes with `ROVE_UPDATE_OPENAPI=1 cargo test -p rove-integration-tests --test api openapi_snapshot`). This file only covers general conventions.

## Basics

- Address: `http://127.0.0.1:8787` by default; Desktop uses a random loopback port.
- Route groups, with no `/api/v1`-style version prefix:
  - `/jobs`, `/runs`: runtime jobs and runs
  - `/product/*`: the product control plane — workspaces, sessions, preferences, providers, MCP, memory, Review, search, migration, events
  - `/providers/models`, `/providers/test`: provider probing
  - `/bench/*`: benchmarks
  - `/debug/*`: debugging
- `GET /health`: liveness for launch scripts (`{"status":"ok","version":...}`), outside the OpenAPI surface like Swagger UI.
- With `--web-dist` (or `ROVE_WEB_DIST`) the same process additionally serves the built Web console at the origin root and mounts the full API a second time under `/api` — the bundle's clients only ever call same-origin `/api/*`. Root paths keep working for existing clients (Desktop transport, `scripts/dev.ps1`, Swagger UI). Unknown paths fall back to `index.html` for client-side routing. Static assets and `/health` are public; the API keeps its auth.
- Auth is enabled by default, including loopback. At first startup the host generates a 32-byte random bearer in `api-token` beside `product.sqlite`; later starts reuse it. An explicit operator `api.token_auth` / `ROVE_API_TOKEN` overrides the file. Project TOML and project `.env` cannot choose or disable authentication. `api.unsafe_remote_without_auth` bypasses auth only on a non-loopback bind; it never disables the local default.
- API clients send `Authorization: Bearer <token>`. Duplicate Authorization headers are refused. Documentation, static assets and `/health` remain public. Token files are mode 0600 with one link on Unix; macOS extended ACLs are refused before writing or accepting credentials. Windows creates an owner-only protected DACL atomically. Corrupt, linked or public credentials fail startup; they are not silently replaced.
- Hosted Web displays a login form. `POST /auth/session` requires a valid bearer, same-origin `Origin`, and a client-generated 32-byte `X-Rove-Session-Binding` encoded as 64 hex characters. It returns 204 plus a separate `HttpOnly; SameSite=Strict; Path=/api` cookie (also `Secure` for HTTPS); the API bearer is never returned or stored in the browser. Browser sessions expire after 12 hours, server restart, or `DELETE /auth/session`. Existing streams close at expiry/revocation. At most 32 sessions can exist.
- Cookies have no port isolation. Each browser tab therefore keeps a random binding in origin-scoped sessionStorage (memory if storage is unavailable); every fetch and SSE request sends that binding. Cookie names are derived from bindings so tabs can log in/out independently. Neither a stolen cookie nor a binding alone authenticates. Reload preserves login when sessionStorage is available; a new tab signs in separately. No credential is placed in a URL or localStorage.
- The Next.js development proxy accepts only loopback requests and checks Host/Origin/Fetch Metadata before forwarding. It rewrites a validated browser Origin to the upstream origin, forwards cookie/binding headers, and injects an explicitly configured `ROVE_API_TOKEN` when present. Without that setting, the browser login exchanges the generated API token through the proxy. The static hosted bundle calls the same-origin `/api/*` mount directly.
- A loopback listener accepts only a loopback IP or `localhost` request authority. Malformed or duplicate Host/Origin headers and conflicting absolute-URI authorities are refused, including requests without an Origin; an attacker-controlled hostname resolving to loopback is not trusted. Same-origin comparison validates HTTP(S) scheme, authority and numeric port. Host validation complements the default bearer/session authentication.
- CORS only allows origins in `ROVE_API_CORS_ORIGINS`; an `Origin` whose authority equals the request's `Host` is treated as same-origin, not cross-origin, and needs no allowlist entry. Rate limiting is per-process (`ROVE_API_RATE_LIMIT_PER_MINUTE`), not distributed.
- `POST /product/provider-onboarding` is the only route whose body carries a raw provider credential (`credential`, `write_only` in the spec). It is refused with 403 `provider_onboarding_loopback_required` unless `api.bind_addr` is a loopback address: a remotely reachable socket must never accept secrets for this machine's keyring. The credential is registered for redaction, handed to the OS credential store by the shared `ProviderOnboardingService`, and zeroized on return — it never reaches ProductStore, a response body, or logs. Bounded fields, `deny_unknown_fields`, and fixed parse errors apply as usual. Browser clients only offer this path from a loopback HTTP(S) page. Desktop Windows uses its native credential prompt; macOS/Linux advertise loopback entry and use this same route through the authenticated host transport. The capability only selects the UI; server bind, bearer and CORS checks still authorize the request.
- `POST /product/sessions/{id}/mutations/revert` undoes one recorded file mutation for `{path}` (optionally scoped by `run_id`) while holding the same exclusive session claim as a turn. New built-in mutations carry exact SHA-256 `before_version` / `after_version` byte identities. A create is deleted only when current bytes match `after_version`; an update in a Repo workspace is reversed in memory from a complete, bounded single-file diff and must match both the current `after_version` and reconstructed `before_version` before publishing. Symlink components, changed files, malformed/multifile/truncated patches, unavailable evidence and legacy records without the required identities are refused. Old records remain readable; rollback does not guess missing bytes. Delete mutations remain unsupported. The target is bounded to 16 MiB, patch input to 2 MiB, and paths stay inside the trusted workspace. The session claim prevents competing operations in that session; external editors are not covered by a cross-process filesystem transaction.
- `POST /product/workspaces/{id}/files/ops` applies an operator file-browser operation (`create_file`, `create_dir`, `rename`, `delete`) outside any run — this is the authorized write path the inspector Files tab uses, not a bare filesystem bypass. Authorization is the same boundary a tool write crosses: the workspace root must satisfy `ensure_workspace_read_allowed` (revoked trust → 409 `project_trust_required`; restricted/unknown pass, matching the read side), `checked_op_path` applies the read-side lexical rules before any syscall (workspace-relative only, ≤4096 chars, no secret/sensitive component — `.env`, `.git`, `.rove`, key/cert paths are refused), and every write runs through `local_environment(...).filesystem()` — the `WorkspaceFileSystem` port whose `resolve_workspace_write_path` canonicalizes, rejects symlinked components and refuses paths outside the root. Recursive delete inherits the port's `MAX_DIRECTORY_MUTATION_ENTRIES` bound. The applied fact is recorded as a `workspace.file_op` `product_events` row (a bounded `{op, path, to_path?, mutations}` JSON summary — never contents), and the response returns the `ToolMutation`s in the same shape a run's `report.tool_mutations` uses. `rename` also refuses a `to_path` inside the source subtree, and `create_dir` materializes no implicit parents — a missing parent is not-found, not a surprise tree.
- Request bodies have a size cap; migration and attachment uploads have separate larger caps (`MAX_*_BODY_BYTES` in `apps/product-store/src/contracts.rs`).
- Time: RFC 3339 / ISO 8601, UTC.

## Response format

Memory responses include `status`, `source_kind`, and optional `source_ref` metadata. The existing memory PUT explicitly confirms displayed content using `expected_updated_at`; candidates require a matching revision even when the body is unchanged. Source references preserve only validated `tool_call:<ULID>` identities. DELETE clears the topic into a tombstone; subsequent reads return not-found and catalogs omit it. Recreating its slug conflicts. Deletion also projects withdrawal into the next model request for attributed memory and recognized verbatim summary copies; canonical history stays intact. See `docs/memory-subsystem.md` for the exact scope and erasure limits.

`GET /product/memory/permissions?workspace_id=<id>` returns `{permissions: {revision, automatic_recall, tool_retrieval, model_proposals, session_retrieval, background_extraction}}` for an explicitly migrated SQLite workspace. `permissions: null` identifies unmanaged legacy Markdown storage; the read does not activate or upgrade storage. New stores and the explicit upgrade from schema version 1 start with all five purposes disabled. Ordinary access to an older, corrupt, missing-authority or unsupported database is refused rather than falling back to Markdown; use the CLI migration preview and explicit `memory migrate --apply` to upgrade a recognized older store.

`PUT` on the same route is an operator control and requires the complete set of three booleans plus `expected_revision` (0 through the maximum signed 64-bit integer). Unknown fields, malformed input and updates to unmanaged legacy storage return 400 `product_invalid_input`; unknown workspaces return 404. A stale revision or unusable storage returns 409 `product_memory_conflict` without changing grants. A changed set increments the revision and memory epoch together; a matching no-op changes neither. Model memory tools do not expose a permission-setting operation. Existing bearer authentication and workspace path resolution apply to both endpoints.

Schema version 3 adds `session_retrieval` disabled while preserving version-2 grants. Schema version 6 adds default-off `background_extraction`. PUT accepts optional `session_retrieval` and `background_extraction`; omission (or null) preserves each stored value so older operators do not overwrite these purposes. The current explicitly migrated schema is version 8.

Purpose grants are independent of topic confirmation and tool approvals. They gate future automatic recall, model `memory_search`/`read_memory`, `save_memory` proposals, and current-session `session_search`/`session_read` respectively; human topic CRUD remains available while all purposes are disabled. Background extraction additionally requires its own grant together with model proposals. Revocation withdraws attributed content before the next model request and cancels uncommitted extraction; it does not rewrite canonical conversation artifacts or sandbox general filesystem, shell or HTTP tools. A failed or ambiguous update must be followed by a fresh GET before another CAS attempt; the Settings panel requires an explicit refresh instead of resubmitting automatically.

Memory procedure candidates — methods distilled by background extraction, corroborated across distinct sessions before they ripen — are exposed workspace-scoped under `/product/workspaces/{workspace_id}/memory/procedures`: GET the collection for metadata rows (counts, never bodies), GET `/{slug}` for the verbatim review detail with full evidence links, POST `/{slug}/promote` to publish the reviewed document into the workspace `procedures/` root (404 when missing, 409 when retired or the target file diverged — file authority wins — and the post-act status is re-read rather than assumed), and POST `/{slug}/retire` to close the row terminally — universal and idempotent: any row retires, promoted included, answering `outcome` (`retired` or `already_retired`, since a repeat is the convergence path for a crash-orphaned file) and `file_withdrawn`, which is true only when the workspace procedure file was the byte-identical machine distillation; diverged operator-owned files survive untouched because file authority wins there too (404 missing, 409 when storage is unsafe or the procedure root is a link). Invalid slugs answer 400. There are no user-store variants: extraction is workspace-scoped always.

Success returns the resource JSON directly, with no envelope.

Failure (`ApiErrorResponse`, `apps/api/src/types.rs`):

```json
{ "code": "conflict", "error": "safe message for the user" }
```

- `error` is sanitized before the response is built.
- A failed JSON body parse returns fixed text plus the route's own error code (`crate::json_body`); raw values from serde errors are never echoed.

## Error codes

| code | HTTP | meaning |
| --- | --- | --- |
| `bad_request` | 400 | parameter validation failed |
| `not_found` | 404 | resource does not exist |
| `conflict` | 409 | revision conflict, active turn already held, etc. |
| `bad_gateway` | 502 | upstream provider or MCP failure |
| `internal_error` | 500 | internal error |
| domain codes | 400/403/404/409/502/503/504 | built via `*_with_code`, e.g. `provider_onboarding_required`, `provider_changed_for_resume`, `state_migration_conflict` |

Clients should branch on `code` and never parse the `error` text.

## Pagination

- Lists use opaque cursors: the request carries `cursor` and `limit`; the response returns `next_cursor`, empty when there is no next page.
- Transcript back-pagination: the request carries `before_ordinal` and `limit_runs`; the response returns `next_before_ordinal` and `has_more`.
- The server truncates `limit` to a maximum.
- Within one page, a run delivers at most 20,000 canonical events (`MAX_EVENTS_PER_RUN`) and the whole response at most 25,000 across segments — raised for subagent-delegation runs, which fan out `subagent_event` rows per tool call. A run that still exceeds the window reports `response_limit_reached` in `partial_reasons` rather than silently truncating.

## Concurrency and idempotency

- One API host owns each ProductStore directory. All `ApiState` constructors are fallible and refuse duplicate ownership before runtime or product recovery. Standalone API and Desktop use the same guard. This is a startup error, not an HTTP error or schema change. In-process embedders must await `ApiState::shutdown()` and drop all router/state clones before constructing a replacement.
- Writes to revisioned resources (preferences, provider catalog, etc.) must carry `expected_revision`; a mismatch returns 409. The provider catalog's version field is `catalog_revision`.
- Side-effecting creates (send message, fork, migrate, etc.) carry `idempotency_key`; retries return the same result.
- `POST /jobs` allows only one active turn per product session.

## Isolated Git sessions and delivery batches

- `POST /product/workspaces/{workspace_id}/isolated-sessions` takes a local target branch, an idempotency key and optional title and approval policy. The host registers a separate workspace and product session. `GET /product/workspaces` includes `delivery_workspaces` with the origin and status of each managed checkout.
- Read the current worktree and its latest evidence at `GET /product/sessions/{session_id}/delivery-worktree` or `GET /product/delivery-worktrees/{worktree_id}`. `is_batch` identifies a managed attempt and `can_revalidate` allows a completed attempt to be checked even after an interrupted first validation. Under the latter path, `POST /preview` captures the Git content and optional checks. `GET /previews/{preview_id}` retrieves an immutable review.
- `POST /synchronize` updates the isolated branch from the local target. `POST /merge` requires the latest `preview_id` and `preview_fingerprint`, a synchronized target and passing checks. A batch also requires a successful, durable agent completion and validation against the same files. Review a new preview after the target or files change.
- `POST /recover` reconciles an approved merge with the recorded Git evidence. `POST /cleanup` removes a delivered checkout. `POST /discard` requires `acknowledge_unmerged_changes` for unmerged work. Both preserve historical evidence and session transcripts.
- `GET` and `POST /product/delivery-plans` list and create plans. `GET` and `PUT /product/delivery-plans/{plan_id}` read and revise them. `POST /product/delivery-batches` freezes the requested revision, selected repositories, parameters and Skills. Use `GET /product/delivery-batches` or `GET /product/delivery-batches/{batch_id}` to inspect progress.
- Batch actions use `POST /product/delivery-batches/{batch_id}/{pause|resume|release|retry}`. Pause suspends new dispatch. Batches without pilots start immediately. With pilots, each rollout dispatch requires manual or automatic release and every pilot's current status must be `awaiting_review`, `no_change` or `delivered`. `POST /product/delivery-items/{item_id}/stop` requests cancellation of one item. Retry preserves earlier attempts and creates a separate session. `POST /product/delivery-worktrees/{worktree_id}/revalidate` checks the files again after a successful run. Interrupted validation requires an explicit revalidation request.
- Use `GET /product/delivery-batches/compare?left=…&right=…` for a repository comparison and `GET /product/delivery-batches/{batch_id}/export?format=html` or `format=json` for offline evidence.

## Streaming (SSE)

- `GET /jobs/{job_id}/events`: replays persisted events first, then streams live events; replay still works after a server restart.
- `GET /product/events`: the product journal, capped at the latest 10000 lines. Resume with SSE `id:` + `Last-Event-ID`; no polling needed.
- `tool_call_started.hook`, when present, identifies a runtime command hook by `parent_call_id` and `phase` (`pre_tool`/`post_tool`). Its following completion/failure uses the hook call ID. Hook events remain visible in SSE and trace, while their results do not become provider conversation entries; older events omit the additive field.
- Event payloads are the canonical `StreamEvent`, sanitized once more before sending. `JobStreamEvent.event` is typed `StreamEvent` in OpenAPI: every variant is a `oneOf` member discriminated by `type` (variants with flattened fields carry the discriminator inside `allOf`), and `crates/tests/event_contract.rs` pins the published kinds to `STREAM_EVENT_KINDS`.
- Clients declare `event_contract` in the request to select a transcript event contract version. Without it, the old contract applies and bytes are unchanged; the server never infers the contract from UA or other fields.

## Execution and usage fields

Product model configuration accepts an optional `max_model_turns` alongside `max_steps`. Existing clients may omit the new field when updating an existing session and its stored value is preserved. A per-run model snapshot records the configured value for resume. The runtime can further cap it using operator settings.

Usage includes optional `cache_creation_tokens`. Prompt tokens include uncached, cached read and cache creation tokens. The field is omitted at zero in events and in product run and daily usage responses. A `prompt_compacted` event can carry the summary request's usage. `execution_budget_updated` can include `segment_baseline` to identify the inherited portion of the cumulative counters on resume.

## Change process

1. Update types and utoipa annotations in `apps/api/src` (new fields need defaults and compatibility).
2. Update the backend implementation and add tests (`apps/api` unit tests, or `crates/tests/api.rs`).
3. Regenerate the frontend types and fix call sites: `cd apps/web && pnpm gen:api-types` rewrites `generated/api-types.ts` from the snapshot; `pnpm check:api-types` fails CI on drift. The `Product*` exports in `product/product-api-types.ts`, `settings/settings-platform-api-types.ts`, and `lib/rove-types.ts` are compile-time aliases of the generated schemas — add a mapping when a schema is new, never a second declaration. Runtime parsing stays only at untrusted boundaries (SSE frames, `localStorage`/migration imports, API error payloads) and for request-side validation the server would reject.
4. For event changes: the producer, persistence, SSE, Web consumers, and the contract test (`crates/tests/event_contract.rs`) all change together.

## Completion and persistence failure

A live `run_completed` is published only after terminal artifacts are verified and the product claim is settled. If persistence fails, the SSE transport fails without publishing completion, `/jobs/{id}/state` reports `error`, and product sessions require attention. Reconnecting must query state; EOF alone is not success. Historical replay also withholds a terminal whose checkpoint/report cannot be verified. Product transcripts preserve available events and sequence numbers, mark the segment `error`, and report `runtime_state_unavailable` with partial history. Raw report/artifact endpoints still return available evidence; their contents alone do not prove a complete run.


### Scoped approval rules

`POST /jobs/{job_id}/approvals/{call_id}` accepts optional `rule: { scope: "session" | "project", command_prefix?: string }` only with `decision: "approve"` and a live rule-capable request. `pending_approvals[].supports_rules` indicates availability; live Web events reconcile the authoritative job snapshot before offering it. Unsupported/stale requests or invalid choices do not create grants; acceptance still awaits shared runtime resolution and canonical events.

`GET /product/workspaces/{workspace_id}/approval-rules` lists active/inactive operator rules; `DELETE /product/workspaces/{workspace_id}/approval-rules/{rule_id}` returns whether that workspace's rule was removed. Both use the same bearer authentication and server-owned workspace resolution as other product routes. There is no standalone create-rule endpoint.

## Tool dispatch and prompt recovery

A tool rejection may include up to 4096 UTF-8 bytes of `feedback`. Plan-approval `feedback` and each step comment have the same 4096-byte cap, at most 128 comments are accepted, and their combined text is limited to 16 KiB. Comment IDs must refer to steps in the pending plan. The API redacts known credentials before forwarding plan feedback into the event stream. A pending tool call can resolve to `tool_call_skipped` with its call ID, wire ID, tool name, reason and status. A start event follows approval. Tool metadata may include `observed_files` with half-open byte ranges, size and version. Prompt compaction can specify retained history length. Message and steer application events preserve attachment blocks.
