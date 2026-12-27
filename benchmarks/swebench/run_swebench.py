#!/usr/bin/env python3
"""Official SWE-bench Verified runner for the rove Rust agent runtime.

Checks out each SWE-bench Verified instance at its base_commit, executes
`rove exec --json` in an isolated workspace and isolated ROVE_DATA_ROOT,
collects runtime telemetry (turns, tool calls, prompt/cached tokens, latency),
and emits standard `predictions.jsonl` compatible with
`python -m swebench.harness.run_evaluation`.
"""

from __future__ import annotations

import argparse
import json
import os
import random
import shutil
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


PROMPT_TEMPLATE = """You are solving a real software engineering issue in this repository.

Issue description:
{problem_statement}

Instructions:
1. Inspect the repository to locate the root cause of the issue.
2. Implement a minimal, clean fix directly in the repository files.
3. Run at most 1-2 focused verification checks (syntax/logic check or relevant unit test). If the host Python environment lacks legacy repository dependencies or has a Python version mismatch, do NOT spend turns writing compatibility shims—verify the edited code directly and stop.
4. Do not commit your changes and do not leave temporary or untracked files behind.
5. When finished, briefly summarize the root cause and the files changed.
"""

CONTAINER_PROMPT_TEMPLATE = """You are solving a real software engineering issue in this repository.

Issue description:
{problem_statement}

Instructions:
1. Inspect the repository to locate the root cause of the issue.
2. Shell commands run inside an offline preconfigured test container (no internet access, with `python`, `pytest`, and pre-built extensions already installed in `/testbed`). Do not run `pip install`/`pip download` or rebuild C extensions from scratch. Reproduce the bug with a focused test or short python snippet when helpful.
3. Implement a minimal, clean fix directly in the repository files.
4. Run 1-2 focused `pytest` or unit test checks to verify your fix and ensure no regressions.
5. Do not commit your changes and do not leave temporary or untracked files behind.
6. When finished, briefly summarize the root cause and the files changed.
"""


@dataclass
class InstanceMetrics:
    instance_id: str
    repo: str
    base_commit: str
    model_name: str
    exit_code: int
    timed_out: bool
    termination_reason: str
    model_turns: int
    tool_calls: int
    tool_failures: int
    prompt_tokens: int
    completion_tokens: int
    cached_tokens: int
    total_tokens: int
    wall_time_ms: int
    patch_bytes: int
    patch_non_empty: bool


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Run rove on SWE-bench Verified and emit official predictions.jsonl."
    )
    parser.add_argument(
        "--dataset",
        default="SWE-bench/SWE-bench_Verified",
        help="HuggingFace dataset name (default: SWE-bench/SWE-bench_Verified).",
    )
    parser.add_argument(
        "--split",
        default="test",
        help="Dataset split (default: test).",
    )
    parser.add_argument(
        "--instances-file",
        type=Path,
        default=None,
        help="Optional local JSONL file of SWE-bench instances (skips HuggingFace load).",
    )
    parser.add_argument(
        "--instance-ids",
        nargs="+",
        default=None,
        help="Explicit list of SWE-bench instance_ids to run.",
    )
    parser.add_argument(
        "--limit",
        type=int,
        default=20,
        help="Number of instances to sample when --instance-ids is not set (default: 20).",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=42,
        help="Deterministic random seed for stratified repo sampling (default: 42).",
    )
    parser.add_argument(
        "--rove-bin",
        type=Path,
        default=Path("target/release/rove"),
        help="Path to the compiled rove CLI binary (default: target/release/rove).",
    )
    parser.add_argument(
        "--base-url",
        default=os.environ.get(
            "DASHSCOPE_API_BASE",
            "https://dashscope.aliyuncs.com/compatible-mode/v1",
        ),
        help="OpenAI-compatible provider base URL.",
    )
    parser.add_argument(
        "--model",
        default="deepseek-v4.1-flash",
        help="Model identifier (default: deepseek-v4.1-flash).",
    )
    parser.add_argument(
        "--api-key-env",
        default="DASHSCOPE_API_KEY",
        help="Environment variable holding the provider API key.",
    )
    parser.add_argument(
        "--max-steps",
        type=int,
        default=32,
        help="Maximum steps/turns per instance (default: 32).",
    )
    parser.add_argument(
        "--strategy",
        choices=["plan_react", "react"],
        default=None,
        help="Optional execution strategy passed via ROVE_EXECUTION_STRATEGY (plan_react or react).",
    )
    parser.add_argument(
        "--max-turns-per-step",
        type=int,
        default=None,
        help="Optional per-step model turn cap passed via ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP.",
    )
    parser.add_argument(
        "--timeout-sec",
        type=int,
        default=300,
        help="Wall-clock timeout per instance in seconds (default: 300).",
    )
    parser.add_argument(
        "--label",
        default=None,
        help="model_name_or_path label written into predictions.jsonl.",
    )
    parser.add_argument(
        "--cache-dir",
        type=Path,
        default=Path("benchmarks/swebench/.cache"),
        help="Directory for cached git mirrors.",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=None,
        help="Output directory for predictions, logs, and summary.",
    )
    parser.add_argument(
        "--resume",
        action="store_true",
        help="Skip instance_ids already recorded in output_dir/predictions.jsonl.",
    )
    parser.add_argument(
        "--use-container",
        action="store_true",
        help="Run rove shell commands inside the instance's SWE-bench Docker container (bind-mounted at /testbed).",
    )
    parser.add_argument(
        "--container-image-prefix",
        default="swebench/sweb.eval.x86_64",
        help="Image repository prefix for --use-container (default: swebench/sweb.eval.x86_64).",
    )
    parser.add_argument(
        "--merge-eval",
        type=Path,
        default=None,
        help="Merge an official swebench evaluation report JSON into output_dir/summary.md and exit.",
    )
    return parser.parse_args()


def load_instances(args: argparse.Namespace) -> list[dict[str, Any]]:
    if args.instances_file is not None:
        rows = []
        with args.instances_file.open("r", encoding="utf-8") as handle:
            for line in handle:
                line = line.strip()
                if line:
                    rows.append(json.loads(line))
    else:
        try:
            from datasets import load_dataset
        except ImportError as exc:
            raise SystemExit(
                "Missing Python package 'datasets'. Install with: pip install datasets swebench"
            ) from exc
        ds = load_dataset(args.dataset, split=args.split)
        rows = [dict(row) for row in ds]

    if args.instance_ids:
        wanted = set(args.instance_ids)
        by_id = {row["instance_id"]: row for row in rows if row["instance_id"] in wanted}
        missing = [iid for iid in args.instance_ids if iid not in by_id]
        if missing:
            raise SystemExit(f"Instance IDs not found in dataset: {', '.join(missing)}")
        return [by_id[iid] for iid in args.instance_ids]

    if args.limit is None or args.limit >= len(rows):
        return rows

    # Stratified deterministic sampling across repositories for balanced coverage.
    rng = random.Random(args.seed)
    by_repo: dict[str, list[dict[str, Any]]] = {}
    for row in rows:
        by_repo.setdefault(row["repo"], []).append(row)
    for repo_rows in by_repo.values():
        repo_rows.sort(key=lambda item: item["instance_id"])
        rng.shuffle(repo_rows)

    repos = sorted(by_repo.keys())
    rng.shuffle(repos)
    selected: list[dict[str, Any]] = []
    while len(selected) < args.limit:
        progressed = False
        for repo in repos:
            if len(selected) >= args.limit:
                break
            if by_repo[repo]:
                selected.append(by_repo[repo].pop(0))
                progressed = True
        if not progressed:
            break
    return selected


def ensure_repo_mirror(repo: str, cache_dir: Path) -> Path:
    mirrors_dir = cache_dir / "repos"
    mirrors_dir.mkdir(parents=True, exist_ok=True)
    slug = repo.replace("/", "__")
    mirror_path = mirrors_dir / f"{slug}.git"
    if not mirror_path.exists():
        url = f"https://github.com/{repo}.git"
        print(f"[git] cloning mirror {repo} -> {mirror_path}", flush=True)
        subprocess.run(
            ["git", "clone", "--mirror", url, str(mirror_path)],
            check=True,
        )
    return mirror_path


def checkout_instance_workspace(
    mirror_path: Path, base_commit: str, workspace_dir: Path
) -> None:
    if workspace_dir.exists():
        shutil.rmtree(workspace_dir)
    workspace_dir.parent.mkdir(parents=True, exist_ok=True)
    # --no-hardlinks avoids nlink > 1 on .git/objects/pack/*, which rove's
    # shell sandbox hardlink-escape guard intentionally refuses.
    subprocess.run(
        [
            "git",
            "clone",
            "--no-hardlinks",
            "--no-checkout",
            str(mirror_path),
            str(workspace_dir),
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    subprocess.run(
        ["git", "-C", str(workspace_dir), "checkout", "--detach", base_commit],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def swebench_image_name(instance_id: str, prefix: str) -> str:
    # Official swebench replaces '__' with '_1776_' in Docker Hub image names.
    safe = instance_id.replace("__", "_1776_").lower()
    return f"{prefix}.{safe}:latest"


def sync_container_build_artifacts(image: str, workspace_dir: Path) -> None:
    """Copy pre-built untracked/ignored artifacts (C/Cython .so extensions,
    setuptools_scm _version.py, *.egg-info, build/) from the image's /testbed
    into the host workspace before bind-mounting workspace_dir over /testbed.

    Uses Python file copying rather than `tar -xf` to avoid VirtioFS / macOS
    directory-status errors (e.g. `Directory renamed before its status could be
    extracted` on nested autotools `.libs` directories).
    """
    sync_script = (
        "import os, shutil, subprocess\n"
        "from pathlib import Path\n"
        "src_root = Path('/testbed')\n"
        "dst_root = Path('/host_ws')\n"
        "out = subprocess.check_output(['git', 'ls-files', '-z', '--others'], cwd=src_root)\n"
        "for raw in out.split(b'\\0'):\n"
        "    if not raw:\n"
        "        continue\n"
        "    rel = raw.decode('utf-8', 'surrogateescape')\n"
        "    src = src_root / rel\n"
        "    dst = dst_root / rel\n"
        "    dst.parent.mkdir(parents=True, exist_ok=True)\n"
        "    if src.is_symlink():\n"
        "        target = os.readlink(src)\n"
        "        if dst.exists() or dst.is_symlink():\n"
        "            dst.unlink()\n"
        "        os.symlink(target, dst)\n"
        "    elif src.is_file():\n"
        "        shutil.copy2(src, dst)\n"
    )
    subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--network",
            "none",
            "-e",
            "PATH=/opt/miniconda3/envs/testbed/bin:/opt/miniconda3/bin:/usr/local/bin:/usr/bin:/bin",
            "-v",
            f"{workspace_dir.resolve()}:/host_ws",
            image,
            "python",
            "-c",
            sync_script,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )


def start_eval_container(
    instance_id: str, workspace_dir: Path, image_prefix: str
) -> str:
    image = swebench_image_name(instance_id, image_prefix)
    sync_container_build_artifacts(image, workspace_dir)
    container_name = f"rove-swebench-{instance_id.replace('__', '-').lower()}-{os.getpid()}"
    subprocess.run(
        [
            "docker",
            "run",
            "-d",
            "--rm",
            "--network",
            "none",
            "--name",
            container_name,
            "-e",
            "PATH=/opt/miniconda3/envs/testbed/bin:/opt/miniconda3/condabin:/opt/miniconda3/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "-e",
            "CONDA_DEFAULT_ENV=testbed",
            "-e",
            "CONDA_PREFIX=/opt/miniconda3/envs/testbed",
            "-v",
            f"{workspace_dir.resolve()}:/testbed",
            "-w",
            "/testbed",
            image,
            "sleep",
            "infinity",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return container_name


def stop_eval_container(container_name: str) -> None:
    subprocess.run(
        ["docker", "rm", "-f", container_name],
        check=False,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def init_isolated_rove_profile(
    rove_bin: Path,
    data_root: Path,
    base_url: str,
    model: str,
    api_key_env: str,
) -> dict[str, str]:
    data_root.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["ROVE_DATA_ROOT"] = str(data_root.resolve())
    if not env.get(api_key_env):
        raise SystemExit(
            f"Environment variable {api_key_env} is not set. Run `set -a && source .env && set +a` first."
        )
    cmd = [
        str(rove_bin.resolve()),
        "provider",
        "add",
        "bench-provider",
        "--provider",
        "openai",
        "--base-url",
        base_url,
        "--model",
        model,
        "--secret-env",
        api_key_env,
    ]
    result = subprocess.run(cmd, env=env, capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(
            f"Failed to configure isolated rove provider profile:\nstdout: {result.stdout}\nstderr: {result.stderr}"
        )
    return env


def parse_stream_metrics(
    events_path: Path,
    data_root: Path,
    fallback_wall_ms: int,
) -> dict[str, Any]:
    turns = 0
    tool_calls = 0
    tool_failures = 0
    prompt_tokens = 0
    completion_tokens = 0
    cached_tokens = 0
    total_tokens = 0
    wall_time_ms = 0
    termination_reason = "unknown"

    if events_path.exists():
        with events_path.open("r", encoding="utf-8", errors="replace") as handle:
            for line in handle:
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                event_type = event.get("type")
                if event_type == "tool_call_started":
                    tool_calls += 1
                elif event_type == "tool_call_failed":
                    tool_failures += 1
                elif event_type in ("usage_recorded", "llm_message"):
                    usage = event.get("usage") or {}
                    if usage:
                        turns += 1
                        prompt_tokens += int(usage.get("prompt_tokens", 0))
                        completion_tokens += int(usage.get("completion_tokens", 0))
                        cached_tokens += int(usage.get("cached_tokens", 0))
                        total_tokens += int(usage.get("total_tokens", 0))
                elif event_type == "execution_budget_updated":
                    consumed = (event.get("snapshot") or {}).get("consumed") or {}
                    wall_time_ms = max(wall_time_ms, int(consumed.get("wall_time_ms", 0)))
                    budget_turns = int(consumed.get("model_turns", 0))
                    if budget_turns > turns:
                        turns = budget_turns
                    budget_tokens = int(consumed.get("total_tokens", 0))
                    if budget_tokens > total_tokens:
                        total_tokens = budget_tokens
                elif event_type == "run_completed":
                    termination_reason = str(event.get("reason", "unknown"))

    # Fall back to report.json if stream events lacked final usage/wall_time.
    if total_tokens == 0 or wall_time_ms == 0:
        reports = sorted(data_root.rglob("report.json"), key=lambda p: p.stat().st_mtime)
        if reports:
            try:
                report = json.loads(reports[-1].read_text(encoding="utf-8"))
                usage = report.get("total_usage") or {}
                if total_tokens == 0:
                    prompt_tokens = int(usage.get("prompt_tokens", 0))
                    completion_tokens = int(usage.get("completion_tokens", 0))
                    cached_tokens = int(usage.get("cached_tokens", 0))
                    total_tokens = int(usage.get("total_tokens", 0))
                if turns == 0:
                    turns = int(report.get("steps", 0))
                if wall_time_ms == 0:
                    wall_time_ms = int(
                        ((report.get("execution_lifecycle") or {}).get("budget_usage") or {}).get(
                            "wall_time_ms", 0
                        )
                    )
                if termination_reason == "unknown" and report.get("termination_reason"):
                    termination_reason = str(report["termination_reason"])
            except Exception:
                pass

    if wall_time_ms == 0:
        wall_time_ms = fallback_wall_ms

    return {
        "model_turns": turns,
        "tool_calls": tool_calls,
        "tool_failures": tool_failures,
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "cached_tokens": cached_tokens,
        "total_tokens": total_tokens,
        "wall_time_ms": wall_time_ms,
        "termination_reason": termination_reason,
    }


def extract_git_diff(workspace_dir: Path) -> str:
    result = subprocess.run(
        ["git", "-C", str(workspace_dir), "diff"],
        capture_output=True,
        text=True,
        check=True,
    )
    return result.stdout


def percentile(values: list[int], pct: int) -> int:
    if not values:
        return 0
    ordered = sorted(values)
    idx = (len(ordered) * pct + 99) // 100
    idx = max(0, min(len(ordered) - 1, idx - 1))
    return ordered[idx]


def render_summary(
    output_dir: Path,
    metrics_list: list[InstanceMetrics],
    eval_report: dict[str, Any] | None = None,
) -> str:
    total_prompt = sum(m.prompt_tokens for m in metrics_list)
    total_cached = sum(m.cached_tokens for m in metrics_list)
    total_tokens = sum(m.total_tokens for m in metrics_list)
    cache_pct = (total_cached * 100.0 / total_prompt) if total_prompt > 0 else 0.0
    non_empty = sum(1 for m in metrics_list if m.patch_non_empty)
    latencies = [m.wall_time_ms for m in metrics_list]
    p50 = percentile(latencies, 50)
    p95 = percentile(latencies, 95)

    resolved_ids = set(eval_report.get("resolved_ids", [])) if eval_report else None
    unresolved_ids = set(eval_report.get("unresolved_ids", [])) if eval_report else None

    lines = [
        "# SWE-bench Verified Run Summary",
        "",
        f"- Output dir: `{output_dir}`",
        f"- Instances run: {len(metrics_list)}",
        f"- Non-empty patches: {non_empty}/{len(metrics_list)}",
    ]
    if resolved_ids is not None:
        rate = (len(resolved_ids) * 100.0 / len(metrics_list)) if metrics_list else 0.0
        lines.append(
            f"- **Official SWE-bench Resolved**: **{len(resolved_ids)}/{len(metrics_list)} ({rate:.1f}%)**"
        )
    lines.extend(
        [
            f"- Total tokens: {total_tokens} (prompt {total_prompt}, cached {total_cached}, cache hit {cache_pct:.1f}%)",
            f"- Latency: p50 {p50} ms, p95 {p95} ms",
            "",
            "| Instance | Status | Patch | Turns | Tools (Fail) | Prompt / Cached | Total Tokens | Wall (ms) |",
            "|---|---|---|---|---|---|---|---|",
        ]
    )
    for m in metrics_list:
        if resolved_ids is not None:
            if m.instance_id in resolved_ids:
                status = "RESOLVED"
            elif unresolved_ids and m.instance_id in unresolved_ids:
                status = "UNRESOLVED"
            else:
                status = "ERROR/SKIP"
        else:
            status = "TIMEOUT" if m.timed_out else m.termination_reason
        patch_label = f"{m.patch_bytes}B" if m.patch_non_empty else "empty"
        lines.append(
            f"| {m.instance_id} | {status} | {patch_label} | {m.model_turns} | "
            f"{m.tool_calls} ({m.tool_failures}) | {m.prompt_tokens} / {m.cached_tokens} | "
            f"{m.total_tokens} | {m.wall_time_ms} |"
        )
    return "\n".join(lines) + "\n"


def load_existing_metrics(metrics_path: Path) -> list[InstanceMetrics]:
    if not metrics_path.exists():
        return []
    items = []
    with metrics_path.open("r", encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if line:
                items.append(InstanceMetrics(**json.loads(line)))
    return items


def main() -> None:
    args = parse_args()

    if args.merge_eval is not None:
        if args.output_dir is None:
            raise SystemExit("--merge-eval requires --output-dir pointing to the run directory.")
        metrics_list = load_existing_metrics(args.output_dir / "metrics.jsonl")
        eval_report = json.loads(args.merge_eval.read_text(encoding="utf-8"))
        summary = render_summary(args.output_dir, metrics_list, eval_report=eval_report)
        (args.output_dir / "summary.md").write_text(summary, encoding="utf-8")
        print(summary)
        return

    if not args.rove_bin.exists():
        raise SystemExit(
            f"rove binary not found at {args.rove_bin}. Build it first with: cargo build --release -p rove-cli"
        )

    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    output_dir = args.output_dir or Path(f"benchmarks/results/{timestamp}-swebench-verified")
    output_dir.mkdir(parents=True, exist_ok=True)

    predictions_path = output_dir / "predictions.jsonl"
    metrics_path = output_dir / "metrics.jsonl"
    workspaces_root = output_dir / "workspaces"
    logs_root = output_dir / "logs"
    logs_root.mkdir(parents=True, exist_ok=True)

    label = args.label or f"rove-{args.model}"
    instances = load_instances(args)

    completed_ids: set[str] = set()
    existing_metrics: list[InstanceMetrics] = []
    if args.resume and predictions_path.exists():
        with predictions_path.open("r", encoding="utf-8") as handle:
            for line in handle:
                line = line.strip()
                if line:
                    completed_ids.add(json.loads(line)["instance_id"])
        existing_metrics = load_existing_metrics(metrics_path)
        print(f"[resume] skipping {len(completed_ids)} already-completed instances", flush=True)

    all_metrics = list(existing_metrics)

    for idx, instance in enumerate(instances, start=1):
        iid = instance["instance_id"]
        if iid in completed_ids:
            continue

        repo = instance["repo"]
        base_commit = instance["base_commit"]
        problem = instance["problem_statement"]

        print(f"\n[{idx}/{len(instances)}] {iid} ({repo} @ {base_commit[:8]})", flush=True)
        mirror = ensure_repo_mirror(repo, args.cache_dir)
        workspace_dir = workspaces_root / iid
        checkout_instance_workspace(mirror, base_commit, workspace_dir)

        data_root = output_dir / "rove-data" / iid
        env = init_isolated_rove_profile(
            rove_bin=args.rove_bin,
            data_root=data_root,
            base_url=args.base_url,
            model=args.model,
            api_key_env=args.api_key_env,
        )
        if args.strategy is not None:
            env["ROVE_EXECUTION_STRATEGY"] = args.strategy
        if args.max_turns_per_step is not None:
            env["ROVE_EXECUTION_MAX_MODEL_TURNS_PER_STEP"] = str(args.max_turns_per_step)
        env.setdefault("ROVE_WEB_FETCH_ENABLED", "false")

        container_name: str | None = None
        if args.use_container:
            container_name = start_eval_container(
                iid, workspace_dir, args.container_image_prefix
            )
            env["ROVE_CONTAINER_ID"] = container_name
            env["ROVE_CONTAINER_WORKDIR"] = "/testbed"
            if env.get("DOCKER_HOST"):
                env["ROVE_DOCKER_HOST"] = env["DOCKER_HOST"]

        template = CONTAINER_PROMPT_TEMPLATE if args.use_container else PROMPT_TEMPLATE
        prompt = template.format(problem_statement=problem)
        events_path = logs_root / f"{iid}.events.jsonl"
        stderr_path = logs_root / f"{iid}.stderr.log"

        cmd = [
            str(args.rove_bin.resolve()),
            "--cwd",
            str(workspace_dir.resolve()),
            "--model",
            args.model,
            "--max-steps",
            str(args.max_steps),
            "--approval",
            "auto",
            "exec",
            "--json",
            prompt,
        ]

        start = time.monotonic()
        timed_out = False
        exit_code = 0
        try:
            with (
                events_path.open("w", encoding="utf-8") as out_f,
                stderr_path.open("w", encoding="utf-8") as err_f,
            ):
                try:
                    proc = subprocess.run(
                        cmd,
                        env=env,
                        stdout=out_f,
                        stderr=err_f,
                        timeout=args.timeout_sec,
                    )
                    exit_code = proc.returncode
                except subprocess.TimeoutExpired:
                    timed_out = True
                    exit_code = 124
        finally:
            if container_name is not None:
                stop_eval_container(container_name)

        elapsed_ms = int((time.monotonic() - start) * 1000)
        patch = extract_git_diff(workspace_dir)
        parsed = parse_stream_metrics(events_path, data_root, fallback_wall_ms=elapsed_ms)

        prediction = {
            "instance_id": iid,
            "model_name_or_path": label,
            "model_patch": patch,
        }
        with predictions_path.open("a", encoding="utf-8") as pred_f:
            pred_f.write(json.dumps(prediction, ensure_ascii=False) + "\n")

        metrics = InstanceMetrics(
            instance_id=iid,
            repo=repo,
            base_commit=base_commit,
            model_name=label,
            exit_code=exit_code,
            timed_out=timed_out,
            termination_reason="timeout" if timed_out else parsed["termination_reason"],
            model_turns=parsed["model_turns"],
            tool_calls=parsed["tool_calls"],
            tool_failures=parsed["tool_failures"],
            prompt_tokens=parsed["prompt_tokens"],
            completion_tokens=parsed["completion_tokens"],
            cached_tokens=parsed["cached_tokens"],
            total_tokens=parsed["total_tokens"],
            wall_time_ms=elapsed_ms if timed_out else parsed["wall_time_ms"],
            patch_bytes=len(patch.encode("utf-8")),
            patch_non_empty=bool(patch.strip()),
        )
        all_metrics.append(metrics)
        with metrics_path.open("a", encoding="utf-8") as met_f:
            met_f.write(json.dumps(asdict(metrics), ensure_ascii=False) + "\n")

        cache_ratio = (
            metrics.cached_tokens * 100.0 / metrics.prompt_tokens
            if metrics.prompt_tokens > 0
            else 0.0
        )
        print(
            f"  -> {metrics.termination_reason} | patch={metrics.patch_bytes}B | "
            f"turns={metrics.model_turns} | tools={metrics.tool_calls}({metrics.tool_failures} fail) | "
            f"tokens={metrics.total_tokens} (cache {cache_ratio:.1f}%) | {metrics.wall_time_ms}ms",
            flush=True,
        )

        # Clean up checked-out workspace after extracting patch to save disk space.
        shutil.rmtree(workspace_dir, ignore_errors=True)

    summary = render_summary(output_dir, all_metrics)
    (output_dir / "summary.md").write_text(summary, encoding="utf-8")
    print("\n" + summary)
    print("Next step — grade with official SWE-bench harness via Kiri:")
    print(
        f"  DOCKER_HOST=\"unix://$HOME/.kiri/run/docker.sock\" "
        f"python3 -m swebench.harness.run_evaluation "
        f"--dataset_name {args.dataset} "
        f"--predictions_path {predictions_path} "
        f"--max_workers 1 "
        f"--run_id {output_dir.name}"
    )


if __name__ == "__main__":
    main()
