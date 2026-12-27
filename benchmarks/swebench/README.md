# SWE-bench Verified Runner for Rove

Runs `rove exec --json` against official `SWE-bench/SWE-bench_Verified` instances, records runtime telemetry (turns, tool calls, prompt/cached tokens, latency), and produces standard `predictions.jsonl` for grading with the unmodified official SWE-bench Docker harness via Kiri.

## 1. Prerequisites

```bash
python3 -m venv .venv-swebench
source .venv-swebench/bin/activate
pip install -U datasets swebench
```

Build the release `rove` binary once:

```bash
cargo build --release -p rove-cli
```

## 2. One-Task Kiri Harness Smoke Check (Gold Patch)

Verify Kiri can pull and grade an official SWE-bench Verified container before spending model tokens:

```bash
export DOCKER_HOST="unix://$HOME/.kiri/run/docker.sock"
python -m swebench.harness.run_evaluation \
  --dataset_name SWE-bench/SWE-bench_Verified \
  --predictions_path gold \
  --instance_ids django__django-11099 \
  --max_workers 1 \
  --run_id kiri-gold-smoke
```

## 3. One-Task Live Rove Smoke Run

```bash
set -a && source .env && set +a
python benchmarks/swebench/run_swebench.py \
  --instance-ids django__django-11099 \
  --max-steps 24 \
  --output-dir benchmarks/results/swebench-smoke-1
```

Then grade the generated `predictions.jsonl` with the official harness:

```bash
export DOCKER_HOST="unix://$HOME/.kiri/run/docker.sock"
python -m swebench.harness.run_evaluation \
  --dataset_name SWE-bench/SWE-bench_Verified \
  --predictions_path benchmarks/results/swebench-smoke-1/predictions.jsonl \
  --max_workers 1 \
  --run_id swebench-smoke-1
```

## 4. Reproducible 20-Task Stratified Evaluation (`seed=42`)

Recommended offline container-isolated configuration (`react` strategy, `web_fetch` disabled, `--use-container` executing `run_shell` inside each instance's offline SWE-bench Docker container with pre-built C/Cython extensions synced from `/testbed`):

```bash
set -a && source .env && set +a
export DOCKER_HOST="unix://$HOME/.kiri/run/docker.sock"
python benchmarks/swebench/run_swebench.py \
  --limit 20 \
  --seed 42 \
  --max-steps 36 \
  --timeout-sec 360 \
  --strategy react \
  --use-container \
  --output-dir benchmarks/results/swebench-v4c-container-20
```

Use `--resume` with the same `--output-dir` to continue after an interruption without re-running completed instances. You can also pass `--strategy plan_react` and `--max-turns-per-step <N>` for execution-strategy ablations.

Grade the generated predictions with `--max_workers 1` (recommended on Kiri to avoid concurrent multi-GB image-pull timeouts), then merge the official report JSON into `summary.md`:

```bash
export DOCKER_HOST="unix://$HOME/.kiri/run/docker.sock"
python -m swebench.harness.run_evaluation \
  --dataset_name SWE-bench/SWE-bench_Verified \
  --predictions_path benchmarks/results/swebench-v4c-container-20/predictions.jsonl \
  --max_workers 1 \
  --run_id swebench-v4c-container-20

mv rove-deepseek-v4.1-flash.swebench-v4c-container-20.json benchmarks/results/swebench-v4c-container-20/
python benchmarks/swebench/run_swebench.py \
  --output-dir benchmarks/results/swebench-v4c-container-20 \
  --merge-eval benchmarks/results/swebench-v4c-container-20/rove-deepseek-v4.1-flash.swebench-v4c-container-20.json
```

## 5. Verified Progression on SWE-bench Verified (`deepseek-v4.1-flash`, 20-Task Stratified `seed=42`)

All runs graded with unmodified official `swebench.harness.run_evaluation` via Kiri (`0` harness errors on all runs):

| Run | Strategy / Harness Config | Official Resolved | Non-Empty Patches (Precision) | Timeouts | Total Tokens | Cache Hit | Latency p50 / p95 |
|---|---|---:|---:|---:|---:|---:|---:|
| Baseline | `plan_react` (`48` turns/step, `web_fetch=on`, host) | **7 / 20 (35.0%)** | 8 / 20 (87.5%) | 12 | 19,176,614 | 94.1% | 300.0s / 300.0s |
| V2 | `plan_react` (`12` turns/step, host) | **3 / 20 (15.0%)** | 3 / 20 (100.0%) | 0 | 5,647,416 (-70.5%) | 89.5% | 46.9s / 147.6s |
| V3 | `react` (`28` turns, offline `web_fetch=off`, host) | **14 / 20 (70.0%)** | 15 / 20 (93.3%) | 4 (-67%) | 12,769,692 (-33.4%) | 90.8% | 108.2s / 300.0s |
| V4b | `react` (`36` turns, `ContainerExecutionEnvironment`, pre-`.so` sync) | **13 / 20 (65.0%)** | 15 / 20 (86.7%) | 5 | 16,896,106 | 80.5% | 253.6s / 360.0s |
| **V4c** | **`react` (`36` turns, offline `--network none` container + pre-built `.so` sync + budget pressure + `web_fetch` disabled schema)** | **16 / 20 (80.0%)** | **20 / 20 (100%, 80.0%)** | **2 (-83%)** | **20,260,712** | **82.1%** | **171.3s / 360.0s** |
