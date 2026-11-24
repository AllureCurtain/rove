// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { ChatMessage } from "../lib/rove-state";
import { TokenDetailPopover } from "./TokenDetailPopover";

/**
 * U12 popover: ghost affordance on a usage-bearing assistant reply.
 *
 * Mounted in jsdom because the panel only exists after a click — the
 * assertions are about the disclosure (present only when asked) and about
 * honesty (no usage → no button; absent cache report → no fabricated split).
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

function message(overrides: Partial<ChatMessage> = {}): ChatMessage {
  return {
    id: "message-1",
    role: "assistant",
    content: "an answer",
    status: "final",
    ...overrides,
  };
}

async function mount(value: ChatMessage) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <TokenDetailPopover message={value} />
      </CopyProvider>,
    );
  });
}

function trigger(): HTMLButtonElement | null {
  return container.querySelector<HTMLButtonElement>("button");
}

async function click(element: Element) {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

const USAGE = {
  prompt_tokens: 1_000,
  completion_tokens: 200,
  total_tokens: 1_200,
  cached_tokens: 600,
};

describe("TokenDetailPopover", () => {
  it("renders no affordance when the message carried no usage", async () => {
    await mount(message());
    expect(trigger()).toBeNull();
    expect(container.querySelector(".token-detail-popover")).toBeNull();
  });

  it("opens on click and shows the segmented burn", async () => {
    await mount(message({ usage: USAGE }));
    const button = trigger();
    expect(button).not.toBeNull();
    expect(button?.getAttribute("aria-haspopup")).toBe("dialog");
    expect(container.querySelector(".token-detail-popover")).toBeNull();

    await click(button!);
    const popover = container.querySelector(".token-detail-popover");
    expect(popover).not.toBeNull();
    expect(button?.getAttribute("aria-expanded")).toBe("true");

    const text = popover!.textContent ?? "";
    // zh-CN copy: 合计 / 输入 / 未命中缓存的输入 / 缓存读取 / 输出 / 缓存命中率.
    expect(text).toContain("1,200");
    expect(text).toContain("1,000");
    expect(text).toContain("400");
    expect(text).toContain("200");
    expect(text).toContain("600");
    expect(text).toContain("60%");
  });

  it("closes on the second click and on Escape", async () => {
    await mount(message({ usage: USAGE }));
    const button = trigger()!;
    await click(button);
    expect(container.querySelector(".token-detail-popover")).not.toBeNull();

    await click(button);
    expect(container.querySelector(".token-detail-popover")).toBeNull();

    await click(button);
    await act(async () => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(container.querySelector(".token-detail-popover")).toBeNull();
  });

  it("omits the cache rows when the provider reported no cache read", async () => {
    await mount(
      message({
        usage: {
          prompt_tokens: 500,
          completion_tokens: 100,
          total_tokens: 600,
        },
      }),
    );
    await click(trigger()!);
    const text = container.querySelector(".token-detail-popover")?.textContent ?? "";

    // An absent cache report is not a zero: neither the split nor a hit rate.
    expect(text).toContain("500");
    expect(text).not.toContain("缓存读取");
    expect(text).not.toContain("缓存命中率");
  });

  it("keeps build identity behind the more-parameters fold", async () => {
    await mount(
      message({
        usage: USAGE,
        promptBuild: {
          prompt_hash: "sha256:abcdef0123456789",
          stable_prefix_hash: "sha256:prefix",
          workspace_fingerprint: "sha256:workspace",
          tool_signature: "sha256:toolsignature",
          token_estimate: 40_000,
          included_history_messages: 6,
          dropped_history_messages: 4,
          pruning: {
            pruned_tool_results: 3,
            pruned_payload_bytes: 90_000,
            pruned_excerpt_bytes: 6_000,
            pruned_omitted_messages: 0,
            pruned_omitted_bytes: 0,
            pruned_payload_digests: [],
            pruning_policy: "rove.pruning.v1",
          },
        },
      }),
    );
    await click(trigger()!);

    const details = container.querySelector<HTMLDetailsElement>(".token-detail__more");
    expect(details).not.toBeNull();
    const text = details!.textContent ?? "";
    // Hashes render elided (8…4); the fold also carries the pruning facts this
    // turn's compaction request produced — the evidence panel's reads.
    expect(text).toContain("sha256:a…6789");
    expect(text).toContain("保留 6 条 / 精简 4 条");
    expect(text).toContain("40,000");
    expect(text).toContain("3 条 · 少发送 82.0 KiB");
    expect(text).toContain("rove.pruning.v1");
  });

  it("renders no fold for a message with usage alone", async () => {
    await mount(message({ usage: USAGE }));
    await click(trigger()!);
    expect(container.querySelector(".token-detail__more")).toBeNull();
  });
});
