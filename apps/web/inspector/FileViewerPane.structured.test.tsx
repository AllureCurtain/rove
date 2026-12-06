// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { ProductFileContentEnvelope } from "../product/product-api-types";
import { FileViewerPane } from "./FileViewerPane";

const state = vi.hoisted(() => ({ content: null as ProductFileContentEnvelope | null }));

vi.mock("../product/product-client", () => ({
  createProductApiClient: () => ({
    async getWorkspaceFileContent() {
      if (!state.content) throw new Error("missing fixture");
      return state.content;
    },
  }),
}));

vi.mock("./DiagramPreview", () => ({
  MermaidPreview: ({ title }: { title: string }) => <div data-testid="mermaid-preview">{title}</div>,
  SvgPreview: ({ title }: { title: string }) => <div data-testid="svg-preview">{title}</div>,
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  state.content = null;
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function envelope(path: string, text: string): ProductFileContentEnvelope {
  return {
    path,
    text,
    mime: "text/plain",
    size: text.length,
    truncated: false,
    preview_allowed: true,
  };
}

async function render(path: string) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <FileViewerPane workspaceId="workspace" path={path} />
      </CopyProvider>,
    );
  });
}

describe("FileViewerPane structured previews", () => {
  it("uses the interactive CSV table by default and retains a source toggle", async () => {
    state.content = envelope("metrics/data.csv", "name,score\nAurora,16\nBoreal,11\n");
    await render("metrics/data.csv");
    expect(container.querySelector(".idt-root")).not.toBeNull();
    expect(container.textContent).toContain("Aurora");
    expect(container.querySelector(".evidence-preview__text")).toBeNull();
    const toggle = container.querySelector<HTMLButtonElement>(
      '.evidence-preview__heading button[aria-pressed]',
    );
    expect(toggle).not.toBeNull();
    await act(async () => toggle!.click());
    expect(container.querySelector(".idt-root")).toBeNull();
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain("Aurora");
  });

  it("projects nested JSON records into the same interactive table", async () => {
    state.content = envelope(
      "metrics/data.json",
      JSON.stringify({ rows: [{ topic: "Aurora", metrics: { peak: 18 } }] }),
    );
    await render("metrics/data.json");
    expect(container.querySelector(".idt-root")).not.toBeNull();
    expect(container.textContent).toContain("metrics.peak");
    expect(container.textContent).toContain("18");
  });

  it("does not present a truncated response as a complete table", async () => {
    state.content = { ...envelope("data.csv", "a,b\n1,2"), truncated: true };
    await render("data.csv");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("文件预览已截断");
    expect(container.querySelector("tbody tr")).toBeNull();
  });

  it("retains source previews for ordinary JSON configuration", async () => {
    state.content = envelope("config.json", '{"name":"rove","enabled":true}');
    await render("config.json");
    expect(container.querySelector(".idt-root")).toBeNull();
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain('"enabled"');
  });

  it("renders TSV and clears positional filters when switching files", async () => {
    state.content = envelope("first.tsv", "name\tscore\nAda\t9");
    await render("first.tsv");
    expect(container.querySelector("table")?.textContent).toContain("Ada");
    state.content = envelope("second.csv", "team,points\nBlue,12");
    await render("second.csv");
    expect(container.querySelector("table")?.textContent).toContain("Blue");
    expect(container.querySelector("table")?.textContent).not.toContain("Ada");
  });

  it("keeps file line links in source view", async () => {
    state.content = envelope("linked.csv", "name,score\nAda,9");
    HTMLElement.prototype.scrollIntoView = vi.fn();
    await act(async () => {
      root.render(<CopyProvider><FileViewerPane workspaceId="workspace" path="linked.csv" focusLine={2} /></CopyProvider>);
    });
    expect(container.querySelector(".idt-root")).toBeNull();
    expect(container.querySelector('[data-line="2"][data-focused="true"]')?.textContent).toContain("Ada");
  });

  it("keeps malformed JSON errors localized and offers the original source", async () => {
    state.content = envelope("bad.json", "[{broken");
    await render("bad.json");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("JSON 格式无效");
    const toggle = container.querySelector<HTMLButtonElement>('.evidence-preview__heading button[aria-pressed]')!;
    await act(async () => toggle.click());
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain("[{broken");
  });

  it("renders a single validation error alert when validation_error is present", async () => {
    state.content = {
      ...envelope("invalid.csv", "a,b\n1,2"),
      validation_error: "invalid_utf8",
    };
    await render("invalid.csv");
    const alerts = container.querySelectorAll('[role="alert"]');
    expect(alerts).toHaveLength(1);
    expect(alerts[0]?.textContent).toContain("内容无法安全预览");
    expect(container.querySelector("tbody tr")).toBeNull();
  });

  it("keeps truncated object JSON in source view while warning on truncated JSON arrays", async () => {
    state.content = {
      ...envelope("package-lock.json", '{"name":"rove","lockfileVersion":3'),
      truncated: true,
    };
    await render("package-lock.json");
    expect(container.querySelector(".idt-root")).toBeNull();
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain('"lockfileVersion"');

    state.content = {
      ...envelope("rows.json", '[{"a":1'),
      truncated: true,
    };
    await render("rows.json");
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("文件预览已截断");
    expect(container.querySelector("tbody tr")).toBeNull();
  });

  it("renders Mermaid and SVG previews by default and toggles back to source", async () => {
    state.content = envelope("diagrams/flow.mmd", "flowchart LR\n  A --> B");
    await render("diagrams/flow.mmd");
    expect(container.querySelector('[data-testid="mermaid-preview"]')?.textContent).toBe("diagrams/flow.mmd");
    expect(container.querySelector(".evidence-preview__text")).toBeNull();
    const toggle = container.querySelector<HTMLButtonElement>('.evidence-preview__heading button[aria-pressed]')!;
    await act(async () => toggle.click());
    expect(container.querySelector('[data-testid="mermaid-preview"]')).toBeNull();
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain("flowchart LR");

    state.content = envelope("diagrams/icon.svg", '<svg xmlns="http://www.w3.org/2000/svg"><rect /></svg>');
    await render("diagrams/icon.svg");
    expect(container.querySelector('[data-testid="svg-preview"]')?.textContent).toBe("diagrams/icon.svg");
  });

  it("keeps line-targeted and truncated diagram files in source view", async () => {
    state.content = envelope("diagrams/flow.mmd", "flowchart LR\n  A --> B");
    HTMLElement.prototype.scrollIntoView = vi.fn();
    await act(async () => {
      root.render(<CopyProvider><FileViewerPane workspaceId="workspace" path="diagrams/flow.mmd" focusLine={2} /></CopyProvider>);
    });
    expect(container.querySelector('[data-testid="mermaid-preview"]')).toBeNull();
    expect(container.querySelector('[data-line="2"][data-focused="true"]')?.textContent).toContain("A --> B");

    state.content = {
      ...envelope("diagrams/large.svg", '<svg xmlns="http://www.w3.org/2000/svg"><rect /></svg>'),
      truncated: true,
    };
    await render("diagrams/large.svg");
    expect(container.querySelector('[data-testid="svg-preview"]')).toBeNull();
    expect(container.querySelector(".evidence-preview__text")?.textContent).toContain("<svg");
  });
});
