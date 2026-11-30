#!/usr/bin/env python3
"""Run real collaboration HTTP regressions in a disposable local environment."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request


ROOT = Path(__file__).resolve().parents[1]


def request(base: str, path: str, body=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(base + path, data=data, headers={"content-type": "application/json"})
    with urllib.request.urlopen(req, timeout=5) as response:
        return json.load(response)


def wait_ready(process: subprocess.Popen, base: str, path: str):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if process.poll() is not None:
            raise RuntimeError(f"local service exited with code {process.returncode}")
        try:
            return request(base, path)
        except (OSError, urllib.error.URLError):
            time.sleep(0.1)
    raise TimeoutError(f"local service readiness timed out: {path}")


def stop(process: subprocess.Popen | None, *, crash=False):
    if process is None or process.poll() is not None:
        return
    process.kill() if crash else process.terminate()
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--output", type=Path, help="new directory for isolated data and logs")
    parser.add_argument("--web-dist", type=Path, help="serve an existing static Web bundle")
    parser.add_argument("--serve", action="store_true", help="keep the isolated API running for browser verification")
    parser.add_argument("--scenarios", default="main,failure-retry,append,append-boundaries,stop-single,stop-group,approval,approval-append,conflict,history")
    args = parser.parse_args()
    scratch = args.output.resolve() if args.output else Path(tempfile.mkdtemp(prefix="rove-collaboration-" )).resolve()
    if args.output:
        scratch.mkdir(parents=True, exist_ok=False)
    print(f"Regression evidence: {scratch}", flush=True)
    if not args.skip_build:
        subprocess.run(["cargo", "build", "-p", "rove-api"], cwd=ROOT, check=True)
    metadata = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--format-version=1"], cwd=ROOT))
    api_binary = Path(metadata["target_directory"]) / "debug" / ("rove-api.exe" if os.name == "nt" else "rove-api")
    env = {key: value for key, value in os.environ.items() if not key.startswith("ROVE_")}
    env.update(PYTHONDONTWRITEBYTECODE="1", TMPDIR=str(scratch))
    model = api = None
    logs = []
    try:
        model_log = (scratch / "model.log").open("w")
        logs.append(model_log)
        model = subprocess.Popen([sys.executable, str(ROOT / "tests/local-model-service/server.py"), "--port", "0", "--port-file", str(scratch / "model.port")], stdout=model_log, stderr=subprocess.STDOUT, env=env)
        deadline = time.monotonic() + 15
        while not (scratch / "model.port").exists():
            if model.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("model fixture did not publish its port")
            time.sleep(0.1)
        control = f"http://127.0.0.1:{(scratch / 'model.port').read_text().strip()}"
        wait_ready(model, control, "/__control/health")
        config = scratch / "config"
        config.mkdir()
        (config / "config.toml").write_text(
            'schema_version = 1\n[model]\ndefault_profile = "local-collab"\ndefault_model = "collab-main"\n'
            '[provider.profiles.local-collab]\nprovider_type = "openai"\nlabel = "Local collaboration fixture"\n'
            f'base_url = "{control}/v1"\nmodel = "collab-main"\n'
            '[provider.profiles.local-collab.auth]\nstyle = "bearer"\nsecret = { env = "ROVE_COLLAB_TEST_KEY" }\n', encoding="utf-8")
        workspace = scratch / "workspace"
        subprocess.run([sys.executable, str(ROOT / "scripts/regenerate-collab-fixtures.py"), str(workspace)], env=env, check=True, stdout=subprocess.DEVNULL)
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            api_port = probe.getsockname()[1]
        base = f"http://127.0.0.1:{api_port}"
        env.update(ROVE_CONFIG_ROOT=str(config), ROVE_DATA_ROOT=str(scratch / "data"), ROVE_PROJECT_TRUST_STORE=str(scratch / "trust.sqlite"), ROVE_COLLAB_TEST_KEY="local-fixture-not-a-secret", ROVE_API_RATE_LIMIT_PER_MINUTE="100000", ROVE_BASE_URL=base, ROVE_CONTROL_URL=control, ROVE_PROFILE_ID="local-collab", ROVE_WORKSPACE_PATH=str(workspace), ROVE_RESTART_STATE=str(scratch / "restart.json"))
        api_log = (scratch / "api.log").open("a")
        logs.append(api_log)
        api_command = [str(api_binary), "--addr", f"127.0.0.1:{api_port}", "--cwd", str(workspace)]
        if args.web_dist:
            api_command += ["--web-dist", str(args.web_dist.resolve())]

        def start_api():
            process = subprocess.Popen(api_command, stdout=api_log, stderr=subprocess.STDOUT, env=env)
            wait_ready(process, base, "/health")
            return process

        api = start_api()
        product_workspace = request(base, "/product/workspaces", {"root": str(workspace), "kind": "folder", "display_name": "Collaboration regression", "pinned": False})
        env["ROVE_WORKSPACE_ID"] = product_workspace["id"]
        (scratch / "environment.json").write_text(json.dumps({"base": base, "control": control, "workspace_id": product_workspace["id"], "workspace_path": str(workspace), "profile_id": "local-collab"}, indent=2), encoding="utf-8")

        def run_scenario(scenario):
            deadline = time.monotonic() + 45
            while request(control, "/__control/health")["active"]:
                if time.monotonic() > deadline:
                    raise TimeoutError("model requests did not finish before scenario reset")
                time.sleep(0.2)
            request(control, "/__control/reset", {})
            env["ROVE_RUN_TAG"] = f"{scenario}-{time.time_ns()}"
            print(f"Running {scenario}", flush=True)
            result = subprocess.run([sys.executable, str(ROOT / "tests/collab-e2e/api_regression.py"), "--scenario", scenario], env=env, cwd=ROOT, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180)
            (scratch / f"{scenario}.log").write_text(result.stdout, encoding="utf-8")
            print(result.stdout[-6000:], end="", flush=True)
            result.check_returncode()

        for scenario in filter(None, args.scenarios.split(",")):
            run_scenario(scenario)
        run_scenario("restart-prepare")
        stop(api, crash=True)
        api = start_api()
        run_scenario("restart-check")
        print(f"PASS isolated collaboration regression; evidence: {scratch}", flush=True)
        if args.serve:
            print(f"Browser verification: {base}", flush=True)
            while api.poll() is None:
                time.sleep(0.5)
    finally:
        stop(api)
        stop(model)
        for log in logs:
            log.close()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        pass
