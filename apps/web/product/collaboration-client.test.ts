import { afterEach, describe, expect, it, vi } from "vitest";

import {
  appendSubtaskMessage,
  isRevisionConflict,
  listSessionTaskGroups,
  updateAgentRole,
} from "./collaboration-client";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("collaboration client", () => {
  it("encodes session ids and reads the group envelope", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      new Response(JSON.stringify({ groups: [] }), {
        status: 200,
        headers: { "content-type": "application/json" },
      }),
    );
    vi.stubGlobal("fetch", fetchMock);
    await expect(listSessionTaskGroups("session/a b")).resolves.toEqual({ groups: [] });
    expect(fetchMock.mock.calls[0]![0]).toBe(
      "/api/product/sessions/session%2Fa%20b/task-groups",
    );
  });

  it("puts expected_revision on role updates and preserves conflict code", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      new Response(
        JSON.stringify({
          code: "product_revision_conflict",
          error: "role revision changed",
        }),
        { status: 409 },
      ),
    );
    vi.stubGlobal("fetch", fetchMock);
    const promise = updateAgentRole("role-1", {
      name: "Reviewer",
      description: "",
      instructions: "",
      capabilities: ["files.read"],
      max_steps: 12,
      expected_revision: 4,
    });
    await expect(promise).rejects.toMatchObject({
      status: 409,
      code: "product_revision_conflict",
    });
    await expect(promise.catch((error: unknown) => isRevisionConflict(error))).resolves.toBe(true);
    const [, init] = fetchMock.mock.calls[0]!;
    expect(init?.method).toBe("PUT");
    expect(JSON.parse(String(init?.body))).toMatchObject({ expected_revision: 4 });
  });

  it("sends the same idempotency key in the message body", async () => {
    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) =>
      new Response(
        JSON.stringify({
          replayed: false,
          attempt: { id: "a1", task_id: "task-1", attempt_no: 2 },
        }),
        { status: 201 },
      ),
    );
    vi.stubGlobal("fetch", fetchMock);
    await appendSubtaskMessage("task-1", "继续", "key-123");
    const [url, init] = fetchMock.mock.calls[0]!;
    expect(url).toBe("/api/product/subtasks/task-1/messages");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({
      content: "继续",
      idempotency_key: "key-123",
    });
  });
});
