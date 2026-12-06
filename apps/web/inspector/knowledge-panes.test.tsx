// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { KnowledgeSourcePane } from "./KnowledgeSourcePane";
import { WikiPagePane } from "./WikiPagePane";

const mocks = vi.hoisted(() => ({
  workbench: {} as Record<string, ReturnType<typeof vi.fn>>,
  download: vi.fn(),
}));

vi.mock("../product/product-client", () => ({
  createWorkbenchApiClient: () => mocks.workbench,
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
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function click(target: Element) {
  await act(async () => {
    target.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("WikiPagePane", () => {
  it("renders the actual body, metadata, tags, sources, and keyboard link buttons", async () => {
    const page = {
      page_id: "page-1",
      key: "launch",
      title: "Launch guide",
      summary: "How to launch",
      path: "wiki/launch.md",
      body_markdown: "**Read the launch checklist.**",
      tags: ["release"],
      source_ids: ["source-1"],
      metadata: { owner: "Docs" },
      section: "Guides",
      revision: 2,
      created_at: "2026-12-01T12:00:00Z",
      updated_at: "2026-12-03T12:00:00Z",
    };
    mocks.workbench = {
      getKnowledgePage: vi.fn().mockResolvedValue({
        page,
        outgoing: [{ source_page_id: "page-1", source_key: "launch", target_key: "next" }],
        backlinks: [{ target_key: "launch", source_page_id: "page-0", source_key: "previous" }],
      }),
      listKnowledgePages: vi.fn().mockResolvedValue({
        pages: [{ page: { page_id: "page-2", key: "next" } }],
        has_more: false,
      }),
    };
    const onOpenPage = vi.fn();
    const onOpenSource = vi.fn();
    await act(async () => {
      root.render(
        <CopyProvider>
          <WikiPagePane
            workspaceId="workspace-1"
            pageId="page-1"
            onOpenPage={onOpenPage}
            onOpenSource={onOpenSource}
          />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Read the launch checklist.");
    expect(container.textContent).toContain("wiki/launch.md");
    expect(container.textContent).toContain("release");
    expect(container.textContent).toContain("Docs");

    const outgoing = Array.from(container.querySelectorAll<HTMLButtonElement>(".wiki-page__links button"))
      .find((button) => button.textContent === "next")!;
    outgoing.focus();
    await act(async () => outgoing.click());
    await expect.poll(() => onOpenPage).toHaveBeenCalledWith("page-2");
    const backlink = Array.from(container.querySelectorAll<HTMLButtonElement>(".wiki-page__links button"))
      .find((button) => button.textContent === "previous")!;
    await click(backlink);
    expect(onOpenPage).toHaveBeenCalledWith("page-0");
    await click(container.querySelector(".wiki-page__sources button")!);
    expect(onOpenSource).toHaveBeenCalledWith("source-1");
  });

  it("keeps unresolved targets pending and loads a real partial-link window", async () => {
    const page = {
      page_id: "page-1",
      key: "launch",
      title: "Launch graph",
      summary: "Graph fixture",
      path: "wiki/launch.md",
      body_markdown: "Body",
      tags: [],
      source_ids: [],
      metadata: {},
      section: "Guides",
      revision: 1,
      created_at: "2026-12-01T12:00:00Z",
      updated_at: "2026-12-03T12:00:00Z",
    };
    const outgoing = [{ source_page_id: "page-1", source_key: "launch", target_key: "next" }];
    const unresolved = [{ source_page_id: "page-1", source_key: "launch", target_key: "missing" }];
    const backlinks = [{ target_key: "launch", source_page_id: "page-0", source_key: "previous" }];
    mocks.workbench = {
      getKnowledgePage: vi.fn().mockResolvedValue({
        page,
        outgoing,
        unresolved_outgoing: unresolved,
        backlinks,
        links: {
          outgoing,
          unresolved_outgoing: unresolved,
          backlinks,
          outgoing_has_more: false,
          unresolved_outgoing_has_more: false,
          backlinks_has_more: true,
          next_backlink: "previous",
          partial: true,
        },
      }),
      getKnowledgePageLinks: vi.fn().mockResolvedValue({
        page_id: "page-1",
        page_key: "launch",
        links: {
          outgoing: [],
          unresolved_outgoing: [],
          backlinks: [
            { target_key: "launch", source_page_id: "page-2", source_key: "new-source" },
          ],
          outgoing_has_more: false,
          unresolved_outgoing_has_more: false,
          backlinks_has_more: false,
          next_backlink: null,
          partial: false,
        },
      }),
    };
    const onOpenPage = vi.fn();
    await act(async () => {
      root.render(
        <CopyProvider>
          <WikiPagePane
            workspaceId="workspace-1"
            pageId="page-1"
            onOpenPage={onOpenPage}
            onOpenSource={vi.fn()}
          />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Launch graph");
    const pending = container.querySelector(".wiki-page__pending-link")!;
    expect(pending.textContent).toContain("missing");
    expect(pending.textContent).toContain("待解析");
    expect(pending.closest("button")).toBeNull();
    expect(Array.from(container.querySelectorAll("button")).some((button) =>
      button.textContent?.includes("missing")
    )).toBe(false);
    expect(container.querySelector(".wiki-page__partial")).not.toBeNull();

    await click(container.querySelector(".wiki-page__load-more")!);
    await expect.poll(() => mocks.workbench.getKnowledgePageLinks).toHaveBeenCalledWith(
      "workspace-1",
      "page-1",
      { backlinks_after: "previous", limit: 128 },
    );
    await expect.poll(() => container.textContent).toContain("new-source");
    expect(container.textContent).toContain("previous");
    expect(container.querySelector(".wiki-page__partial")).toBeNull();
    expect(onOpenPage).not.toHaveBeenCalled();
  });
});

describe("KnowledgeSourcePane", () => {
  it("shows source/extraction diagnostics and downloads original bytes", async () => {
    mocks.workbench = {
      getKnowledgeSource: vi.fn().mockResolvedValue({
        source: {
          dirty: true,
          failure: {
            code: "parser_failed",
            reason: "Parser rejected one row",
            job_id: "job-1",
            item_id: "item-1",
            attempt_id: "attempt-1",
            session_id: "session-1",
            run_id: "run-1",
          },
          source: {
            source_id: "source-1",
            workspace_id: "workspace-1",
            group_name: "docs",
            display_name: "Guide",
            storage_kind: "managed",
            path: "imports/guide.md",
            format: "markdown",
            media_kind: "document",
            sha256: "sha256:abc",
            byte_size: 123,
            current_revision: 2,
            current_hash: "sha256:def",
            processed_revision: 1,
            processed_hash: "sha256:abc",
            status: "needs_attention",
            parser: "markdown",
            error_code: "partial_extraction",
            error_message: "One block was skipped",
            created_at: "2026-12-01T12:00:00Z",
            updated_at: "2026-12-03T12:00:00Z",
            processed_at: "2026-12-02T12:00:00Z",
          },
        },
        extraction: {
          source_id: "source-1",
          source_hash: "sha256:abc",
          source_revision: 1,
          text: "Extracted **bounded** text",
          status: "error",
          parser: "markdown",
          error_code: "partial_extraction",
          error_message: "One block was skipped",
          updated_at: "2026-12-03T12:00:00Z",
        },
      }),
      downloadKnowledgeSource: vi.fn().mockResolvedValue(new Blob(["raw"], { type: "text/markdown" })),
    };
    await act(async () => {
      root.render(
        <CopyProvider>
          <KnowledgeSourcePane workspaceId="workspace-1" sourceId="source-1" />
        </CopyProvider>,
      );
    });
    await expect.poll(() => container.textContent).toContain("Extracted **bounded** text");
    expect(container.textContent).toContain("parser_failed");
    expect(container.textContent).toContain("Parser rejected one row");
    expect(container.textContent).toContain("partial_extraction");
    expect(container.textContent).toContain("needs_attention");
    await click(container.querySelector(".knowledge-source__download")!);
    await expect.poll(() => mocks.download).toHaveBeenCalledWith(
      expect.objectContaining({ filename: "guide.md", mediaType: "text/markdown" }),
    );
  });
});
