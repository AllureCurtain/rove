import { describe, expect, it, vi } from "vitest";

import type {
  AgentRole,
  Subtask,
  SubtaskAttempt,
  SubtaskDetail,
  TaskGroup,
} from "../product/collaboration-client";
import {
  canAppendSubtask,
  canStopSubtask,
  appendAttemptStatusMessage,
  createIdempotencyKey,
  groupPollInterval,
  isSubtaskActive,
  mergeRoleModelIds,
  needsCorrection,
  nextIdempotencyKey,
  projectTaskGroup,
  randomIdempotencyKey,
  roleVersionLabel,
  selectAttempt,
  subtaskStatusLabel,
  taskActivity,
  taskModelLabel,
  taskResultSummary,
} from "./model";

const role: AgentRole = {
  id: "role-1",
  name: "代码审查员",
  description: "检查修改",
  instructions: "只读文件",
  profile_id: null,
  model: "test-model",
  capabilities: ["files.read"],
  max_steps: 16,
  revision: 7,
  created_at: "2026-01-01T00:00:00Z",
  updated_at: "2026-01-02T00:00:00Z",
};

function task(overrides: Partial<Subtask> = {}): Subtask {
  return {
    id: "task-1",
    group_id: "group-1",
    child_session_id: "child-1",
    role_id: role.id,
    role_name: role.name,
    role_version: role.revision,
    role,
    title: "审查认证模块",
    prompt: "检查认证模块的边界条件\n并给出测试建议",
    status: "running",
    desired_stop: false,
    current_attempt_no: 2,
    result_text: null,
    error_code: null,
    error_message: null,
    files: ["src/auth.ts"],
    usage: {
      prompt_tokens: 10,
      completion_tokens: 5,
      total_tokens: 15,
      tool_calls: 2,
      tool_failures: 0,
    },
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:01Z",
    ...overrides,
  };
}

function group(tasks: Subtask[], overrides: Partial<TaskGroup> = {}): TaskGroup {
  return {
    id: "group-1",
    parent_session_id: "parent-1",
    parent_job_id: null,
    parent_run_id: null,
    parent_call_id: "call-1",
    title: "并行审查",
    status: "running",
    revision: 1,
    tasks,
    usage: {
      prompt_tokens: 0,
      completion_tokens: 0,
      total_tokens: 0,
      tool_calls: 0,
      tool_failures: 0,
    },
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:01Z",
    ...overrides,
  };
}

function attempt(overrides: Partial<SubtaskAttempt> = {}): SubtaskAttempt {
  return {
    id: `attempt-${overrides.attempt_no ?? 1}`,
    task_id: "task-1",
    attempt_no: 1,
    kind: "initial",
    child_session_id: "child-1",
    job_id: null,
    run_id: null,
    status: "failed",
    error_code: "test_error",
    error_message: "old failure",
    result_text: null,
    usage: task().usage,
    files: [],
    created_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

describe("task group projection", () => {
  it("counts real task states without inventing a percentage", () => {
    const projected = projectTaskGroup(
      group([
        task({ id: "a", status: "completed" }),
        task({ id: "b", status: "failed", error_message: "boom" }),
        task({ id: "c", status: "waiting_approval" }),
        task({ id: "d", status: "stopped" }),
      ]),
    );
    expect(projected).toMatchObject({
      total: 4,
      completed: 1,
      failed: 1,
      stopped: 1,
      active: 1,
      waitingApproval: 1,
      canStop: true,
      statusLabel: "等待审批",
      tone: "warning",
    });
    expect(projected.summary).toBe("1/4 完成 · 1 需处理 · 1 已停止");
    expect(projected.summary).not.toContain("%");
  });

  it("treats desired_stop as stopping and disables duplicate stops", () => {
    const stopping = task({ status: "running", desired_stop: true });
    expect(canStopSubtask(stopping)).toBe(false);
    expect(projectTaskGroup(group([stopping]))).toMatchObject({
      stopping: 1,
      canStop: false,
    });
    expect(canStopSubtask(task({ status: "stopping" }))).toBe(false);
    expect(canStopSubtask(task({ status: "queued" }))).toBe(true);
    expect(canStopSubtask(task({ status: "completed" }))).toBe(false);
  });

  it("polls active groups about once a second and settled groups more slowly", () => {
    expect(groupPollInterval([group([task({ status: "running" })])])).toBe(1_000);
    expect(groupPollInterval([group([task({ status: "completed" })])])).toBe(5_000);
    expect(groupPollInterval([])).toBe(5_000);
  });
});

describe("subtask actions and labels", () => {
  it("uses the backend append/retry boundaries", () => {
    expect(canAppendSubtask("running")).toBe(true);
    expect(canAppendSubtask("waiting_approval")).toBe(true);
    expect(canAppendSubtask("completed")).toBe(true);
    expect(canAppendSubtask("stopped")).toBe(true);
    expect(canAppendSubtask("stopping")).toBe(false);
    expect(canAppendSubtask("failed")).toBe(false);
    expect(canAppendSubtask("interrupted")).toBe(false);
    expect(canAppendSubtask("needs_attention")).toBe(false);
    expect(needsCorrection("failed")).toBe(true);
    expect(needsCorrection("interrupted")).toBe(true);
    expect(needsCorrection("completed")).toBe(false);
    expect(isSubtaskActive("needs_attention")).toBe(false);
  });

  it("keeps append feedback aligned with the durable attempt status", () => {
    expect(appendAttemptStatusMessage(attempt({ status: "queued" }))).toBe(
      "已接收，排队等待执行。",
    );
    expect(appendAttemptStatusMessage(attempt({ status: "running" }))).toBe(
      "已接收，正在执行。",
    );
    expect(appendAttemptStatusMessage(attempt({ status: "completed" }))).toBe(
      "追加要求已完成。",
    );
    expect(appendAttemptStatusMessage(attempt({ status: "failed" }))).toBe(
      "追加要求执行失败；可查看错误或重试。",
    );
  });

  it("keeps role attribution and model on the immutable snapshot", () => {
    expect(roleVersionLabel(task())).toBe("代码审查员@v7");
    expect(taskModelLabel(task())).toBe("test-model");
    expect(taskModelLabel(task({ role: { ...role, model: "  " } }))).toBe(
      "会话默认模型",
    );
  });

  it("derives activity from the latest real tool call", () => {
    const running = task({ status: "running" });
    expect(
      taskActivity(running, [
        { id: "old", name: "read_file", status: "done", details: "a.ts" },
        { id: "new", name: "shell", status: "running", details: "pnpm test" },
      ]),
    ).toBe("正在调用 shell · pnpm test");
    expect(taskActivity(task({ status: "queued" }))).toBe("排队等待执行");
    expect(taskActivity(task({ status: "stopping" }))).toBe("停止请求处理中");
    expect(subtaskStatusLabel("waiting_approval")).toBe("等待审批");
  });

  it("prefers an error summary and truncates long single-line previews", () => {
    expect(
      taskResultSummary(task({ result_text: "done", error_message: "bad" })),
    ).toBe("bad");
    expect(taskResultSummary(task({ result_text: "first line\nsecond" }))).toBe(
      "first line",
    );
    expect(taskResultSummary(task())).toBeNull();
  });
});

describe("role model inventory", () => {
  it("merges live, saved, default, and current ids without losing edit echo", () => {
    expect(
      mergeRoleModelIds(
        ["live-a", "live-b", " live-a "],
        ["saved-a"],
        ["default-model"],
        ["historical-model", " "],
      ),
    ).toEqual(["live-a", "live-b", "saved-a", "default-model", "historical-model"]);
    expect(mergeRoleModelIds([], [], [], [null, undefined, ""])).toEqual([]);
  });
});

describe("attempt selection", () => {
  const detail: SubtaskDetail = {
    task: task({ current_attempt_no: 3 }),
    group_id: "group-1",
    parent_session_id: "parent-1",
    attempts: [
      attempt({ attempt_no: 1, child_session_id: "child-1" }),
      attempt({ attempt_no: 2, child_session_id: "child-2", kind: "retry" }),
      attempt({ attempt_no: 3, child_session_id: "child-3", kind: "retry", status: "running" }),
    ],
  };

  it("follows the current attempt when no historical selection exists", () => {
    expect(selectAttempt(detail, null)?.attempt_no).toBe(3);
  });

  it("preserves an explicitly selected old attempt", () => {
    expect(selectAttempt(detail, 1)).toMatchObject({
      attempt_no: 1,
      child_session_id: "child-1",
    });
    expect(selectAttempt(detail, 2)?.child_session_id).toBe("child-2");
  });

  it("falls back safely if the selected attempt disappeared", () => {
    expect(selectAttempt(detail, 99)?.attempt_no).toBe(3);
    expect(selectAttempt(null, 1)).toBeNull();
  });
});

describe("idempotency keys", () => {
  it("creates stable-shaped unique fallback keys", () => {
    expect(randomIdempotencyKey(0.5, 123)).toBe(randomIdempotencyKey(0.5, 123));
    expect(randomIdempotencyKey(0.1, 123)).not.toBe(randomIdempotencyKey(0.2, 123));
    expect(createIdempotencyKey().length).toBeGreaterThan(8);
  });

  it("reuses a failed attempt's key and mints another only after acceptance", () => {
    const generate = vi.fn(() => "generated-key");
    const first = nextIdempotencyKey(null, generate);
    const afterFailure = nextIdempotencyKey(first, generate);
    expect(first).toBe("generated-key");
    expect(afterFailure).toBe(first);
    expect(generate).toHaveBeenCalledTimes(1);
    // The composer clears its ref after success; the next submit starts fresh.
    expect(nextIdempotencyKey(null, generate)).toBe("generated-key");
    expect(generate).toHaveBeenCalledTimes(2);
  });
});
