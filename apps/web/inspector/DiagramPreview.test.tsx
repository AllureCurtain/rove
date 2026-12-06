// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { MermaidPreview, SvgPreview } from "./DiagramPreview";
import { MAX_MERMAID_SOURCE_CHARACTERS } from "./diagram-preview";

const mermaid = vi.hoisted(() => ({
  initialize: vi.fn(),
  render: vi.fn(),
}));

// Only the lazy Mermaid module boundary is mocked; sanitization and UI are real.
vi.mock("mermaid", () => ({ default: mermaid }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.setItem("rove.locale", "en-US");
  mermaid.initialize.mockReset();
  mermaid.render.mockReset();
  mermaid.render.mockResolvedValue({
    svg: '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><style>.node { fill: currentColor; }</style><rect class="node" width="10" height="10" /></svg>',
  });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  localStorage.removeItem("rove.locale");
  vi.unstubAllGlobals();
});

describe("MermaidPreview", () => {
  it("lazily imports Mermaid with strict security and renders only sandboxed SVG", async () => {
    await mount(<MermaidPreview source={"flowchart LR\n A --> B"} title="Build flow" />);

    expect(mermaid.render).toHaveBeenCalledWith(expect.any(String), "flowchart LR\n A --> B");
    expect(mermaid.initialize).toHaveBeenCalledWith(expect.objectContaining({
      startOnLoad: false,
      securityLevel: "strict",
      suppressErrorRendering: true,
      htmlLabels: false,
      flowchart: { htmlLabels: false },
      maxTextSize: MAX_MERMAID_SOURCE_CHARACTERS,
    }));
    const frame = previewFrame();
    expect(frame.getAttribute("sandbox")).toBe("");
    expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
    expect(frame.getAttribute("loading")).toBe("lazy");
    expect(frame.getAttribute("srcdoc")).toContain("script-src 'none'");
    expect(frame.getAttribute("srcdoc")).toContain('<rect class="node"');
    expect(container.querySelector(".diagram-preview-stage svg")).toBeNull();
    expect(container.querySelector(".diagram-preview-root")?.getAttribute("data-state")).toBe("ready");
  });

  it("shows Mermaid errors and exposes the source as text", async () => {
    mermaid.render.mockRejectedValue(new Error("Invalid Mermaid syntax"));
    await mount(<MermaidPreview source="flowchart ???" />);

    expect(container.querySelector('[role="alert"]')?.textContent).toContain("Invalid Mermaid syntax");
    expect(previewFrame).toThrow();
    await click(button("Show diagram source"));
    const source = container.querySelector<HTMLPreElement>(".diagram-preview-source");
    expect(source?.textContent).toBe("flowchart ???");
    expect(source?.querySelector("script")).toBeNull();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("Invalid Mermaid syntax");
  });

  it("rejects oversized source without importing the renderer", async () => {
    const source = "x".repeat(MAX_MERMAID_SOURCE_CHARACTERS + 1);
    await mount(<MermaidPreview source={source} />);

    expect(mermaid.render).not.toHaveBeenCalled();
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("20,000 character limit");
    await click(button("Show diagram source"));
    expect(container.querySelector(".diagram-preview-source")?.textContent).toHaveLength(MAX_MERMAID_SOURCE_CHARACTERS);
  });

  it("waits for viewport intersection before loading Mermaid", async () => {
    let observer: FakeIntersectionObserver | undefined;
    class Observer extends FakeIntersectionObserver {
      constructor(callback: IntersectionObserverCallback) {
        super(callback);
        observer = this;
      }
    }
    vi.stubGlobal("IntersectionObserver", Observer);
    await mount(<MermaidPreview source={"flowchart LR\n A --> B"} />);
    expect(mermaid.render).not.toHaveBeenCalled();
    expect(container.textContent).toContain("approaches the viewport");

    await act(async () => observer!.intersect());
    await flush();
    expect(mermaid.render).toHaveBeenCalledTimes(1);
    expect(observer!.disconnected).toBe(true);
  });
});

describe("SvgPreview", () => {
  it("does not pass hostile SVG into the preview and grants no iframe privileges", async () => {
    const hostile = `<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)">
      <script>alert(1)</script>
      <foreignObject><img src="https://attacker.test/pixel" /></foreignObject>
      <image href="https://attacker.test/pixel" />
      <a href="javascript:alert(1)"><rect width="20" height="20" /></a>
      <rect id="visible" width="10" height="10" onclick="alert(1)" />
    </svg>`;
    await mount(<SvgPreview source={hostile} title="Untrusted icon" />);

    const frame = previewFrame();
    const document = frame.getAttribute("srcdoc") ?? "";
    expect(document).toContain('<rect id="visible"');
    expect(document).not.toMatch(/<script|foreignObject|<image|onload|onclick|javascript:|attacker\.test/iu);
    expect(frame.getAttribute("sandbox")).toBe("");
    expect(frame.getAttribute("sandbox")).not.toMatch(/allow-/u);
    expect(document).toContain("default-src 'none'");
    expect(document).toContain("connect-src 'none'");
  });

  it("offers keyboard-operable zoom and a source toggle", async () => {
    await mount(<SvgPreview source={'<svg xmlns="http://www.w3.org/2000/svg"><rect /></svg>'} />);

    await click(button("Zoom in"));
    expect(container.querySelector(".diagram-preview-zoom")?.textContent).toBe("125%");
    expect(previewFrame().getAttribute("srcdoc")).toContain("width:125%");
    await click(button("Reset zoom"));
    expect(container.querySelector(".diagram-preview-zoom")?.textContent).toBe("100%");

    const stage = container.querySelector<HTMLDivElement>(".diagram-preview-stage")!;
    await key(stage, "-");
    expect(container.querySelector(".diagram-preview-zoom")?.textContent).toBe("75%");
    await key(stage, "+");
    expect(container.querySelector(".diagram-preview-zoom")?.textContent).toBe("100%");
    await key(stage, "-");
    await key(stage, "0");
    expect(container.querySelector(".diagram-preview-zoom")?.textContent).toBe("100%");

    await click(button("Show diagram source"));
    expect(container.querySelector(".diagram-preview-source")?.textContent).toContain("<svg");
    expect(button("Zoom in").disabled).toBe(true);
    await click(button("Show rendered diagram"));
    expect(previewFrame()).toBeTruthy();
  });

  it("shows SVG validation errors instead of a frame", async () => {
    await mount(<SvgPreview source="<svg><path></svg>" />);
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("well-formed XML");
    expect(container.querySelector("iframe")).toBeNull();
  });
});

async function mount(element: React.ReactNode) {
  await act(async () => { root.render(<CopyProvider>{element}</CopyProvider>); });
  await flush();
}

async function flush() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

function button(label: string): HTMLButtonElement {
  const match = Array.from(container.querySelectorAll<HTMLButtonElement>("button"))
    .find((candidate) => candidate.getAttribute("aria-label") === label);
  if (!match) throw new Error(`Missing button: ${label}`);
  return match;
}

function previewFrame(): HTMLIFrameElement {
  const frame = container.querySelector<HTMLIFrameElement>("iframe.diagram-preview-frame");
  if (!frame) throw new Error("Missing diagram iframe");
  return frame;
}

async function click(target: HTMLButtonElement) {
  await act(async () => target.click());
}

async function key(target: HTMLElement, key: string) {
  await act(async () => {
    target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }));
  });
}

class FakeIntersectionObserver {
  disconnected = false;
  constructor(private callback: IntersectionObserverCallback) {}
  observe() {}
  unobserve() {}
  disconnect() { this.disconnected = true; }
  intersect() {
    this.callback(
      [{ isIntersecting: true } as IntersectionObserverEntry],
      this as unknown as IntersectionObserver,
    );
  }
}
