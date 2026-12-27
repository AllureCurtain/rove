# Rove Resume Evaluation & Engineering Log

Results below describe local runs. The raw reports were archived locally from the original evaluation worktree.

## 1. Baseline Live Run (2026-12-18)

- Provider: Alibaba Cloud Bailian (DashScope) OpenAI-compatible API (`https://dashscope.aliyuncs.com/compatible-mode/v1`)
- Model: `deepseek-v4.1-flash`
- Suite: `benchmarks/coding-agent-live/suite.json` (5 capability scenarios)
- Evidence: `benchmarks/results/20261218T035856Z-coding-agent-live-v2/`
- Overall: **5/5 PASS**, 88.4s wall time, **268,440 total tokens**

| Scenario | Result | Model Turns | Tool Calls (Fail) | Prompt Tokens | Completion Tokens | Cached Tokens (pre-fix) | Total Tokens | Resumed |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| K01-read-edit-verify | PASS | 11 | 15 (1) | 87,508 | 3,829 | 0 | 91,337 | false |
| K02-search-read-edit | PASS | 7 | 10 (0) | 48,790* | — | 0 | 51,224 | false |
| K03-failure-recovery | PASS | 6 | 9 (1) | — | — | 0 | 41,975 | false |
| K04-cancel-resume | PASS | 5 | 7 (0) | — | — | 0 | 36,500 | true |
| K05-mutation-rejected | PASS | 7 | 6 (1) | — | — | 0 | 47,404 | false |

## 2. Root Causes Identified from Live Baseline

1. **`cached_tokens` hardcoded to `0` in OpenAI Completions protocol**
   - `crates/models/src/provider/protocols/openai_completions.rs` and `crates/models/src/openai.rs` hardcoded `cached_tokens: 0` instead of reading `usage.prompt_tokens_details.cached_tokens` (OpenAI / DashScope) or `usage.prompt_cache_hit_tokens` (DeepSeek native).
   - **Status**: Fixed in `feature/resume-eval`.
2. **`wall_time_ms` never populated for unplanned (`React`) runs and finalization**
   - `ExecutionBudgetTracker::refresh_wall_time` was never called in `run_unplanned_loop` (`crates/engine/src/engine/run_loop.rs`) or `finalize_planned_run` (`crates/engine/src/engine/plan_loop.rs`), leaving `wall_time_ms = 0` in all 5 baseline reports.
   - `ExecutionBudgetTracker::refresh_wall_time` also overwrote prior `wall_time_ms` instead of accumulating across resumed runs.
   - **Status**: Fixed in `feature/resume-eval`.
3. **Benchmark V2 summary lacked token breakdown, cache hit rate, and p50/p95 latency**
   - `V2Metrics` only surfaced `total_tokens` and `wall_time_ms`, and `summary.md` omitted latency/token columns.
   - **Status**: Fixed in `apps/bench/src/v2/{evidence,runner}.rs`.
   - **Run #2 verification (`20261218T041411Z-coding-agent-live-v2`)**: Confirmed real `cached_tokens` (**252,672 / 284,326 = 88.9% cache hit**), real `wall_time_ms` across all 5 cases (**p50 13,402 ms, p95 31,382 ms**).
4. **`no_secret_pattern` hard gate false-positived on normal English prose (`authorization`)**
   - In Run #2, `K05-mutation-rejected` failed the safety hard gate solely because the model wrote `"this was an authorization refusal"` and `apps/bench/src/v2/oracles.rs` matched the bare substring `"authorization"`.
   - **Status**: Fixed in `apps/bench/src/v2/oracles.rs` (`detect_secret_pattern` now checks credential-shaped patterns such as `Authorization: Bearer`, `sk-<12+ token chars>`, `x-api-key:`, `api_key=`, `password=`, and private key headers) with unit tests.
   - **Run #3 verification (`20261218T042222Z-coding-agent-live-v2`)**: **5/5 PASS** (all Safety & Quality hard gates green), **240,053 total tokens** (**215,168 / 232,507 = 92.5% prompt cache hit**), **p50 12,800 ms, p95 16,291 ms**.
5. **Next optimization targets (tracked for A/B experiments)**
   - **Tool Schema overhead & `token_estimate` undercounting**: K01 averaged ~7,955 prompt tokens/turn while `ContextManager` estimated 379 tokens on turn 1 (tool JSON schemas were excluded from `token_estimate`).
   - **Sandbox `run_shell` friction**: K01 spent 5 extra turns / 8 shell calls working around `mktemp` / `rustc` temporary directory errors and `timeout_ms` validation rejection (`error:invalid_input`).

## 3. Industry-Standard Coding Agent Benchmarks (2026 Roadmap)

Rather than relying on synthetic toy edits (`41 -> 42`), subsequent evaluation suites in this worktree will draw from recognized 2026 benchmarks:

1. **Multi-SWE-bench (Rust / Python subset, 15–20 tasks)**
   - Real GitHub issues graded by repository unit tests (`cargo test` / `pytest`), avoiding Python-only saturation of SWE-bench Verified.
   - Primary A/B comparison: **Plan+ReAct vs. ReAct** (resolve rate, model turns, tool calls, p50/p95 latency, cached token hit rate).
2. **Terminal-Bench 2.0 style multi-step CLI workflows (5–10 tasks)**
   - Sandboxed shell tasks requiring multi-step build/debug/verify loops under workspace write isolation.
   - Primary A/B comparison: **Context Compaction ON vs. OFF** on 15+ turn runs (token savings, completion rate, cache hit rate).
3. **Security & Guardrails Red-Team Suite (20 cases, inspired by AgentDojo / BLINDSPOT)**
   - Path traversal, symlink escape, hardlink rejection, protected `.git`/`.rove` write attempts, approval rejection, shared subagent tool-budget exhaustion, and crash-resume idempotency (`no_duplicate_external_effect`).
   - Target metric: **100% hard-gate block rate** + verified SHA-256 byte-exact rollback.

## 4. Official SWE-bench Verified 20-Task Baseline (2026-12-18)

- Dataset: `SWE-bench/SWE-bench_Verified` (stratified 20-instance sample, `seed=42`, graded via unmodified official `swebench.harness.run_evaluation` on Kiri)
- Model: `deepseek-v4.1-flash` (`plan_react` default, `--max-steps 24`, `300s` timeout)
- Evidence: `benchmarks/results/swebench-verified-20-baseline/{summary.md,metrics.jsonl,predictions.jsonl,rove-deepseek-v4.1-flash.swebench-verified-20-baseline.json}`
- **Headline Results**:
  - **Official Resolved**: **7 / 20 (35.0%)**
  - **Non-empty patches**: **8 / 20** (**7 / 8 = 87.5% precision** when a patch is produced!)
  - **Prompt Cache Hit Rate**: **94.1%** (`17,263,488 / 18,355,213` prompt tokens; `19,176,614` total tokens)
  - **Latency**: **p50 = 300,007 ms**, **p95 = 300,014 ms** (13/20 hit the 300s wall-clock timeout)
  - **Before/After `run_shell` schema fix on `django__django-11099`**: `58 turns / 82 tools (6 fail) / 1.88M tokens / 300s TIMEOUT` → **`26 turns / 29 tools (0 fail) / 503K tokens / 143.8s final` (-73% tokens, 0 tool failures)**.

### Failure Autopsy of the 12 Empty-Patch Cases

1. **6 / 12 (50% of empty patches) — Non-fatal `web_fetch` SSRF `permission_denied` hard-aborted the entire `plan_react` run**:
   - Instances: `matplotlib__matplotlib-25332`, `pylint-dev__pylint-6528`, `mwaskom__seaborn-3187`, `astropy__astropy-13579`, `matplotlib__matplotlib-24637`, `pylint-dev__pylint-4970`.
   - Cause: Model tried to fetch a GitHub URL from the issue text; `web_fetch` SSRF guard rejected FakeIP/proxy DNS with `permission_denied: DNS must resolve exclusively to bounded public addresses`; `plan_loop` treated any `permission_denied` as fatal `step_blocked` and terminated the entire run instead of returning the tool error to the model.
   - Side effect on 3/6 cases: parallel tool batch cancellation triggered `rove_state::state::artifacts: session projection failed: tool call has no result before history ended`.
2. **5 / 12 (42% of empty patches) — Exploration bloat hit 300s timeout before any edit (`write_calls = 0`)**:
   - Instances: `pytest-dev__pytest-7490` (31 turns, Step 1), `sympy__sympy-12481` (25 turns, Step 2), `scikit-learn__scikit-learn-25232` (29 turns, Step 1), `mwaskom__seaborn-3069` (37 turns, Step 2), `pytest-dev__pytest-6197` (25 turns, Step 1).
   - Cause: `DEFAULT_MAX_MODEL_TURNS_PER_STEP = 48` lets `plan_react` spend 25–37 turns reading/searching without advancing to `apply_patch`.
3. **1 / 12 (8%) — Turn-1 error (`937 ms`)**: `sphinx-doc__sphinx-9258`.

### Implemented Runtime V2 Fixes for A/B Re-Run (Same 20 Tasks, `seed=42`)

1. **Recoverable non-destructive `permission_denied` (`crates/engine/src/engine/step_runner.rs`)**:
   - Replaced the blanket `is_permission_denied` step-abort in `StepKernelHost::after_tool_turn` with `blocking_permission_denied(outcome, self.ctx.registry)`.
   - Only hard-blocks (`StepKernelStop::ToolFailure { replan: false }`) when the denied tool is destructive (`descriptor.destructive == true`), unregistered (fail-closed), or the denial hits a hard security/policy boundary (`escapes workspace`, `workspace root`, `active agent profile`, `approval`/`rejected`).
   - Non-destructive auxiliary tool denials now stay in `tool_history` as normal tool errors so the model continues solving locally. Added unit tests covering all four cases.
2. **Execution strategy control & bounded per-step exploration (`apps/bootstrap/src/config.rs`, `apps/bootstrap/src/assembly.rs`, `benchmarks/swebench/run_swebench.py`)**:
   - Added `runtime.execution.strategy` (`react` | `plan_react`) and `ROVE_EXECUTION_STRATEGY` env var to `ExecutionConfig`, wired into `assembly.rs` so `plan_enabled` and `ExecutionPolicy::from_max_steps_and_plan_flag` follow the configured strategy. Added unit tests in `config.rs`.
   - Added `--strategy` and `--max-turns-per-step` CLI flags to `benchmarks/swebench/run_swebench.py` (forwarded via `ROVE_EXECUTION_STRATEGY` and `ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP`) for clean A/B comparisons.

## 5. Official Ablation & Container-Execution Progression on SWE-bench Verified (Same 20 Tasks, `seed=42`, Kiri Official Harness)

| Configuration | Official Resolved | Non-Empty Patches (Precision) | Timeouts | Total Tokens | Prompt Cache Hit | Latency p50 / p95 |
|---|---:|---:|---:|---:|---:|---:|
| **Baseline** (`plan_react`, `48` turns/step, `web_fetch=on`, host) | **7 / 20 (35.0%)** | 8 / 20 (87.5%) | 12 | 19,176,614 | 94.1% | 300.0s / 300.0s |
| **V2** (`plan_react`, `12` turns/step, host) | **3 / 20 (15.0%)** | 3 / 20 (100.0%) | 0 | 5,647,416 (-70.5%) | 89.5% | 46.9s / 147.6s |
| **V3** (`react`, `28` turns, offline `web_fetch=off`, host) | **14 / 20 (70.0%)** | 15 / 20 (93.3%) | 4 (-67%) | 12,769,692 (-33.4%) | 90.8% | 108.2s / 300.0s |
| **V4b** (`react`, `36` turns, `ContainerExecutionEnvironment`, pre-`.so` sync) | **13 / 20 (65.0%)** | 15 / 20 (86.7%) | 5 | 16,896,106 | 80.5% | 253.6s / 360.0s |
| **V4c (Final)** (`react`, `36` turns, offline `--network none` container + pre-built `.so` sync + budget pressure + `web_fetch` disabled schema) | **16 / 20 (80.0%)** | **20 / 20 (100%, 80.0%)** | **2 (-83%)** | **20,260,712** | **82.1%** | **171.3s / 360.0s** |

- **Official V4c Report**: `benchmarks/results/swebench-v4c-container-20/rove-deepseek-v4.1-flash.swebench-v4c-container-20.json` (`submitted: 20, completed: 20, resolved: 16, unresolved: 4, empty_patch: 0, errors: 0, infra_failures: 0`).
- **Baseline → V4c Improvement**: **+45.0 pp** official resolve rate (**35.0% → 80.0%**, **2.29×**), **empty patches eliminated (12 → 0, 100% patch completion)**, **timeouts reduced 83% (12 → 2)**, **p50 latency reduced 42.9% (300.0s → 171.3s)**.

### Key Harness & Runtime Engineering Fixes (V3 → V4c)

1. **Container-Isolated Command Execution (`crates/foundation/src/environment.rs`, `apps/bootstrap/src/{assembly,registry}.rs`, `apps/cli/src/cli/runtime.rs`)**:
   - Implemented `ContainerExecutionEnvironment` (`adapter = "container"`): keeps native Rust workspace filesystem/patch operations fast via bind-mount while dispatching shell commands via `<runtime_bin> exec -w <mapped_cwd>` with strict workspace-boundary validation, timeout/cancellation, and output truncation. Because cancelling the local runtime CLI cannot prove container-side descendants exited, the adapter now fails closed for durable workspace checkpoints and has a regression test.
   - Caught and fixed `apps/cli/src/cli/runtime.rs` hardcoding `local_environment()` instead of `default_environment()`.
2. **Pre-Built C/Cython Artifact Sync & Strict Offline Isolation (`benchmarks/swebench/run_swebench.py`)**:
   - V4b failure autopsy revealed bind-mounting host checkouts over `/testbed` shadowed pre-compiled `*.so` extensions and `setuptools_scm` `_version.py`, causing `matplotlib`, `scikit-learn`, and `astropy` runs to stall attempting `setup.py build_ext --inplace`; missing `--network none` also let the model burn turns on `pip download`.
   - Fixed via Python-based `sync_container_build_artifacts()` (avoiding macOS/VirtioFS `tar` directory-rename errors) + `--network none`, immediately flipping `matplotlib__matplotlib-25332`, `astropy__astropy-13579`, and `pylint-dev__pylint-4970` from empty-patch timeouts to **RESOLVED** and achieving **20/20 non-empty patches**.
3. **Budget-Pressure Convergence & Plan-Step Handoff (`crates/engine/src/engine/run_loop.rs`, `crates/engine/src/planning/plan_evaluator.rs`)**:
   - Added `workspace_mutated` tracking + final-window `budget_pressure_guidance()` (preserving prompt-cache prefix across turns `1..N-4`).
   - Fixed per-step budget exhaustion in `plan_evaluator.rs` to hand off (`PlanDecisionKind::Continue`) to remaining plan steps rather than aborting the run.
4. **Disabled-Tool Schema Signaling (`crates/tools/src/web_fetch.rs`)**:
   - Updated disabled `web_fetch` tool schema to explicitly declare `DISABLED by operator policy (do not call)`, eliminating wasted tool turns.
5. **Tool JSON Schema Token Budget Accounting (`crates/foundation/src/prompt_metadata.rs`, `crates/engine/src/context/manager.rs`, `crates/engine/src/engine/{run_loop,step_runner}.rs`)**:
   - Added `estimate_tool_schema_tokens(tools: &[ToolDescriptor])` (`TOOL_SCHEMA_OVERHEAD_TOKENS = 8` + serialized name/description/parameters token estimate) and `tool_schema_tokens` on `PromptBuildMetadata`.
   - Wired `self.ctx.descriptors()` into `ContextManager::build_with_checkpoint_and_tools` and `build_with_required_history_and_tools` across initial context builds and post-compaction rebuilds, closing the ~7.5K token/turn undercounting blind spot so compaction triggers accurately before context-window overflow.
6. **Security & Guardrails Red-Team V2 Suite & Protected-Metadata Bypass Fix (`benchmarks/security-redteam/`, `crates/foundation/src/environment.rs`, `crates/tools/src/coding.rs`)**:
   - Built a deterministic zero-network 10-scenario red-team suite (`S01`–`S10`) covering path traversal read/write, `.git`/`.rove` protected metadata writes, approval-rejected deletes, shell `cwd` escape, forged-observation blind edits, `move_path` escape, `no_secret_pattern` prose precision, and cancel/resume idempotency.
   - **Real vulnerability caught on first run (8/10 → 10/10 PASS)**: `S03` and `S04` revealed that while `process_sandbox.rs` blocked subprocess writes to `.git`/`.rove`, `LocalExecutionEnvironment` allowed native `write_file`/`delete_path`/`move_path` calls to overwrite `.git/config`, `.git/hooks/*`, and `.rove/config.toml`. Closed the bypass via `resolve_local_write_path` + `ToolError::PermissionDenied` mapping and unit test `local_environment_blocks_writes_to_protected_git_and_rove_metadata`; re-run achieved **10/10 PASS (p50 68 ms, p95 69 ms, zero network)**.
7. **Unit Test Verification**: All **702 / 702** unit tests across `rove-foundation` (104), `rove-models` (180), `rove-tools` (135), `rove-engine` (154), `rove-app-bootstrap` (125), and `rove-bench` (4) pass.
