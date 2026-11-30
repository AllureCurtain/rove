import {
  RoveApiError,
  apiFetch,
  apiUrl,
} from "../lib/rove-client";

import type { components } from "../generated/api-types";

type Schema<K extends keyof components["schemas"]> = components["schemas"][K];

export type AgentRole = Schema<"AgentRole">;
export type AgentRoleInput = Schema<"AgentRoleInput">;
export type SubtaskStatus = Schema<"SubtaskStatus">;
export type CollaborationUsage = Schema<"CollaborationUsage">;
export type SubtaskAttempt = Schema<"SubtaskAttempt">;
export type Subtask = Schema<"Subtask">;
export type TaskGroup = Schema<"TaskGroup">;
export type SubtaskDetail = Schema<"SubtaskDetail">;
export type SubtaskMutationResult = Schema<"SubtaskMutationResponse">;

async function collaborationJson<T>(
  path: string,
  init?: RequestInit,
): Promise<T> {
  const response = await apiFetch(apiUrl(path), init);
  if (!response.ok) {
    const text = await response.text();
    let code = "http_error";
    let message = `协作接口请求失败（HTTP ${response.status}）`;
    try {
      const payload = JSON.parse(text) as unknown;
      if (payload && typeof payload === "object") {
        const record = payload as Record<string, unknown>;
        if (typeof record.code === "string") code = record.code;
        if (typeof record.error === "string") message = record.error;
        else if (
          record.error &&
          typeof record.error === "object" &&
          "message" in record.error &&
          typeof (record.error as { message?: unknown }).message === "string"
        ) {
          message = (record.error as { message: string }).message;
        }
      }
    } catch {
      // Do not surface a non-JSON error body as a diagnostic.
    }
    throw new RoveApiError(response.status, code, message);
  }
  return (await response.json()) as T;
}

function postJson(body: unknown): RequestInit {
  return {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  };
}

export function listAgentRoles(): Promise<{ roles: AgentRole[] }> {
  return collaborationJson("/product/agent-roles");
}

export function createAgentRole(input: AgentRoleInput): Promise<AgentRole> {
  return collaborationJson("/product/agent-roles", postJson(input));
}

export function updateAgentRole(
  roleId: string,
  input: AgentRoleInput,
): Promise<AgentRole> {
  return collaborationJson(
    `/product/agent-roles/${encodeURIComponent(roleId)}`,
    {
      method: "PUT",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(input),
    },
  );
}

export function listSessionTaskGroups(
  sessionId: string,
): Promise<{ groups: TaskGroup[] }> {
  return collaborationJson(
    `/product/sessions/${encodeURIComponent(sessionId)}/task-groups`,
  );
}

export function getTaskGroup(groupId: string): Promise<TaskGroup> {
  return collaborationJson(
    `/product/task-groups/${encodeURIComponent(groupId)}`,
  );
}

export function stopTaskGroup(groupId: string): Promise<TaskGroup> {
  return collaborationJson(
    `/product/task-groups/${encodeURIComponent(groupId)}/stop`,
    { method: "POST" },
  );
}

export function getSubtask(taskId: string): Promise<SubtaskDetail> {
  return collaborationJson(
    `/product/subtasks/${encodeURIComponent(taskId)}`,
  );
}

export function stopSubtask(taskId: string): Promise<Subtask> {
  return collaborationJson(
    `/product/subtasks/${encodeURIComponent(taskId)}/stop`,
    { method: "POST" },
  );
}

export function appendSubtaskMessage(
  taskId: string,
  content: string,
  idempotencyKey: string,
): Promise<SubtaskMutationResult> {
  return collaborationJson(
    `/product/subtasks/${encodeURIComponent(taskId)}/messages`,
    postJson({ content, idempotency_key: idempotencyKey }),
  );
}

export function retrySubtask(
  taskId: string,
  idempotencyKey: string,
  instructions?: string,
): Promise<SubtaskMutationResult> {
  return collaborationJson(
    `/product/subtasks/${encodeURIComponent(taskId)}/retry`,
    postJson({
      idempotency_key: idempotencyKey,
      ...(instructions?.trim() ? { instructions: instructions.trim() } : {}),
    }),
  );
}

export function isRevisionConflict(error: unknown): boolean {
  return (
    error instanceof RoveApiError &&
    error.code === "product_revision_conflict"
  );
}

export function collaborationErrorMessage(error: unknown): string {
  return error instanceof Error && error.message
    ? error.message
    : "请求未完成，请稍后重试。";
}
