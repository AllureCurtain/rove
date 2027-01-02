# TODO

Updated: 2027-01-02

## Design discussion

- [x] [Core Agent runtime redesign](docs/plans/agent-engine-optimization.md) — Completed 6-round source-verified design, independent second-pass architecture audit (10 source/protocol gaps closed), and multi-architecture synthesis across Claude Code, Pi, PI-Desktop, and Codex-rs.
  - [x] Round 1: Shared two-tier loop, Plan Mode hosted-draft/capability/provider boundaries, tool-approval rejection feedback & mid-turn input boundaries.
  - [x] Round 2: [Context management, CJK calibration, retained-tail compaction & multi-provider Prompt Cache](docs/plans/agent-engine-optimization.md#上下文管理压缩与-prompt-cache).
  - [x] Round 3: [Class-bounded tool concurrency, `ToolCallSkipped` pairing, nested `AGENTS.md` read fast-path & dual-mode `FileReadState` (`edit_file` + `apply_patch`)](docs/plans/agent-engine-optimization.md#工具调用与文件编辑).
  - [x] Round 4: [Convergence, `MaxTokens` truncated-tool guard & completion checks](docs/plans/agent-engine-optimization.md#结束与交付).
  - [x] Round 5: [`max_steps` vs `max_model_turns` full-chain decoupling, crate-clean `SharedRunBudget` & subagent delegation](docs/plans/agent-engine-optimization.md#预算与子任务).
  - [x] Round 6: [`TraceFence` write barrier, `compacted_through_seq` & `observed_files` recovery, additive contracts & 5-phase migration](docs/plans/agent-engine-optimization.md#中断与恢复).

## Core Engine implementation

- [x] Phase 1. Independent plan-step and model-turn limits, cumulative wall-time cancellation, durable tool dispatch, normalized model requests and usage, and V1/V2 benchmark resume aggregation. See the [implementation record](docs/plans/agent-engine-optimization.md#phase-1-实施记录).
- [x] Phase 1 follow-up. V1/V2 stop on failed checkpoint restoration, flag sequence gaps and unlinked prior usage, and ignore torn writes beyond the resume cutoff. [Regression coverage](docs/development.md#engine-foundation-regression) includes both benchmark runners.
- [x] Phase 2 provider routing. Carry a session anchor through direct, planned, delegated and compaction calls. Cover cache controls and opt-in gateway affinity with local protocol fixtures.
- [x] Phase 2. Stabilize context prefixes, calibrate context pressure, retain recent transactions and improve tool dispatch and file observations.
- [x] Phase 3. Share run budgets, enforce convergence and record delivery evidence.
- [x] Phase 4. Integrate interactive Plan Mode and recover pending reviews.
- [x] Phase 5. Default new runs across CLI, API, Web, Desktop, and GPUI to the shared React loop (80 model turns), add `[runtime.execution].strategy` (`react` default, `plan_react` opt-in), keep saved in-flight policies on resume, guard legacy `plan_loop` gates to `Ask`, and bound/redact plan review feedback at the API boundary.

## Remaining verification

- [ ] **GPUI Desktop** — Verify physical-window rendering, system IME composition and OS lifecycle on macOS, Windows and Linux. File browsing, diffs, Canvas and settings remain in the [migration plan](docs/plans/gpui-refactor-design.md).
- [ ] **Real-provider durable collaboration and memory quality**: the configured DeepSeek task timed out after 35 seconds on 2026-12-04. Deterministic Engine/Fake fixtures pass, but real-model quality, latency and monetary savings remain unverified. See `evidence/pilot/2026-12-04-memory-completion/VALIDATION.md`.
- [ ] **Installed Desktop acceptance on Windows and Linux**: run the installation, onboarding, approval, restart, second-instance and uninstall matrix in `docs/desktop-plan.md`. Native Windows filesystem contracts and three-OS package builds pass; they do not establish installed application behavior. macOS arm64 installed acceptance passed on 2026-11-14.
- [ ] **Signed release and clean-machine validation**: macOS signing/notarization, Windows signing, a formal release channel and clean-machine package validation require the corresponding certificates and machines.
- [ ] **Windows ConPTY real-use automation**: remains an external environment gate.
- [ ] **GPUI G0/G1 and conversation probe**: repeat the six paired Markdown trials after block completion changes, review browser recovery results and verify real OS input before migrating product screens. See the [local P0 review](evidence/pilot/2026-12-15-gpui-p0/VALIDATION.md).

## Completed reliability work

The 2026-12-03 repository audit follow-up is implemented and integrated on 2026-12-04. Its external verification limits are listed above. The closure record is `evidence/pilot/2026-12-04-reliability-completion/VALIDATION.md`.

- [x] Offline Fake execution without real-provider credential resolution (#149).
- [x] Loopback Host/Origin authority, default local authentication, expiring/revocable browser/SSE sessions, workspace authority and Next proxy normalization (#155, #165, #172).
- [x] Redacted durable artifacts, checked terminal completion and canonical CLI JSONL/exit codes (#156–157).
- [x] Provider credential trust continuity and native shell environment/write/process boundaries (#158–159).
- [x] Verified historical forks, pending-input cancellation and deterministic direct-agent execution (#160–162).
- [x] Production browser and hosted offline-Fake CI, trusted command hooks and aggregate delegated tool budgets (#163–166).
- [x] Bounded MCP schema validation and official filesystem/memory interoperability (#167). Sampling and remote OAuth remain separate follow-ups.
- [x] Bounded multi-file `apply_patch`, policy-controlled `web_fetch`, persistent scoped operator approvals and durable whole-turn rollback (#168–171). Independent reviews, negative contracts and native Windows boundary checks are recorded in their respective `evidence/pilot/2026-12-04-*` directories.
- [x] Attachment continuity during terminal refresh and the final transcript correction after a stalled browser frame (#173, #175–176). New user gestures still take control immediately; accessibility scans wait for route metadata. Deliberate sidebar selection focuses the title only after the drawer close commits.
- [x] Integrate all 13 experimental memory stages with schema v8, independent default-off grants, evidence/provenance, complete-fleet erasure, exact-content prompt withdrawal, and Web skill review/publication/retirement (#174; replaces drafts #141–148 and #150–154). Canonical history and operator-edited files remain authoritative.
- [x] Hosted API acceptance waits for the confirmed preference write before reload, then verifies the saved theme (#177).
- [x] Reconcile README, system overview, architecture, API, memory, desktop and task documentation against the implemented source and verified results.

## Follow-ups outside the completed audit scope

- [Shared task workspace UX](docs/plans/task-workspace-ux.md) follow-ups cover settings link compatibility, model and trust scope, and schedule and delivery return paths (P2), then notification activation, installed Desktop and real-terminal acceptance (P3).
- MCP sampling and remote OAuth: not enabled by schema compatibility; require their own design and interoperability work.
- [x] ACP editor integration (#117): implemented via `rove acp` (ACP v1 JSON-RPC 2.0 over stdio reusing Engine, StateStore, RunArtifactRecorder, and bidirectional `session/request_permission` tool/plan approvals, with docs and duplex contract tests).
- Stranded-queue recovery: explicit consent remains the design recorded in #89. Consider a directory-level recover-all shortcut only if real use demonstrates friction; automatic confirmation stays off.

## Known local-machine details

- On macOS, use canonical `TMPDIR=/private/tmp` for SQLite no-follow guard tests. Divergent worktree builds need separate Cargo target directories to avoid stale cross-checkout artifacts.
- Preserve generated per-OS desktop schemas as untracked files; do not use `git add -A`.
- Pinned Playwright Chromium headless shell 1223 is installed locally. Production browser and hosted API tests use the pinned build.
- A Windows Defender exclusion needs administrator rights. The old Git Bash `link.exe`/Visual Studio registration issue was repaired on 2026-10-01; `scripts/fix-vs-registration.ps1` records the repair.

## Recently completed

Keep only the last 10 entries; detailed historical evidence remains under `evidence/` and in Git.

- 2027-01-02 Added ACP v1 stdio server (`rove acp`, closes #117), operator-controlled external ACP v1 client (`delegate_external_acp`), pure-Rust multi-language `code_outline`, shell-free `workspace_diagnostics` (Rust/TS/Python), `web_search` and opt-in safe redirects/readable extraction on `web_fetch`, and opt-in `prompt_cache_key` routing on `OpenAiCompletionsProtocol` (zero new dependencies).
- 2027-01-02 Added pure-Rust document extraction (`read_document` for `.docx`/`.xlsx`/`.ipynb` via already-locked `zip 3.0.0`), transient multimodal `model_media` projection with `view_image` (PNG/JPEG/WebP/GIF) across Anthropic/OpenAI/Responses/Ollama, built-in `task.agent` roles (`explorer`/`architect`/`coder`/`verifier`), and 6 shell-free hardened Git tools (`git_status`, `git_diff`, `git_log`, `git_stage`, `git_commit`, `git_branch`).
- 2027-01-02 Hardened native `.git`/`.rove` write protection (`resolve_local_write_path`), unblocked the production shell sandbox (targeted `.git`/`.rove` link and hardlink checks compatible with `pnpm`/`uv` and >100k-entry workspaces, per-command isolated writable `TMPDIR`, safe toolchain env allowlist, bounded `timeout_ms` schema, async CLI approval stdin), aligned `FsReadTool` and disabled `web_fetch` descriptions, added `ContainerExecutionEnvironment` (`ROVE_CONTAINER_ID`) and `ROVE_EXECUTION_STRATEGY`, and ported the 10-case `benchmarks/security-redteam` V2 suite and `benchmarks/swebench` harness.
- 2027-01-02 Completed Phases 1–5 of the [Core Agent runtime redesign](docs/plans/agent-engine-optimization.md): decoupled `max_steps`/`max_model_turns`, `TraceFence`, normalized `ModelTurnRequest`/usage, append-only prefix-stable context with CJK calibration and retained-tail compaction, graded tool dispatch with `ToolCallSkipped`/`FileReadState`, shared budgets/convergence/`RunEvidenceLedger`, interactive shared-loop Plan Mode across CLI/TUI/API/Web/GPUI, and default switch of new runs to the shared React loop while retaining explicit `plan_react` and persisted resume routing.
- 2026-12-28 Added token usage and p50/p95 latency to V2 coding benchmark reports.
- 2026-12-28 Recorded cached prompt tokens in Chat Completions usage, with regression coverage for nested and flat provider responses.
- 2026-12-28 Fixed the Windows Desktop build by matching the Knowledge API file-open observer signature across platforms.
- 2026-12-28 Added the [native GPUI conversation preview](docs/development.md#gpui-native-conversation-client). Verified embedded API startup and restart, concurrent queue receipts, approvals, Chinese attachments, cancellation and headless window interaction with Fake. The WebGL2 and WebGPU probes passed the browser recovery and conversation checks. Follow-up tests verify idle sessions receive approvals for externally started runs, composer actions wait during navigation, and attachment upload rejects links and special files.
- 2026-12-26 Added task status filters and read-only turn change receipts (P1). Search includes matching pinned sessions. Batch selection drops filtered-out sessions. The combined P0/P1 build passed 1,495 Web unit tests and 269 production browser tests. The 8 browser skips passed separately with the real API and Fake provider, including the optional workbench smoke. All 8 accessibility checks passed in three consecutive runs.
- 2026-12-26 Implemented shared Web and Desktop task controls (P0). The decision panel owns pending approvals and questions, and Stop preserves pending-send attachments and any newer draft. Production browser regression passed 265 tests with 8 skipped, and hosted real-API acceptance with Fake passed 7 tests with 1 optional smoke skipped.
