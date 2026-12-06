# Task 57 Selective Adoption Plan

Status: All batches complete (1, 2, 3a, 3b, 4a, 4b, 5a, 5b).

## Baseline & Review Findings

Current `main` (`134d1ca`) already includes durable memory governance (`crates/state` schema v8, default-deny purpose grants, provenance, two-phase erasure, prompt-time withdrawal), Web skill review/publication/retirement (`apps/product-store/src/memory_procedures.rs`, `apps/api/src/product/procedures.rs`), `ProductStore` schema v27 (`apps/product-store/src/store/schema.rs`), and hardened loopback authentication.

The five Task 57 submissions in `coding_task_57` were built against an earlier baseline and overlap 32–37 files with `main`. Blindly overwriting `main` would revert memory and skill governance. Based on the verified review (`review/最终评语.md`, `res/_review/findings/aecium.md`, `res/_review/findings/bolide.md`):

- **`bolide`** is strongest on multi-workspace isolation, crash recovery, bounded extraction/parsing, and automated test depth (159 Web test files / 1,408 tests; Rust tests and `workspace_architecture` passing), but shipped with `references/` retained, `config.toml` profile fallback bugs (404 in Settings / 409 + stuck `running` state in auto-KB), a blocked canvas export preview, leaked subtask prompt headers in v2 comparison cells, and untranslated English labels.
- **`aecium`** is strongest on single-workspace UX polish, clean Chinese Wiki navigation, `wp_` stable-ID move reconciliation, and the isolated HTML canvas preview host (`apps/api/src/canvas_host.rs`), but binds `KnowledgeStore` to `--cwd` only, leaks the `--cwd` workspace's skills list into untrusted workspaces, and clips wide canvas comparison tables at default panel width.

## Adoption Sequence

### Batch 1 — Bounded CSV/TSV/JSON Table Preview (Done in `feature/task57-table-preview`)

- **Source**: Adapted from `bolide` (`apps/web/inspector/tabular-data.ts`, `InteractiveDataTable.tsx`, `FileViewerPane.tsx`, `RunInspector.tsx`, `use-work-panel.ts`).
- **Adjustments made**:
  - Normalized numeric comparison in `compareTabularValues` so equivalent values (`1`, `1.0`, `1e0`) compare consistently.
  - Separated ordinary file opening (`line = null`) from explicit line-targeted links (`line >= 1`) so CSV/TSV/tabular JSON open in table view by default while line links jump to source view.
  - Added single-pass JSON pre-parsing in `FileViewerPane`, source fallback for truncated non-array JSON configs, single `validation_error` alerting, full `en-US` / `zh-CN` copy, and token-aligned `product-v2.css` styling.
- **No backend, schema, or Cargo dependency changes.**

### Batch 2 — Bounded Document Extraction (`crates/tools-text` — Done in `feature/task57-doc-extract`)

- **Source**: `bolide`'s `crates/tools-text/src/document_extraction.rs` (pure-Rust, zero-IO extraction for Markdown, PlainText, SourceCode, JSON, CSV, TSV, HTML, and PDF with input/output byte bounds and explicit `corrupt_pdf` / `encrypted_pdf` / `no_extractable_text` error codes); DOCX/XLSX extraction can optionally be adapted later from `aecium` if needed.
- **Delivered**:
  - Added `crates/tools-text/src/document_extraction.rs` and re-exported its types/entry points from `crates/tools-text/src/lib.rs`.
  - Audited and documented `csv = "1.4.0"`, `html-escape = "0.3.1"`, and `pdf-extract = "0.12.1"` in `crates/tools-text/Cargo.toml` and `docs/decisions.md`.
  - Higher-level callers added in Batches 3–4 must keep filesystem reads inside the resolved workspace trust boundary and offload parsing off Tokio async worker threads.

### Batch 3 — Multi-Workspace Skills Workbench & Role Snapshots

- **Batch 3a (Done in `feature/task57-skills-core`)**: Ported `bolide`'s `crates/agents/src/skill.rs` (`SKILL.md` -> `ProcedureDocument` trust adapter and immutable `SkillRunSnapshot` with bounded resource projection).
- **Batch 3b Storage (Done in `feature/task57-product-store`)**: Landed `apps/product-store` migrations `028` and `030` (`WorkbenchControlStore`, `product_turn_workbench`, `product_skill_drafts`, `product_skill_states`, `product_skill_run_snapshots`, `product_skill_snapshot_loads`, `AgentRole.skill_refs`, `CreateProductMessageRequest.workbench`, `ProductErrorCode::ProductMessageIdempotencyConflict`) while preserving `memory_procedures`.
- **Batch 3b API, Tools & Trust (Done in `feature/task57-workbench-api`)**: Ported `bolide`'s `apps/api/src/product/{workbench_tools,skill_files,skills}.rs`, `.rove/skills` trust invalidation in `apps/bootstrap/src/project_trust.rs`, `build_engine_with_extra_tools`, `document_extraction` re-export in `crates/tools`, and session message workbench wiring while preserving `main`'s `memory_procedures`, `memory_permissions`, `approval_rules`, `checkpoints`, `hooks`, and auth controls.
- **Batch 3b Web (Done in `feature/task57-skills-web`)**: Adopted `bolide`'s multi-workspace Skills Web UI (`apps/web/settings/SkillsSettings.tsx`, `apps/web/chat/SkillAttachmentControl.tsx`, `apps/web/composer/Composer.tsx`, `apps/web/collaboration/{AgentRolesDialog,SubtaskTab}.tsx`, `apps/web/state/use-session-continuity.ts`), localized all user-facing strings across `zh-CN` / `en-US`, preserved `Settings -> Memory` (`MemoryProceduresSettings`) and `ApprovalRuleChoice`, and verified unit + Playwright suites.

### Batch 4 — Local Knowledge Base / Wiki & Background Agent Processing

- **Batch 4a (Done in `feature/task57-knowledge-store`)**: Ported `bolide`'s multi-workspace `crates/state/src/knowledge.rs` and `knowledge_store.rs` plus `StateIndex` migrations `007–009` (`workspace_knowledge_wiki`, `knowledge_pending_links`, `knowledge_watch_directories`) while keeping `main`'s runtime index queries and memory schema v8 intact.
- **Batch 4b API & Scheduler (Done in `feature/task57-workbench-api`)**: Ported `bolide`'s `apps/api/src/product/{knowledge,knowledge_scheduler,knowledge_tools,knowledge_watch}.rs`, wired scheduler startup and terminal reconciliation, fixed `PUT /product/preferences` (`config.toml` profile upsert instead of `404`), fixed `product_session_execution_config` (`config.toml` `default_profile` fallback with `CAP_PROVIDER_CREDENTIALS` trust gate instead of `409`), and hooked `reconcile_knowledge_for_abandoned_session` into follow-up abandonment so KB jobs never stay stuck in `status: "running"`.
- **Batch 4b Web (Done in `feature/task57-knowledge-web`)**: Ported `KnowledgeSettings.tsx`, `knowledge-settings-model.ts`, `ProjectTrustSettings.tsx` `selectionTouched` fix, `WikiPagePane.tsx`, `KnowledgeSourcePane.tsx`, `RichText` `rove:(wiki|source)/...` citation handling, `work-panel-tabs` / `RunInspector` resource tabs, full `zh-CN` / `en-US` copy, and fixed mixed English labels plus long-path right-edge clipping in `.knowledge-settings-source`.

### Batch 5 — Interactive Canvas & Diagram Preview

- **Batch 5a (Done in `feature/task57-diagram-preview`)**: Ported `bolide`'s sandboxed Mermaid/SVG diagram preview (`apps/web/inspector/diagram-preview.ts`, `DiagramPreview.tsx`) into `FileViewerPane.tsx` with `en-US` / `zh-CN` localization, token-aligned `product-v2.css` styling, and unit + production Playwright coverage.
- **Batch 5b Storage (Done in `feature/task57-product-store`)**: Ported `apps/product-store` migration `029` (`CanvasStore`, `product_canvases`, `product_canvas_versions`, `render_canvas_html`).
- **Batch 5b API (Done in `feature/task57-workbench-api`)**: Ported `bolide`'s `apps/api/src/product/canvases.rs`, collaboration `"canvas"` capability mapping, and canvas tool injection into `assemble_job_engine`.
- **Batch 5b Web (Done in `feature/task57-canvas-web`)**: Ported `bolide`'s `apps/web/canvas/*` (`canvas-utils`, `CanvasChart`, `CanvasPane`), `CanvasHostPane`, `CanvasIndexPane`, work-panel `canvases` / `canvas` tabs, internal `rove:canvas/...` citation routing, and `--cp-chart-1..4` + `.canvas-*` styles; localized all UI copy across `zh-CN` / `en-US`; fixed blocked `Preview export` by synchronously pre-opening the popup before async export/preview calls and falling back to an in-panel preview tab; fixed comparison cell leaked subtask headers via `sanitizeCanvasComparisonCell`; ensured bounded horizontal scroll for wide tables; and strengthened `canvas_create` / `canvas_update` tool descriptions to enforce atomic cross-block consistency on revisions.

## Cross-Cutting Guardrails

- Never import `references/` or external fixture directories into the repository.
- Keep `rove-models <- ... <- rove-api` one-way dependency boundaries intact (`cargo test -p rove-integration-tests --test it workspace_architecture`).
- Regenerate `apps/api/openapi.json` via `ROVE_UPDATE_OPENAPI=1` after any API route/schema changes.
- Preserve `main`'s loopback Host/Origin checks, API token auth, and memory governance invariants across all new endpoints and UI surfaces.
