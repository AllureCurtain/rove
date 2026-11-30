#!/usr/bin/env python3
"""Real HTTP regression scenarios for ROVE collaboration.

The API and the deterministic model service must already be running. This
script never injects transcript fixtures: it creates real product sessions,
roles and messages, drives the Rust runtime, and asserts persisted state.

Examples:
    python3 tests/collab-e2e/api_regression.py --scenario main
    python3 tests/collab-e2e/api_regression.py --scenario failure-retry
    python3 tests/collab-e2e/api_regression.py --scenario stop-single
    python3 tests/collab-e2e/api_regression.py --scenario stop-group
    python3 tests/collab-e2e/api_regression.py --scenario conflict
    python3 tests/collab-e2e/api_regression.py --scenario history

Environment / arguments:
    ROVE_BASE_URL (default http://127.0.0.1:18788)
    ROVE_CONTROL_URL (default http://127.0.0.1:18080)
    ROVE_WORKSPACE_ID, ROVE_PROFILE_ID
    ROVE_WORKSPACE_PATH (needed to reset/read shared.md in conflict scenario)
    ROVE_RUN_TAG (unique idempotency namespace; default fixed "regression")
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

BASE = os.environ.get("ROVE_BASE_URL", "http://127.0.0.1:18788").rstrip("/")
CONTROL = os.environ.get("ROVE_CONTROL_URL", "http://127.0.0.1:18080").rstrip("/")
TAG = os.environ.get("ROVE_RUN_TAG") or f"reg-{int(time.time())}"
MAIN_PROMPT = (
    "请并行创建内容梳理和依据核对两个子任务：内容梳理员生成 output/outline.md，"
    "依据核对员生成 output/fact-check.md；等待结果后由主 Agent 生成 "
    "output/final-report.md。"
)


class Api:
    def __init__(self, base: str):
        self.base = base

    def call(self, method: str, path: str, body: Any = None, expected: int | None = None) -> Any:
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(
            self.base + path,
            data=data,
            method=method,
            headers={"content-type": "application/json"},
        )
        try:
            with urllib.request.urlopen(request, timeout=90) as response:
                raw = response.read()
                status = response.status
        except urllib.error.HTTPError as error:
            raw = error.read()
            status = error.code
            if expected is None or status not in (expected if isinstance(expected, tuple) else (expected,)):
                raise AssertionError(f"{method} {path} -> {status}: {raw.decode()[:1500]}") from error
        if expected is not None:
            allowed = expected if isinstance(expected, tuple) else (expected,)
            assert status in allowed, (method, path, status, raw[:1000])
        return json.loads(raw) if raw else None

    def get(self, path: str) -> Any:
        return self.call("GET", path)

    def post(self, path: str, body: Any = None, expected: int | tuple[int, ...] = 200) -> Any:
        return self.call("POST", path, body, expected)

    def put(self, path: str, body: Any = None) -> Any:
        return self.call("PUT", path, body, 200)


def control(scenario: dict[str, Any]) -> None:
    request = urllib.request.Request(
        CONTROL + "/__control/scenario",
        data=json.dumps(scenario).encode(),
        method="POST",
        headers={"content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=30) as response:
        response.read()


def fixture_health() -> dict[str, Any]:
    with urllib.request.urlopen(CONTROL + "/__control/health", timeout=30) as response:
        return json.loads(response.read())


def wait_until(predicate, timeout: float = 120, interval: float = 1.0, label: str = "condition"):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        last = value
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {label}; last={last!r}")


def resolve_ids(api: Api, args) -> tuple[str, str]:
    workspace_id = args.workspace_id or os.environ.get("ROVE_WORKSPACE_ID")
    profile_id = args.profile_id or os.environ.get("ROVE_PROFILE_ID")
    if not workspace_id:
        workspaces = api.get("/product/workspaces")["workspaces"]
        assert workspaces, "create a workspace first or set ROVE_WORKSPACE_ID"
        workspace_id = workspaces[0]["id"]
    if not profile_id:
        profiles = api.get("/product/provider-profiles")["provider_profiles"]
        assert profiles, "onboard a provider first or set ROVE_PROFILE_ID"
        profile_id = profiles[0]["id"]
    return workspace_id, profile_id


def grant_trust(api: Api, workspace_id: str) -> None:
    api.put(
        f"/product/workspaces/{workspace_id}/trust",
        {
            "decision": "grant",
            "capabilities": [
                "project_configuration",
                "workspace_instructions",
                "mcp_processes",
                "hooks_extensions",
                "provider_credentials",
                "external_paths",
            ],
        },
    )


def set_approval(api: Api, policy: str) -> None:
    prefs = api.get("/product/preferences")
    api.put(
        "/product/preferences",
        {
            "schema_version": prefs["schema_version"],
            "theme": prefs["theme"],
            "default_approval_policy": policy,
            "expected_revision": prefs["revision"],
        },
    )


def create_roles(api: Api, profile_id: str, tag: str) -> dict[str, dict[str, Any]]:
    saved_roles = api.get("/product/agent-roles")["roles"]
    roles = {}
    for key, name, model, description, instructions in [
        (
            "researcher",
            f"回归梳理员-{tag}",
            "collab-researcher",
            "梳理材料并生成提纲",
            "阅读 research-notes.md 与 source-register.md，生成 output/outline.md，保留来源编号。",
        ),
        (
            "checker",
            f"回归核对员-{tag}",
            "collab-checker",
            "独立核对事实与计算",
            "核对 source-register.md、research-notes.md 和 policies.md，生成 output/fact-check.md。",
        ),
    ]:
        prior = next((r for r in saved_roles if r["name"].startswith("回归梳理员-" if key == "researcher" else "回归核对员-")), None)
        role_body = {
                "name": name,
                "description": description,
                "instructions": instructions,
                "profile_id": profile_id,
                "model": model,
                "capabilities": ["files.read", "files.write", "shell", "input"],
                "max_steps": 48,
            }
        if prior:
            role_body["expected_revision"] = prior["revision"]
            role = api.put(f"/product/agent-roles/{prior['id']}", role_body)
        else:
            role = api.post("/product/agent-roles", role_body, 201)
        roles[key] = role
    return roles


def create_session(api: Api, workspace_id: str, profile_id: str, title: str) -> dict[str, Any]:
    session = api.post(
        "/product/sessions", {"workspace_id": workspace_id, "title": title}, 201
    )
    api.put(
        f"/product/sessions/{session['id']}/model-config",
        {
            "profile_id": profile_id,
            "model": "collab-main",
            "reasoning": "default",
            "max_steps": 48,
        },
    )
    # Provider trust digests include every session's resolved profile/model.
    # Grant only after adding the configured session so its capability digest
    # is not immediately invalidated by this test setup.
    grant_trust(api, workspace_id)
    return session


def start_main(api: Api, session_id: str, key: str) -> None:
    api.post(
        f"/product/sessions/{session_id}/messages",
        {"content": MAIN_PROMPT, "idempotency_key": key, "attachments": []},
        (200, 201),
    )


def latest_group(api: Api, session_id: str, required: bool = True) -> dict[str, Any] | None:
    groups = api.get(f"/product/sessions/{session_id}/task-groups")["groups"]
    if not groups:
        if required:
            raise AssertionError("main agent did not create a task group")
        return None
    return groups[-1]


def wait_group(api: Api, session_id: str, timeout: float = 150) -> dict[str, Any]:
    def settled():
        groups = api.get(f"/product/sessions/{session_id}/task-groups")["groups"]
        if not groups:
            return None
        group = groups[-1]
        return group if group["status"] in {"completed", "partial", "failed", "stopped", "interrupted"} else None

    return wait_until(settled, timeout, label="group terminal")


def task_by_role(group: dict[str, Any], role_name_part: str) -> dict[str, Any]:
    for task in group["tasks"]:
        if role_name_part in task["role_name"]:
            return task
    raise AssertionError(f"role {role_name_part} missing from {group['tasks']}")


def detail(api: Api, task_id: str) -> dict[str, Any]:
    return api.get(f"/product/subtasks/{task_id}")


def clean_generated_outputs(ctx) -> None:
    if not ctx.workspace_path:
        return
    output = Path(ctx.workspace_path) / "output"
    for name in ("outline.md", "fact-check.md", "final-report.md", "append-report.md"):
        (output / name).unlink(missing_ok=True)


def scenario_main(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "delay", "delay_ms": 5_000, "target": "researcher"})
    set_approval(api, "auto")
    roles = create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归主流程-{TAG}")
    start_main(api, session["id"], f"{TAG}-main")
    group = wait_group(api, session["id"])
    assert len(group["tasks"]) == 2
    assert group["status"] == "completed", group["status"]
    for task in group["tasks"]:
        assert task["status"] == "completed", task
        assert task["role"]["revision"] == 1
        assert task["usage"]["total_tokens"] > 0
    if ctx.workspace_path:
        output = Path(ctx.workspace_path) / "output"
        for name in ("outline.md", "fact-check.md"):
            assert (output / name).is_file(), f"missing {name}"
        wait_until(
            lambda: (output / "final-report.md").is_file(),
            timeout=90,
            label="main agent final report",
        )
    health = fixture_health()
    assert health["max_active"] >= 2, health
    print("PASS main: two roles, real runs, usage and artifacts", session["id"], group["id"])


def scenario_failure_retry(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "failing", "status": 500, "code": "server_error", "fail_times": 1, "target": "researcher"})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归失败重试-{TAG}")
    start_main(api, session["id"], f"{TAG}-retry-main")
    group = wait_group(api, session["id"])
    researcher = task_by_role(group, "梳理")
    checker = task_by_role(group, "核对")
    assert researcher["status"] == "failed", researcher["status"]
    assert checker["status"] == "completed", checker["status"]
    before = len(detail(api, checker["id"])["attempts"])
    key = f"{TAG}-retry-key"
    body = {"idempotency_key": key, "instructions": "服务已恢复，请核对现有文件后完成 outline.md。"}
    first = api.post(f"/product/subtasks/{researcher['id']}/retry", body, (200, 201))
    second = api.post(f"/product/subtasks/{researcher['id']}/retry", body, 200)
    assert first["attempt"]["attempt_no"] == second["attempt"]["attempt_no"] == 2
    final = wait_until(
        lambda: detail(api, researcher["id"])["task"]
        if detail(api, researcher["id"])["task"]["status"] in {"completed", "failed", "needs_attention"}
        else None,
        label="retry terminal",
    )
    attempts = detail(api, researcher["id"])["attempts"]
    assert [a["attempt_no"] for a in attempts] == [1, 2]
    assert attempts[0]["status"] == "failed"
    assert final["status"] == "completed", final
    assert len(detail(api, checker["id"])["attempts"]) == before == 1
    print("PASS failure-retry: only failed task retried; attempts and sibling preserved")


def scenario_append(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "auto"})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归追加-{TAG}")
    start_main(api, session["id"], f"{TAG}-append-main")
    group = wait_group(api, session["id"])
    researcher = task_by_role(group, "梳理")
    assert researcher["status"] == "completed", researcher["status"]

    control({"name": "append", "path": "output/outline.md"})
    key = f"{TAG}-append-key"
    body = {
        "content": "请追加说明抽样不是随机抽样，并保留现有结论。",
        "idempotency_key": key,
    }
    first = api.post(f"/product/subtasks/{researcher['id']}/messages", body, (200, 201))
    second = api.post(f"/product/subtasks/{researcher['id']}/messages", body, 200)
    assert second["replayed"] is True
    assert first["attempt"]["attempt_no"] == second["attempt"]["attempt_no"] == 2
    final = wait_until(
        lambda: detail(api, researcher["id"])["task"]
        if detail(api, researcher["id"])["task"]["status"] in {"completed", "failed", "needs_attention"}
        and detail(api, researcher["id"])["task"]["current_attempt_no"] == 2
        else None,
        label="append terminal",
    )
    attempts = detail(api, researcher["id"])["attempts"]
    assert final["status"] == "completed", final
    assert [attempt["status"] for attempt in attempts] == ["completed", "completed"]
    assert "## Appended revision" in (Path(ctx.workspace_path) / "output/outline.md").read_text(encoding="utf-8")
    print("PASS append: completed task continued in place; status and artifact updated")


def scenario_stop(api: Api, ctx, whole_group: bool) -> None:
    clean_generated_outputs(ctx)
    control({"name": "stop", "mode": "delay", "delay_ms": 30_000, "target": ["researcher", "checker"] if whole_group else "researcher"})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归停止-{TAG}")
    start_main(api, session["id"], f"{TAG}-stop-main")
    def running_group():
        group = latest_group(api, session["id"], required=False)
        if not group or not group["tasks"]:
            return None
        if whole_group:
            return group if all(t["status"] in {"running", "queued"} for t in group["tasks"]) else None
        researcher = task_by_role(group, "梳理")
        return group if researcher["status"] in {"running", "queued"} else None

    group = wait_until(running_group, label="running tasks")
    if whole_group:
        stopped = api.post(f"/product/task-groups/{group['id']}/stop")
        assert all(t["status"] == "stopping" for t in stopped["tasks"])
        final = wait_until(
            lambda: (lambda g: g if g["status"] == "stopped" else None)(api.get(f"/product/task-groups/{group['id']}")),
            label="group stopped",
        )
        assert all(t["status"] == "stopped" for t in final["tasks"])
        print("PASS stop-group: all active children stopped")
    else:
        researcher = task_by_role(group, "梳理")
        checker = task_by_role(group, "核对")
        api.post(f"/product/subtasks/{researcher['id']}/stop")
        task = wait_until(
            lambda: detail(api, researcher["id"])["task"]
            if detail(api, researcher["id"])["task"]["status"] == "stopped"
            else None,
            label="single stopped",
        )
        assert task["status"] == "stopped"
        assert detail(api, checker["id"])["task"]["status"] in {"completed", "running", "queued"}
        print("PASS stop-single: target stopped; sibling not cancelled")


def scenario_conflict(api: Api, ctx) -> None:
    assert ctx.workspace_path, "--workspace-path is required for conflict scenario"
    shared = Path(ctx.workspace_path) / "shared.md"
    shared.write_text("# Shared collaboration document\n\nBaseline for conflict regression.\n", encoding="utf-8")
    control({"name": "conflict", "target": ["researcher", "checker"], "read_barrier_parties": 2})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归冲突-{TAG}")
    start_main(api, session["id"], f"{TAG}-conflict-main")
    group = wait_group(api, session["id"])
    statuses = {t["role_name"]: t["status"] for t in group["tasks"]}
    text = shared.read_text(encoding="utf-8")
    assert ("researcher (a)" in text) != ("checker (b)" in text), text
    assert "observation version is stale" in json.dumps(group, ensure_ascii=False) or any(
        t["status"] == "needs_attention" for t in group["tasks"]
    ), statuses
    print("PASS conflict: one versioned edit won, stale writer was rejected without overwrite", statuses)


def scenario_history(api: Api, ctx) -> None:
    roles = create_roles(api, ctx.profile_id, TAG)
    role = roles["researcher"]
    original = dict(role)
    updated = api.put(
        f"/product/agent-roles/{role['id']}",
        {
            "name": role["name"],
            "description": "新的职责说明，只影响新任务",
            "instructions": role["instructions"],
            "profile_id": role["profile_id"],
            "model": "collab-checker",
            "capabilities": role["capabilities"],
            "max_steps": 12,
            "expected_revision": role["revision"],
        },
    )
    assert updated["revision"] == original["revision"] + 1
    assert updated["model"] == "collab-checker"
    print("PASS history: role revision incremented; task snapshots are immutable (checked in main)")



def latest_job_id(api: Api, session_id: str) -> str:
    transcript = api.get(f"/product/sessions/{session_id}/transcript")
    segments = transcript.get("segments", [])
    if not segments:
        return None
    return segments[-1]["binding"]["runtime_job_id"]


def approve_plan_if_pending(api: Api, job_id: str) -> None:
    state = api.get(f"/jobs/{job_id}/state")
    for approval in state.get("pending_plan_approvals", []):
        api.post(
            f"/jobs/{job_id}/plan-approvals/{approval['approval_id']}",
            {"mode": "ask"},
        )


def scenario_approval(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "auto"})
    set_approval(api, "ask")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归审批-{TAG}")
    start_main(api, session["id"], f"{TAG}-approval-main")
    parent_job = wait_until(lambda: latest_job_id(api, session["id"]), label="parent job")
    wait_until(
        lambda: api.get(f"/jobs/{parent_job}/state").get("pending_plan_approvals"),
        label="parent plan approval",
    )
    approve_plan_if_pending(api, parent_job)
    group = wait_until(
        lambda: latest_group(api, session["id"], required=False),
        label="task group",
    )
    jobs = {}
    for task in group["tasks"]:
        job_id = wait_until(
            lambda: detail(api, task["id"])["attempts"][-1].get("job_id"),
            label="child job id",
        )
        jobs[task["id"]] = job_id
        wait_until(
            lambda: api.get(f"/jobs/{job_id}/state").get("pending_plan_approvals"),
            label=f"child plan approval {task['role_name']}",
        )
        approve_plan_if_pending(api, job_id)

    decisions = {"梳理": "approve", "核对": "reject"}
    for task in group["tasks"]:
        job_id = jobs[task["id"]]
        state = wait_until(
            lambda: (lambda s: s if s.get("pending_approvals") else None)(api.get(f"/jobs/{job_id}/state")),
            label=f"tool approval {task['role_name']}",
        )
        call_id = state["pending_approvals"][0]["call_id"]
        decision = next(value for key, value in decisions.items() if key in task["role_name"])
        api.post(f"/jobs/{job_id}/approvals/{call_id}", {"decision": decision})

    final = wait_group(api, session["id"])
    researcher = task_by_role(final, "梳理")
    checker = task_by_role(final, "核对")
    assert researcher["status"] == "completed", researcher["status"]
    assert checker["status"] == "failed", checker["status"]
    print("PASS approval: parent/child plan gates, approve and reject tool path")


def scenario_append_boundaries(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "stop", "mode": "delay", "delay_ms": 30_000, "target": "researcher"})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归追加边界-{TAG}")
    start_main(api, session["id"], f"{TAG}-main")
    group = wait_until(lambda: latest_group(api, session["id"], required=False), label="task group")
    task = task_by_role(group, "梳理")
    running = wait_until(lambda: (lambda d: d if d["attempts"][0].get("job_id") else None)(detail(api, task["id"])), label="active child")
    job_id = running["attempts"][0]["job_id"]
    api.post(f"/product/subtasks/{task['id']}/messages", {
        "content": "应在前序取消后进入待处理终态", "idempotency_key": "x" * 115,
    }, 400)
    assert len(detail(api, task["id"])["attempts"]) == 1
    api.post(f"/product/subtasks/{task['id']}/messages", {
        "content": "应在前序取消后进入待处理终态", "idempotency_key": "x" * 114,
    }, 201)
    api.post(f"/jobs/{job_id}/cancel", expected=(200, 202))
    ended = wait_until(lambda: (lambda d: d if d["task"]["status"] == "needs_attention" else None)(detail(api, task["id"])), label="cancelled predecessor closes successor")
    assert [a["status"] for a in ended["attempts"]] == ["stopped", "needs_attention"]
    assert ended["attempts"][1].get("job_id") is None
    control({"name": "auto"})
    api.post(f"/product/subtasks/{task['id']}/retry", {
        "instructions": "核对已有文件后恢复", "idempotency_key": "y" * 115,
    }, 400)
    assert len(detail(api, task["id"])["attempts"]) == 2
    api.post(f"/product/subtasks/{task['id']}/retry", {
        "instructions": "核对已有文件后恢复", "idempotency_key": "y" * 114,
    }, 201)
    final = wait_until(lambda: (lambda d: d if d["task"]["status"] == "completed" else None)(detail(api, task["id"])), label="explicit retry")
    assert len(final["attempts"]) == 3
    print("PASS append-boundaries: maximum keys, cancellation, conservative successor and explicit retry")


def scenario_approval_append(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "auto"})
    set_approval(api, "ask")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归审批追加-{TAG}")
    start_main(api, session["id"], f"{TAG}-main")
    parent_job = wait_until(lambda: latest_job_id(api, session["id"]), label="parent job")
    wait_until(lambda: api.get(f"/jobs/{parent_job}/state").get("pending_plan_approvals"), label="parent plan")
    approve_plan_if_pending(api, parent_job)
    group = wait_until(lambda: latest_group(api, session["id"], required=False), label="task group")
    task = task_by_role(group, "梳理")
    before = wait_until(lambda: (lambda d: d if d["attempts"][0].get("job_id") else None)(detail(api, task["id"])), label="child job")
    job_id = before["attempts"][0]["job_id"]
    wait_until(lambda: api.get(f"/jobs/{job_id}/state").get("pending_plan_approvals"), label="child plan")
    api.post(f"/product/subtasks/{task['id']}/messages", {"content": "审批通过后补充来源说明", "idempotency_key": f"{TAG}-append"}, 201)
    after = detail(api, task["id"])
    assert after["task"]["status"] == "waiting_approval", after["task"]
    assert after["attempts"][0]["job_id"] == job_id
    assert after["attempts"][1]["status"] == "queued"
    assert api.get(f"/jobs/{job_id}/state")["pending_plan_approvals"]
    approve_plan_if_pending(api, job_id)
    wait_until(lambda: api.get(f"/jobs/{job_id}/state").get("pending_approvals"), label="child tool gate survives append")
    api.post(f"/product/task-groups/{group['id']}/stop")
    wait_until(lambda: api.get(f"/product/task-groups/{group['id']}")["status"] == "stopped", label="stop active and queued attempts")
    set_approval(api, "auto")
    print("PASS approval-append: active job and approval survive queued append; stop closes both")


def scenario_restart_prepare(api: Api, ctx) -> None:
    clean_generated_outputs(ctx)
    control({"name": "stop", "mode": "delay", "delay_ms": 30_000, "target": "researcher"})
    set_approval(api, "auto")
    create_roles(api, ctx.profile_id, TAG)
    session = create_session(api, ctx.workspace_id, ctx.profile_id, f"回归重启-{TAG}")
    start_main(api, session["id"], f"{TAG}-restart-main")
    group = wait_until(lambda: latest_group(api, session["id"], required=False), label="group")
    researcher = task_by_role(group, "梳理")
    wait_until(
        lambda: detail(api, researcher["id"])["task"]["status"] == "running",
        label="researcher running",
    )
    api.post(
        f"/product/subtasks/{researcher['id']}/messages",
        {"content": "服务重启前的追加要求：保留来源编号。", "idempotency_key": f"{TAG}-crash-append"},
        (200, 201),
    )
    state = {"session_id": session["id"], "task_id": researcher["id"], "group_id": group["id"]}
    path = Path(os.environ.get("ROVE_RESTART_STATE", "/tmp/rove-collab-restart-state.json"))
    path.write_text(json.dumps(state), encoding="utf-8")
    print("READY restart-prepare", state)


def scenario_restart_check(api: Api, ctx) -> None:
    path = Path(os.environ.get("ROVE_RESTART_STATE", "/tmp/rove-collab-restart-state.json"))
    state = json.loads(path.read_text(encoding="utf-8"))
    task = detail(api, state["task_id"])["task"]
    assert task["status"] == "interrupted", task["status"]
    assert task["error_code"] == "runtime_restarted"
    attempts = detail(api, state["task_id"])["attempts"]
    assert any(a["status"] == "interrupted" for a in attempts)
    control({"name": "auto"})
    body = {"idempotency_key": f"{TAG}-restart-retry", "instructions": "服务已重启，请核对现有文件后继续。"}
    first = api.post(f"/product/subtasks/{state['task_id']}/retry", body, (200, 201))
    second = api.post(f"/product/subtasks/{state['task_id']}/retry", body, 200)
    assert first["attempt"]["attempt_no"] == second["attempt"]["attempt_no"]
    final = wait_until(
        lambda: detail(api, state["task_id"])["task"]
        if detail(api, state["task_id"])["task"]["status"] in {"completed", "failed", "needs_attention"}
        else None,
        timeout=150,
        label="restart retry terminal",
    )
    assert final["status"] == "completed", final
    print("PASS restart: interrupted state persisted; explicit idempotent retry completed")

def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--scenario", choices=["main", "failure-retry", "append", "append-boundaries", "approval-append", "stop-single", "stop-group", "conflict", "history", "approval", "restart-prepare", "restart-check"], required=True)
    parser.add_argument("--workspace-id")
    parser.add_argument("--profile-id")
    parser.add_argument("--workspace-path", default=os.environ.get("ROVE_WORKSPACE_PATH"))
    args = parser.parse_args()
    api = Api(BASE)
    workspace_id, profile_id = resolve_ids(api, args)
    grant_trust(api, workspace_id)
    ctx = argparse.Namespace(
        workspace_id=workspace_id,
        profile_id=profile_id,
        workspace_path=args.workspace_path,
    )
    if args.scenario == "main":
        scenario_main(api, ctx)
    elif args.scenario == "failure-retry":
        scenario_failure_retry(api, ctx)
    elif args.scenario == "append":
        scenario_append(api, ctx)
    elif args.scenario == "append-boundaries":
        scenario_append_boundaries(api, ctx)
    elif args.scenario == "approval-append":
        scenario_approval_append(api, ctx)
    elif args.scenario == "stop-single":
        scenario_stop(api, ctx, False)
    elif args.scenario == "stop-group":
        scenario_stop(api, ctx, True)
    elif args.scenario == "conflict":
        scenario_conflict(api, ctx)
    elif args.scenario == "history":
        scenario_history(api, ctx)
    elif args.scenario == "approval":
        scenario_approval(api, ctx)
    elif args.scenario == "restart-prepare":
        scenario_restart_prepare(api, ctx)
    elif args.scenario == "restart-check":
        scenario_restart_check(api, ctx)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except Exception as error:
        print(f"FAIL: {error}", file=sys.stderr)
        raise
