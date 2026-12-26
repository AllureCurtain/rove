// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createComposerDraftStore } from "../state/composer-draft-store";
import { Composer } from "./Composer";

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

function harness() {
  const store = createComposerDraftStore();
  const identity = { workspaceId: "workspace-a", productSessionId: "session-a" };
  const render = async (options: { busy: boolean }) =>
    act(async () => {
      root.render(
        <CopyProvider>
          <Composer
            draftBinding={{ store, ...identity }}
            disabled={false}
            busy={options.busy}
            error={null}
            profiles={[]}
            modelConfig={null}
            modelConfigSaving={false}
            onSend={vi.fn(async () => true)}
            onCancel={() => {}}
            onLoadProviderModels={async () => ({ profile_id: "fixture", models: [] })}
            onModelConfigChange={async () => true}
            controlError={null}
          />
        </CopyProvider>,
      );
    });
  return { store, identity, render };
}

describe("Composer send/stop morph", () => {
  it("mounts the settled glyph for the slot it first shows, with no transition", async () => {
    const h = harness();
    await h.render({ busy: false });
    // §6.1: idle is the send side — the arrow geometry, no animation running.
    expect(container.querySelector('[data-slot="send"]')?.getAttribute("data-icon-state")).toBe(
      "send",
    );
    expect(container.querySelector('[data-slot="send"] .send-morph__stem')).not.toBeNull();
    expect(container.querySelectorAll(".chat-composer__ripple")).toHaveLength(0);
  });

  it("mounts the settled stop glyph when the session is already busy", async () => {
    const h = harness();
    await h.render({ busy: true });
    // A composer that appears over a running turn opens on the square — a
    // morph here would invent a transition the reader never saw.
    expect(container.querySelector('[data-slot="stop"]')?.getAttribute("data-icon-state")).toBe(
      "stop",
    );
  });

  it("enters to-stop when the slot swaps to stop, with the ripple rings", async () => {
    const h = harness();
    await h.render({ busy: false });
    await h.render({ busy: true });
    const stop = container.querySelector('[data-slot="stop"]');
    // jsdom never fires animationend, so the transient state persists here;
    // in the browser the stem's animationend settles it to "stop".
    expect(stop?.getAttribute("data-icon-state")).toBe("to-stop");
    expect(container.querySelectorAll(".chat-composer__ripple")).toHaveLength(2);
  });

  it("enters to-send when the slot swaps back to send", async () => {
    const h = harness();
    await h.render({ busy: true });
    await h.render({ busy: false });
    expect(container.querySelector('[data-slot="send"]')?.getAttribute("data-icon-state")).toBe(
      "to-send",
    );
    expect(container.querySelectorAll(".chat-composer__ripple")).toHaveLength(0);
  });

  it("keeps stop beside the live status while a draft offers queue and interject", async () => {
    const h = harness();
    await h.render({ busy: true });
    expect(container.querySelectorAll(".chat-composer__ripple")).toHaveLength(2);
    await act(async () => h.store.setText(h.identity, "draft during the run"));
    await h.render({ busy: true });
    expect(container.querySelector('[data-slot="stop"]')).not.toBeNull();
    expect(container.querySelector(".composer-delivery")?.textContent).toContain("加入队列");
    expect(container.querySelector(".composer-delivery")?.textContent).toContain("插话给本轮");
    expect(container.querySelectorAll(".chat-composer__ripple")).toHaveLength(2);
  });

  it("does not fly the outgoing arrow when no send was accepted", async () => {
    const h = harness();
    await h.render({ busy: false });
    await h.render({ busy: true });
    // The arrow only flies right after a message actually left the composer;
    // a slot that turns into Stop for any other reason morphs without it.
    expect(container.querySelector(".send-morph-outgoing")).toBeNull();
  });

  it("flies the outgoing arrow right after an accepted send", async () => {
    const h = harness();
    await act(async () => h.store.setText(h.identity, "a message"));
    await h.render({ busy: false });
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-slot="send"]')!.click();
    });
    // The run starts a beat after the send is accepted — the slot swaps to
    // stop and the arrow clone flies up out of it, the "your message left"
    // flourish.
    await h.render({ busy: true });
    expect(container.querySelector(".send-morph-outgoing")).not.toBeNull();
  });
});
