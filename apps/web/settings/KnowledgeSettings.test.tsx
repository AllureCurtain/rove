// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { KnowledgeSettings } from "./KnowledgeSettings";
import type {
  KnowledgeDashboard,
  KnowledgeJobDetail,
  KnowledgeJobStatus,
  KnowledgePage,
  KnowledgePageDetail,
  KnowledgeProcessResponse,
  KnowledgeSource,
  KnowledgeSourceView,
  KnowledgeSettings as KnowledgeAutoSettings,
} from "./knowledge-settings-model";

const mockClient = vi.hoisted(() => ({
  getKnowledgeDashboard: vi.fn(),
  linkKnowledgeSource: vi.fn(),
  importKnowledgeSource: vi.fn(),
  replaceKnowledgeSourceContent: vi.fn(),
  updateKnowledgeSource: vi.fn(),
  deleteKnowledgeSource: vi.fn(),
  getKnowledgeSource: vi.fn(),
  downloadKnowledgeSource: vi.fn(),
  getKnowledgePage: vi.fn(),
  moveKnowledgePage: vi.fn(),
  searchKnowledge: vi.fn(),
  processKnowledge: vi.fn(),
  resumeKnowledgeJob: vi.fn(),
  setKnowledgeSettings: vi.fn(),
  getKnowledgeWatchDirectories: vi.fn(),
  setKnowledgeWatchDirectories: vi.fn(),
}));

vi.mock("../product/product-client", () => ({
  createWorkbenchApiClient: () => mockClient,
}));

function makeSource(id: string, overrides: Partial<KnowledgeSource> = {}): KnowledgeSourceView {
  const code = overrides.error_code;
  return {
    dirty: true,
    failure: code ? { code, reason: overrides.error_message ?? "fixture reason" } : null,
    source: {
      source_id: id,
      workspace_id: "ws-1",
      group_name: "docs",
      display_name: id,
      storage_kind: "managed",
      path: `imports/${id}.md`,
      format: "markdown",
      media_kind: "document",
      sha256: `sha256:${id}`,
      byte_size: 12,
      current_revision: 2,
      current_hash: `sha256:${id}-2`,
      processed_revision: 1,
      processed_hash: `sha256:${id}-1`,
      status: "ready",
      parser: "markdown",
      error_code: null,
      error_message: null,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
      ...overrides,
    },
  };
}

function makeDashboard(overrides: Partial<KnowledgeDashboard> = {}): KnowledgeDashboard {
  return {
    workspace_id: "ws-1",
    groups: [],
    pages: [],
    navigation: [],
    jobs: [],
    settings: {
      workspace_id: "ws-1",
      auto_enabled: false,
      interval_seconds: 300,
      last_scan_at: null,
    },
    partial: false,
    ...overrides,
  };
}

function makePage(overrides: Partial<KnowledgePage> = {}): KnowledgePage {
  return {
    page_id: "page-stable",
    key: "stable-key",
    title: "Stable page",
    summary: "A durable summary",
    path: "guides/old.md",
    body_markdown: "Actual **Markdown** body",
    tags: ["alpha", "shared"],
    source_ids: ["source-a"],
    metadata: { owner: "docs" },
    section: "Guides",
    revision: 3,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function descriptor(page: KnowledgePage) {
  const { body_markdown: _body, metadata: _metadata, created_at: _created, ...value } = page;
  return value;
}

function makePageDetail(overrides: Partial<KnowledgePage> = {}): KnowledgePageDetail {
  return {
    page: makePage(overrides),
    outgoing: [{ source_page_id: "page-stable", source_key: "stable-key", target_key: "target-key" }],
    backlinks: [{ target_key: "stable-key", source_page_id: "page-back", source_key: "back-key" }],
  };
}

function makeJob(
  status: KnowledgeJobStatus,
  itemStatuses: KnowledgeJobStatus[],
  sessionId: string | null = "session-old",
): KnowledgeJobDetail {
  return {
    job: {
      job_id: "job-a",
      workspace_id: "ws-1",
      status,
      total_items: itemStatuses.length,
      finished_items: itemStatuses.filter((item) => item === "done").length,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
    items: itemStatuses.map((itemStatus, index) => ({
      item_id: `item-${index}`,
      job_id: "job-a",
      source_id: index === 0 ? "done-source" : "pending-source",
      source_revision: index + 1,
      source_hash: `sha256:${index}`,
      status: itemStatus,
      attempt_count: 1,
      error_code: itemStatus === "failed" ? "corrupt_pdf" : null,
      error_message: itemStatus === "failed" ? "broken PDF" : null,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    })),
    attempts: sessionId ? [{
      attempt_id: "attempt-old",
      job_id: "job-a",
      attempt_number: 1,
      status,
      session_id: sessionId,
      run_id: "run-old",
      created_at: "2026-12-01T00:00:00Z",
    }] : [],
  };
}

function processResponse(
  detail: KnowledgeJobDetail,
  sessionId: string | null,
  empty = false,
): KnowledgeProcessResponse {
  return {
    job: detail,
    attempt: sessionId ? detail.attempts[0] ?? null : null,
    session: sessionId ? {
      session_id: sessionId,
      title: "Wiki processing",
      api_path: `/product/sessions/${sessionId}`,
    } : null,
    message_id: sessionId ? "message-a" : null,
    manifest: empty ? [] : detail.items.filter((item) => item.status !== "done").map((item) => ({
      source_id: item.source_id,
      source_revision: item.source_revision,
      source_sha256: item.source_hash,
    })),
    manifest_sha256: "sha256:manifest",
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  for (const method of Object.values(mockClient)) method.mockReset();
  mockClient.getKnowledgeDashboard.mockImplementation((workspaceId: string) =>
    Promise.resolve(makeDashboard({ workspace_id: workspaceId, settings: {
      workspace_id: workspaceId,
      auto_enabled: false,
      interval_seconds: 300,
      last_scan_at: null,
    } })),
  );
  mockClient.linkKnowledgeSource.mockImplementation(() => Promise.resolve(makeSource("linked")));
  mockClient.importKnowledgeSource.mockImplementation((workspaceId: string, content: Blob, query: { filename: string }) =>
    Promise.resolve(makeSource(query.filename, { byte_size: content.size })),
  );
  mockClient.replaceKnowledgeSourceContent.mockImplementation(() => Promise.resolve(makeSource("replaced")));
  mockClient.updateKnowledgeSource.mockImplementation(() => Promise.resolve(makeSource("updated")));
  mockClient.deleteKnowledgeSource.mockImplementation((workspaceId: string, sourceId: string) =>
    Promise.resolve({ source_id: sourceId, deleted: true, workspace_file_preserved: true }),
  );
  mockClient.getKnowledgeSource.mockImplementation((workspaceId: string, sourceId: string) =>
    Promise.resolve({ source: makeSource(sourceId), extraction: null }),
  );
  mockClient.downloadKnowledgeSource.mockImplementation(() => Promise.resolve(new Blob(["raw"])));
  mockClient.getKnowledgePage.mockImplementation(() => Promise.resolve(makePageDetail()));
  mockClient.moveKnowledgePage.mockImplementation((workspaceId: string, pageId: string, request: { path: string }) =>
    Promise.resolve(makePageDetail({ page_id: pageId, path: request.path, revision: 4 })),
  );
  mockClient.searchKnowledge.mockImplementation(() => Promise.resolve({ hits: [], limit: 50 }));
  mockClient.processKnowledge.mockImplementation(() => Promise.resolve(processResponse(makeJob("done", [], null), null, true)));
  mockClient.resumeKnowledgeJob.mockImplementation(() => Promise.resolve(processResponse(makeJob("queued", ["interrupted"], "session-resumed"), "session-resumed")));
  mockClient.setKnowledgeSettings.mockImplementation((workspaceId: string, request: { auto_enabled: boolean; interval_seconds: number }) =>
    Promise.resolve({
      workspace_id: workspaceId,
      auto_enabled: request.auto_enabled,
      interval_seconds: request.interval_seconds,
      last_scan_at: null,
    } satisfies KnowledgeAutoSettings),
  );
  mockClient.getKnowledgeWatchDirectories.mockResolvedValue({ paths: [] });
  mockClient.setKnowledgeWatchDirectories.mockImplementation((workspaceId: string, request: { paths: string[] }) =>
    Promise.resolve({ paths: [...new Set(request.paths)].sort() }),
  );
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  vi.useRealTimers();
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function render(props: {
  workspaceId?: string;
  onOpenSession?: (sessionId: string) => void;
  onOpenWikiPage?: (pageId: string) => void;
} = {}) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <KnowledgeSettings {...props} workspaceId={props.workspaceId ?? "ws-1"} />
      </CopyProvider>,
    );
  });
}

function button(text: string, exact = true): HTMLButtonElement {
  const match = [...container.querySelectorAll("button")].find((candidate) => {
    const value = candidate.textContent?.replace(/\s+/g, " ").trim();
    return exact ? value === text : value?.includes(text);
  });
  if (!match) throw new Error(`Button not found: ${text}. Available: ${[...container.querySelectorAll("button")].map((item) => item.textContent).join(" | ")}`);
  return match;
}

function control(labelText: string): HTMLInputElement {
  const label = [...container.querySelectorAll("label")].find((candidate) => candidate.textContent?.includes(labelText));
  if (!label?.htmlFor) throw new Error(`Label not found: ${labelText}`);
  const element = document.getElementById(label.htmlFor);
  if (!(element instanceof HTMLInputElement)) throw new Error(`Input not found: ${labelText}`);
  return element;
}

function textareaControl(labelText: string): HTMLTextAreaElement {
  const label = [...container.querySelectorAll("label")].find((candidate) => candidate.textContent?.includes(labelText));
  if (!label?.htmlFor) throw new Error(`Label not found: ${labelText}`);
  const element = document.getElementById(label.htmlFor);
  if (!(element instanceof HTMLTextAreaElement)) throw new Error(`Textarea not found: ${labelText}`);
  return element;
}

async function textareaValue(input: HTMLTextAreaElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function inputValue(input: HTMLInputElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function submit(element: HTMLElement) {
  const form = element.closest("form");
  if (!form) throw new Error("No containing form");
  await act(async () => {
    form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  });
}

describe("KnowledgeSettings", () => {
  it("groups sources, links a relative path, and sends every actual File as bytes", async () => {
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({
      groups: [
        {
          group: { workspace_id: "ws-1", group_name: "zeta", display_name: "Zeta", created_at: "", updated_at: "" },
          sources: [makeSource("source-z", { group_name: "zeta" })],
        },
        {
          group: { workspace_id: "ws-1", group_name: "alpha", display_name: "Alpha", created_at: "", updated_at: "" },
          sources: [makeSource("source-a", { group_name: "alpha" })],
        },
      ],
    }));
    await render();
    expect(container.textContent).toContain("Alpha");
    expect(container.textContent).toContain("Zeta");

    const path = container.querySelector<HTMLInputElement>("input[placeholder='docs/guide.md']")!;
    await inputValue(path, "docs/new.md");
    await submit(path);
    expect(mockClient.linkKnowledgeSource).toHaveBeenCalledWith("ws-1", {
      path: "docs/new.md",
      group_name: "alpha",
    }, expect.objectContaining({ signal: expect.any(AbortSignal) }));

    const first = new File([new Uint8Array([0, 1, 2, 255])], "one.md", { type: "text/markdown" });
    const second = new File(["name,value\na,1\n"], "two.csv", { type: "text/csv" });
    mockClient.importKnowledgeSource
      .mockImplementationOnce(() => Promise.resolve(makeSource("one")))
      .mockRejectedValueOnce(Object.assign(new Error("malformed CSV"), { code: "malformed_structured_text" }));
    const fileInput = container.querySelector<HTMLInputElement>("input[type=file][multiple]")!;
    Object.defineProperty(fileInput, "files", { configurable: true, value: [first, second] });
    await act(async () => {
      fileInput.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(mockClient.importKnowledgeSource).toHaveBeenCalledTimes(2);
    expect(mockClient.importKnowledgeSource.mock.calls[0][1]).toBe(first);
    expect(mockClient.importKnowledgeSource.mock.calls[1][1]).toBe(second);
    expect(mockClient.importKnowledgeSource.mock.calls[0][2]).toEqual({ filename: "one.md", group_name: "alpha" });
    expect(new Uint8Array(await (mockClient.importKnowledgeSource.mock.calls[0][1] as Blob).arrayBuffer())).toEqual(new Uint8Array([0, 1, 2, 255]));
    expect(container.textContent).toContain("成功 1");
    expect(container.textContent).toContain("two.csv：malformed_structured_text: malformed CSV");
  });

  it("shows corrupt, no-text and encrypted PDF codes and extraction diagnostics", async () => {
    const corrupt = makeSource("corrupt", { format: "pdf", error_code: "corrupt_pdf", error_message: "broken xref" });
    const empty = makeSource("empty", { format: "pdf", error_code: "no_extractable_text", error_message: "image only" });
    const encrypted = makeSource("encrypted", { format: "pdf", error_code: "encrypted_pdf", error_message: "password required" });
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({
      groups: [{ group: { workspace_id: "ws-1", group_name: "docs", display_name: "Docs", created_at: "", updated_at: "" }, sources: [corrupt, empty, encrypted] }],
    }));
    mockClient.getKnowledgeSource.mockResolvedValue({
      source: encrypted,
      extraction: {
        source_id: "encrypted",
        source_hash: "sha256:encrypted",
        source_revision: 2,
        text: null,
        status: "error",
        parser: "pdf-extract",
        error_code: "encrypted_pdf",
        error_message: "password required",
        truncation: { max_output_bytes: 1024, omitted_bytes: 12, omitted_chars: 9 },
        updated_at: "2026-12-01T00:00:00Z",
      },
    });
    await render();
    for (const code of ["corrupt_pdf", "no_extractable_text", "encrypted_pdf"]) {
      expect(container.textContent).toContain(code);
    }
    expect(container.textContent).toContain("broken xref");
    const row = [...container.querySelectorAll("li")].find((item) => item.textContent?.includes("password required"))!;
    await act(async () => {
      [...row.querySelectorAll("button")].find((item) => item.textContent === "来源详情")!.click();
    });
    expect(container.textContent).toContain("pdf-extract");
    expect(container.textContent).toContain("省略 12 字节 / 9 字符");
    expect(container.textContent).toContain("已加密");
  });

  it("processes dirty sources, opens real sessions, resumes incomplete jobs and keeps done items", async () => {
    const failed = makeJob("failed", ["done", "interrupted"]);
    const done = { ...makeJob("done", ["done"], "session-done"), job: { ...makeJob("done", ["done"]).job, job_id: "job-done" } };
    const running = makeJob("running", ["done", "running"], "session-new");
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({
      groups: [{ group: { workspace_id: "ws-1", group_name: "docs", display_name: "Docs", created_at: "", updated_at: "" }, sources: [makeSource("source-a")] }],
      jobs: [failed, done],
    }));
    mockClient.processKnowledge.mockResolvedValue(processResponse(running, "session-new"));
    mockClient.resumeKnowledgeJob.mockResolvedValue(processResponse(running, "session-resumed"));
    const onOpenSession = vi.fn();
    await render({ onOpenSession });

    await act(async () => button("处理待加工来源 (1)").click());
    expect(mockClient.processKnowledge).toHaveBeenCalledWith("ws-1", { source_ids: [] }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    await act(async () => button("打开实际产品会话").click());
    expect(onOpenSession).toHaveBeenCalledWith("session-new");

    expect(container.textContent).toContain("done-source");
    expect(container.textContent).toContain("pending-source");
    expect(container.querySelectorAll("button")).toSatisfy((buttons: NodeListOf<HTMLButtonElement>) =>
      [...buttons].filter((item) => item.textContent?.includes("恢复未完成项")).length === 1,
    );
    await act(async () => button("恢复未完成项（保留完成项）").click());
    expect(mockClient.resumeKnowledgeJob).toHaveBeenCalledWith("ws-1", "job-a", expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(container.textContent).toContain("已完成项保留且不会重放");
  });

  it("reports a durable no-op without opening or inventing a session", async () => {
    const onOpenSession = vi.fn();
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard());
    mockClient.processKnowledge.mockResolvedValue(processResponse(makeJob("done", [], null), null, true));
    await render({ onOpenSession });
    await act(async () => button("处理待加工来源 (0)").click());
    expect(container.textContent).toContain("没有待处理变更");
    expect(container.textContent).toContain("未创建产品会话");
    expect(container.textContent).toContain("空批次");
    expect(onOpenSession).not.toHaveBeenCalled();
    expect([...container.querySelectorAll("button")].some((item) => item.textContent === "打开实际产品会话")).toBe(false);
  });

  it("moves a logical path without replacing stable identity or links", async () => {
    const page = makePage();
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({
      pages: [descriptor(page)],
      navigation: [{ name: "Guides", entries: [{
        page_id: page.page_id,
        key: page.key,
        title: page.title,
        summary: page.summary,
        path: page.path,
        tags: page.tags,
        section: page.section,
      }] }],
    }));
    mockClient.getKnowledgePage.mockResolvedValue(makePageDetail());
    mockClient.moveKnowledgePage.mockResolvedValue({
      ...makePageDetail({ path: "reference/new.md", revision: 4 }),
      page: { ...makePage({ path: "reference/new.md", revision: 4 }), page_id: "page-stable", key: "stable-key" },
    });
    const onOpenWikiPage = vi.fn();
    await render({ onOpenWikiPage });
    await act(async () => button("Stable page").click());
    expect(onOpenWikiPage).toHaveBeenCalledWith("page-stable");
    expect(mockClient.getKnowledgePage).toHaveBeenCalledWith("ws-1", "page-stable", expect.objectContaining({ signal: expect.any(AbortSignal) }));
    await inputValue(control("编辑逻辑路径"), "reference/new.md");
    await act(async () => button("移动逻辑路径").click());
    expect(mockClient.moveKnowledgePage).toHaveBeenCalledWith("ws-1", "page-stable", { path: "reference/new.md" }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(container.querySelector("[data-testid='knowledge-page-id']")?.textContent).toBe("page-stable");
    expect(container.textContent).toContain("stable-key");
    expect(container.textContent).toContain("target-key");
    expect(container.textContent).toContain("back-key");
    expect(container.textContent).toContain("出链和反向链接保持不变");
  });

  it("uses tag chips, semantic navigation and full-text search at the client boundary", async () => {
    const alpha = makePage();
    const beta = makePage({ page_id: "page-beta", key: "beta-key", title: "Beta page", path: "other/beta.md", tags: ["beta"] });
    const navigation = [{ name: "Guides", entries: [alpha, beta].map((page) => ({
      page_id: page.page_id,
      key: page.key,
      title: page.title,
      summary: page.summary,
      path: page.path,
      tags: page.tags,
      section: page.section,
    })) }];
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({ pages: [descriptor(alpha), descriptor(beta)], navigation }));
    mockClient.searchKnowledge.mockResolvedValue({
      hits: [{ page: descriptor(alpha), snippet: "matched needle in body" }],
      limit: 50,
    });
    await render();
    expect(container.textContent).toContain("Guides");
    await act(async () => button("alpha").click());
    expect(mockClient.searchKnowledge).toHaveBeenLastCalledWith("ws-1", { tags_all: ["alpha"], limit: 50 }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    await inputValue(control("全文搜索"), "needle");
    await act(async () => button("搜索", true).click());
    expect(mockClient.searchKnowledge).toHaveBeenLastCalledWith("ws-1", { q: "needle", tags_all: ["alpha"], limit: 50 }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(container.textContent).toContain("matched needle in body");
    expect(container.textContent).toContain("搜索命中 1 项");
  });

  it("saves auto settings and refuses invalid intervals before the API", async () => {
    await render();
    const toggle = control("启用自动扫描");
    await act(async () => toggle.click());
    expect(mockClient.setKnowledgeSettings).toHaveBeenCalledWith("ws-1", { auto_enabled: true, interval_seconds: 300 }, expect.objectContaining({ signal: expect.any(AbortSignal) }));

    const interval = control("扫描间隔（秒）");
    await inputValue(interval, "14");
    expect(interval.getAttribute("aria-invalid")).toBe("true");
    expect(toggle.disabled).toBe(true);
    expect(button("保存自动设置").disabled).toBe(true);
    expect(mockClient.setKnowledgeSettings).toHaveBeenCalledTimes(1);

    await inputValue(interval, "60");
    await act(async () => button("保存自动设置").click());
    expect(mockClient.setKnowledgeSettings).toHaveBeenLastCalledWith("ws-1", { auto_enabled: true, interval_seconds: 60 }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
  });

  it("loads, validates, and saves explicit watch directories with honest pending and empty states", async () => {
    await render();
    const textarea = textareaControl("工作区相对目录");
    expect(textarea.value).toBe("");
    expect(container.textContent).toContain("服务器当前配置为空：自动发现已停用");
    expect(container.textContent).toContain("不会隐式扫描整个工作区");

    await textareaValue(textarea, "docs, references/guide\ndocs");
    let resolveSave!: (value: { paths: string[] }) => void;
    mockClient.setKnowledgeWatchDirectories.mockImplementationOnce(() => new Promise<{ paths: string[] }>((resolve) => {
      resolveSave = resolve;
    }));
    await act(async () => button("保存自动发现目录").click());
    expect(mockClient.setKnowledgeWatchDirectories).toHaveBeenCalledWith("ws-1", {
      paths: ["docs", "references/guide"],
    }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(textarea.disabled).toBe(true);
    expect(button("正在保存目录…").disabled).toBe(true);
    await act(async () => {
      resolveSave({ paths: ["docs", "references/guide"] });
      await Promise.resolve();
    });
    expect(textarea.value).toBe("docs\nreferences/guide");
    expect(container.textContent).toContain("已保存 2 个自动发现目录");

    await textareaValue(textarea, "../outside\n/absolute");
    expect(textarea.getAttribute("aria-invalid")).toBe("true");
    expect(button("保存自动发现目录").disabled).toBe(true);
    expect(container.textContent).toContain("目录无效");
    expect(mockClient.setKnowledgeWatchDirectories).toHaveBeenCalledTimes(1);

    await textareaValue(textarea, "docs");
    mockClient.setKnowledgeWatchDirectories.mockRejectedValueOnce(
      Object.assign(new Error("read-only store"), { code: "wiki_storage_failure" }),
    );
    await act(async () => button("保存自动发现目录").click());
    expect(container.textContent).toContain("自动发现目录保存失败：wiki_storage_failure: read-only store");
    expect(textarea.value).toBe("docs");

    await textareaValue(textarea, "");
    await act(async () => button("保存自动发现目录").click());
    expect(mockClient.setKnowledgeWatchDirectories).toHaveBeenLastCalledWith("ws-1", { paths: [] }, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(container.textContent).toContain("自动发现目录已保存为空；不会扫描整个工作区");
  });

  it("keeps watch directories unavailable after a load failure until an explicit retry succeeds", async () => {
    mockClient.getKnowledgeWatchDirectories.mockRejectedValueOnce(
      Object.assign(new Error("settings unavailable"), { code: "wiki_storage_failure" }),
    );
    await render();
    const textarea = textareaControl("工作区相对目录");
    expect(textarea.disabled).toBe(true);
    expect(button("保存自动发现目录").disabled).toBe(true);
    expect(container.textContent).toContain("自动发现目录加载失败：wiki_storage_failure: settings unavailable");
    expect(mockClient.setKnowledgeWatchDirectories).not.toHaveBeenCalled();

    mockClient.getKnowledgeWatchDirectories.mockResolvedValueOnce({ paths: ["docs"] });
    await act(async () => button("重试加载目录").click());
    expect(textarea.disabled).toBe(false);
    expect(textarea.value).toBe("docs");
    expect(container.textContent).toContain("服务器当前保存 1 个目录");
  });

  it("updates source metadata, replaces managed bytes, and requires delete confirmation", async () => {
    const original = makeSource("source-a");
    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({
      groups: [{ group: { workspace_id: "ws-1", group_name: "docs", display_name: "Docs", created_at: "", updated_at: "" }, sources: [original] }],
    }));
    mockClient.getKnowledgeSource.mockResolvedValue({ source: original, extraction: null });
    mockClient.replaceKnowledgeSourceContent.mockResolvedValue(makeSource("source-a", {
      current_revision: 3,
      current_hash: "sha256:new",
    }));
    mockClient.deleteKnowledgeSource.mockResolvedValue({ source_id: "source-a", deleted: true, workspace_file_preserved: false });
    await render();

    await act(async () => button("编辑分组/名称/路径").click());
    await inputValue(control("分组"), "research");
    await inputValue(control("来源显示名称"), "Renamed source");
    await inputValue(control("逻辑/工作区相对路径"), "docs/renamed.md");
    await act(async () => button("保存来源修改").click());
    expect(mockClient.updateKnowledgeSource).toHaveBeenCalledWith("ws-1", "source-a", {
      group_name: "research",
      display_name: "Renamed source",
      path: "docs/renamed.md",
    }, expect.objectContaining({ signal: expect.any(AbortSignal) }));

    const replacement = new File(["replacement bytes"], "replacement.md");
    const replaceInput = control("以本地文件替换来源内容");
    Object.defineProperty(replaceInput, "files", { configurable: true, value: [replacement] });
    await act(async () => replaceInput.dispatchEvent(new Event("change", { bubbles: true })));
    expect(mockClient.replaceKnowledgeSourceContent).toHaveBeenCalledWith("ws-1", "source-a", replacement, expect.objectContaining({ signal: expect.any(AbortSignal) }));
    expect(container.textContent).toContain("新修订等待加工");

    await act(async () => button("删除").click());
    expect(mockClient.deleteKnowledgeSource).not.toHaveBeenCalled();
    await act(async () => button("确认删除").click());
    expect(mockClient.deleteKnowledgeSource).toHaveBeenCalledWith("ws-1", "source-a", expect.objectContaining({ signal: expect.any(AbortSignal) }));
  });

  it("polls an active batch and stops after the API reports a terminal state", async () => {
    vi.useFakeTimers();
    mockClient.getKnowledgeDashboard
      .mockResolvedValueOnce(makeDashboard({ jobs: [makeJob("running", ["running"])] }))
      .mockResolvedValue(makeDashboard({ jobs: [makeJob("done", ["done"])] }));
    await render();
    expect(mockClient.getKnowledgeDashboard).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2_000);
    });
    expect(mockClient.getKnowledgeDashboard).toHaveBeenCalledTimes(2);
    expect(container.textContent).toContain("不轮询");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(10_000);
    });
    expect(mockClient.getKnowledgeDashboard).toHaveBeenCalledTimes(2);
  });

  it("aborts and ignores a stale workspace dashboard response", async () => {
    let resolveFirst!: (value: KnowledgeDashboard) => void;
    const first = new Promise<KnowledgeDashboard>((resolve) => { resolveFirst = resolve; });
    mockClient.getKnowledgeDashboard.mockImplementation((workspaceId: string) => workspaceId === "ws-1"
      ? first
      : Promise.resolve(makeDashboard({
          workspace_id: "ws-2",
          settings: { workspace_id: "ws-2", auto_enabled: false, interval_seconds: 300 },
          groups: [{ group: { workspace_id: "ws-2", group_name: "second", display_name: "Workspace two", created_at: "", updated_at: "" }, sources: [] }],
        })),
    );
    await render({ workspaceId: "ws-1" });
    const firstSignal = mockClient.getKnowledgeDashboard.mock.calls[0][1].signal as AbortSignal;
    await render({ workspaceId: "ws-2" });
    expect(firstSignal.aborted).toBe(true);
    expect(container.textContent).toContain("Workspace two");
    await act(async () => {
      resolveFirst(makeDashboard({
        workspace_id: "ws-1",
        groups: [{ group: { workspace_id: "ws-1", group_name: "first", display_name: "Workspace one stale", created_at: "", updated_at: "" }, sources: [] }],
      }));
      await first;
    });
    expect(container.textContent).not.toContain("Workspace one stale");
    expect(container.textContent).toContain("Workspace two");
  });

  it("keeps load, partial, and mutation failures visible without fake success", async () => {
    const failure = Object.assign(new Error("database unavailable"), { code: "wiki_storage_failure" });
    mockClient.getKnowledgeDashboard.mockRejectedValueOnce(failure);
    await render();
    expect(container.textContent).toContain("wiki_storage_failure: database unavailable");
    expect(container.textContent).toContain("来源不可用");

    mockClient.getKnowledgeDashboard.mockResolvedValue(makeDashboard({ partial: true }));
    await act(async () => button("刷新").click());
    expect(container.textContent).toContain("有界部分数据");
    mockClient.processKnowledge.mockRejectedValue(Object.assign(new Error("provider unavailable"), { code: "launch_failed" }));
    await act(async () => button("处理待加工来源 (0)").click());
    expect(container.textContent).toContain("launch_failed: provider unavailable");
    expect(container.textContent).not.toContain("已创建真实的产品会话");
  });
});
