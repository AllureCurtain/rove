import type { ChatMessage, ToolCallView } from "../lib/rove-state";
import type {
  AgentRole,
  Subtask,
  SubtaskAttempt,
  SubtaskDetail,
  SubtaskStatus,
  TaskGroup,
} from "../product/collaboration-client";

export const ROLE_CAPABILITIES = [
  "files.read",
  "files.write",
  "shell",
  "network.http.fetch",
  "memory",
  "input",
  "delegation",
  "mcp",
  "knowledge",
  "skills",
  "canvas",
] as const;

export type RoleCapability = (typeof ROLE_CAPABILITIES)[number];

export const CAPABILITY_LABELS: Record<string, string> = {
  "files.read": "读取文件",
  "files.write": "写入文件",
  shell: "执行命令",
  "network.http.fetch": "读取公开网页",
  memory: "记忆",
  input: "向用户提问",
  delegation: "继续委派",
  mcp: "MCP 工具",
  knowledge: "本地知识",
  skills: "Skills",
  canvas: "Canvas",
};

export const CAPABILITY_DESCRIPTIONS: Record<string, string> = {
  "files.read": "读取工作区文件与目录；不包含写入或命令执行。",
  "files.write": "通过现有工具边界修改文件；仍受工作区和审批约束。",
  shell: "通过现有命令工具执行 shell；不会由 Skill 绑定自动授予。",
  "network.http.fetch": "通过现有安全策略读取公开网页，不包含内网或任意本地网络访问。",
  memory: "读取或更新已有记忆工具。",
  input: "通过标准输入请求向用户提问。",
  delegation: "继续委派子任务；不会递归开放独立协作控制面。",
  mcp: "调用已配置的 MCP 工具。",
  knowledge: "使用 Wiki 导航、检索和来源读取工具；不授予任意文件读取。",
  skills: "加载显式挂载或角色快照中的 Skill 正文、资源和草稿工具；不会执行其中的命令。",
  canvas: "通过结构化 Canvas 工具创建或更新受约束的文档；不是任意 HTML 执行权限。",
};

export const SUBTASK_STATUS_LABELS: Record<SubtaskStatus, string> = {
  queued: "排队中",
  running: "运行中",
  waiting_approval: "等待审批",
  completed: "已完成",
  failed: "失败",
  stopping: "停止中",
  stopped: "已停止",
  interrupted: "已中断",
  needs_attention: "需要处理",
};

export const GROUP_STATUS_LABELS: Record<string, string> = {
  queued: "排队中",
  running: "运行中",
  waiting_approval: "等待审批",
  stopping: "停止中",
  completed: "全部完成",
  partial: "部分完成",
  failed: "失败",
  stopped: "已停止",
  interrupted: "已中断",
};

export type StatusTone =
  | "neutral"
  | "working"
  | "success"
  | "warning"
  | "danger";

const STATUS_TONES: Record<SubtaskStatus, StatusTone> = {
  queued: "neutral",
  running: "working",
  waiting_approval: "warning",
  completed: "success",
  failed: "danger",
  stopping: "warning",
  stopped: "neutral",
  interrupted: "danger",
  needs_attention: "warning",
};

export function subtaskStatusLabel(status: string): string {
  return (
    SUBTASK_STATUS_LABELS[status as SubtaskStatus] ??
    status ??
    "未知状态"
  );
}

export function groupStatusLabel(status: string): string {
  return GROUP_STATUS_LABELS[status] ?? status ?? "未知状态";
}

export function subtaskStatusTone(status: string): StatusTone {
  return STATUS_TONES[status as SubtaskStatus] ?? "neutral";
}

export function isSubtaskActive(status: SubtaskStatus): boolean {
  return ![
    "completed",
    "failed",
    "stopped",
    "interrupted",
    "needs_attention",
  ].includes(status);
}

export function canStopSubtask(task: Pick<Subtask, "status" | "desired_stop">): boolean {
  return (
    isSubtaskActive(task.status) &&
    task.status !== "stopping" &&
    !task.desired_stop
  );
}

export function canAppendSubtask(status: SubtaskStatus): boolean {
  return ["queued", "running", "waiting_approval", "completed", "stopped"].includes(
    status,
  );
}

export function needsCorrection(status: SubtaskStatus): boolean {
  return ["failed", "interrupted", "needs_attention"].includes(status);
}

export function canRetrySubtask(status: SubtaskStatus): boolean {
  return !isSubtaskActive(status);
}

export interface TaskGroupProjection {
  total: number;
  completed: number;
  failed: number;
  stopped: number;
  active: number;
  waitingApproval: number;
  stopping: number;
  canStop: boolean;
  statusLabel: string;
  tone: StatusTone;
  summary: string;
}

export function projectTaskGroup(group: TaskGroup): TaskGroupProjection {
  const tasks = group.tasks;
  const completed = tasks.filter((task) => task.status === "completed").length;
  const failed = tasks.filter((task) =>
    ["failed", "interrupted", "needs_attention"].includes(task.status),
  ).length;
  const stopped = tasks.filter((task) => task.status === "stopped").length;
  const waitingApproval = tasks.filter(
    (task) => task.status === "waiting_approval",
  ).length;
  const stopping = tasks.filter(
    (task) => task.status === "stopping" || task.desired_stop,
  ).length;
  const active = tasks.filter((task) => isSubtaskActive(task.status)).length;
  const tone: StatusTone =
    waitingApproval > 0
      ? "warning"
      : failed > 0
        ? "danger"
        : active > 0 || stopping > 0
          ? "working"
          : group.status === "completed"
            ? "success"
            : "neutral";
  const summary =
    tasks.length === 0
      ? "暂无子任务"
      : `${completed}/${tasks.length} 完成${failed ? ` · ${failed} 需处理` : ""}${stopped ? ` · ${stopped} 已停止` : ""}`;
  return {
    total: tasks.length,
    completed,
    failed,
    stopped,
    active,
    waitingApproval,
    stopping,
    canStop: tasks.some(canStopSubtask),
    statusLabel:
      waitingApproval > 0
        ? "等待审批"
        : stopping > 0
          ? "停止中"
          : groupStatusLabel(group.status),
    tone,
    summary,
  };
}

export function groupPollInterval(groups: TaskGroup[]): number {
  return groups.some((group) =>
    group.tasks.some((task) => isSubtaskActive(task.status)),
  )
    ? 1_000
    : 5_000;
}

/** Model ids shown in a role's datalist, preserving the saved value even when
 * the live provider inventory is empty or unavailable. */
export function mergeRoleModelIds(
  ...sources: ReadonlyArray<readonly (string | null | undefined)[]>
): string[] {
  const ids = new Set<string>();
  for (const source of sources) {
    for (const value of source) {
      const id = value?.trim();
      if (id) ids.add(id);
    }
  }
  return [...ids];
}

export function roleVersionLabel(task: Pick<Subtask, "role_name" | "role_version">): string {
  return `${task.role_name}@v${task.role_version}`;
}

/** Legacy role payloads predate the additive field and mean an empty binding. */
export function roleSkillRefs(role: AgentRole): string[] {
  const candidate = (role as AgentRole & { skill_refs?: unknown }).skill_refs;
  return Array.isArray(candidate)
    ? candidate.filter((ref): ref is string => typeof ref === "string")
    : [];
}

export function taskModelLabel(task: Pick<Subtask, "role">): string {
  const model = task.role.model?.trim();
  return model || "会话默认模型";
}

export function firstLine(value: string | null | undefined, max = 180): string {
  const line = value?.trim().split(/\r?\n/u).find(Boolean) ?? "";
  return line.length > max ? `${line.slice(0, max)}…` : line;
}

export function taskResultSummary(task: Pick<Subtask, "result_text" | "error_message">): string | null {
  if (task.error_message?.trim()) return firstLine(task.error_message, 260);
  if (task.result_text?.trim()) return firstLine(task.result_text, 260);
  return null;
}

export function attemptLabel(attempt: Pick<SubtaskAttempt, "attempt_no" | "kind">): string {
  const kind =
    attempt.kind === "initial"
      ? "初始"
      : attempt.kind === "append"
        ? "追加"
        : attempt.kind === "retry"
          ? "重试"
          : attempt.kind;
  return `第 ${attempt.attempt_no} 次 · ${kind}`;
}

export function appendAttemptStatusMessage(attempt: SubtaskAttempt): string {
  switch (attempt.status) {
    case "queued":
      return "已接收，排队等待执行。";
    case "running":
      return "已接收，正在执行。";
    case "waiting_approval":
      return "已接收，等待你处理审批。";
    case "completed":
      return "追加要求已完成。";
    case "failed":
      return "追加要求执行失败；可查看错误或重试。";
    case "stopping":
      return "追加执行正在停止。";
    case "stopped":
      return "追加执行已停止。";
    case "interrupted":
      return "追加执行已中断；请检查结果后继续。";
    case "needs_attention":
      return "追加执行需要处理；请查看详情。";
  }
}

export function selectAttempt(
  detail: SubtaskDetail | null,
  selectedAttemptNo: number | null,
): SubtaskAttempt | null {
  if (!detail || detail.attempts.length === 0) return null;
  if (selectedAttemptNo !== null) {
    const selected = detail.attempts.find(
      (attempt) => attempt.attempt_no === selectedAttemptNo,
    );
    if (selected) return selected;
  }
  return (
    detail.attempts.find(
      (attempt) => attempt.attempt_no === detail.task.current_attempt_no,
    ) ??
    detail.attempts.at(-1) ??
    null
  );
}

export function latestToolActivity(tools: ToolCallView[]): string | null {
  const running = [...tools]
    .reverse()
    .find((tool) => tool.status === "running" || tool.status === "waiting");
  const tool = running ?? tools.at(-1);
  if (!tool) return null;
  const detail = firstLine(tool.details || tool.reason || "", 120);
  if (tool.status === "waiting") {
    return `等待审批：${tool.name}${detail ? ` · ${detail}` : ""}`;
  }
  if (tool.status === "running") {
    return `正在调用 ${tool.name}${detail ? ` · ${detail}` : ""}`;
  }
  return `${tool.name}${detail ? ` · ${detail}` : ""}`;
}

export function taskActivity(
  task: Pick<Subtask, "status" | "desired_stop">,
  tools: ToolCallView[] = [],
  messages: ChatMessage[] = [],
): string {
  if (task.status === "queued") return "排队等待执行";
  if (task.status === "stopping" || task.desired_stop) return "停止请求处理中";
  if (task.status === "waiting_approval") {
    return latestToolActivity(tools) ?? "等待审批后继续";
  }
  if (task.status === "running") {
    return (
      latestToolActivity(tools) ??
      (messages.some((message) => message.status === "streaming")
        ? "正在生成回复"
        : "正在启动执行")
    );
  }
  if (task.status === "completed") return "已完成，可展开查看结果";
  if (task.status === "failed") return "执行失败，可修正后重试";
  if (task.status === "interrupted") return "执行中断，旧尝试已保留";
  if (task.status === "needs_attention") return "需要核对后继续";
  if (task.status === "stopped") return "已停止，可追加说明继续";
  return subtaskStatusLabel(task.status);
}

export function createIdempotencyKey(): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return globalThis.crypto.randomUUID();
  }
  return randomIdempotencyKey(Math.random(), Date.now());
}

/** A failed submission keeps its key; only an accepted response clears it. */
export function nextIdempotencyKey(
  existing: string | null,
  create: () => string = createIdempotencyKey,
): string {
  return existing ?? create();
}

/** Pure fallback used by environments without crypto.randomUUID. */
export function randomIdempotencyKey(random: number, now: number): string {
  return `subtask-${now.toString(36)}-${Math.floor(random * 1_000_000_000).toString(36)}`;
}

export function formatUsage(usage: Subtask["usage"] | undefined): string {
  if (!usage) return "用量未记录";
  return `${usage.total_tokens.toLocaleString("zh-CN")} tokens · ${usage.tool_calls} 次工具调用${usage.tool_failures ? ` · ${usage.tool_failures} 次失败` : ""}`;
}
