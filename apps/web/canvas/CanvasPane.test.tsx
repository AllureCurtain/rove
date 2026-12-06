// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";

import {
  CanvasPane,
  type CanvasEvidence,
  type CanvasResponse,
  type CanvasVersionMetadata,
  type CanvasPaneProps,
} from "./CanvasPane";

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
  vi.restoreAllMocks();
});

const evidence: CanvasEvidence = {
  id: "evidence-launch",
  kind: "wiki_page",
  reference: "wiki:launch-report",
  label: "Launch document",
  excerpt: "The launch completed after approval.",
};

const versions: CanvasVersionMetadata[] = [1, 2, 3].map((version) => ({
  canvas_id: "canvas-1",
  version,
  change_summary: `Change ${version}`,
  created_by_run_id: `run-${version}`,
  created_by_call_id: `call-${version}`,
  created_at: `2026-12-0${version}T12:00:00Z`,
}));

function response(version = 2): CanvasResponse {
  return {
    canvas: {
      canvas_id: "canvas-1",
      workspace_id: "workspace-1",
      product_session_id: "session-1",
      title: "Launch report",
      current_version: 3,
      created_at: "2026-12-01T12:00:00Z",
      updated_at: "2026-12-03T12:00:00Z",
      created_by_run_id: "run-1",
    },
    version: versions[version - 1]!,
    document: {
      schema_version: 1,
      version,
      title: "Launch report",
      summary: "A bounded launch summary",
      evidence: [evidence],
      blocks: [
        {
          kind: "metric",
          id: "metric-revenue",
          label: "Revenue",
          value: "$12,500",
          delta: "+4.2%",
          tone: "positive",
        },
        {
          kind: "comparison",
          id: "comparison-release",
          columns: ["Before", "After"],
          rows: [{ cells: ["10", "12"] }],
        },
        {
          kind: "chart",
          id: "chart-release",
          chart_type: "bar",
          labels: ["Before", "After"],
          series: [{ name: "Revenue", values: [10, 12] }],
        },
        {
          kind: "timeline",
          id: "timeline-release",
          entries: [{
            date: "2026-12-02",
            title: "Published",
            description: "The report was published",
            evidence_ids: [evidence.id],
          }],
        },
        {
          kind: "evidence_gallery",
          id: "gallery-release",
          evidence_ids: [evidence.id],
        },
        {
          kind: "text",
          id: "text-plain",
          format: "plain",
          text: "Plain bounded text",
        },
        {
          kind: "text",
          id: "text-markdown",
          format: "markdown",
          text: "**Markdown remains data**",
        },
      ],
    },
  };
}

function handlers() {
  return {
    onSelectVersion: vi.fn<CanvasPaneProps["onSelectVersion"]>(),
    onExportDownload: vi.fn<CanvasPaneProps["onExportDownload"]>(),
    onExportPreview: vi.fn<CanvasPaneProps["onExportPreview"]>(),
    onOpenEvidence: vi.fn<CanvasPaneProps["onOpenEvidence"]>(),
  };
}

async function render(
  value: CanvasResponse | null,
  overrides: Partial<CanvasPaneProps> = {},
) {
  const callbacks = handlers();
  await act(async () => {
    root.render(
      <CopyProvider>
        <CanvasPane
          response={value}
          versions={versions}
          {...callbacks}
          {...overrides}
        />
      </CopyProvider>,
    );
  });
  return callbacks;
}

async function click(element: Element): Promise<void> {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("CanvasPane blocks", () => {
  it("renders every whitelisted block kind with stable, bounded content", async () => {
    await render(response());
    expect(container.querySelector(".canvas-metric")?.textContent).toContain("$12,500");
    expect(container.querySelector(".canvas-comparison")?.textContent).toContain("Before");
    expect(container.querySelector(".canvas-chart")).not.toBeNull();
    expect(container.querySelector(".canvas-timeline")?.textContent).toContain("Published");
    expect(container.querySelector(".canvas-evidence-card")?.textContent).toContain("Launch document");
    expect(container.querySelector(".canvas-text__plain")?.textContent).toContain("Plain bounded text");
    expect(container.querySelector(".canvas-text__markdown")?.textContent).toContain("Markdown remains data");
    expect(container.querySelector("strong")).not.toBeNull();
  });

  it("opens real evidence buttons with the exact opaque evidence record", async () => {
    const callbacks = await render(response());
    await click(container.querySelector(".canvas-evidence-card")!);
    expect(callbacks.onOpenEvidence).toHaveBeenCalledTimes(1);
    expect(callbacks.onOpenEvidence).toHaveBeenCalledWith(evidence);
  });

  it("never renders raw HTML from titles, Markdown, or evidence", async () => {
    const malicious = response();
    malicious.document.title = "<img src=x onerror=alert('title')>";
    malicious.document.evidence![0]!.excerpt = "<script>alert('evidence')</script>";
    malicious.document.blocks = [{
      kind: "text",
      id: "unsafe-markdown",
      format: "markdown",
      text: "Safe **text** <img src=x onerror=alert('markdown')><script>alert('no')</script>",
    }];
    await render(malicious);
    expect(container.querySelector("script, img, iframe, object, embed")).toBeNull();
    expect(container.querySelector("[onerror], [onload]")).toBeNull();
    expect(container.textContent).toContain("Safe text");
    expect(container.querySelector("h1")?.textContent).toBe(malicious.document.title);
  });

  it("handles loading, error, and empty states without inventing a document", async () => {
    await render(null, { loading: true });
    expect(container.textContent).toContain("正在加载画布");
    await render(null, { error: "Canvas unavailable" });
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("Canvas unavailable");
    await render(null);
    expect(container.textContent).toContain("未选择画布");
  });
});

describe("CanvasPane versions and export", () => {
  it("keeps current_version visible on an old snapshot and emits select/previous/next versions", async () => {
    const callbacks = await render(response(2));
    expect(container.textContent).toContain("v2 / v3");
    expect(container.textContent).toContain("正在查看历史快照");
    expect(container.textContent).toContain("Change 2");
    expect(container.textContent).toContain("最新已保存版本为 v3");

    await click(container.querySelector(".canvas-version__previous")!);
    expect(callbacks.onSelectVersion).toHaveBeenLastCalledWith(1);
    await click(container.querySelector(".canvas-version__next")!);
    expect(callbacks.onSelectVersion).toHaveBeenLastCalledWith(3);

    const select = container.querySelector<HTMLSelectElement>(".canvas-version__select select")!;
    await act(async () => {
      select.value = "1";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(callbacks.onSelectVersion).toHaveBeenLastCalledWith(1);
  });

  it("exports the selected immutable snapshot through both actions", async () => {
    const callbacks = await render(response(2));
    await click(container.querySelector(".canvas-export__download")!);
    await click(container.querySelector(".canvas-export__preview")!);
    expect(callbacks.onExportDownload).toHaveBeenCalledWith(2);
    expect(callbacks.onExportPreview).toHaveBeenCalledWith(2);
    expect(callbacks.onExportDownload).not.toHaveBeenCalledWith(3);
    expect(callbacks.onExportPreview).not.toHaveBeenCalledWith(3);
  });

  it.each(["download", "preview"] as const)("shows an honest async %s pending state", async (kind) => {
    let resolve!: () => void;
    const pending = new Promise<void>((done) => { resolve = done; });
    const callbacks = handlers();
    callbacks[kind === "download" ? "onExportDownload" : "onExportPreview"].mockReturnValue(pending);
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasPane response={response(2)} versions={versions} {...callbacks} />
        </CopyProvider>,
      );
    });
    const action = container.querySelector<HTMLButtonElement>(`.canvas-export__${kind}`)!;
    const other = container.querySelector<HTMLButtonElement>(
      `.canvas-export__${kind === "download" ? "preview" : "download"}`,
    )!;
    await act(async () => action.click());
    expect(action.getAttribute("aria-busy")).toBe("true");
    expect(action.disabled).toBe(true);
    expect(other.disabled).toBe(true);
    expect(action.textContent).toContain("v2");
    await act(async () => resolve());
    expect(action.getAttribute("aria-busy")).toBe("false");
    expect(action.disabled).toBe(false);
    expect(other.disabled).toBe(false);
  });

  it("surfaces rejected exports without claiming success", async () => {
    await render(response(2), {
      onExportDownload: vi.fn().mockRejectedValue(new Error("Export refused")),
    });
    await click(container.querySelector(".canvas-export__download")!);
    expect(container.querySelector('[role="alert"]')?.textContent).toBe("Export refused");
  });
});
