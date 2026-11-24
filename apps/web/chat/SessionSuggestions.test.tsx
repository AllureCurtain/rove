// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import {
  createComposerDraftStore,
  type ComposerDraftStore,
} from "../state/composer-draft-store";
import type { ProductSessionFollowupSuggestions } from "../product/product-api-types";

/**
 * U15 bubble row over the session composer: the fetch is opt-in and once per
 * busy→idle edge, the chips fill the draft but never send, and a draft that
 * already holds text collapses the row — every gate is a render contract.
 */

const PREF_KEY = "rove.ui-suggest-followups";
const BINDING = { workspaceId: "ws-1", productSessionId: "session-1" };

let container: HTMLDivElement;
let root: Root;
let store: ComposerDraftStore;
let SessionSuggestions: typeof import("./SessionSuggestions").SessionSuggestions;

beforeEach(async () => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
    true;
  window.localStorage.clear();
  // The preference hook caches its stored value module-wide; a fresh module
  // registry re-reads localStorage so one test's opt-in cannot leak into the
  // next.
  vi.resetModules();
  ({ SessionSuggestions } = await import("./SessionSuggestions"));
  store = createComposerDraftStore();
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

function answer(suggestions: readonly string[]): ProductSessionFollowupSuggestions {
  return {
    product_session_id: BINDING.productSessionId,
    suggestions: [...suggestions],
  };
}

function renderRow(options: {
  busy: boolean;
  sessionId?: string | null;
  fetchSuggestions: (sessionId: string) => Promise<ProductSessionFollowupSuggestions>;
  onPick?: (prompt: string) => void;
}) {
  return (
    <CopyProvider>
      <SessionSuggestions
        sessionId={options.sessionId ?? BINDING.productSessionId}
        busy={options.busy}
        draftBinding={{ store, ...BINDING }}
        fetchSuggestions={options.fetchSuggestions}
        onPick={options.onPick ?? (() => {})}
      />
    </CopyProvider>
  );
}

async function render(
  props: Parameters<typeof renderRow>[0],
) {
  await act(async () => {
    root.render(renderRow(props));
  });
}

async function flush() {
  await act(async () => {});
}

function chips(): HTMLElement[] {
  return [...container.querySelectorAll<HTMLElement>(".session-suggestion")];
}

describe("SessionSuggestions", () => {
  it("fetches once on the busy→idle edge and fills the draft on click", async () => {
    window.localStorage.setItem(PREF_KEY, "1");
    const fetchSuggestions = vi.fn().mockResolvedValue(
      answer(["Run the tests", "Explain the diff"]),
    );
    const onPick = vi.fn();

    await render({ busy: true, fetchSuggestions, onPick });
    expect(fetchSuggestions).not.toHaveBeenCalled();

    await render({ busy: false, fetchSuggestions, onPick });
    await flush();
    expect(fetchSuggestions).toHaveBeenCalledTimes(1);
    expect(fetchSuggestions).toHaveBeenCalledWith("session-1");
    expect(chips().map((chip) => chip.textContent)).toEqual([
      "Run the tests",
      "Explain the diff",
    ]);

    act(() => {
      chips()[0].dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onPick).toHaveBeenCalledWith("Run the tests");
    // The pick itself never sends: the shell writes the draft, and the row
    // collapses once the draft holds text.
    act(() => store.setText(BINDING, "Run the tests"));
    await flush();
    expect(chips()).toHaveLength(0);
  });

  it("does not fetch while the preference is off", async () => {
    const fetchSuggestions = vi.fn().mockResolvedValue(answer(["one"]));
    await render({ busy: true, fetchSuggestions });
    await render({ busy: false, fetchSuggestions });
    await flush();
    expect(fetchSuggestions).not.toHaveBeenCalled();
    expect(chips()).toHaveLength(0);
  });

  it("does not fetch on an idle mount that never saw a turn end", async () => {
    window.localStorage.setItem(PREF_KEY, "1");
    const fetchSuggestions = vi.fn().mockResolvedValue(answer(["one"]));
    await render({ busy: false, fetchSuggestions });
    await flush();
    // An already-idle session just opened spends no prediction call; only a
    // turn boundary this window witnessed counts.
    expect(fetchSuggestions).not.toHaveBeenCalled();
  });

  it("fires once per turn boundary, not per render", async () => {
    window.localStorage.setItem(PREF_KEY, "1");
    const fetchSuggestions = vi
      .fn()
      .mockResolvedValueOnce(answer(["first"]))
      .mockResolvedValueOnce(answer(["second"]));

    await render({ busy: true, fetchSuggestions });
    await render({ busy: false, fetchSuggestions });
    await flush();
    // Re-render at the same boundary: the deduped target refuses a refire.
    await render({ busy: false, fetchSuggestions });
    await flush();
    expect(fetchSuggestions).toHaveBeenCalledTimes(1);
    expect(chips()[0]?.textContent).toBe("first");

    // A second turn is a new boundary and fetches again.
    await render({ busy: true, fetchSuggestions });
    expect(chips()).toHaveLength(0);
    await render({ busy: false, fetchSuggestions });
    await flush();
    expect(fetchSuggestions).toHaveBeenCalledTimes(2);
    expect(chips()[0]?.textContent).toBe("second");
  });

  it("collapses to no row when the fetch rejects", async () => {
    window.localStorage.setItem(PREF_KEY, "1");
    const fetchSuggestions = vi.fn().mockRejectedValue(new Error("offline"));
    await render({ busy: true, fetchSuggestions });
    await render({ busy: false, fetchSuggestions });
    await flush();
    expect(chips()).toHaveLength(0);
    expect(container.querySelector(".session-suggestions")).toBeNull();
  });

  it("hides while the draft already holds text", async () => {
    window.localStorage.setItem(PREF_KEY, "1");
    const fetchSuggestions = vi.fn().mockResolvedValue(answer(["one"]));
    act(() => store.setText(BINDING, "typed already"));
    await render({ busy: true, fetchSuggestions });
    await render({ busy: false, fetchSuggestions });
    await flush();
    // The fetch still happened (the suggestion is for the boundary), but the
    // row stays collapsed behind the draft the reader already wrote.
    expect(fetchSuggestions).toHaveBeenCalledTimes(1);
    expect(chips()).toHaveLength(0);
  });
});
