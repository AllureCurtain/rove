// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { useWorkPanel } from "./use-work-panel";

function Harness() {
  const panel = useWorkPanel("workspace-1", "session-1");
  return (
    <div
      data-testid="panel-state"
      data-collapsed={panel.collapsed}
      data-active={panel.activeId ?? ""}
      data-tabs={panel.tabs.map((tab) => tab.id).join(",")}
    >
      <button
        data-testid="canvas-citation"
        onClick={() => panel.openCanvas("canvas-citation", null, false)}
      >
        Canvas citation
      </button>
      <button
        data-testid="citation"
        onClick={() => panel.openWikiPage("page-citation", null, false)}
      >
        Wiki citation
      </button>
      <button
        data-testid="explicit"
        onClick={() => panel.openWikiPage("page-1")}
      >
        Explicit
      </button>
      <button data-testid="close" onClick={panel.close}>Close</button>
      <button
        data-testid="source-citation"
        onClick={() => panel.openKnowledgeSource("source-1", null, false)}
      >
        Source citation
      </button>
    </div>
  );
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  window.localStorage.clear();
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

describe("useWorkPanel Knowledge resource destinations", () => {
  it("prepares citations without opening a closed panel and preserves explicit reveal behavior", async () => {
    await act(async () => root.render(<Harness />));
    const state = () => container.querySelector<HTMLElement>('[data-testid="panel-state"]')!;
    expect(state().dataset.collapsed).toBe("true");

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="canvas-citation"]')!.click();
    });
    expect(state().dataset.collapsed).toBe("true");
    expect(state().dataset.active).toBe("canvas:canvas-citation");

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="citation"]')!.click();
    });
    expect(state().dataset.collapsed).toBe("true");
    expect(state().dataset.active).toBe("wiki:page-citation");
    expect(window.localStorage.getItem("rove.ui-work-panel-open")).toBeNull();

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="explicit"]')!.click();
    });
    expect(state().dataset.collapsed).toBe("false");
    expect(state().dataset.active).toBe("wiki:page-1");
    expect(window.localStorage.getItem("rove.ui-work-panel-open")).toBe("1");

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="close"]')!.click();
    });
    expect(state().dataset.collapsed).toBe("true");
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="source-citation"]')!.click();
    });
    expect(state().dataset.collapsed).toBe("true");
    expect(state().dataset.active).toBe("source:source-1");
    expect(state().dataset.tabs).toContain("wiki:page-1");
    expect(state().dataset.tabs).toContain("source:source-1");
  });
});
