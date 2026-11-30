#!/usr/bin/env python3
"""Fast in-process smoke tests for the local ROVE fixture service."""

from __future__ import annotations

import hashlib
from concurrent.futures import ThreadPoolExecutor
import json
import tempfile
import threading
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

import fixtures
import server


def _http_json(
    base: str,
    path: str,
    payload: dict[str, Any] | None = None,
    *,
    method: str | None = None,
) -> tuple[int, dict[str, Any], dict[str, str]]:
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    request = urllib.request.Request(
        base + path,
        data=data,
        method=method or ("POST" if data is not None else "GET"),
        headers={"Content-Type": "application/json", "Authorization": "Bearer local-test"},
    )
    try:
        response = urllib.request.urlopen(request, timeout=5)
    except urllib.error.HTTPError as error:
        response = error
    raw = response.read()
    headers = {key.lower(): value for key, value in response.headers.items()}
    return response.status, json.loads(raw.decode("utf-8")), headers


def _stream_tool_call(base: str) -> None:
    payload = {
        "model": "collab-researcher",
        "messages": [{"role": "user", "content": server.ScenarioEngine._role_prompt("researcher")}],
        "tools": actual_tools("read_file", "write_file"),
        "stream": True,
    }
    request = urllib.request.Request(
        base + "/v1/chat/completions",
        data=json.dumps(payload).encode(),
        method="POST",
        headers={"Content-Type": "application/json", "Authorization": "Bearer local-test"},
    )
    partial: dict[int, dict[str, str]] = {}
    finish_reason = None
    usage = None
    with urllib.request.urlopen(request, timeout=5) as response:
        for raw_line in response:
            line = raw_line.decode("utf-8").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                break
            chunk = json.loads(data)
            usage = chunk.get("usage") or usage
            for choice in chunk.get("choices") or []:
                finish_reason = choice.get("finish_reason") or finish_reason
                for call in (choice.get("delta") or {}).get("tool_calls") or []:
                    index = call.get("index", 0)
                    state = partial.setdefault(index, {"id": "", "name": "", "arguments": ""})
                    state["id"] += call.get("id") or ""
                    function = call.get("function") or {}
                    state["name"] += function.get("name") or ""
                    state["arguments"] += function.get("arguments") or ""
    _assert(finish_reason == "tool_calls", "tool finish reason")
    _assert(usage and usage["total_tokens"] > 0, "tool stream usage")
    _assert(len(partial) == 1, "one streamed tool call")
    call = partial[0]
    _assert(call["id"].startswith("call_"), "streamed tool call id")
    _assert(call["name"] == "read_file", "streamed tool name")
    args = json.loads(call["arguments"])
    _assert(args["path"] == "materials/research-notes.md", "streamed tool args")
    _assert(args["offset"] == 0 and args["limit"] == 65536, "streamed observation args")


def _stream_completion(base: str, model: str = "local-normal") -> tuple[str, dict[str, Any], bool]:
    payload = {
        "model": model,
        "messages": [{"role": "user", "content": "ping"}],
        "stream": True,
    }
    request = urllib.request.Request(
        base + "/v1/chat/completions",
        data=json.dumps(payload).encode(),
        method="POST",
        headers={"Content-Type": "application/json", "Authorization": "Bearer local-test"},
    )
    text_parts: list[str] = []
    usage: dict[str, Any] = {}
    done = False
    with urllib.request.urlopen(request, timeout=5) as response:
        assert response.headers.get_content_type() == "text/event-stream"
        for raw_line in response:
            line = raw_line.decode("utf-8").strip()
            if not line.startswith("data:"):
                continue
            data = line[5:].strip()
            if data == "[DONE]":
                done = True
                break
            chunk = json.loads(data)
            if chunk.get("usage"):
                usage = chunk["usage"]
            for choice in chunk.get("choices") or []:
                content = (choice.get("delta") or {}).get("content")
                if content:
                    text_parts.append(content)
    return "".join(text_parts), usage, done


def _tool(name: str, properties: dict[str, Any], required: list[str]) -> dict[str, Any]:
    return {
        "type": "function",
        "function": {
            "name": name,
            "description": f"fixture schema for {name}",
            "parameters": {
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": False,
            },
        },
    }


def actual_tools(*names: str) -> list[dict[str, Any]]:
    path = {"type": "string"}
    content = {"type": "string"}
    observation_id = {"type": "string"}
    version = {"type": "string"}
    definitions = {
        "read_file": _tool(
            "read_file",
            {
                "path": path,
                "offset": {"type": "integer", "minimum": 0},
                "limit": {"type": "integer", "minimum": 1, "maximum": 262144},
                "continuation": {"type": "string"},
            },
            ["path"],
        ),
        "write_file": _tool(
            "write_file",
            {
                "path": path,
                "content": content,
                "mode": {"type": "string", "enum": ["create", "overwrite"]},
                "observation_id": observation_id,
                "version": version,
            },
            ["path", "content"],
        ),
        "edit_file": _tool(
            "edit_file",
            {
                "path": path,
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "observation_id": observation_id,
                "version": version,
            },
            ["path", "old_text", "new_text", "observation_id", "version"],
        ),
        "task": _tool(
            "task",
            {
                "prompt": {"type": "string"},
                "agent": {"type": "string"},
                "max_turns": {"type": "integer"},
            },
            ["prompt"],
        ),
        "run_shell": _tool(
            "run_shell",
            {
                "command": {"type": "string"},
                "background": {"type": "boolean"},
                "paths": {"type": "array", "items": {"type": "string"}},
            },
            ["command"],
        ),
    }
    return [definitions[name] for name in names]


def group_tools() -> list[dict[str, Any]]:
    role_schema = {
        "type": "object",
        "properties": {
            "role": {"type": "string", "enum": ["researcher", "checker"]},
            "title": {"type": "string"},
            "prompt": {"type": "string"},
        },
        "required": ["role", "title", "prompt"],
        "additionalProperties": False,
    }
    create = _tool(
        "create_subtask_group",
        {
            "tasks": {"type": "array", "items": role_schema},
        },
        ["tasks"],
    )
    wait = _tool(
        "wait_subtasks",
        {
            "group_id": {"type": "string"},
            "task_ids": {"type": "array", "items": {"type": "string"}},
            "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 300},
        },
        ["group_id"],
    )
    return [create, wait, *actual_tools("write_file")]


def _decide(
    messages: list[dict[str, Any]],
    tools: list[dict[str, Any]],
    *,
    model: str = "collab-main",
    config: dict[str, Any] | None = None,
) -> server.Decision:
    body = {"model": model, "messages": messages, "tools": tools, "stream": True}
    conversation = server.Conversation.parse(messages)
    role = server.detect_role(model, conversation)
    scenario = server.infer_model_scenario(model, role)
    return server.ScenarioEngine(config or {"name": "auto"}).decide(
        model=model,
        body=body,
        conversation=conversation,
        role=role,
        scenario=scenario,
    )


def _append_results(
    messages: list[dict[str, Any]],
    decision: server.Decision,
    results: list[str] | None = None,
) -> None:
    tool_calls = []
    for index, (name, args) in enumerate(decision.calls):
        tool_calls.append(
            {
                "id": f"call-{len(messages)}-{index}",
                "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }
        )
    messages.append(
        {
            "role": "assistant",
            "content": decision.text,
            "tool_calls": tool_calls,
        }
    )
    for index, call in enumerate(tool_calls):
        result = results[index] if results and index < len(results) else "{}"
        messages.append(
            {"role": "tool", "tool_call_id": call["id"], "content": result}
        )


def _read_result(path: str, content: str | None = None) -> str:
    text = content if content is not None else f"# {path}\n\nBaseline shared document.\n"
    return json.dumps(
        {
            "path": path,
            "content": text,
            "offset": 0,
            "end": len(text.encode()),
            "total_bytes": len(text.encode()),
            "version": "sha256:v1",
            "observation_id": f"obs-{path}",
            "truncated": False,
            "continuation": None,
        }
    )


def _assert(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def test_workflows() -> None:
    catalog_conversation = server.Conversation.parse(
        [
            {
                "role": "system",
                "content": (
                    '- role="资料研究员" (id=role-research-1): 提取研究事实; model=collab-researcher\n'
                    '- role="事实核查员" (id=role-check-1): 核查计算和来源; model=collab-checker'
                ),
            }
        ]
    )
    _assert(
        server._preferred_role_id(catalog_conversation, "researcher") == "role-research-1",
        "researcher role catalog id",
    )
    _assert(
        server._preferred_role_id(catalog_conversation, "checker") == "role-check-1",
        "checker role catalog id",
    )
    chinese_role = server.Conversation.parse(
        [
            {
                "role": "system",
                "content": "你是本次协作中的子任务角色「事实核查员」。\n职责说明：核查来源。",
            },
            {"role": "user", "content": "continue"},
        ]
    )
    _assert(server.detect_role("collab-main", chinese_role) == "checker", "Chinese role detection")

    # Future persistent-group protocol.
    messages: list[dict[str, Any]] = [
        {"role": "system", "content": "You are the coordinator."},
        {"role": "user", "content": "Run the Atlas collaboration."},
    ]
    tools = group_tools()
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "create_subtask_group", "main must create a group")
    tasks = decision.calls[0][1]["tasks"]
    _assert([task["role"] for task in tasks] == ["researcher", "checker"], "two roles required")
    _assert(all({"role", "title", "prompt"} <= set(task) for task in tasks), "task fields")
    _append_results(messages, decision, [json.dumps({"group_id": "group-test"})])
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "wait_subtasks", "main must wait")
    _assert(decision.calls[0][1]["group_id"] == "group-test", "wait group id")
    _assert(decision.calls[0][1]["timeout_seconds"] == 120, "wait timeout_seconds")
    _assert("timeout_ms" not in decision.calls[0][1], "no speculative wait fields")
    _append_results(messages, decision, [json.dumps({"status": "completed"})])
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "write_file", "main must write report")
    _assert(decision.calls[0][1]["path"] == "output/final-report.md", "report path")

    # Current task-only runtime fallback.
    messages = [{"role": "user", "content": "Run collaboration with researcher and checker."}]
    tools = actual_tools("task", "write_file")
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "task", "task fallback")
    _assert("collab-researcher" in decision.calls[0][1]["prompt"], "researcher prompt role")
    _append_results(messages, decision, ["researcher done"])
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "task", "checker task follows")
    _assert("collab-checker" in decision.calls[0][1]["prompt"], "checker prompt role")
    _append_results(messages, decision, ["checker done"])
    decision = _decide(messages, tools)
    _assert(decision.calls[0][0] == "write_file", "task fallback report")

    # Researcher uses explicit offset/limit and writes the expected artifact.
    messages = [
        {"role": "system", "content": "You are a delegated subagent inside one rove run."},
        {"role": "user", "content": server.ScenarioEngine._role_prompt("researcher")},
    ]
    tools = actual_tools("read_file", "write_file")
    decision = _decide(messages, tools, model="collab-main")
    _assert(decision.calls[0][0] == "read_file", "researcher reads first")
    read_args = decision.calls[0][1]
    _assert(read_args["offset"] == 0 and read_args["limit"] == 65536, "observation read args")
    _assert(read_args["path"] == "materials/research-notes.md", "prose basename must not force root")
    _append_results(messages, decision, [_read_result(read_args["path"], "# research\n18 [S-001]")])
    decision = _decide(messages, tools, model="collab-main")
    _assert(len(decision.calls) == 2, "remaining sources read together")
    _assert(all(call[0] == "read_file" for call in decision.calls), "source reads")
    _append_results(
        messages,
        decision,
        [_read_result(call[1]["path"], "# source\nS-001") for call in decision.calls],
    )
    decision = _decide(messages, tools, model="collab-main")
    _assert(decision.calls[0][0] == "write_file", "researcher writes outline")
    _assert(decision.calls[0][1]["path"] == "output/outline.md", "outline path")
    _assert("S-001" in decision.calls[0][1]["content"], "outline cites sources")

    # Conflict read -> edit -> stale result is reported as a conflict.
    messages = [{"role": "user", "content": "role_id=collab-checker\nEdit shared.md."}]
    tools = actual_tools("read_file", "edit_file")
    decision = _decide(messages, tools, model="collab-conflict-a")
    _assert(decision.calls[0][0] == "read_file", "conflict starts with read")
    path = decision.calls[0][1]["path"]
    _append_results(messages, decision, [_read_result(path)])
    decision = _decide(messages, tools, model="collab-conflict-a")
    _assert(decision.calls[0][0] == "edit_file", "conflict then edit")
    edit_args = decision.calls[0][1]
    _assert(edit_args["observation_id"] == f"obs-{path}", "observation id propagated")
    _assert(edit_args["version"] == "sha256:v1", "version propagated")
    _append_results(messages, decision, ["Error: observation version is stale"])
    decision = _decide(messages, tools, model="collab-conflict-a")
    _assert("CONFLICT_DETECTED" in decision.text, "stale edit surfaces conflict")

    # Append revises only after a new user message, not after the write result.
    messages = [{"role": "user", "content": "Create the append report."}]
    tools = actual_tools("read_file", "write_file")
    decision = _decide(messages, tools, model="collab-append")
    _assert(decision.calls[0][0] == "write_file", "initial append write")
    path = decision.calls[0][1]["path"]
    _append_results(messages, decision, [json.dumps({"path": path, "version": "v1"})])
    decision = _decide(messages, tools, model="collab-append")
    _assert(not decision.calls, "same-turn write result ends the turn")
    messages.append({"role": "assistant", "content": decision.text})
    messages.append({"role": "user", "content": "Append this exact instruction: add S-003 limit."})
    decision = _decide(messages, tools, model="collab-append")
    _assert(decision.calls[0][0] == "read_file", "append reads old version")
    _append_results(messages, decision, [_read_result(path, "# Old report\n")])
    decision = _decide(messages, tools, model="collab-append")
    _assert(decision.calls[0][0] == "write_file", "append writes revision")
    _assert("add S-003 limit" in decision.calls[0][1]["content"], "latest append text included")

    # Approval can exercise both destructive operations.
    messages = [{"role": "user", "content": "approval both"}]
    tools = actual_tools("read_file", "write_file", "edit_file")
    config = {"name": "approval", "include_edit": True}
    decision = _decide(messages, tools, model="collab-approval", config=config)
    _assert(decision.calls[0][0] == "write_file", "approval write")
    path = decision.calls[0][1]["path"]
    _append_results(messages, decision, [json.dumps({"path": path})])
    decision = _decide(messages, tools, model="collab-approval", config=config)
    _assert(decision.calls[0][0] == "read_file", "approval read before edit")
    _append_results(messages, decision, [_read_result(path, "# Approval\n\nApproval write v1.\n")])
    decision = _decide(messages, tools, model="collab-approval", config=config)
    _assert(decision.calls[0][0] == "edit_file", "approval edit")

    # Stop tool mode advances from tool results rather than request count.
    messages = [{"role": "user", "content": "stop tools"}]
    tools = actual_tools("run_shell")
    config = {"name": "stop", "mode": "tools", "turns": 2}
    decision = _decide(messages, tools, model="collab-stop", config=config)
    _assert(decision.calls[0][0] == "run_shell", "stop starts shell turn")
    _append_results(messages, decision, [json.dumps({"success": True})])
    decision = _decide(messages, tools, model="collab-stop", config=config)
    _assert(decision.calls[0][0] == "run_shell", "stop advances after result")
    _append_results(messages, decision, [json.dumps({"success": True})])
    decision = _decide(messages, tools, model="collab-stop", config=config)
    _assert(not decision.calls, "stop finishes configured turns")


def run_selftest() -> int:
    test_workflows()
    print("workflow state machines: ok")

    barrier = server.ControlState()
    with ThreadPoolExecutor(max_workers=2) as pool:
        first = pool.submit(barrier.wait_for_conflict_reads, "shared.md", "v1", "researcher", 2)
        try:
            first.result(timeout=0.05)
        except TimeoutError:
            pass
        else:
            raise AssertionError("conflict barrier released before the second reader")
        second = pool.submit(barrier.wait_for_conflict_reads, "shared.md", "v1", "checker", 2)
        first.result(timeout=2)
        second.result(timeout=2)
    try:
        barrier.wait_for_conflict_reads("shared.md", "v2", "checker", 2, timeout=0)
    except TimeoutError:
        pass
    else:
        raise AssertionError("conflict barrier accepted readers of different versions")
    print("conflict read barrier: ok")

    with tempfile.TemporaryDirectory(prefix="rove-fixture-selftest-") as temporary:
        output = Path(temporary) / "materials"
        fixtures.write_fixtures(output)
        first = {
            path.name: hashlib.sha256(path.read_bytes()).hexdigest()
            for path in output.glob("*.md")
        }
        fixtures.write_fixtures(output)
        second = {
            path.name: hashlib.sha256(path.read_bytes()).hexdigest()
            for path in output.glob("*.md")
        }
        _assert(first == second, "fixture generation is deterministic")
        _assert(not fixtures.check_fixtures(output), "fixture check passes")
        _assert(len(fixtures.long_notes().encode()) > 64 * 1024, "long notes exceed read page")
    print("deterministic fixtures: ok")

    state = server.ControlState()
    httpd = server.create_server(port=0, state=state)
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    host, port = httpd.server_address[:2]
    base = f"http://{host}:{port}"
    try:
        status, models, _ = _http_json(base, "/v1/models")
        _assert(status == 200, "models status")
        _assert(len(models["data"]) >= 80, "at least 80 models")
        ids = {model["id"] for model in models["data"]}
        _assert(
            {
                "collab-main",
                "collab-researcher",
                "collab-checker",
                "collab-failing",
                "collab-writer",
            }
            <= ids,
            "core model ids",
        )
        status, searched, _ = _http_json(base, "/v1/models?q=researcher")
        _assert(status == 200 and searched["data"], "model search")

        text, usage, done = _stream_completion(base)
        _assert(text == "pong", "streamed completion text")
        _assert(done and usage["total_tokens"] > 0, "SSE usage and DONE")
        _stream_tool_call(base)

        for model, expected_status, code in [
            ("collab-unauthorized", 401, "invalid_api_key"),
            ("collab-not-found", 404, "model_not_found"),
            ("collab-rate-limited", 429, "rate_limit_exceeded"),
            ("collab-server-error", 500, "server_error"),
        ]:
            status, error, headers = _http_json(
                base,
                "/v1/chat/completions",
                {"model": model, "messages": [{"role": "user", "content": "ping"}]},
            )
            _assert(status == expected_status, f"{model} status {status}")
            _assert(error["error"]["code"] == code, f"{model} error code")
            if expected_status == 429:
                _assert("retry-after" in headers, "Retry-After header")

        status, error, _ = _http_json(
            base,
            "/v1/chat/completions",
            {"model": "not-in-catalog", "messages": []},
        )
        _assert(status == 404 and error["error"]["code"] == "model_not_found", "unknown model")

        failing_body = {
            "model": "collab-failing",
            "messages": [{"role": "user", "content": "retry this exact request"}],
        }
        status, _, _ = _http_json(base, "/v1/chat/completions", failing_body)
        _assert(status == 500, "first failing request is 500")
        status, recovered, _ = _http_json(base, "/v1/chat/completions", failing_body)
        _assert(status == 200 and recovered["choices"], "identical retry succeeds")

        status, _, _ = _http_json(
            base,
            "/__control/scenario",
            {"name": "rate_limited", "retry_after": 0},
        )
        _assert(status == 200, "scenario control")
        status, _, _ = _http_json(
            base,
            "/v1/chat/completions",
            {"model": "local-normal", "messages": [{"role": "user", "content": "ping"}]},
        )
        _assert(status == 429, "global scenario applies")

        _http_json(base, "/__control/reset", {})
        status, _, _ = _http_json(
            base,
            "/__control/scenario",
            {"name": "delay", "delay_ms": 100},
        )
        _assert(status == 200, "delay scenario")
        results: list[int] = []

        def concurrent() -> None:
            status, _, _ = _http_json(
                base,
                "/v1/chat/completions",
                {"model": "local-normal", "messages": [{"role": "user", "content": "ping"}]},
            )
            results.append(status)

        threads = [threading.Thread(target=concurrent) for _ in range(2)]
        for item in threads:
            item.start()
        for item in threads:
            item.join()
        _assert(results == [200, 200], "concurrent completions")
        status, records, _ = _http_json(base, "/__control/requests")
        _assert(status == 200 and records["max_active"] >= 2, "max_active recorded")
        _assert(records["requests"], "request records")
        sample = records["requests"][0]
        _assert("messages" in sample and "tools" in sample and "request_id" in sample, "record fields")
        _assert("timestamp" in sample and "duration_ms" in sample, "timing fields")
        print("HTTP, SSE, errors, controls, concurrency: ok")
    finally:
        httpd.shutdown()
        httpd.server_close()
        thread.join(timeout=2)
    return 0


if __name__ == "__main__":
    raise SystemExit(run_selftest())
