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
- Auth: with `api.token_auth` configured, business routes require `Authorization: Bearer <token>`, corresponding to `BearerAuth` in OpenAPI. Documentation endpoints need no auth.
- The Web browser never carries a token directly: in dev it goes through the Next.js server-side `/api/*` proxy, which injects `ROVE_API_TOKEN`; under `--web-dist` serving, the bundle calls same-origin `/api/*` directly — that mode is meant for the zero-config loopback case (no `token_auth`), and a browser credential hand-off for the token-configured case is a separate decision.
- CORS only allows origins in `ROVE_API_CORS_ORIGINS`; an `Origin` whose authority equals the request's `Host` is treated as same-origin, not cross-origin, and needs no allowlist entry. Rate limiting is per-process (`ROVE_API_RATE_LIMIT_PER_MINUTE`), not distributed.
- `POST /product/provider-onboarding` is the only route whose body carries a raw provider credential (`credential`, `write_only` in the spec). It is refused with 403 `provider_onboarding_loopback_required` unless `api.bind_addr` is a loopback address: a remotely reachable socket must never accept secrets for this machine's keyring. The credential is registered for redaction, handed to the OS credential store by the shared `ProviderOnboardingService`, and zeroized on return — it never reaches ProductStore, a response body, or logs. Bounded fields, `deny_unknown_fields`, and fixed parse errors apply as usual. Browser clients only offer this path from a loopback HTTP(S) page. Desktop Windows uses its native credential prompt; macOS/Linux advertise loopback entry and use this same route through the authenticated host transport. The capability only selects the UI; server bind, bearer and CORS checks still authorize the request.
- `POST /product/sessions/{id}/mutations/revert` undoes one recorded file mutation for `{path}` (optionally scoped by `run_id`) while holding the same exclusive session claim as a turn. New built-in mutations carry exact SHA-256 `before_version` / `after_version` byte identities. A create is deleted only when current bytes match `after_version`; an update in a Repo workspace is reversed in memory from a complete, bounded single-file diff and must match both the current `after_version` and reconstructed `before_version` before publishing. Symlink components, changed files, malformed/multifile/truncated patches, unavailable evidence and legacy records without the required identities are refused. Old records remain readable; rollback does not guess missing bytes. Delete mutations remain unsupported. The target is bounded to 16 MiB, patch input to 2 MiB, and paths stay inside the trusted workspace. The session claim prevents competing operations in that session; external editors are not covered by a cross-process filesystem transaction.
- `POST /product/workspaces/{id}/files/ops` applies an operator file-browser operation (`create_file`, `create_dir`, `rename`, `delete`) outside any run — this is the authorized write path the inspector Files tab uses, not a bare filesystem bypass. Authorization is the same boundary a tool write crosses: the workspace root must satisfy `ensure_workspace_read_allowed` (revoked trust → 409 `project_trust_required`; restricted/unknown pass, matching the read side), `checked_op_path` applies the read-side lexical rules before any syscall (workspace-relative only, ≤4096 chars, no secret/sensitive component — `.env`, `.git`, `.rove`, key/cert paths are refused), and every write runs through `local_environment(...).filesystem()` — the `WorkspaceFileSystem` port whose `resolve_workspace_write_path` canonicalizes, rejects symlinked components and refuses paths outside the root. Recursive delete inherits the port's `MAX_DIRECTORY_MUTATION_ENTRIES` bound. The applied fact is recorded as a `workspace.file_op` `product_events` row (a bounded `{op, path, to_path?, mutations}` JSON summary — never contents), and the response returns the `ToolMutation`s in the same shape a run's `report.tool_mutations` uses. `rename` also refuses a `to_path` inside the source subtree, and `create_dir` materializes no implicit parents — a missing parent is not-found, not a surprise tree.
- Request bodies have a size cap; migration and attachment uploads have separate larger caps (`MAX_*_BODY_BYTES` in `apps/product-store/src/contracts.rs`).
- Time: RFC 3339 / ISO 8601, UTC.

## Response format

Experimental memory responses add `status`, `source_kind`, and optional `source_ref` metadata. The existing memory PUT explicitly confirms displayed content using `expected_updated_at`; candidates require a matching revision even when the body is unchanged. Source references preserve only validated `tool_call:<ULID>` identities. DELETE clears the topic into a tombstone; subsequent reads return not-found and catalogs omit it. Recreating its slug conflicts. These semantics affect new memory reads, not previously loaded run context. See `docs/memory-subsystem.md` for limits and remaining work.

`GET /product/memory/permissions?workspace_id=<id>` returns `{permissions: {revision, automatic_recall, tool_retrieval, model_proposals, session_retrieval}}` for an explicitly migrated SQLite workspace. `permissions: null` identifies unmanaged legacy Markdown storage; the read does not activate or upgrade storage. New stores and the explicit upgrade from schema version 1 start with all four purposes disabled. Ordinary access to an older, corrupt, missing-authority or unsupported database is refused rather than falling back to Markdown; use the CLI migration preview and explicit `memory migrate --apply` to upgrade a recognized older store.

`PUT` on the same route is an operator control and requires the complete set of three booleans plus `expected_revision` (0 through the maximum signed 64-bit integer). Unknown fields, malformed input and updates to unmanaged legacy storage return 400 `product_invalid_input`; unknown workspaces return 404. A stale revision or unusable storage returns 409 `product_memory_conflict` without changing grants. A changed set increments the revision and memory epoch together; a matching no-op changes neither. Model memory tools do not expose a permission-setting operation. Existing bearer authentication and workspace path resolution apply to both endpoints.

Schema version 3 adds `session_retrieval` disabled while preserving version-2 grants. PUT accepts optional `session_retrieval`; omission (or null) preserves the stored value so older operators do not overwrite this purpose.

Purpose grants are independent of topic confirmation and tool approvals. They gate future automatic recall, model `memory_search`/`read_memory`, `save_memory` proposals, and current-session `session_search`/`session_read` respectively; human topic CRUD remains available while all purposes are disabled. Revocation does not retract previously loaded context or conversation artifacts, and is not a sandbox around general filesystem, shell or HTTP tools. A failed or ambiguous update must be followed by a fresh GET before another CAS attempt; the Settings panel requires an explicit refresh instead of resubmitting automatically.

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

## Streaming (SSE)

- `GET /jobs/{job_id}/events`: replays persisted events first, then streams live events; replay still works after a server restart.
- `GET /product/events`: the product journal, capped at the latest 10000 lines. Resume with SSE `id:` + `Last-Event-ID`; no polling needed.
- Event payloads are the canonical `StreamEvent`, sanitized once more before sending. `JobStreamEvent.event` is typed `StreamEvent` in OpenAPI: every variant is a `oneOf` member discriminated by `type` (variants with flattened fields carry the discriminator inside `allOf`), and `crates/tests/event_contract.rs` pins the published kinds to `STREAM_EVENT_KINDS`.
- Clients declare `event_contract` in the request to select a transcript event contract version. Without it, the old contract applies and bytes are unchanged; the server never infers the contract from UA or other fields.

## Change process

1. Update types and utoipa annotations in `apps/api/src` (new fields need defaults and compatibility).
2. Update the backend implementation and add tests (`apps/api` unit tests, or `crates/tests/api.rs`).
3. Regenerate the frontend types and fix call sites: `cd apps/web && pnpm gen:api-types` rewrites `generated/api-types.ts` from the snapshot; `pnpm check:api-types` fails CI on drift. The `Product*` exports in `product/product-api-types.ts`, `settings/settings-platform-api-types.ts`, and `lib/rove-types.ts` are compile-time aliases of the generated schemas — add a mapping when a schema is new, never a second declaration. Runtime parsing stays only at untrusted boundaries (SSE frames, `localStorage`/migration imports, API error payloads) and for request-side validation the server would reject.
4. For event changes: the producer, persistence, SSE, Web consumers, and the contract test (`crates/tests/event_contract.rs`) all change together.
