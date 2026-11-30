#!/usr/bin/env python3
"""Local OpenAI-compatible fixture server for ROVE runtime and UI E2E tests.

Only the Python standard library is used.  This is deliberately a deterministic
state-machine fixture, not a model: it validates wire framing, tool schemas,
history-driven continuation, concurrency, and error paths.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
import sys
import threading
import time
import uuid
from dataclasses import dataclass, field
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any, Iterable
from urllib.parse import parse_qs, unquote, urlparse

try:  # Support both ``python server.py`` and package-style imports.
    from . import fixtures as fixture_data
except ImportError:  # pragma: no cover - exercised by the CLI/selftest imports
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    import fixtures as fixture_data  # type: ignore[no-redef]

MODEL_CREATED = 1_767_225_600  # 2026-01-01T00:00:00Z; fixed for stable catalogs.
DEFAULT_CONTEXT_WINDOW = 65_536
DEFAULT_MAX_OUTPUT = 8_192
MAX_REQUEST_BODY_BYTES = 32 * 1024 * 1024

CORE_MODELS = [
    "collab-main",
    "collab-researcher",
    "collab-checker",
    "collab-failing",
    "collab-writer",
    "collab-approval",
    "collab-conflict-a",
    "collab-conflict-b",
    "collab-append",
    "collab-stop",
    "collab-long-notes",
    "collab-long-output",
    "collab-unauthorized",
    "collab-not-found",
    "collab-rate-limited",
    "collab-server-error",
    "collab-timeout",
    "collab-context-length",
    "local-normal",
    "local-test",
    "gpt-test",
    "gpt-4.1-mini",
    "gpt-4o-mini",
    "test-model",
]

ERROR_ALIASES = {
    "error-401": "unauthorized",
    "error-404": "not_found",
    "error-429": "rate_limited",
    "error-500": "server_error",
    "error-504": "timeout",
}

SCENARIO_NAMES = {
    "auto",
    "normal",
    "collab",
    "researcher",
    "checker",
    "writer",
    "approval",
    "conflict",
    "append",
    "stop",
    "long",
    "delay",
    "failing",
    "unauthorized",
    "not_found",
    "rate_limited",
    "server_error",
    "timeout",
    "context_length",
}

SCENARIO_ALIASES = {
    "none": "auto",
    "default": "auto",
    "ok": "normal",
    "completion": "normal",
    "401": "unauthorized",
    "auth": "unauthorized",
    "404": "not_found",
    "model_not_found": "not_found",
    "429": "rate_limited",
    "rate_limit": "rate_limited",
    "500": "server_error",
    "error": "server_error",
    "504": "timeout",
    "slow": "delay",
    "latency": "delay",
    "fail": "failing",
    "fail_once": "failing",
    "collaboration": "collab",
    "research": "researcher",
    "fact_check": "checker",
    "fact-check": "checker",
    "conflict-a": "conflict",
    "conflict-b": "conflict",
    "long-notes": "long",
}

ROLE_ALIASES = {
    "main": "main",
    "coordinator": "main",
    "orchestrator": "main",
    "researcher": "researcher",
    "research": "researcher",
    "collab-researcher": "researcher",
    "checker": "checker",
    "fact-checker": "checker",
    "fact_checker": "checker",
    "collab-checker": "checker",
    "writer": "writer",
    "collab-writer": "writer",
}


def _text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        parts: list[str] = []
        for block in content:
            if isinstance(block, str):
                parts.append(block)
            elif isinstance(block, dict):
                if isinstance(block.get("text"), str):
                    parts.append(block["text"])
                elif isinstance(block.get("content"), str):
                    parts.append(block["content"])
        return "\n".join(parts)
    if content is None:
        return ""
    return str(content)


def _json_loads(value: Any) -> Any:
    if not isinstance(value, str):
        return value if isinstance(value, (dict, list)) else None
    try:
        return json.loads(value)
    except (json.JSONDecodeError, TypeError):
        return None


def _norm_path(path: Any) -> str:
    if not isinstance(path, str):
        return ""
    value = path.replace("\\", "/")
    while value.startswith("./"):
        value = value[2:]
    return value


def _same_path(left: Any, right: str) -> bool:
    return _norm_path(left) == _norm_path(right)


def _sha(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()[:20]


def model_catalog() -> list[dict[str, Any]]:
    ids: list[str] = []
    seen: set[str] = set()

    def add(model_id: str) -> None:
        if model_id not in seen:
            seen.add(model_id)
            ids.append(model_id)

    for model_id in CORE_MODELS:
        add(model_id)
    for model_id in ERROR_ALIASES:
        add(model_id)
    for index in range(1, 25):
        add(f"long-context-{index:03d}")
    for index in range(1, 25):
        add(f"searchable-research-{index:03d}")
    for index in range(1, 17):
        add(f"local-synthetic-{index:03d}")
    for index in range(1, 9):
        add(f"long-output-{index:03d}")
    for model_id in ("long-notes", "long-context", "long-output", "long-report"):
        add(model_id)

    models: list[dict[str, Any]] = []
    for model_id in ids:
        context_window = DEFAULT_CONTEXT_WINDOW
        max_output = DEFAULT_MAX_OUTPUT
        if model_id.startswith("long-") or "context" in model_id:
            context_window = 262_144
            max_output = 16_384
        models.append(
            {
                "id": model_id,
                "object": "model",
                "created": MODEL_CREATED,
                "owned_by": "rove-local-synthetic-fixture",
                "context_window": context_window,
                "max_context_tokens": context_window,
                "max_output_tokens": max_output,
                "context_window_source": "local-fixture-declared",
                "capabilities": {
                    "streaming": True,
                    "tool_calls": True,
                    "vision": False,
                },
            }
        )
    return models


MODEL_CATALOG = model_catalog()
MODEL_IDS = {model["id"] for model in MODEL_CATALOG}


@dataclass
class Call:
    index: int
    message_index: int
    call_id: str
    name: str
    args: dict[str, Any]
    result: str | None = None
    result_message_index: int | None = None

    @property
    def error(self) -> bool:
        if self.result is None:
            return False
        stripped = self.result.lstrip()
        if stripped.startswith("Error:") or stripped.startswith("ERROR:"):
            return True
        payload = _json_loads(self.result)
        return isinstance(payload, dict) and bool(payload.get("error"))

    @property
    def payload(self) -> dict[str, Any] | None:
        payload = _json_loads(self.result)
        if isinstance(payload, dict):
            return payload
        return None

    @property
    def path(self) -> str:
        return _norm_path(self.args.get("path"))


@dataclass
class Conversation:
    messages: list[dict[str, Any]]
    calls: list[Call] = field(default_factory=list)
    by_id: dict[str, Call] = field(default_factory=dict)
    last_user_index: int = -1
    last_user_text: str = ""
    system_text: str = ""

    @classmethod
    def parse(cls, messages: list[dict[str, Any]]) -> "Conversation":
        conversation = cls(messages=messages)
        system_parts: list[str] = []
        for index, message in enumerate(messages):
            if not isinstance(message, dict):
                continue
            role = message.get("role")
            text = _text(message.get("content"))
            if role == "system":
                system_parts.append(text)
            elif role == "user":
                # ROVE plan-step nudges are runtime scaffolding, not a new
                # human turn. Treating them as one makes stateful fixtures
                # repeat already-successful tool calls.
                if "Current step " in text and "Complete this step" in text:
                    continue
                conversation.last_user_index = index
                conversation.last_user_text = text
            elif role == "assistant":
                for raw_call in message.get("tool_calls") or []:
                    if not isinstance(raw_call, dict):
                        continue
                    function = raw_call.get("function") or {}
                    name = str(function.get("name") or raw_call.get("name") or "")
                    raw_args = function.get("arguments", raw_call.get("args", {}))
                    args = _json_loads(raw_args)
                    if not isinstance(args, dict):
                        args = {"_raw_arguments": raw_args}
                    call = Call(
                        index=len(conversation.calls),
                        message_index=index,
                        call_id=str(raw_call.get("id") or f"call_{len(conversation.calls)}"),
                        name=name,
                        args=args,
                    )
                    conversation.calls.append(call)
                    conversation.by_id[call.call_id] = call
            elif role == "tool":
                call_id = str(message.get("tool_call_id") or "")
                call = conversation.by_id.get(call_id)
                if call is None:
                    # Some legacy projections omit tool_call_id.  Associate the
                    # result with the oldest unresolved call in order.
                    call = next(
                        (item for item in conversation.calls if item.result is None),
                        None,
                    )
                if call is not None:
                    call.result = text
                    call.result_message_index = index
        conversation.system_text = "\n\n".join(system_parts)
        return conversation

    def after_user(self, call: Call) -> bool:
        return call.message_index > self.last_user_index

    def successful(
        self,
        name: str,
        path: str | None = None,
        *,
        after_latest_user: bool = False,
    ) -> list[Call]:
        result = []
        for call in self.calls:
            if call.name != name or call.result is None or call.error:
                continue
            if path is not None and not _same_path(call.path, path):
                continue
            if after_latest_user and not self.after_user(call):
                continue
            result.append(call)
        return result

    def failed(
        self,
        name: str,
        path: str | None = None,
        *,
        after_latest_user: bool = False,
    ) -> list[Call]:
        result = []
        for call in self.calls:
            if call.name != name or not call.error:
                continue
            if path is not None and not _same_path(call.path, path):
                continue
            if after_latest_user and not self.after_user(call):
                continue
            result.append(call)
        return result

    def latest_read(self, path: str, *, after_latest_user: bool = False) -> Call | None:
        reads = [
            call
            for call in self.calls
            if call.name == "read_file"
            and _same_path(call.path, path)
            and call.result is not None
            and (not after_latest_user or self.after_user(call))
        ]
        return reads[-1] if reads else None


def normalize_role(value: Any) -> str:
    raw = str(value or "").strip().lower()
    if raw in ROLE_ALIASES:
        return ROLE_ALIASES[raw]
    if "check" in raw or "fact" in raw or "verify" in raw or "核查" in raw or "校验" in raw or "检查" in raw:
        return "checker"
    if "research" in raw or "研究" in raw or "调研" in raw:
        return "researcher"
    if "writ" in raw or "撰写" in raw or "写作" in raw:
        return "writer"
    if "main" in raw or "coord" in raw or "orchestr" in raw:
        return "main"
    return raw


def detect_role(model: str, conversation: Conversation) -> str:
    model_lower = model.lower()
    if "researcher" in model_lower:
        return "researcher"
    if "checker" in model_lower:
        return "checker"
    if "writer" in model_lower:
        return "writer"

    # Prefer an explicit current role-guidance section over the main agent's
    # role catalog/directory, which intentionally mentions every role.
    strong_patterns = [
        r"Agent\s+([A-Za-z0-9_-]+)\s+role guidance follows",
        r"##\s*(?:Current\s+)?Role\s*[:#]\s*([A-Za-z0-9_-]+)",
        r"You are the\s+([A-Za-z0-9_-]+)\s+(?:role|agent|researcher|checker|writer)",
        r"子任务角色[「\"']?([^」\"'\n，。]+)",
    ]
    role_id_pattern = r"role_id\s*[:=]\s*[\"']?([A-Za-z0-9_-]+)"
    catalog_markers = (
        "role catalog",
        "available roles",
        "role directory",
        "角色目录",
        "可用角色",
    )
    system_texts: list[str] = []
    for message in reversed(conversation.messages):
        if isinstance(message, dict) and message.get("role") == "system":
            system_texts.append(_text(message.get("content")))
    for text in system_texts:
        lowered = text.lower()
        is_catalog = any(marker in lowered for marker in catalog_markers)
        if is_catalog and "role guidance follows" not in lowered:
            continue
        for pattern in strong_patterns:
            matches = list(re.finditer(pattern, text, re.IGNORECASE))
            if matches:
                role = normalize_role(matches[-1].group(1))
                if role in {"main", "researcher", "checker", "writer"}:
                    return role
    for text in system_texts:
        lowered = text.lower()
        if any(marker in lowered for marker in catalog_markers):
            continue
        matches = list(re.finditer(role_id_pattern, text, re.IGNORECASE))
        if matches:
            role = normalize_role(matches[-1].group(1))
            if role in {"main", "researcher", "checker", "writer"}:
                return role

    delegated = "delegated subagent" in conversation.system_text.lower()
    if delegated or model_lower not in {"collab-main", "local-normal", "local-test"}:
        user_texts = [
            _text(message.get("content"))
            for message in reversed(conversation.messages)
            if isinstance(message, dict) and message.get("role") == "user"
        ]
        patterns = [
            role_id_pattern,
            r"\brole\s*[:=]\s*[\"']?([A-Za-z0-9_-]+)",
            r"\bagent\s*[:=]\s*[\"']?([A-Za-z0-9_-]+)",
            r"角色\s*(?:ID|id)?\s*[：:]\s*([A-Za-z0-9_-]+)",
        ]
        for text in user_texts:
            for pattern in patterns:
                matches = list(re.finditer(pattern, text, re.IGNORECASE))
                if matches:
                    role = normalize_role(matches[-1].group(1))
                    if role in {"researcher", "checker", "writer", "main"}:
                        return role
            if delegated:
                lowered = text.lower()
                if re.search(r"\bchecker\b|fact[- ]checker|核查|校验", lowered):
                    return "checker"
                if re.search(r"\bresearcher\b|研究[员职]", lowered):
                    return "researcher"
                if re.search(r"\bwriter\b|撰写|写作", lowered):
                    return "writer"

        # A steer or recovery nudge can become the latest user message.  Prior
        # tool artifacts preserve which child conversation this is.
        if delegated:
            for call in reversed(conversation.calls):
                if "fact-check" in call.path:
                    return "checker"
                if "outline" in call.path or "research-notes" in call.path:
                    return "researcher"
                if "writer-report" in call.path:
                    return "writer"
    return "main"


def infer_model_scenario(model: str, role: str) -> str:
    lowered = model.lower()
    if lowered in ERROR_ALIASES:
        return ERROR_ALIASES[lowered]
    if "unauthorized" in lowered or lowered.endswith("-401"):
        return "unauthorized"
    if "not-found" in lowered or "missing-model" in lowered or lowered.endswith("-404"):
        return "not_found"
    if "rate-limit" in lowered or lowered.endswith("-429"):
        return "rate_limited"
    if "server-error" in lowered or lowered.endswith("-500"):
        return "server_error"
    if "context-length" in lowered or "context_length" in lowered:
        return "context_length"
    if "timeout" in lowered or lowered.startswith("delay-") or "slow" in lowered:
        return "timeout" if "timeout" in lowered else "delay"
    if "failing" in lowered:
        return "failing"
    if "approval" in lowered:
        return "approval"
    if "conflict" in lowered:
        return "conflict"
    if "append" in lowered:
        return "append"
    if "stop" in lowered:
        return "stop"
    if "long-notes" in lowered:
        return "long"
    if "long-output" in lowered:
        return "long_output"
    if "writer" in lowered:
        return "writer"
    if "researcher" in lowered or role == "researcher":
        return "researcher"
    if "checker" in lowered or role == "checker":
        return "checker"
    if "collab-main" in lowered:
        return "collab"
    if role == "writer":
        return "writer"
    return "normal"


def _schema_for(body: dict[str, Any], name: str) -> dict[str, Any] | None:
    for tool in body.get("tools") or []:
        if not isinstance(tool, dict):
            continue
        function = tool.get("function") or {}
        if function.get("name") == name:
            parameters = function.get("parameters")
            return parameters if isinstance(parameters, dict) else {}
    return None


def _has_tool(body: dict[str, Any], name: str) -> bool:
    return _schema_for(body, name) is not None


def _enum_for_role(schema: dict[str, Any] | None) -> list[str]:
    if not isinstance(schema, dict):
        return []
    properties = schema.get("properties") or {}
    role_schema = properties.get("role") if isinstance(properties, dict) else None
    if isinstance(role_schema, dict) and isinstance(role_schema.get("enum"), list):
        return [str(value) for value in role_schema["enum"]]
    # Some future schemas may nest task definitions under items.
    tasks = properties.get("tasks") if isinstance(properties, dict) else None
    if isinstance(tasks, dict):
        items = tasks.get("items") or {}
        task_props = items.get("properties") or {}
        role_schema = task_props.get("role") or task_props.get("role_id")
        if isinstance(role_schema, dict) and isinstance(role_schema.get("enum"), list):
            return [str(value) for value in role_schema["enum"]]
    return []


def _role_value(schema: dict[str, Any] | None, role: str, preferred: str | None = None) -> str:
    values = _enum_for_role(schema)
    if not values:
        return preferred or f"collab-{role}"
    for candidate in (preferred, f"collab-{role}", role):
        if candidate and candidate in values:
            return candidate
    for value in values:
        if role in value.lower():
            return value
    return values[0]


def _catalog_roles(conversation: Conversation) -> list[dict[str, str]]:
    """Parse the product API's ``role="Name" (id=...): ...`` catalog lines."""

    roles: list[dict[str, str]] = []
    seen: set[str] = set()
    for text in conversation.system_text.splitlines():
        match = re.search(r'role="([^"]+)"\s*\(id=([^)]+)\)\s*:\s*(.*)', text)
        if not match:
            continue
        name, role_id, remainder = match.groups()
        if role_id in seen:
            continue
        seen.add(role_id)
        description = remainder.split("; model=", 1)[0]
        roles.append({"id": role_id, "name": name, "description": description})
    return roles


def _preferred_role_id(conversation: Conversation, role: str) -> str | None:
    entries = _catalog_roles(conversation)
    if not entries:
        return None
    exact = (f"collab-{role}", role)
    for entry in entries:
        if entry["id"] in exact or entry["name"] in exact:
            return entry["id"]
    tokens = {
        "researcher": ("research", "研究", "调研", "梳理"),
        "checker": ("check", "fact", "verify", "核查", "核对", "校验", "检查"),
        "writer": ("writ", "撰写", "写作"),
    }.get(role, (role,))
    for entry in entries:
        haystack = " ".join((entry["id"], entry["name"], entry["description"])).lower()
        if any(token.lower() in haystack for token in tokens):
            return entry["id"]
    return None


def _project_arguments(
    schema: dict[str, Any] | None,
    desired: dict[str, Any],
    *,
    fallback: dict[str, Any] | None = None,
) -> dict[str, Any]:
    """Drop unsupported fields and fill only otherwise-unmet required fields."""

    if schema is None:
        return desired
    properties = schema.get("properties") if isinstance(schema, dict) else None
    properties = properties if isinstance(properties, dict) else {}
    result: dict[str, Any] = {}
    for key, value in desired.items():
        # Built-in ROVE schemas enumerate properties.  Dropping speculative
        # aliases keeps the wire payload exact even when additionalProperties
        # was omitted (and therefore defaults to true in JSON Schema).
        if properties and key not in properties:
            continue
        result[key] = value
    required = schema.get("required") if isinstance(schema, list) else schema.get("required")
    if isinstance(required, list):
        for key in required:
            if key in result or not isinstance(key, str):
                continue
            prop = properties.get(key) if isinstance(properties.get(key), dict) else {}
            if fallback and key in fallback:
                result[key] = fallback[key]
            elif key in {"group_id", "id", "task_group_id"}:
                result[key] = "group-local-collab"
            elif key in {"task_ids", "subtask_ids"}:
                result[key] = []
            elif key in {"timeout_ms", "wait_timeout_ms"}:
                result[key] = 30_000
            elif key in {"observation_id", "version"}:
                # Callers should supply these.  An empty string is invalid;
                # omit and let the runtime report a useful schema error.
                continue
            elif prop.get("type") == "array":
                result[key] = []
            elif prop.get("type") == "integer":
                result[key] = 1
            elif prop.get("type") == "number":
                result[key] = 1
            elif prop.get("type") == "boolean":
                result[key] = False
            else:
                result[key] = "local-fixture"
    return result


@dataclass
class Decision:
    text: str = ""
    calls: list[tuple[str, dict[str, Any]]] = field(default_factory=list)
    metadata: dict[str, Any] = field(default_factory=dict)

    @property
    def finish_reason(self) -> str:
        return "tool_calls" if self.calls else "stop"


class ScenarioEngine:
    def __init__(self, config: dict[str, Any]):
        self.config = config

    def decide(
        self,
        *,
        model: str,
        body: dict[str, Any],
        conversation: Conversation,
        role: str,
        scenario: str,
    ) -> Decision:
        messages = body.get("messages") if isinstance(body.get("messages"), list) else []
        system_text = "\n".join(
            str(message.get("content", ""))
            for message in messages
            if isinstance(message, dict) and message.get("role") == "system"
        )
        if role == "main":
            user_text = "\n".join(
                str(message.get("content", ""))
                for message in messages
                if isinstance(message, dict) and message.get("role") == "user"
            )
            if "role_id=collab-researcher" in user_text:
                role = "researcher"
            elif "role_id=collab-checker" in user_text:
                role = "checker"
        if "You are the planner for rove" in system_text:
            goal = next(
                (
                    str(message.get("content", ""))
                    for message in reversed(messages)
                    if isinstance(message, dict) and message.get("role") == "user"
                ),
                "完成用户任务",
            )
            goal = goal.removeprefix("Goal: ").strip().splitlines()[0][:240]
            return Decision(
                text=json.dumps(
                    {
                        "goal": goal,
                        "steps": [{"id": "1", "title": "执行并核对用户任务"}],
                    },
                    ensure_ascii=False,
                ),
                metadata={"planner": True},
            )
        if scenario == "normal":
            return self.normal(model, conversation)
        if scenario == "collab":
            return self.collaboration(body, conversation)
        if scenario == "researcher":
            return self.material_agent(body, conversation, "researcher")
        if scenario == "checker":
            return self.material_agent(body, conversation, "checker")
        if scenario == "writer":
            return self.writer(body, conversation)
        if scenario == "approval":
            return self.approval(body, conversation)
        if scenario == "conflict":
            if "conflict-b" in model.lower():
                side = "b"
            elif "conflict-a" in model.lower():
                side = "a"
            else:
                side = "b" if role == "checker" else "a"
            return self.conflict(body, conversation, side, role)
        if scenario == "append":
            return self.append(body, conversation)
        if scenario == "stop":
            return self.stop(body, conversation)
        if scenario == "long":
            return self.long_notes(body, conversation)
        if scenario == "long_output":
            return self.long_output()
        if scenario in {"delay", "failing"}:
            # Delay is applied by the HTTP layer.  A consumed failure injection
            # should not prevent the model's normal role workflow.
            inferred = infer_model_scenario(model, role)
            if inferred in {"delay", "failing"}:
                if role == "researcher":
                    inferred = "researcher"
                elif role == "checker":
                    inferred = "checker"
                elif role == "writer":
                    inferred = "writer"
                elif "collab-main" in model.lower():
                    inferred = "collab"
                else:
                    inferred = "normal"
            return self.decide(
                model=model,
                body=body,
                conversation=conversation,
                role=role,
                scenario=inferred,
            )
        if role == "researcher":
            return self.material_agent(body, conversation, "researcher")
        if role == "checker":
            return self.material_agent(body, conversation, "checker")
        if role == "writer":
            return self.writer(body, conversation)
        return self.normal(model, conversation)

    def normal(self, model: str, conversation: Conversation) -> Decision:
        prompt = conversation.last_user_text.strip()
        lowered = prompt.lower()
        if "ping" in lowered:
            text = "pong"
        elif "say hello" in lowered or "说 hello" in lowered:
            text = "hello"
        elif prompt:
            excerpt = " ".join(prompt.split())[:240]
            text = (
                f"ROVE local synthetic response from {model}. "
                f"Received request: {excerpt}"
            )
        else:
            text = f"ROVE local synthetic response from {model}."
        return Decision(text=text, metadata={"scenario": "normal"})

    def long_output(self) -> Decision:
        paragraph = (
            "Synthetic long-output token for UI scrolling and rendering tests. "
            "No factual claim or external model response is involved.\n\n"
        )
        return Decision(text=paragraph * 80, metadata={"scenario": "long_output"})

    def _tool_call(
        self,
        body: dict[str, Any],
        name: str,
        args: dict[str, Any],
    ) -> tuple[str, dict[str, Any]] | None:
        schema = _schema_for(body, name)
        if schema is None:
            return None
        return name, _project_arguments(schema, args)

    def _read(self, body: dict[str, Any], path: str) -> tuple[str, dict[str, Any]] | None:
        return self._tool_call(
            body,
            "read_file",
            {"path": path, "offset": 0, "limit": 65_536},
        )

    def _write(
        self,
        body: dict[str, Any],
        path: str,
        content: str,
        *,
        observation: Call | None = None,
    ) -> tuple[str, dict[str, Any]] | None:
        args: dict[str, Any] = {"path": path, "content": content, "mode": "overwrite"}
        if observation is not None:
            payload = observation.payload or {}
            observation_id = payload.get("observation_id")
            version = payload.get("version")
            if isinstance(observation_id, str) and isinstance(version, str):
                args["observation_id"] = observation_id
                args["version"] = version
        return self._tool_call(body, "write_file", args)

    def _final_write_or_retry(
        self,
        body: dict[str, Any],
        conversation: Conversation,
        path: str,
        content: str,
        final_text: str,
    ) -> Decision:
        successes = conversation.successful("write_file", path, after_latest_user=True)
        if any(call.name == "write_file" for call in successes):
            return Decision(text=final_text, metadata={"output": path})
        failures = conversation.failed("write_file", path, after_latest_user=True)
        if failures:
            reason = failures[-1].result or "write_file failed"
            return Decision(
                text=f"Unable to write {path}: {reason[:1200]}",
                metadata={"scenario": "write_failed", "output": path},
            )
        call = self._write(body, path, content)
        if call:
            return Decision(text=f"Writing {path}.", calls=[call], metadata={"output": path})
        return Decision(
            text=f"The runtime did not expose write_file; planned output was {path}.",
            metadata={"missing_tool": "write_file"},
        )

    def collaboration(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        report_path = "output/final-report.md"
        report = conversation.successful("write_file", report_path, after_latest_user=True)
        if report:
            return Decision(
                text=(
                    "Collaboration complete. The researcher produced "
                    "output/outline.md and the checker produced "
                    "output/fact-check.md; the final report is at "
                    "output/final-report.md."
                ),
                metadata={"scenario": "collab", "output": report_path},
            )
        failed_report = conversation.failed(
            "write_file", report_path, after_latest_user=True
        )
        if failed_report:
            return Decision(
                text="The final report write failed: "
                + (failed_report[-1].result or "")[:1200],
                metadata={"scenario": "collab", "error": "report_write_failed"},
            )

        create_calls = [call for call in conversation.calls if call.name == "create_subtask_group"]
        wait_calls = [call for call in conversation.calls if call.name == "wait_subtasks"]
        create_tool = _schema_for(body, "create_subtask_group")

        if create_tool is not None:
            if not create_calls:
                tasks = self._subtask_tasks(create_tool, conversation)
                task_key = "tasks"
                props = create_tool.get("properties") or {}
                if "tasks" not in props and "subtasks" in props:
                    task_key = "subtasks"
                desired = {task_key: tasks}
                call = self._tool_call(body, "create_subtask_group", desired)
                if call:
                    return Decision(
                        text="Creating the research and fact-check subtask group.",
                        calls=[call],
                        metadata={"scenario": "collab", "phase": "create_group"},
                    )
            latest_create = create_calls[-1]
            if latest_create.error:
                return Decision(
                    text="Subtask group creation failed: "
                    + (latest_create.result or "")[:1200],
                    metadata={"scenario": "collab", "error": "create_failed"},
                )
            if _has_tool(body, "wait_subtasks"):
                if not wait_calls:
                    group_id = self._extract_group_id(latest_create)
                    wait_schema = _schema_for(body, "wait_subtasks")
                    desired_wait: dict[str, Any] = {}
                    if group_id:
                        desired_wait["group_id"] = group_id
                    desired_wait["timeout_seconds"] = 120
                    task_ids = self._extract_task_ids(latest_create)
                    if task_ids:
                        desired_wait["task_ids"] = task_ids
                    call = self._tool_call(body, "wait_subtasks", desired_wait)
                    if call:
                        return Decision(
                            text="Waiting for research and fact-check subtasks.",
                            calls=[call],
                            metadata={"scenario": "collab", "phase": "wait"},
                        )
                elif wait_calls[-1].error:
                    return Decision(
                        text="Waiting for subtasks failed: "
                        + (wait_calls[-1].result or "")[:1200],
                        metadata={"scenario": "collab", "error": "wait_failed"},
                    )

            return self._final_write_or_retry(
                body,
                conversation,
                report_path,
                self.final_report(),
                "Collaboration complete; final report written to output/final-report.md.",
            )

        # Current ROVE releases expose ``task`` rather than persistent group
        # tools.  Emit both role calls in one assistant turn; the executor may
        # still run non-parallel-safe delegated tasks serially.
        if _has_tool(body, "task"):
            task_calls = [call for call in conversation.calls if call.name == "task"]
            roles_seen = {self._task_role(call) for call in task_calls}
            missing = [role for role in ("researcher", "checker") if role not in roles_seen]
            if missing:
                # Do not launch another role while an earlier task is unresolved.
                unresolved = [call for call in task_calls if call.result is None]
                if not unresolved:
                    role = missing[0]
                    call = self._tool_call(
                        body,
                        "task",
                        {
                            "prompt": self._role_prompt(role),
                            "agent": f"collab-{role}",
                            "max_turns": 16,
                        },
                    )
                    if call:
                        return Decision(
                            text=f"Delegating the {role} subtask.",
                            calls=[call],
                            metadata={"scenario": "collab", "phase": "task", "role": role},
                        )
            errors = [call for call in task_calls if call.error]
            if errors:
                return Decision(
                    text="A delegated subtask failed: " + (errors[-1].result or "")[:1200],
                    metadata={"scenario": "collab", "error": "task_failed"},
                )
            if len(task_calls) >= 2 and all(call.result is not None for call in task_calls):
                return self._final_write_or_retry(
                    body,
                    conversation,
                    report_path,
                    self.final_report(),
                    "Collaboration complete; final report written to output/final-report.md.",
                )
            return Decision(
                text="Waiting for delegated subtask results.",
                metadata={"scenario": "collab", "phase": "wait_task"},
            )

        return Decision(
            text=(
                "No collaboration tools are available. The fixture expected "
                "create_subtask_group/wait_subtasks or task, plus write_file."
            ),
            metadata={"scenario": "collab", "missing_tool": "collaboration"},
        )

    def _subtask_tasks(
        self, schema: dict[str, Any], conversation: Conversation
    ) -> list[dict[str, Any]]:
        tasks: list[dict[str, Any]] = []
        for role, title in (
            ("researcher", "Extract and cite verified research facts"),
            ("checker", "Check calculations, sources, and policy limits"),
        ):
            task_schema = self._task_item_schema(schema)
            preferred_role = _preferred_role_id(conversation, role)
            role_value = _role_value(task_schema or schema, role, preferred_role)
            prompt = self._role_prompt(role)
            desired: dict[str, Any] = {
                "role": role_value,
                "role_id": role_value,
                "agent": role_value,
                "agent_id": role_value,
                "title": title,
                "prompt": prompt,
                "description": prompt,
            }
            if task_schema is not None:
                projected = _project_arguments(task_schema, desired)
            else:
                projected = {"role": role_value, "title": title, "prompt": prompt}
            tasks.append(projected)
        return tasks

    def _task_item_schema(self, schema: dict[str, Any]) -> dict[str, Any] | None:
        properties = schema.get("properties") or {}
        tasks = properties.get("tasks") or properties.get("subtasks")
        if isinstance(tasks, dict) and isinstance(tasks.get("items"), dict):
            return tasks["items"]
        return None

    @staticmethod
    def _role_prompt(role: str) -> str:
        if role == "researcher":
            return (
                "role_id=collab-researcher\n"
                "Your responsibility is research extraction, not final approval. "
                "Read research-notes.md, source-register.md, and policies.md from "
                "materials/ when present, otherwise from the workspace root. "
                "Use read_file with explicit offset=0 and limit=65536. "
                "Write output/outline.md with F-001 through F-006 and source IDs. "
                "Then finish with a concise summary."
            )
        return (
            "role_id=collab-checker\n"
            "Your responsibility is independent fact-checking. "
            "Read research-notes.md, source-register.md, and policies.md from "
            "materials/ when present, otherwise from the workspace root. "
            "Use read_file with explicit offset=0 and limit=65536. "
            "Verify 18 participants, 12/18 completion, 15/42 setup reduction, "
            "and 37.5% relative error reduction. Reject 20 as the final cohort "
            "and reject unsupported causal or publication claims. "
            "Write output/fact-check.md, then finish with a concise summary."
        )

    @staticmethod
    def _task_role(call: Call) -> str:
        agent = normalize_role(call.args.get("agent") or call.args.get("role"))
        if agent in {"researcher", "checker"}:
            return agent
        prompt = str(call.args.get("prompt") or "")
        match = re.search(r"role_id\s*=\s*([A-Za-z0-9_-]+)", prompt)
        if match:
            return normalize_role(match.group(1))
        return normalize_role(prompt)

    @staticmethod
    def _extract_group_id(call: Call) -> str | None:
        payload = call.payload or {}
        for key in ("group_id", "task_group_id", "id"):
            value = payload.get(key)
            if isinstance(value, str) and value:
                return value
        match = re.search(r"\b(?:group|task_group)[_-]?id\b[\"':=\s]+([A-Za-z0-9_.-]+)", call.result or "")
        return match.group(1) if match else None

    @staticmethod
    def _extract_task_ids(call: Call) -> list[str]:
        payload = call.payload or {}
        for key in ("task_ids", "subtask_ids", "tasks"):
            value = payload.get(key)
            if isinstance(value, list):
                ids = []
                for item in value:
                    if isinstance(item, str):
                        ids.append(item)
                    elif isinstance(item, dict):
                        item_id = item.get("task_id") or item.get("id")
                        if isinstance(item_id, str):
                            ids.append(item_id)
                return ids
        return []

    @staticmethod
    def final_report() -> str:
        return """# Atlas collaboration final report

Generated by the deterministic collab-main fixture.

## Verified findings

- Final cohort: 18 participants; 20 was only an early recruitment count. [S-001]
- Median setup time fell from 42 to 27 minutes: 15 minutes / 35.7%. [S-001]
- Completion: 12/18 = 66.7%. [S-002]
- Recovered-error rate fell from 8.0% to 5.0%: 3.0 percentage points / 37.5%
  relative reduction. [S-002]

## Role artifacts

- Researcher: `output/outline.md`
- Checker: `output/fact-check.md`

## Limits and policy

The small, non-randomized study supports only a feasibility interpretation
[S-003]. External publication requires explicit human approval, and no real
secrets may be added [P-001].
"""

    def _explicit_material_path(self, conversation: Conversation, filename: str) -> str | None:
        # Prefer a path explicitly present in the current user/task prompt.
        text = conversation.last_user_text
        pattern = rf"((?:[A-Za-z0-9_.-]+/)*{re.escape(filename)})"
        matches = re.findall(pattern, text)
        if matches:
            value = _norm_path(matches[-1])
            # A bare basename in prose does not assert that the file is at the
            # workspace root.  Only an explicit directory prefix overrides the
            # materials/ -> root discovery order.
            if "/" in value:
                return value
        return None

    def _material_base(self, conversation: Conversation) -> str:
        source_names = {
            "research-notes.md",
            "source-register.md",
            "policies.md",
            "long-notes.md",
        }
        for call in reversed(conversation.calls):
            if call.name == "read_file" and call.result is not None:
                basename = call.path.rsplit("/", 1)[-1]
                if basename in source_names and "/" in call.path:
                    return call.path.rsplit("/", 1)[0]
        # If the default materials/ probe was not found, fall back to root.
        for call in conversation.failed("read_file"):
            if call.path in {"materials/research-notes.md", "materials/long-notes.md"}:
                return ""
        return "materials"

    def _discovered_material_paths(
        self, conversation: Conversation, filenames: Iterable[str]
    ) -> dict[str, str]:
        wanted = set(filenames)
        found: dict[str, str] = {}
        for call in conversation.calls:
            if call.name not in {"list_directory", "glob_paths"} or call.result is None or call.error:
                continue
            payload = call.payload or {}
            entries = payload.get("entries")
            if isinstance(entries, list):
                for entry in entries:
                    path = entry.get("path") if isinstance(entry, dict) else entry
                    if not isinstance(path, str):
                        continue
                    normalized = _norm_path(path)
                    basename = normalized.rsplit("/", 1)[-1]
                    if basename in wanted:
                        found[basename] = normalized
            for match in re.finditer(
                rf"([A-Za-z0-9_./-]*/)?({ '|'.join(re.escape(name) for name in wanted) })",
                call.result or "",
            ):
                found.setdefault(match.group(2), _norm_path(match.group(0)))
        return found

    def material_agent(
        self, body: dict[str, Any], conversation: Conversation, role: str
    ) -> Decision:
        if role == "researcher":
            required = ("research-notes.md", "source-register.md", "policies.md")
            output = "output/outline.md"
            content = fixture_data.fact_outline()
            done = "Research complete; output/outline.md contains cited facts."
        else:
            required = ("research-notes.md", "source-register.md", "policies.md")
            output = "output/fact-check.md"
            content = fixture_data.fact_check()
            done = "Fact-check complete; output/fact-check.md records verdicts and sources."

        output_success = conversation.successful("write_file", output, after_latest_user=True)
        if any(call.name == "write_file" for call in output_success):
            return Decision(text=done, metadata={"scenario": role, "output": output})
        output_failure = conversation.failed("write_file", output, after_latest_user=True)
        if output_failure:
            return Decision(
                text=f"Unable to write {output}: {(output_failure[-1].result or '')[:1200]}",
                metadata={"scenario": role, "error": "write_failed"},
            )

        base = self._material_base(conversation)
        discovered = self._discovered_material_paths(conversation, required)
        paths: dict[str, str] = {}
        for filename in required:
            explicit = self._explicit_material_path(conversation, filename)
            if explicit:
                paths[filename] = explicit
            elif filename in discovered:
                paths[filename] = discovered[filename]
            elif base:
                paths[filename] = f"{base}/{filename}"
            else:
                paths[filename] = filename

        # Follow a bounded read continuation before treating a file as complete.
        for filename in required:
            path = paths[filename]
            latest = conversation.latest_read(path)
            if latest is None or latest.error:
                continue
            payload = latest.payload or {}
            continuation = payload.get("continuation")
            if payload.get("truncated") and isinstance(continuation, str):
                call = self._tool_call(
                    body,
                    "read_file",
                    {"path": path, "continuation": continuation},
                )
                if call:
                    return Decision(
                        text=f"Reading the next page of {path}.",
                        calls=[call],
                        metadata={"scenario": role, "phase": "continuation", "path": path},
                    )

        complete: set[str] = set()
        failed_paths: set[str] = set()
        for filename in required:
            path = paths[filename]
            latest = conversation.latest_read(path)
            if latest is not None and not latest.error:
                payload = latest.payload or {}
                if not payload.get("truncated"):
                    complete.add(filename)
            elif latest is not None and latest.error:
                failed_paths.add(path)

        missing = [name for name in required if name not in complete]
        if missing:
            # Probe the primary research file first so a materials/ vs root
            # layout can be discovered without three simultaneous failures.
            ordered = [name for name in required if name in missing]
            if "research-notes.md" in ordered and conversation.latest_read(
                paths["research-notes.md"]
            ) is None:
                ordered = ["research-notes.md"]
            else:
                ordered = [
                    name
                    for name in ordered
                    if conversation.latest_read(paths[name]) is None
                    or (conversation.latest_read(paths[name]) and conversation.latest_read(paths[name]).error)  # type: ignore[union-attr]
                ]

            calls: list[tuple[str, dict[str, Any]]] = []
            for filename in ordered:
                path = paths[filename]
                latest = conversation.latest_read(path)
                if latest is not None and latest.error:
                    # If both conventional roots failed, ask the runtime for a
                    # recursive directory listing rather than looping forever.
                    if _has_tool(body, "list_directory") and not any(
                        call.name == "list_directory" and call.result is not None
                        for call in conversation.calls
                    ):
                        listing = self._tool_call(
                            body,
                            "list_directory",
                            {"path": ".", "recursive": True, "limit": 500},
                        )
                        if listing:
                            return Decision(
                                text="Locating the synthetic material files.",
                                calls=[listing],
                                metadata={"scenario": role, "phase": "discover"},
                            )
                    continue
                read = self._read(body, path)
                if read:
                    calls.append(read)
                if len(calls) >= 3:
                    break
            if calls:
                return Decision(
                    text="Reading the synthetic source materials with bounded observations.",
                    calls=calls,
                    metadata={"scenario": role, "phase": "read"},
                )
            if len(complete) < len(required):
                return Decision(
                    text=(
                        f"Could not locate all required materials for {role}. "
                        f"Missing: {', '.join(missing)}. Failed paths: "
                        f"{', '.join(sorted(failed_paths)) or 'none'}."
                    ),
                    metadata={"scenario": role, "error": "materials_missing"},
                )

        return self._final_write_or_retry(body, conversation, output, content, done)

    def writer(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        output = "output/writer-report.md"
        content = (
            "# Writer fixture\n\n"
            "The deterministic writer role uses verified facts from S-001 and "
            "S-002 and preserves the limitations in S-003.\n"
        )
        return self._final_write_or_retry(
            body,
            conversation,
            output,
            content,
            "Writer output complete: output/writer-report.md.",
        )

    def approval(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        config = self.config
        path = str(config.get("path") or "output/approval-demo.md")
        include_edit = bool(config.get("include_edit", False))
        if str(config.get("operations") or "").lower() == "both":
            include_edit = True
        if str(config.get("operation") or "").lower() == "edit":
            include_edit = True

        writes = conversation.successful("write_file", path, after_latest_user=True)
        write_done = any(call.name == "write_file" for call in writes)
        write_failures = conversation.failed("write_file", path, after_latest_user=True)
        if write_failures:
            return Decision(
                text="Approval write did not complete: "
                + (write_failures[-1].result or "")[:1200],
                metadata={"scenario": "approval", "decision": "denied_or_failed"},
            )
        if not write_done:
            content = "# Approval fixture\n\nApproval write v1.\n"
            call = self._write(body, path, content)
            if call:
                return Decision(
                    text="Requesting approval for the fixture write.",
                    calls=[call],
                    metadata={"scenario": "approval", "operation": "write_file"},
                )

        if not include_edit:
            return Decision(
                text="Approval write completed; no edit was requested.",
                metadata={"scenario": "approval", "approved": True},
            )

        reads = [
            call
            for call in conversation.calls
            if call.name == "read_file"
            and _same_path(call.path, path)
            and call.result is not None
            and conversation.after_user(call)
        ]
        if not reads:
            read = self._read(body, path)
            if read:
                return Decision(
                    text="Reading the approved file before the second approval edit.",
                    calls=[read],
                    metadata={"scenario": "approval", "phase": "read_for_edit"},
                )
        edits = [
            call
            for call in conversation.calls
            if call.name == "edit_file" and _same_path(call.path, path) and conversation.after_user(call)
        ]
        if not edits:
            observation = reads[-1] if reads else None
            payload = observation.payload if observation else None
            observation_id = (payload or {}).get("observation_id")
            version = (payload or {}).get("version")
            if isinstance(observation_id, str) and isinstance(version, str):
                edit = self._tool_call(
                    body,
                    "edit_file",
                    {
                        "path": path,
                        "old_text": "Approval write v1.",
                        "new_text": "Approval write v2 after edit approval.",
                        "observation_id": observation_id,
                        "version": version,
                    },
                )
                if edit:
                    return Decision(
                        text="Requesting approval for the fixture exact edit.",
                        calls=[edit],
                        metadata={"scenario": "approval", "operation": "edit_file"},
                    )
        if edits and edits[-1].error:
            return Decision(
                text="Approval edit did not complete: " + (edits[-1].result or "")[:1200],
                metadata={"scenario": "approval", "decision": "edit_denied_or_failed"},
            )
        return Decision(
            text="Approval write and edit completed.",
            metadata={"scenario": "approval", "approved": True},
        )

    def conflict(
        self,
        body: dict[str, Any],
        conversation: Conversation,
        side: str,
        detected_role: str = "main",
    ) -> Decision:
        configured_path = str(self.config.get("path") or "shared.md")
        prompt_match = re.search(r"([A-Za-z0-9_./-]*shared\.md)", conversation.last_user_text)
        path = _norm_path(prompt_match.group(1)) if prompt_match else configured_path
        if path == "shared.md" and any(
            _same_path(call.path, "materials/shared.md") for call in conversation.calls
        ):
            path = "materials/shared.md"
        default_role = detected_role if detected_role in {"researcher", "checker", "writer"} else f"collaborator-{side}"
        role = str(self.config.get("role") or default_role)
        old_text = str(self.config.get("old_text") or "Baseline shared document.")
        new_text = str(
            self.config.get("new_text")
            or f"Updated by {role} ({side}); conflict fixture marker."
        )

        edits = [
            call
            for call in conversation.calls
            if call.name == "edit_file" and _same_path(call.path, path)
        ]
        if edits:
            latest = edits[-1]
            if latest.error:
                return Decision(
                    text=(
                        f"CONFLICT_DETECTED for {role}: the observed version was "
                        "stale or the baseline text was no longer present. "
                        + (latest.result or "")[:1000]
                    ),
                    metadata={
                        "scenario": "conflict",
                        "side": side,
                        "outcome": "conflict",
                        "path": path,
                    },
                )
            return Decision(
                text=f"Conflict-fixture edit for {role} succeeded.",
                metadata={"scenario": "conflict", "side": side, "outcome": "edited"},
            )

        read = conversation.latest_read(path)
        if read is None or read.error:
            if read is not None and read.error and path == "shared.md":
                alternate = "materials/shared.md"
                if not any(_same_path(call.path, alternate) for call in conversation.calls):
                    read_call = self._read(body, alternate)
                    if read_call:
                        return Decision(
                            text="Reading the shared fixture from materials/.",
                            calls=[read_call],
                            metadata={"scenario": "conflict", "phase": "read", "path": alternate},
                        )
            read_call = self._read(body, path)
            if read_call and read is None:
                return Decision(
                    text=f"Reading {path} with an explicit versioned observation.",
                    calls=[read_call],
                    metadata={"scenario": "conflict", "phase": "read", "path": path},
                )
            return Decision(
                text=f"Unable to read shared conflict fixture {path}.",
                metadata={"scenario": "conflict", "error": "read_failed"},
            )

        payload = read.payload or {}
        observation_id = payload.get("observation_id")
        version = payload.get("version")
        if not isinstance(observation_id, str) or not isinstance(version, str):
            return Decision(
                text="read_file did not return observation_id/version; explicit offset/limit is required.",
                metadata={"scenario": "conflict", "error": "missing_observation"},
            )

        observed_content = str(payload.get("content") or "")
        edit_old = old_text
        if edit_old not in observed_content:
            if "conflict fixture marker" in observed_content:
                # Another role already changed the baseline.  Keep the original
                # old_text so a sequential second role also observes the
                # concurrent-modification failure instead of rebasing silently.
                pass
            else:
                # Keep the fixture usable with a custom shared file.  A unique
                # non-empty observed line is safer than inventing text.
                candidates = [
                    line.strip()
                    for line in observed_content.splitlines()
                    if line.strip() and not line.lstrip().startswith("#")
                ]
                if candidates:
                    edit_old = candidates[0]
        edit = self._tool_call(
            body,
            "edit_file",
            {
                "path": path,
                "old_text": edit_old,
                "new_text": new_text,
                "observation_id": observation_id,
                "version": version,
            },
        )
        if edit:
            return Decision(
                text=f"Submitting {role}'s edit with observation {observation_id}.",
                calls=[edit],
                metadata={
                    "scenario": "conflict",
                    "phase": "edit",
                    "side": side,
                    "observation_id": observation_id,
                    "version": version,
                },
            )
        return Decision(
            text="edit_file is unavailable; cannot exercise the conflict path.",
            metadata={"scenario": "conflict", "missing_tool": "edit_file"},
        )

    def append(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        configured_path = self.config.get("path")
        prompt_paths = re.findall(
            r"([A-Za-z0-9_./-]+\.md)", conversation.last_user_text
        )
        append_paths = [value for value in prompt_paths if "append" in value.lower()]
        prior_append_writes = [
            call
            for call in conversation.calls
            if call.name == "write_file" and "append" in call.path.lower()
        ]
        if configured_path:
            path = _norm_path(configured_path)
        elif append_paths:
            path = _norm_path(append_paths[-1])
        elif prior_append_writes:
            path = prior_append_writes[-1].path
        else:
            path = "output/append-report.md"
        prompt = conversation.last_user_text.strip()
        writes_after = [
            call
            for call in conversation.calls
            if call.name == "write_file"
            and _same_path(call.path, path)
            and call.result is not None
            and conversation.after_user(call)
        ]
        if writes_after:
            if writes_after[-1].error:
                return Decision(
                    text="Append revision write failed: " + (writes_after[-1].result or "")[:1200],
                    metadata={"scenario": "append", "error": "write_failed"},
                )
            return Decision(
                text=f"Append revision incorporated into {path}. Latest instruction: {prompt[:400]}",
                metadata={"scenario": "append", "revised": True, "path": path},
            )

        prior_writes = [
            call
            for call in conversation.calls
            if call.name == "write_file"
            and _same_path(call.path, path)
            and call.result is not None
            and not call.error
        ]
        revising = bool(prior_writes)
        observation: Call | None = None
        if revising:
            read = conversation.latest_read(path, after_latest_user=True)
            if read is None:
                read_call = self._read(body, path)
                if read_call:
                    return Decision(
                        text="Reading the previous report before applying the append instruction.",
                        calls=[read_call],
                        metadata={"scenario": "append", "phase": "read"},
                    )
            elif read.error:
                return Decision(
                    text=f"Unable to read {path} for append revision: {(read.result or '')[:1000]}",
                    metadata={"scenario": "append", "error": "read_failed"},
                )
            else:
                observation = read

        previous = ""
        if observation and observation.payload:
            previous = str(observation.payload.get("content") or "")
        if not previous:
            previous = "# Append report\n\nInitial verified cohort: 18 participants [S-001].\n"
        marker = "## Appended revision"
        content = (
            previous.rstrip()
            + f"\n\n{marker}\n\n"
            + "The following appended user instruction was incorporated by the "
            + f"deterministic fixture:\n\n> {prompt}\n"
        )
        call = self._write(body, path, content, observation=observation)
        if call:
            return Decision(
                text="Revising the report with the appended instruction.",
                calls=[call],
                metadata={"scenario": "append", "phase": "write", "revising": revising},
            )
        return Decision(
            text=f"write_file is unavailable; appended instruction was: {prompt[:800]}",
            metadata={"scenario": "append", "missing_tool": "write_file"},
        )

    def stop(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        mode = str(self.config.get("mode") or "delay")
        if mode != "tools":
            return Decision(
                text="Stop fixture reached its delayed final response.",
                metadata={"scenario": "stop", "mode": "delay"},
            )
        shell_calls = [
            call
            for call in conversation.calls
            if call.name == "run_shell" and conversation.after_user(call)
        ]
        turns = max(1, int(self.config.get("turns") or 3))
        if len(shell_calls) < turns:
            command = str(
                self.config.get("command")
                or "printf 'rove local stop scenario tick\\n'"
            )
            call = self._tool_call(
                body,
                "run_shell",
                {"command": command, "background": False},
            )
            if call:
                return Decision(
                    text=f"Stop fixture tool turn {len(shell_calls) + 1}/{turns}.",
                    calls=[call],
                    metadata={"scenario": "stop", "phase": "tool", "turn": len(shell_calls) + 1},
                )
        return Decision(
            text="Stop fixture completed all configured tool turns.",
            metadata={"scenario": "stop", "mode": "tools"},
        )

    def long_notes(self, body: dict[str, Any], conversation: Conversation) -> Decision:
        # Reuse the bounded material reader with long-notes as its sole source.
        path = "materials/long-notes.md"
        explicit = self._explicit_material_path(conversation, "long-notes.md")
        if explicit:
            path = explicit
        else:
            base = self._material_base(conversation)
            path = f"{base}/long-notes.md" if base else "long-notes.md"
        latest = conversation.latest_read(path)
        if latest is None:
            read = self._read(body, path)
            if read:
                return Decision(text="Reading long-notes.md.", calls=[read])
        elif not latest.error:
            payload = latest.payload or {}
            continuation = payload.get("continuation")
            if payload.get("truncated") and isinstance(continuation, str):
                read = self._tool_call(
                    body,
                    "read_file",
                    {"path": path, "continuation": continuation},
                )
                if read:
                    return Decision(text="Following the long-notes continuation.", calls=[read])
            else:
                output = "output/long-summary.md"
                return self._final_write_or_retry(
                    body,
                    conversation,
                    output,
                    "# Long-notes summary\n\nReached L-321 and verified 18 participants [S-001].\n",
                    "Long-notes read to the end and summary written.",
                )
        return Decision(
            text="Could not read long-notes.md; generate fixtures and place them in the workspace.",
            metadata={"scenario": "long", "error": "read_failed"},
        )


class ControlState:
    def __init__(self, max_records: int = 1000):
        self.lock = threading.RLock()
        self.max_records = max_records
        self.requests: list[dict[str, Any]] = []
        self.active = 0
        self.max_active = 0
        self.sequence = 0
        self.scenario = self.default_scenario()
        self.failure_budgets: dict[str, int] = {}
        self.seen_conversation_failures: set[str] = set()
        self.conflict_reads: dict[tuple[str, str], set[str]] = {}
        self.conflict_condition = threading.Condition(self.lock)

    @staticmethod
    def default_scenario() -> dict[str, Any]:
        return {"name": "auto"}

    def reset(self, scenario: dict[str, Any] | None = None) -> None:
        with self.lock:
            self.requests.clear()
            self.active = 0
            self.max_active = 0
            self.sequence = 0
            self.failure_budgets.clear()
            self.seen_conversation_failures.clear()
            self.conflict_reads.clear()
            self.scenario = normalize_scenario(scenario or {"name": "auto"})

    def begin(self) -> None:
        with self.lock:
            self.active += 1
            self.max_active = max(self.max_active, self.active)

    def end(self) -> None:
        with self.lock:
            self.active = max(0, self.active - 1)

    def new_request_id(self, supplied: str | None) -> str:
        with self.lock:
            self.sequence += 1
            sequence = self.sequence
        if supplied and re.fullmatch(r"[A-Za-z0-9_.:-]{1,128}", supplied):
            return supplied
        return f"req-{sequence:06d}-{uuid.uuid4().hex[:8]}"

    def add_record(self, record: dict[str, Any]) -> None:
        with self.lock:
            self.requests.append(record)
            if len(self.requests) > self.max_records:
                del self.requests[: len(self.requests) - self.max_records]

    def update_record(self, request_id: str, **fields: Any) -> None:
        with self.lock:
            for record in reversed(self.requests):
                if record.get("request_id") == request_id:
                    record.update(fields)
                    return

    def snapshot_requests(self, *, limit: int | None = None, summary: bool = False) -> dict[str, Any]:
        with self.lock:
            records = list(self.requests)
            active = self.active
            max_active = self.max_active
            total_recorded = len(self.requests)
        if limit is not None:
            records = records[-limit:]
        if summary:
            records = [
                {
                    key: record.get(key)
                    for key in (
                        "request_id",
                        "sequence",
                        "model",
                        "timestamp",
                        "duration_ms",
                        "status",
                        "scenario",
                        "role",
                        "active",
                        "max_active",
                        "tool_names",
                        "error_code",
                    )
                }
                for record in records
            ]
        return {
            "requests": records,
            "count": len(records),
            "total_recorded": total_recorded,
            "active": active,
            "max_active": max_active,
            "scenario": self.get_scenario(),
        }

    def get_scenario(self) -> dict[str, Any]:
        with self.lock:
            snapshot = json.loads(json.dumps(self.scenario))
            snapshot.pop("_remaining", None)
            return snapshot

    def set_scenario(self, scenario: dict[str, Any]) -> dict[str, Any]:
        normalized = normalize_scenario(scenario)
        with self.lock:
            self.scenario = normalized
            self.failure_budgets.clear()
            self.seen_conversation_failures.clear()
            self.conflict_reads.clear()
            return json.loads(json.dumps(self.scenario))

    def wait_for_conflict_reads(
        self, path: str, version: str, role: str, parties: int, timeout: float = 15
    ) -> None:
        with self.conflict_condition:
            roles = self.conflict_reads.setdefault((path, version), set())
            roles.add(role)
            self.conflict_condition.notify_all()
            if not self.conflict_condition.wait_for(lambda: len(roles) >= parties, timeout):
                raise TimeoutError("conflict fixture did not observe all roles reading the same version")

    def should_fail(self, scenario: str, conversation_key: str) -> bool:
        with self.lock:
            config = self.scenario
            if config.get("name") == scenario and config.get("fail_times") is not None:
                remaining = int(config.get("_remaining", config["fail_times"]))
                if remaining < 0:
                    return True
                if remaining <= 0:
                    return False
                config["_remaining"] = remaining - 1
                return True
            if scenario == "failing":
                # Model-selected failing fails once per logical conversation,
                # even when retries and appended turns reorder request sequence.
                if conversation_key in self.seen_conversation_failures:
                    return False
                self.seen_conversation_failures.add(conversation_key)
                return True
            return True


def normalize_scenario(raw: dict[str, Any]) -> dict[str, Any]:
    if "scenario" in raw and isinstance(raw["scenario"], (str, dict)):
        nested = raw["scenario"]
        if isinstance(nested, str):
            raw = {**raw, "name": nested}
        else:
            raw = {**raw, **nested}
    name = str(raw.get("name") or raw.get("scenario_name") or "auto").strip().lower()
    name = SCENARIO_ALIASES.get(name, name)
    if name not in SCENARIO_NAMES:
        raise ValueError(f"unknown scenario: {name}")
    result = dict(raw)
    result["name"] = name
    result.pop("scenario", None)
    result.pop("scenario_name", None)
    result.pop("_remaining", None)

    defaults: dict[str, Any] = {}
    if name == "failing":
        defaults = {"status": 500, "code": "server_error", "fail_times": 1}
    elif name == "unauthorized":
        defaults = {"status": 401, "code": "invalid_api_key"}
    elif name == "not_found":
        defaults = {"status": 404, "code": "model_not_found"}
    elif name == "rate_limited":
        defaults = {"status": 429, "code": "rate_limit_exceeded", "retry_after": 0}
    elif name == "server_error":
        defaults = {"status": 500, "code": "server_error"}
    elif name == "timeout":
        defaults = {"delay_ms": 30_000, "status": 504, "code": "model_timeout"}
    elif name == "delay":
        defaults = {"delay_ms": 2_000}
    elif name == "stop":
        defaults = {"mode": "delay", "delay_ms": 30_000, "turns": 3}
    elif name == "approval":
        defaults = {"include_edit": False}
    if "status" not in raw and "error_status" in raw:
        result["status"] = raw["error_status"]
    if "fail_times" not in raw and "fail_first" in raw:
        result["fail_times"] = 1 if raw["fail_first"] else 0
    result = {**defaults, **result}
    if "fail_times" in result:
        try:
            result["fail_times"] = int(result["fail_times"])
        except (TypeError, ValueError):
            raise ValueError("fail_times must be an integer")
    if "delay_ms" in result:
        try:
            result["delay_ms"] = max(0, min(600_000, int(result["delay_ms"])))
        except (TypeError, ValueError):
            raise ValueError("delay_ms must be an integer")
    return result


def _scenario_target_matches(config: dict[str, Any], model: str, role: str) -> bool:
    target = config.get("target")
    if target is None:
        return True
    targets = target if isinstance(target, list) else [target]
    lowered_model = model.lower()
    for item in targets:
        value = str(item).lower()
        if value in {role, f"collab-{role}", lowered_model} or value in lowered_model:
            return True
    return False


def _error_payload(status: int, code: str, message: str, model: str) -> dict[str, Any]:
    error_type = {
        401: "authentication_error",
        403: "permission_error",
        404: "not_found_error",
        429: "rate_limit_error",
        400: "invalid_request_error",
    }.get(status, "api_error")
    if code == "context_length_exceeded":
        message = (
            "This model's maximum context length is 8192 tokens. However, your "
            "messages resulted in 9001 tokens."
        )
    return {
        "error": {
            "message": message,
            "type": error_type,
            "param": None,
            "code": code,
            "model": model,
        }
    }


class LocalModelServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address: tuple[str, int], state: ControlState, verbose: bool = False):
        self.state = state
        self.verbose = verbose
        super().__init__(address, LocalModelHandler)


class LocalModelHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "ROVELocalFixture/1.0"
    sys_version = ""

    @property
    def control(self) -> ControlState:
        return self.server.state  # type: ignore[attr-defined]

    def log_message(self, fmt: str, *args: Any) -> None:
        if getattr(self.server, "verbose", False):
            super().log_message(fmt, *args)

    def _send_json(
        self,
        status: int,
        payload: Any,
        *,
        request_id: str | None = None,
        extra_headers: dict[str, str] | None = None,
    ) -> None:
        data = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("Access-Control-Allow-Origin", "*")
        if request_id:
            self.send_header("X-Request-ID", request_id)
        for key, value in (extra_headers or {}).items():
            self.send_header(key, value)
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def _read_json(self) -> Any:
        raw_length = self.headers.get("Content-Length")
        if raw_length is None:
            raise ValueError("Content-Length is required")
        try:
            length = int(raw_length)
        except ValueError as exc:
            raise ValueError("invalid Content-Length") from exc
        if length == 0:
            return {}
        if length < 0 or length > MAX_REQUEST_BODY_BYTES:
            raise ValueError("request body too large")
        data = self.rfile.read(length)
        return json.loads(data.decode("utf-8"))

    def do_OPTIONS(self) -> None:  # noqa: N802 - stdlib handler name
        self.send_response(204)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.send_header("Access-Control-Allow-Methods", "GET, POST, OPTIONS")
        self.send_header("Access-Control-Allow-Headers", "Authorization, Content-Type, X-Request-ID")
        self.send_header("Content-Length", "0")
        self.end_headers()

    def do_GET(self) -> None:  # noqa: N802
        parsed = urlparse(self.path)
        path = parsed.path
        query = parse_qs(parsed.query)
        request_id = self.control.new_request_id(self.headers.get("X-Request-ID"))
        if path in {"/v1/models", "/models"}:
            models = MODEL_CATALOG
            search = (query.get("search") or query.get("q") or [""])[0].strip().lower()
            if search:
                terms = search.split()
                models = [
                    model
                    for model in models
                    if all(term in model["id"].lower() for term in terms)
                ]
            self._send_json(
                200,
                {"object": "list", "data": models},
                request_id=request_id,
            )
            return
        if path.startswith("/v1/models/"):
            model_id = unquote(path.rsplit("/", 1)[-1])
            model = next((item for item in MODEL_CATALOG if item["id"] == model_id), None)
            if model is None:
                self._send_json(
                    404,
                    _error_payload(404, "model_not_found", f"Unknown model: {model_id}", model_id),
                    request_id=request_id,
                )
            else:
                self._send_json(200, model, request_id=request_id)
            return
        if path == "/__control/requests":
            limit_raw = (query.get("limit") or [None])[0]
            try:
                limit = int(limit_raw) if limit_raw is not None else None
            except ValueError:
                limit = None
            summary = (query.get("summary") or ["0"])[0] in {"1", "true", "yes"}
            self._send_json(
                200,
                self.control.snapshot_requests(limit=limit, summary=summary),
                request_id=request_id,
            )
            return
        if path == "/__control/scenario":
            self._send_json(
                200,
                {"scenario": self.control.get_scenario()},
                request_id=request_id,
            )
            return
        if path == "/__control/health":
            self._send_json(
                200,
                {
                    "ok": True,
                    "service": "rove-local-model-fixture",
                    "models": len(MODEL_CATALOG),
                    "active": self.control.active,
                    "max_active": self.control.max_active,
                },
                request_id=request_id,
            )
            return
        if path == "/":
            self._send_json(
                200,
                {
                    "service": "rove-local-model-fixture",
                    "models": len(MODEL_CATALOG),
                    "endpoints": [
                        "/v1/models",
                        "/v1/chat/completions",
                        "/__control/requests",
                        "/__control/reset",
                        "/__control/scenario",
                    ],
                },
                request_id=request_id,
            )
            return
        self._send_json(
            404,
            _error_payload(404, "not_found", f"Unknown endpoint: {path}", ""),
            request_id=request_id,
        )

    def do_POST(self) -> None:  # noqa: N802
        path = urlparse(self.path).path
        request_id = self.control.new_request_id(self.headers.get("X-Request-ID"))
        if path == "/__control/reset":
            try:
                raw = self._read_json() if self.headers.get("Content-Length") else {}
                if raw is None:
                    raw = {}
                if not isinstance(raw, dict):
                    raise ValueError("reset body must be an object")
                scenario = raw.get("scenario", raw)
                self.control.reset(scenario if isinstance(scenario, dict) else {"name": scenario})
            except (ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, _error_payload(400, "invalid_request_error", str(exc), ""))
                return
            scenario = self.control.get_scenario()
            self._send_json(
                200,
                {"ok": True, "scenario": scenario, "name": scenario.get("name")},
                request_id=request_id,
            )
            return
        if path == "/__control/scenario":
            try:
                raw = self._read_json()
                if not isinstance(raw, dict):
                    raise ValueError("scenario body must be an object")
                scenario = self.control.set_scenario(raw)
            except (ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, _error_payload(400, "invalid_request_error", str(exc), ""))
                return
            self._send_json(
                200,
                {"ok": True, "scenario": scenario, "name": scenario.get("name")},
                request_id=request_id,
            )
            return
        if path not in {"/v1/chat/completions", "/chat/completions"}:
            self._send_json(
                404,
                _error_payload(404, "not_found", f"Unknown endpoint: {path}", ""),
                request_id=request_id,
            )
            return
        self.handle_chat(request_id)

    def handle_chat(self, request_id: str) -> None:
        started = time.monotonic()
        timestamp = datetime.now(timezone.utc).isoformat()
        self.control.begin()
        record: dict[str, Any] = {
            "request_id": request_id,
            "sequence": self.control.sequence,
            "timestamp": timestamp,
            "epoch": time.time(),
            "model": None,
            "messages": [],
            "tools": [],
            "tool_choice": None,
            "stream": None,
            "options": {},
            "auth_present": bool(self.headers.get("Authorization")),
            "client_request_id": self.headers.get("X-Request-ID"),
            "status": None,
            "scenario": None,
            "role": None,
            "active": self.control.active,
            "max_active": self.control.max_active,
        }
        try:
            try:
                body = self._read_json()
                if not isinstance(body, dict):
                    raise ValueError("request body must be a JSON object")
            except (ValueError, json.JSONDecodeError, UnicodeDecodeError) as exc:
                record.update(status=400, error_code="invalid_request_error", error=str(exc))
                self.control.add_record(record)
                self._send_json(
                    400,
                    _error_payload(400, "invalid_request_error", str(exc), ""),
                    request_id=request_id,
                )
                return

            model = str(body.get("model") or "")
            messages = body.get("messages") if isinstance(body.get("messages"), list) else []
            tools = body.get("tools") if isinstance(body.get("tools"), list) else []
            record.update(
                model=model,
                messages=messages,
                tools=tools,
                tool_choice=body.get("tool_choice"),
                stream=bool(body.get("stream")),
                options={
                    key: body.get(key)
                    for key in (
                        "temperature",
                        "top_p",
                        "max_tokens",
                        "frequency_penalty",
                        "presence_penalty",
                        "reasoning_effort",
                    )
                    if key in body
                },
            )
            record["status"] = "in_progress"
            self.control.add_record(record)
            conversation = Conversation.parse([m for m in messages if isinstance(m, dict)])
            role = detect_role(model, conversation)
            config = self.control.get_scenario()
            global_name = config.get("name", "auto")
            inferred = infer_model_scenario(model, role)
            if global_name != "auto" and _scenario_target_matches(config, model, role):
                scenario = str(global_name)
            else:
                scenario = inferred
            record["role"] = role
            record["scenario"] = scenario

            if model not in MODEL_IDS and not model.startswith("delay-") and global_name == "auto":
                self._finish_error(
                    request_id,
                    record,
                    started,
                    404,
                    "model_not_found",
                    f"The model '{model}' does not exist in the local fixture catalog.",
                    extra_headers={},
                )
                return

            conversation_key = _sha(f"{role}\0{conversation.last_user_text}")
            error_status: int | None = None
            error_code = str(config.get("code") or "")
            error_message = str(config.get("message") or "")
            retry_after = config.get("retry_after")

            if scenario in {"unauthorized", "not_found", "rate_limited", "server_error", "timeout", "context_length"}:
                # Model-selected errors are persistent.  Control-selected
                # failing uses a per-conversation/global failure budget.
                if global_name == scenario and global_name == "failing":
                    pass
                else:
                    error_status = int(config.get("status") or {
                        "unauthorized": 401,
                        "not_found": 404,
                        "rate_limited": 429,
                        "server_error": 500,
                        "timeout": 504,
                        "context_length": 400,
                    }[scenario])
                    error_code = error_code or {
                        "unauthorized": "invalid_api_key",
                        "not_found": "model_not_found",
                        "rate_limited": "rate_limit_exceeded",
                        "server_error": "server_error",
                        "timeout": "model_timeout",
                        "context_length": "context_length_exceeded",
                    }[scenario]
                    error_message = error_message or f"Local fixture injected {error_status} ({scenario})."
            elif scenario == "failing":
                if self.control.should_fail(scenario, conversation_key):
                    error_status = int(config.get("status") or 500)
                    error_code = error_code or "server_error"
                    error_message = error_message or "Local fixture injected a retryable failure."

            delay_ms = config.get("delay_ms") if global_name == scenario else None
            if scenario in {"delay", "stop", "timeout"} and delay_ms is None:
                delay_ms = {"delay": 2_000, "stop": 30_000, "timeout": 30_000}[scenario]
            if model.startswith("delay-") and global_name == "auto":
                match = re.match(r"delay-(\d+)", model)
                if match:
                    delay_ms = min(600_000, int(match.group(1)))
            if delay_ms:
                record["delay_ms"] = delay_ms
                time.sleep(float(delay_ms) / 1000.0)

            if error_status is not None:
                headers = {}
                if error_status == 429:
                    seconds = retry_after if retry_after is not None else 0
                    headers["Retry-After"] = str(max(0, int(seconds)))
                self._finish_error(
                    request_id,
                    record,
                    started,
                    error_status,
                    error_code,
                    error_message,
                    extra_headers=headers,
                )
                return

            engine = ScenarioEngine(config)
            decision = engine.decide(
                model=model,
                body=body,
                conversation=conversation,
                role=role,
                scenario=scenario,
            )
            if scenario == "conflict" and decision.metadata.get("phase") == "edit":
                parties = int(config.get("read_barrier_parties") or 0)
                if parties:
                    self.control.wait_for_conflict_reads(
                        str(decision.calls[0][1]["path"]),
                        str(decision.metadata["version"]),
                        role,
                        parties,
                    )
            # Assign stable IDs only at the wire boundary.
            calls = [
                {
                    "id": f"call_{uuid.uuid4().hex}_{index}",
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": json.dumps(args, ensure_ascii=False, separators=(",", ":")),
                    },
                }
                for index, (name, args) in enumerate(decision.calls)
            ]
            record.update(
                status=200,
                duration_ms=round((time.monotonic() - started) * 1000, 3),
                tool_names=[call["function"]["name"] for call in calls],
                decision=decision.metadata,
                response_text=decision.text[:2000],
                response_tool_calls=calls,
                prompt_tokens=max(1, self._estimate_tokens(json.dumps(messages, ensure_ascii=False))),
                completion_tokens=max(
                    1,
                    self._estimate_tokens(
                        decision.text + "".join(call["function"]["arguments"] for call in calls)
                    ),
                ),
            )
            record["total_tokens"] = record["prompt_tokens"] + record["completion_tokens"]
            self.control.update_record(request_id, **{
                key: value
                for key, value in record.items()
                if key not in {"request_id", "messages", "tools"}
            })
            if body.get("stream") is True:
                self._send_sse(
                    model=model,
                    request_id=request_id,
                    text=decision.text,
                    calls=calls,
                    finish_reason=decision.finish_reason,
                    usage={
                        "prompt_tokens": record["prompt_tokens"],
                        "completion_tokens": record["completion_tokens"],
                        "total_tokens": record["total_tokens"],
                    },
                )
            else:
                message: dict[str, Any] = {"role": "assistant", "content": decision.text}
                if calls:
                    message["tool_calls"] = calls
                payload = {
                    "id": f"chatcmpl-{request_id}",
                    "object": "chat.completion",
                    "created": MODEL_CREATED,
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "message": message,
                            "finish_reason": decision.finish_reason,
                        }
                    ],
                    "usage": {
                        "prompt_tokens": record["prompt_tokens"],
                        "completion_tokens": record["completion_tokens"],
                        "total_tokens": record["total_tokens"],
                    },
                }
                self._send_json(200, payload, request_id=request_id)
        except (BrokenPipeError, ConnectionResetError):
            self.control.update_record(request_id, status=499, error_code="client_disconnected")
        except Exception as exc:  # Keep the fixture server alive and make failures visible.
            self.control.update_record(
                request_id,
                status=500,
                error_code="fixture_exception",
                error=f"{type(exc).__name__}: {exc}",
            )
            try:
                self._send_json(
                    500,
                    _error_payload(500, "fixture_exception", f"{type(exc).__name__}: {exc}", ""),
                    request_id=request_id,
                )
            except (BrokenPipeError, ConnectionResetError):
                pass
        finally:
            self.control.end()

    def _finish_error(
        self,
        request_id: str,
        record: dict[str, Any],
        started: float,
        status: int,
        code: str,
        message: str,
        *,
        extra_headers: dict[str, str],
    ) -> None:
        record.update(
            status=status,
            error_code=code,
            error=message[:2000],
            duration_ms=round((time.monotonic() - started) * 1000, 3),
        )
        self.control.update_record(
            request_id,
            status=status,
            error_code=code,
            error=message[:2000],
            duration_ms=round((time.monotonic() - started) * 1000, 3),
        )
        self._send_json(
            status,
            _error_payload(status, code, message, str(record.get("model") or "")),
            request_id=request_id,
            extra_headers=extra_headers,
        )

    @staticmethod
    def _estimate_tokens(text: str) -> int:
        return math.ceil(len(text.encode("utf-8")) / 4)

    def _send_sse(
        self,
        *,
        model: str,
        request_id: str,
        text: str,
        calls: list[dict[str, Any]],
        finish_reason: str,
        usage: dict[str, int],
    ) -> None:
        completion_id = f"chatcmpl-{request_id}"

        def chunk(delta: dict[str, Any], finish: str | None = None, include_usage: bool = False) -> bytes:
            payload: dict[str, Any] = {
                "id": completion_id,
                "object": "chat.completion.chunk",
                "created": MODEL_CREATED,
                "model": model,
                "choices": [
                    {"index": 0, "delta": delta, "finish_reason": finish}
                ],
            }
            if include_usage:
                payload["usage"] = usage
            return f"data: {json.dumps(payload, ensure_ascii=False, separators=(',', ':'))}\n\n".encode("utf-8")

        frames: list[bytes] = [chunk({"role": "assistant", "content": ""})]
        if text:
            # Small deterministic chunks exercise delta accumulation without
            # making ordinary E2E runs slow.
            size = 96
            for offset in range(0, len(text), size):
                frames.append(chunk({"content": text[offset : offset + size]}))
        for index, call in enumerate(calls):
            function = call["function"]
            arguments = function["arguments"]
            frames.append(
                chunk(
                    {
                        "tool_calls": [
                            {
                                "index": index,
                                "id": call["id"],
                                "type": "function",
                                "function": {"name": function["name"], "arguments": ""},
                            }
                        ]
                    }
                )
            )
            split = max(1, len(arguments) // 2)
            for part in (arguments[:split], arguments[split:]):
                if part:
                    frames.append(
                        chunk(
                            {
                                "tool_calls": [
                                    {
                                        "index": index,
                                        "function": {"arguments": part},
                                    }
                                ]
                            }
                        )
                    )
        frames.append(chunk({}, finish_reason))
        usage_payload = {
            "id": completion_id,
            "object": "chat.completion.chunk",
            "created": MODEL_CREATED,
            "model": model,
            "choices": [],
            "usage": usage,
        }
        frames.append(
            f"data: {json.dumps(usage_payload, separators=(',', ':'))}\n\n".encode("utf-8")
        )
        frames.append(b"data: [DONE]\n\n")
        body = b"".join(frames)

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache, no-transform")
        self.send_header("Connection", "close")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("X-Request-ID", request_id)
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.close_connection = True
        # Flush frame-by-frame so clients observe genuine incremental delivery.
        for frame in frames:
            self.wfile.write(frame)
            self.wfile.flush()


def create_server(
    host: str = "127.0.0.1",
    port: int = 0,
    *,
    state: ControlState | None = None,
    verbose: bool = False,
    max_records: int = 1000,
) -> LocalModelServer:
    if host != "127.0.0.1":
        raise ValueError("the fixture server only supports binding 127.0.0.1")
    return LocalModelServer((host, port), state or ControlState(max_records), verbose)


def main(argv: Iterable[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run the ROVE local OpenAI-compatible fixture")
    parser.add_argument("--port", type=int, default=0, help="TCP port; 0 selects an ephemeral port")
    parser.add_argument("--port-file", help="write the selected port to this file")
    parser.add_argument("--verbose", action="store_true", help="enable HTTP access logs")
    parser.add_argument("--max-records", type=int, default=1000)
    parser.add_argument("--selftest", action="store_true", help="run in-process protocol/workflow tests")
    args = parser.parse_args(list(argv) if argv is not None else None)

    if args.selftest:
        from selftest import run_selftest

        return run_selftest()

    server = create_server(port=args.port, verbose=args.verbose, max_records=args.max_records)
    host, port = server.server_address[:2]
    base_url = f"http://{host}:{port}/v1"
    if args.port_file:
        port_path = Path(args.port_file)
        port_path.parent.mkdir(parents=True, exist_ok=True)
        port_path.write_text(str(port) + "\n", encoding="ascii")
    print(f"ROVE_LOCAL_MODEL_BASE_URL={base_url}", flush=True)
    print("OPENAI_API_KEY=local-fixture-not-a-secret", flush=True)
    print(f"models={len(MODEL_CATALOG)} control=http://{host}:{port}/__control/requests", flush=True)
    try:
        server.serve_forever(poll_interval=0.2)
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        if args.port_file:
            try:
                Path(args.port_file).unlink()
            except OSError:
                pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
