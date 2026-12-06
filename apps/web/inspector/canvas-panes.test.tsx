// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { CanvasResponse } from "../canvas/CanvasPane";
import { CanvasHostPane } from "./CanvasHostPane";
import { CanvasIndexPane } from "./CanvasIndexPane";

const mocks = vi.hoisted(() => ({
  workbench: {} as Record<string, ReturnType<typeof vi.fn>>,
  preview: {} as Record<string, ReturnType<typeof vi.fn>>,
  download: vi.fn(),
}));

vi.mock("../product/product-client", () => ({
  createWorkbenchApiClient: () => mocks.workbench,
  createProductApiClient: () => mocks.preview,
}));

vi.mock("../product/evidence-export", () => ({
  downloadEvidenceFile: mocks.download,
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.download.mockReset();
  mocks.preview = {
    createWorkspacePreview: vi.fn().mockResolvedValue({
      workspace_id: "workspace-1",
      preview_id: "preview-1",
      entry: "reports/launch-v2.html",
      url: "http://127.0.0.1:9999/preview-token/reports/launch-v2.html",
      created_at: "2026-12-04T12:00:00Z",
      expires_at: "2026-12-04T12:30:00Z",
    }),
    closeWorkspacePreview: vi.fn().mockResolvedValue(undefined),
  };
  vi.spyOn(window, "open").mockReturnValue({} as Window);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

const callbacks = () => ({
  onOpenWikiPage: vi.fn(),
  onOpenKnowledgeSource: vi.fn(),
  onOpenFile: vi.fn(),
  onOpenSubtask: vi.fn(),
});

function canvasResponse(version = 2, canvasId = "canvas-1"): CanvasResponse {
  return {
    canvas: {
      canvas_id: canvasId,
      workspace_id: "workspace-1",
      product_session_id: "session-1",
      title: `Launch ${canvasId}`,
      current_version: 3,
      created_at: "2026-12-01T12:00:00Z",
      updated_at: "2026-12-03T12:00:00Z",
      created_by_run_id: "run-1",
    },
    version: {
      canvas_id: canvasId,
      version,
      change_summary: `Change ${version}`,
      created_by_run_id: "run-1",
      created_by_call_id: "call-1",
      created_at: "2026-12-03T12:00:00Z",
    },
    document: {
      schema_version: 1,
      title: `Launch ${canvasId}`,
      summary: "Summary",
      version,
      blocks: [
        { kind: "text", id: "notes", format: "plain", text: `Body v${version}` },
        { kind: "evidence_gallery", id: "gallery", evidence_ids: ["wiki", "source", "file", "task"] },
      ],
      evidence: [
        { id: "wiki", kind: "wiki_page", reference: "page-1", label: "Wiki" },
        { id: "source", kind: "knowledge_source", reference: "source-1", label: "Source" },
        { id: "file", kind: "workspace_file", reference: "src/result.json", label: "File" },
        { id: "task", kind: "subtask", reference: "task-1", label: "Task" },
      ],
    },
  };
}

function canvasExport(version = 2) {
  return {
    canvas_id: "canvas-1",
    version,
    suggested_filename: `launch-v${version}.html`,
    html: "<!doctype html><html></html>",
    preview_content_type: "text/html",
  };
}

async function click(element: Element): Promise<void> {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
  });
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

describe("CanvasHostPane", () => {
  it("opens popup synchronously before awaiting export, downloads snapshots, and routes evidence", async () => {
    const current = canvasResponse(2);
    const callOrder: string[] = [];
    const popup = {
      opener: window,
      location: { replace: vi.fn(() => callOrder.push("location.replace")) },
      close: vi.fn(),
    };
    vi.mocked(window.open).mockImplementation(() => {
      callOrder.push("window.open");
      return popup as unknown as Window;
    });
    mocks.workbench = {
      getCanvas: vi.fn().mockResolvedValue(current),
      listCanvasVersions: vi.fn().mockResolvedValue({
        canvas_id: "canvas-1",
        current_version: 3,
        versions: [current.version],
      }),
      getCanvasVersion: vi.fn().mockResolvedValue(canvasResponse(3)),
      getCanvasExport: vi.fn().mockResolvedValue(canvasExport(2)),
      saveCanvasExport: vi.fn().mockImplementation(async () => {
        callOrder.push("saveCanvasExport");
        return {
          ...canvasExport(2),
          path: "reports/launch-v2.html",
          preview_path: "reports/launch-v2.html",
        };
      }),
    };
    const handlers = callbacks();
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane
            workspaceId="workspace-1"
            sessionId="session-1"
            canvasId="canvas-1"
            {...handlers}
          />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Launch canvas-1");
    expect(container.textContent).toContain("v2 / v3");

    await click(container.querySelector(".canvas-export__download")!);
    await expect.poll(() => mocks.download).toHaveBeenCalled();
    expect(mocks.workbench.getCanvasExport).toHaveBeenCalledWith("workspace-1", "canvas-1", 2);
    expect(mocks.download.mock.calls[0]?.[0].filename).toBe("launch-v2.html");

    await click(container.querySelector(".canvas-export__preview")!);
    await expect.poll(() => popup.location.replace).toHaveBeenCalledWith(
      "http://127.0.0.1:9999/preview-token/reports/launch-v2.html",
    );
    expect(callOrder).toEqual(["window.open", "saveCanvasExport", "location.replace"]);
    expect(popup.opener).toBeNull();
    expect(mocks.preview.closeWorkspacePreview).not.toHaveBeenCalled();

    for (const kind of ["wiki_page", "knowledge_source", "workspace_file", "subtask"] as const) {
      await click(container.querySelector(`[data-evidence-kind="${kind}"]`)!);
    }
    expect(handlers.onOpenWikiPage).toHaveBeenCalledWith("page-1");
    expect(handlers.onOpenKnowledgeSource).toHaveBeenCalledWith("source-1");
    expect(handlers.onOpenFile).toHaveBeenCalledWith("src/result.json");
    expect(handlers.onOpenSubtask).toHaveBeenCalledWith("task-1", "Task");

    await click(container.querySelector(".canvas-version__next")!);
    await expect.poll(() => mocks.workbench.getCanvasVersion).toHaveBeenCalledWith("workspace-1", "canvas-1", 3);
    await expect.poll(() => container.textContent).toContain("v3 / v3");
  });

  it("falls back to the built-in preview tab when onOpenPreview is supplied and popup is blocked", async () => {
    mocks.workbench = {
      getCanvas: vi.fn().mockResolvedValue(canvasResponse(2)),
      listCanvasVersions: vi.fn().mockResolvedValue({ canvas_id: "canvas-1", versions: [] }),
      saveCanvasExport: vi.fn().mockResolvedValue({
        ...canvasExport(2),
        path: "reports/launch-v2.html",
        preview_path: "reports/launch-v2.html",
      }),
    };
    vi.mocked(window.open).mockReturnValue(null);
    const onOpenPreview = vi.fn();
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane
            workspaceId="workspace-1"
            sessionId="session-1"
            canvasId="canvas-1"
            onOpenPreview={onOpenPreview}
            {...callbacks()}
          />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Launch canvas-1");
    await click(container.querySelector(".canvas-export__preview")!);
    await expect.poll(() => onOpenPreview).toHaveBeenCalledWith("reports/launch-v2.html");
    expect(mocks.preview.createWorkspacePreview).not.toHaveBeenCalled();
  });

  it("closes the preview session when popup is blocked and no built-in fallback exists", async () => {
    mocks.workbench = {
      getCanvas: vi.fn().mockResolvedValue(canvasResponse(2)),
      listCanvasVersions: vi.fn().mockResolvedValue({ canvas_id: "canvas-1", versions: [] }),
      saveCanvasExport: vi.fn().mockResolvedValue({
        ...canvasExport(2),
        path: "reports/launch-v2.html",
        preview_path: "reports/launch-v2.html",
      }),
    };
    vi.mocked(window.open).mockReturnValue(null);
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane workspaceId="workspace-1" sessionId="session-1" canvasId="canvas-1" {...callbacks()} />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Launch canvas-1");
    await click(container.querySelector(".canvas-export__preview")!);
    await expect.poll(() => mocks.preview.closeWorkspacePreview).toHaveBeenCalledWith("workspace-1", "preview-1");
    await expect.poll(() => container.textContent).toContain("浏览器拦截了弹窗预览");
  });

  it("does not publish a stale response after the session or Canvas changes", async () => {
    const oldRead = deferred<CanvasResponse>();
    const newRead = deferred<CanvasResponse>();
    mocks.workbench = {
      getCanvas: vi.fn((_workspace: string, id: string) =>
        id === "canvas-old" ? oldRead.promise : newRead.promise
      ),
      listCanvasVersions: vi.fn().mockImplementation((_workspace: string, id: string) =>
        Promise.resolve({ canvas_id: id, current_version: 3, versions: [] })
      ),
    };
    const handlers = callbacks();
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane workspaceId="workspace-1" sessionId="session-1" canvasId="canvas-old" {...handlers} />
        </CopyProvider>,
      );
    });
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane workspaceId="workspace-1" sessionId="session-2" canvasId="canvas-new" {...handlers} />
        </CopyProvider>,
      );
    });
    const current = canvasResponse(2, "canvas-new");
    current.canvas.product_session_id = "session-2";
    await act(async () => newRead.resolve(current));
    await expect.poll(() => container.textContent).toContain("Launch canvas-new");
    await act(async () => oldRead.resolve(canvasResponse(2, "canvas-old")));
    expect(container.textContent).toContain("Launch canvas-new");
    expect(container.textContent).not.toContain("Launch canvas-old");
  });

  it("keeps loading and error states explicit", async () => {
    mocks.workbench = {
      getCanvas: vi.fn().mockRejectedValue(new Error("Canvas unavailable")),
      listCanvasVersions: vi.fn().mockResolvedValue({ canvas_id: "canvas-1", versions: [] }),
    };
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasHostPane workspaceId="workspace-1" sessionId="session-1" canvasId="canvas-1" {...callbacks()} />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.querySelector('[role="alert"]')?.textContent).toBe("Canvas unavailable");
    expect(container.querySelector(".canvas-pane")?.getAttribute("aria-busy")).not.toBe("true");
    expect(container.querySelector(".canvas-pane--state")).not.toBeNull();
  });
});

describe("CanvasIndexPane", () => {
  it("lists only the current session's Canvases and opens the existing stable tab", async () => {
    mocks.workbench = {
      listSessionCanvases: vi.fn().mockResolvedValue({
        workspace_id: "workspace-1",
        product_session_id: "session-1",
        canvases: [canvasResponse(3).canvas],
      }),
    };
    const onOpenCanvas = vi.fn();
    await act(async () => {
      root.render(
        <CopyProvider>
          <CanvasIndexPane workspaceId="workspace-1" sessionId="session-1" onOpenCanvas={onOpenCanvas} />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Launch canvas-1");
    await click(container.querySelector(".canvas-index__open")!);
    expect(onOpenCanvas).toHaveBeenCalledWith("canvas-1");
    expect(onOpenCanvas).toHaveBeenCalledTimes(1);
  });
});
