// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { contextUsage, type ContextUsage } from "./context-usage";
import { ContextUsageRing } from "./ContextUsageRing";

/**
 * U6: the ring's popover decomposes the prompt into the build's measured byte
 * regions. Mounted in jsdom because the bar and the drill-in only exist after
 * the disclosure opens — the assertions are about honesty: no build identity
 * means no bar, and no reported window means no reserve is drawn.
 */

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

const BUILD = {
  prompt_hash: "sha256:promptvalue",
  stable_prefix_hash: "sha256:prefix",
  workspace_fingerprint: "sha256:workspace",
  tool_signature: "sha256:toolsignature",
  token_estimate: 512,
  included_history_messages: 6,
  dropped_history_messages: 4,
  stable_prefix_bytes: 2_000,
  history_bytes: 6_000,
  total_bytes: 10_000,
};

function usage(overrides: Partial<ContextUsage> = {}): ContextUsage {
  return {
    ...contextUsage({
      promptTokens: 8_000,
      completionTokens: 2_000,
      window: 40_000,
      promptBuild: BUILD,
    }),
    ...overrides,
  };
}

async function mount(value: ContextUsage) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <ContextUsageRing usage={value} />
      </CopyProvider>,
    );
  });
}

async function open() {
  const trigger = container.querySelector<HTMLButtonElement>("button.context-usage");
  expect(trigger).not.toBeNull();
  await act(async () => {
    trigger!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("ContextUsageRing popover", () => {
  it("draws the measured segments plus the reserve against a known window", async () => {
    await mount(usage());
    await open();
    const segments = container.querySelectorAll(".context-usage__segment");
    const kinds = Array.from(segments).map((node) =>
      node.getAttribute("data-segment"),
    );
    expect(kinds).toEqual(["system", "conversation", "turn", "reserve"]);
  });

  it("drills into per-segment rows and the build's own facts", async () => {
    await mount(usage());
    await open();
    const details = container.querySelector(".context-usage__segments");
    expect(details).not.toBeNull();
    const text = details!.textContent ?? "";
    // The drill-in names each region and surfaces the build's own counts —
    // history included/dropped, the context estimate, and the elided hashes.
    expect(text).toContain("保留 6 条 / 精简 4 条");
    expect(text).toContain("512");
    expect(text).toContain("sha256:t…ture");
  });

  it("draws no reserve when the model never reported a window", async () => {
    await mount(
      usage({
        ...contextUsage({
          promptTokens: 8_000,
          completionTokens: 2_000,
          window: null,
          promptBuild: BUILD,
        }),
      }),
    );
    await open();
    const kinds = Array.from(
      container.querySelectorAll(".context-usage__segment"),
    ).map((node) => node.getAttribute("data-segment"));
    expect(kinds).toEqual(["system", "conversation", "turn"]);
  });

  it("keeps the diminished form when the turn recorded no build identity", async () => {
    await mount(
      usage({
        ...contextUsage({
          promptTokens: 8_000,
          completionTokens: 2_000,
          window: 40_000,
          promptBuild: null,
        }),
      }),
    );
    await open();
    expect(container.querySelector(".context-usage__bar")).toBeNull();
    expect(container.querySelector(".context-usage__segments")).toBeNull();
    // The totals still render — absent identity is not absent usage.
    const text = container.querySelector(".context-usage__popover")?.textContent ?? "";
    expect(text).toContain("8,000");
  });
});
