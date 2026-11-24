// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { attentionEdges } from "./attention-signal";
import { useAttentionSignal } from "./use-attention-signal";
import type { SessionStatus } from "./product-types";

/**
 * Attention signal (U2).
 *
 * The pure edge table is asserted directly; the hook is mounted in jsdom so
 * `document.title` and `visibilitychange` behave like a browser's. The
 * Notification constructor is stubbed — headless cannot show or grant real
 * permission dialogs.
 */

interface SessionLike {
  id: string;
  title: string;
  status: SessionStatus;
  workspaceId?: string;
}

function session(id: string, status: SessionStatus, title = id): SessionLike {
  return { id, title, status, workspaceId: `ws-${id}` };
}

describe("attentionEdges", () => {
  it("seeds first-seen statuses without signalling", () => {
    const { events, known } = attentionEdges(new Map(), [
      session("a", "running"),
      session("b", "idle"),
      session("c", "needs_attention"),
    ]);
    expect(events).toEqual([]);
    expect(known.get("a")).toBe("running");
    expect(known.get("c")).toBe("needs_attention");
  });

  it("flags running → idle as a completion", () => {
    const known = new Map<string, SessionStatus>([["a", "running"]]);
    const { events } = attentionEdges(known, [session("a", "idle", "Done")]);
    expect(events).toEqual([
      {
        kind: "completed",
        sessionId: "a",
        workspaceId: "ws-a",
        title: "Done",
      },
    ]);
  });

  it("flags needs_attention → idle as a completion", () => {
    const known = new Map<string, SessionStatus>([["a", "needs_attention"]]);
    const { events } = attentionEdges(known, [session("a", "idle")]);
    expect(events.map((event) => event.kind)).toEqual(["completed"]);
  });

  it("flags any transition into needs_attention", () => {
    for (const previous of ["idle", "running", "error"] as const) {
      const known = new Map<string, SessionStatus>([["a", previous]]);
      const { events } = attentionEdges(known, [
        session("a", "needs_attention"),
      ]);
      expect(events.map((event) => event.kind)).toEqual(["needs_attention"]);
    }
  });

  it("does not flag a needs_attention status that was already seen", () => {
    const known = new Map<string, SessionStatus>([["a", "needs_attention"]]);
    const { events } = attentionEdges(known, [
      session("a", "needs_attention"),
    ]);
    expect(events).toEqual([]);
  });

  it("does not flag idle → running, error transitions, or a missing session", () => {
    const known = new Map<string, SessionStatus>([
      ["a", "idle"],
      ["b", "running"],
      ["c", "error"],
    ]);
    const { events } = attentionEdges(known, [
      session("a", "running"),
      session("b", "error"),
      session("c", "idle"),
    ]);
    expect(events).toEqual([]);
  });
});

describe("useAttentionSignal", () => {
  let container: HTMLDivElement;
  let root: Root;
  let notificationCalls: Array<{ title: string; options?: NotificationOptions }>;

  function Harness({
    sessions,
    notifyEnabled = false,
  }: {
    sessions: SessionLike[];
    notifyEnabled?: boolean;
  }) {
    useAttentionSignal({ sessions, notifyEnabled });
    return null;
  }

  async function render(sessions: SessionLike[], notifyEnabled = false) {
    await act(async () => {
      root.render(
        <CopyProvider>
          <Harness sessions={sessions} notifyEnabled={notifyEnabled} />
        </CopyProvider>,
      );
    });
  }

  function setVisibility(state: DocumentVisibilityState) {
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => state,
    });
    act(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
  }

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
      true;
    container = document.createElement("div");
    document.body.append(container);
    root = createRoot(container);
    document.title = "Rove";
    notificationCalls = [];
    const StubNotification = function (
      this: Notification,
      title: string,
      options?: NotificationOptions,
    ) {
      notificationCalls.push({ title, options });
      return {} as Notification;
    } as unknown as typeof Notification;
    Object.defineProperty(StubNotification, "permission", {
      configurable: true,
      get: () => "granted",
    });
    vi.stubGlobal("Notification", StubNotification);
    setVisibility("visible");
  });

  afterEach(async () => {
    setVisibility("visible");
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.unstubAllGlobals();
    document.title = "";
  });

  it("marks the title for a running → idle edge while hidden and restores it on return", async () => {
    await render([session("a", "running", "Fix the bug")]);
    setVisibility("hidden");
    await render([session("a", "idle", "Fix the bug")]);

    expect(document.title).toBe("● Fix the bug");

    setVisibility("visible");
    expect(document.title).toBe("Rove");
  });

  it("marks the title for an idle → needs_attention edge while hidden", async () => {
    await render([session("a", "idle", "Plan review")]);
    setVisibility("hidden");
    await render([session("a", "needs_attention", "Plan review")]);

    expect(document.title).toBe("● Plan review");
  });

  it("does not signal while the tab is visible", async () => {
    await render([session("a", "running", "Fix the bug")]);
    await render([session("a", "idle", "Fix the bug")]);

    expect(document.title).toBe("Rove");
    expect(notificationCalls).toEqual([]);
  });

  it("does not signal sessions already idle on first render", async () => {
    setVisibility("hidden");
    await render([session("a", "idle", "Old session")]);

    expect(document.title).toBe("Rove");
    expect(notificationCalls).toEqual([]);
  });

  it("fires an OS notification with the session title when enabled", async () => {
    await render([session("a", "running", "Fix the bug")], true);
    setVisibility("hidden");
    await render([session("a", "idle", "Fix the bug")], true);

    expect(notificationCalls).toHaveLength(1);
    expect(notificationCalls[0].title).toBe("Fix the bug");
  });

  it("suppresses the OS notification while still marking the title when disabled", async () => {
    await render([session("a", "running", "Fix the bug")], false);
    setVisibility("hidden");
    await render([session("a", "idle", "Fix the bug")], false);

    expect(document.title).toBe("● Fix the bug");
    expect(notificationCalls).toEqual([]);
  });

  it("restores the title on unmount while hidden", async () => {
    await render([session("a", "running", "Fix the bug")]);
    setVisibility("hidden");
    await render([session("a", "idle", "Fix the bug")]);
    expect(document.title).toBe("● Fix the bug");

    await act(async () => {
      root.unmount();
    });
    expect(document.title).toBe("Rove");
    // Re-mount for the afterEach cleanup path.
    root = createRoot(container);
  });
});
