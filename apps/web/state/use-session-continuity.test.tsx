// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ProductApiClient } from "../product/product-client";
import type { ProductMessage } from "../product/product-api-types";
import type { ProductCatalog } from "./product-catalog";
import type { SessionRecord } from "./product-types";
import {
  SKILL_DISTILL_MESSAGE,
  useSessionContinuity,
} from "./use-session-continuity";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

type Continuity = ReturnType<typeof useSessionContinuity>;

const SESSION: SessionRecord = {
  id: "session-1",
  workspaceId: "workspace-1",
  title: "Skill session",
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
  // Running keeps an accepted queued message on the existing queue path rather
  // than starting the unrelated successor-binding reconciliation under test.
  status: "running",
  archived: false,
  hasDurableTurn: true,
  lastOutcome: "success",
  tags: [],
};

function acceptedMessage(id: string): ProductMessage {
  return {
    id,
    product_session_id: SESSION.id,
    content: "accepted",
    status: "queued",
    requested_delivery: "successor",
    seq: Number(id.replace(/\D/gu, "")) || 1,
    created_at: "2026-01-01T00:00:00Z",
  };
}

async function harness() {
  const catalog: ProductCatalog = {
    workspaces: [],
    sessions: [SESSION],
    active: { workspaceId: SESSION.workspaceId, sessionId: SESSION.id },
  };
  const catalogRef = { current: catalog };
  const sendMessage = vi.fn();
  sendMessage.mockImplementation(async () => acceptedMessage("message-1"));
  const productClient = {
    sendMessage,
    listMessages: vi.fn(async () => ({ messages: [] })),
  } as unknown as ProductApiClient;
  let latest: Continuity | null = null;
  function Harness() {
    latest = useSessionContinuity({
      productClient,
      catalogRef,
      activeSession: SESSION,
      selection: {
        mode: "default",
        model: "fake",
        approval: "ask",
        maxSteps: 8,
      },
      profiles: [],
      markSession: vi.fn(),
      refreshSessionStatuses: vi.fn(async () => true),
      updateSessionTitle: vi.fn(async () => {}),
      setConnection: vi.fn(),
    });
    return null;
  }
  await act(async () => root.render(<Harness />));
  await act(async () => latest!.prepareSession(SESSION.id));
  return {
    sendMessage,
    continuity: () => latest!,
  };
}

describe("useSessionContinuity workbench sends", () => {
  it("omits workbench for an explicitly empty Skill selection", async () => {
    const h = await harness();
    await act(async () => {
      await h.continuity().send("plain message", [], undefined, { skillRefs: [] });
    });
    expect(h.sendMessage).toHaveBeenCalledTimes(1);
    const request = h.sendMessage.mock.calls[0]![1];
    expect(request).toEqual({
      content: "plain message",
      idempotency_key: expect.any(String),
    });
    expect(request).not.toHaveProperty("workbench");
  });

  it("canonicalizes refs and keeps them in idempotency identity", async () => {
    const h = await harness();
    await act(async () => {
      await h.continuity().send("review", [], undefined, {
        skillRefs: ["workspace:local-research", "global:source-review", "workspace:local-research"],
      });
    });
    const first = h.sendMessage.mock.calls[0]![1];
    expect(first.workbench).toEqual({
      skill_refs: ["global:source-review", "workspace:local-research"],
    });

    // Only an explicit retry can resubmit the same intent and key.
    h.sendMessage.mockReset();
    h.sendMessage
      .mockRejectedValueOnce(new TypeError("fetch failed"))
      .mockImplementationOnce(async () => acceptedMessage("message-2"));
    await act(async () => {
      await h.continuity().send("ambiguous", [], undefined, {
        skillRefs: ["global:source-review"],
      });
    });
    expect(h.sendMessage).toHaveBeenCalledTimes(1);
    await act(async () => {
      await h.continuity().send("ambiguous", [], undefined, {
        skillRefs: ["global:source-review"],
      });
    });
    expect(h.sendMessage).toHaveBeenCalledTimes(2);
    const ambiguousRequests = h.sendMessage.mock.calls.map((call) => call[1]);
    expect(ambiguousRequests[0].idempotency_key).toBe(ambiguousRequests[1].idempotency_key);
    expect(ambiguousRequests[0].workbench).toEqual(ambiguousRequests[1].workbench);
  });

  it("does not reuse one in-flight key for different Skill bindings", async () => {
    const h = await harness();
    const resolvers: Array<(message: ProductMessage) => void> = [];
    h.sendMessage.mockImplementation(() => new Promise<ProductMessage>((resolve) => {
      resolvers.push(resolve);
    }));
    let first!: Promise<boolean>;
    let second!: Promise<boolean>;
    await act(async () => {
      first = h.continuity().send("concurrent", [], undefined, {
        skillRefs: ["global:source-review"],
      });
      second = h.continuity().send("concurrent", [], undefined, {
        skillRefs: ["workspace:local-research"],
      });
    });
    expect(h.sendMessage).toHaveBeenCalledTimes(2);
    const firstRequest = h.sendMessage.mock.calls[0]![1];
    const secondRequest = h.sendMessage.mock.calls[1]![1];
    expect(firstRequest.idempotency_key).not.toBe(secondRequest.idempotency_key);
    expect(firstRequest.workbench.skill_refs).toEqual(["global:source-review"]);
    expect(secondRequest.workbench.skill_refs).toEqual(["workspace:local-research"]);
    await act(async () => {
      resolvers[0]!(acceptedMessage("message-3"));
      resolvers[1]!(acceptedMessage("message-4"));
      expect(await Promise.all([first, second])).toEqual([true, true]);
    });
  });

  it("refuses an invalid ref before the request leaves", async () => {
    const h = await harness();
    await act(async () => {
      const accepted = await h.continuity().send("review", [], undefined, {
        skillRefs: ["unqualified"],
      });
      expect(accepted).toBe(false);
    });
    expect(h.sendMessage).not.toHaveBeenCalled();
  });

  it("requests SkillDistill through sendMessage without saving or activating a Skill", async () => {
    const h = await harness();
    await act(async () => {
      await h.continuity().distillSession();
    });
    expect(h.sendMessage).toHaveBeenCalledWith(SESSION.id, {
      content: SKILL_DISTILL_MESSAGE,
      idempotency_key: expect.any(String),
      workbench: {
        skill_refs: [],
        action: { kind: "skill_distill" },
      },
    });
    expect(h.sendMessage).toHaveBeenCalledTimes(1);
  });
});
