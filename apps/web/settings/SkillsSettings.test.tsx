// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createWorkbenchApiClient } from "../product/product-client";
import { SkillsSettings } from "./SkillsSettings";
import type {
  SkillBundle,
  SkillDetail,
  SkillDraftView,
  SkillRunSnapshot,
  SkillScope,
  SkillSnapshotSummary,
  SkillSummary,
  SkillView,
  SkillsWorkbenchClient,
  SkillWriteRequest,
} from "./skills-settings-model";

vi.mock("../product/product-client", () => ({
  createWorkbenchApiClient: vi.fn(),
}));

(globalThis as typeof globalThis & { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeSummary(scope: SkillScope, name: string, overrides: Partial<SkillSummary> = {}): SkillSummary {
  return {
    skill_ref: `${scope}:${name}`,
    name,
    description: `${name} description`,
    version: "1.0.0",
    title: name,
    trust: scope === "workspace" ? "workspace" : "operator",
    source_path: `${scope}:${name}/SKILL.md`,
    content_hash: `hash-${scope}-${name}`,
    tags: ["testing"],
    references: [],
    eligible: true,
    ineligibility_codes: [],
    ...overrides,
  };
}

function makeSkill(scope: SkillScope, name: string, overrides: Partial<SkillView> = {}): SkillView {
  return {
    skill_ref: `${scope}:${name}`,
    summary: makeSummary(scope, name),
    resources: [],
    enabled: true,
    ...overrides,
  };
}

function makeDetail(
  scope: SkillScope,
  name: string,
  body = `Current ${name} body`,
  overrides: Partial<SkillDetail> = {},
): SkillDetail {
  return {
    skill: makeSkill(scope, name),
    body,
    resources: [],
    ...overrides,
  };
}

function makeDraft(overrides: Partial<SkillDraftView> = {}): SkillDraftView {
  return {
    id: "draft-1",
    workspace_id: "workspace-1",
    session_id: "session-1",
    name: "distilled-review",
    description: "Draft review method",
    version: "0.1.0",
    title: "Distilled review",
    tags: ["review"],
    references: ["references/checklist.md"],
    body: "Draft body",
    resources: [
      {
        path: "references/checklist.md",
        content: "Draft checklist",
        media_type: "text/markdown",
      },
    ],
    status: "draft",
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function makeSnapshotSummary(overrides: Partial<SkillSnapshotSummary> = {}): SkillSnapshotSummary {
  return {
    run_id: "run-old",
    session_id: "session-1",
    skill_ref: "workspace:review",
    name: "review",
    version: "1.0.0",
    content_hash: "frozen-hash",
    source_label: "workspace:review/SKILL.md",
    binding_reason: "explicit attachment",
    attached_at: "2026-11-01T00:00:00Z",
    loaded_at: "2026-11-01T00:01:00Z",
    load_count: 2,
    body_bytes: 20,
    resource_count: 1,
    ...overrides,
  };
}

function makeSnapshot(overrides: Partial<SkillRunSnapshot> = {}): SkillRunSnapshot {
  return {
    ...makeSnapshotSummary(),
    body: "OLD_FROZEN_BODY",
    resources_json: JSON.stringify([
      {
        skill: "workspace:review",
        binding_reason: "explicit attachment",
        path: "references/frozen.md",
        content: "OLD_FROZEN_RESOURCE",
        content_hash: "frozen-resource-hash",
      },
    ]),
    ...overrides,
  };
}

function detailFromRequest(request: SkillWriteRequest): SkillDetail {
  return makeDetail(request.scope, request.name, request.body, {
    skill: makeSkill(request.scope, request.name, {
      summary: makeSummary(request.scope, request.name, {
        description: request.description,
        title: request.title || request.name,
        version: request.version || "0.0.0",
        tags: request.tags,
        references: request.references,
      }),
      resources: request.resources.map((resource) => ({
        path: resource.path,
        byte_length: resource.content.length,
        content_hash: `hash-${resource.path}`,
        media_type: resource.media_type,
      })),
    }),
    resources: request.resources.map((resource) => ({
      ...resource,
      content_hash: `hash-${resource.path}`,
    })),
  });
}

function makeClient(overrides: Partial<SkillsWorkbenchClient> = {}): SkillsWorkbenchClient {
  return {
    listSkills: vi.fn(async () => ({ workspace_id: "workspace-1", skills: [] })),
    getSkill: vi.fn(async (_workspaceId: string, scope: SkillScope, name: string) =>
      makeDetail(scope, name),
    ),
    createSkill: vi.fn(async (_workspaceId: string, request: SkillWriteRequest) =>
      detailFromRequest(request),
    ),
    importSkill: vi.fn(async (_workspaceId: string, request: SkillWriteRequest) =>
      detailFromRequest(request),
    ),
    updateSkill: vi.fn(async (_workspaceId: string, _scope: SkillScope, _name: string, request: SkillWriteRequest) =>
      detailFromRequest(request),
    ),
    setSkillEnabled: vi.fn(async (_workspaceId: string, scope: SkillScope, name: string, request: { enabled: boolean }) =>
      makeSkill(scope, name, {
        enabled: request.enabled,
        summary: makeSummary(scope, name, {
          eligible: request.enabled,
          ineligibility_codes: request.enabled ? [] : ["disabled"],
        }),
      }),
    ),
    listSkillDrafts: vi.fn(async () => ({ drafts: [] })),
    createSkillDraft: vi.fn(async (_sessionId: string, request: SkillBundle) =>
      makeDraft({ ...request, title: request.title, version: request.version }),
    ),
    updateSkillDraft: vi.fn(async (draftId: string, request: SkillBundle) =>
      makeDraft({ ...request, id: draftId, title: request.title, version: request.version }),
    ),
    saveSkillDraft: vi.fn(async (draftId: string, request: { scope: SkillScope }) => {
      const draft = makeDraft({ id: draftId, status: "saved" });
      return {
        draft,
        skill: makeDetail(request.scope, draft.name, draft.body, {
          skill: makeSkill(request.scope, draft.name, {
            summary: makeSummary(request.scope, draft.name, {
              title: draft.title,
              description: draft.description,
            }),
          }),
          resources: draft.resources.map((resource) => ({
            ...resource,
            content_hash: "saved-resource-hash",
          })),
        }),
      };
    }),
    listSkillSnapshots: vi.fn(async (sessionId: string) => ({
      session_id: sessionId,
      snapshots: [],
      total: 0,
      truncated: false,
    })),
    getSkillSnapshot: vi.fn(async () => makeSnapshot()),
    ...overrides,
  };
}

let container: HTMLDivElement;
let root: Root;
let client: SkillsWorkbenchClient;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  client = makeClient();
  vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

async function flush(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function render(props?: { sessionId?: string; onOpenSession?: (sessionId: string) => void }): Promise<void> {
  await act(async () => {
    root.render(
      <CopyProvider>
        <SkillsSettings workspaceId="workspace-1" {...props} />
      </CopyProvider>,
    );
    await Promise.resolve();
  });
  await flush();
}

function button(text: string, exact = false): HTMLButtonElement {
  const found = Array.from(container.querySelectorAll("button")).find((candidate) => {
    const content = candidate.textContent?.replace(/\s+/gu, " ").trim() ?? "";
    return exact ? content === text : content.includes(text);
  });
  if (!(found instanceof HTMLButtonElement)) {
    throw new Error(`Button not found: ${text}. Available: ${Array.from(container.querySelectorAll("button")).map((item) => item.textContent).join(" | ")}`);
  }
  return found;
}

async function click(target: HTMLElement): Promise<void> {
  await act(async () => {
    target.click();
    await Promise.resolve();
  });
  await flush();
}

function field(labelText: string): HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement {
  const label = Array.from(container.querySelectorAll("label")).find((candidate) =>
    candidate.textContent?.replace(/\s+/gu, " ").trim().startsWith(labelText),
  );
  const control = label?.querySelector("input, textarea, select");
  if (!(control instanceof HTMLInputElement || control instanceof HTMLTextAreaElement || control instanceof HTMLSelectElement)) {
    throw new Error(`Field not found: ${labelText}`);
  }
  return control;
}

async function fill(labelText: string, value: string): Promise<void> {
  const control = field(labelText);
  if (control instanceof HTMLSelectElement) {
    throw new Error("Use choose() for select fields");
  }
  const prototype = control instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  await act(async () => {
    Object.getOwnPropertyDescriptor(prototype, "value")?.set?.call(control, value);
    control.dispatchEvent(new Event("input", { bubbles: true }));
    control.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function submit(text: string): Promise<void> {
  await click(button(text, true));
}

describe("SkillsSettings", () => {
  it("lists each scope and loads the selected body and resources", async () => {
    const workspace = makeSkill("workspace", "review");
    const global = makeSkill("global", "release");
    client = makeClient({
      listSkills: vi.fn(async () => ({ workspace_id: "workspace-1", skills: [workspace, global] })),
      getSkill: vi.fn(async () =>
        makeDetail("workspace", "review", "SELECTED_REVIEW_BODY", {
          resources: [{ path: "references/checklist.md", content: "SELECTED_RESOURCE", content_hash: "resource-hash" }],
        }),
      ),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render();

    expect(container.querySelector('[aria-label="工作区 Skills 列表"]')?.textContent).toContain("workspace:review");
    expect(container.querySelector('[aria-label="工作区 Skills 列表"]')?.textContent).not.toContain("global:release");
    expect(client.getSkill).not.toHaveBeenCalled();

    await click(button("全局", true));
    expect(container.querySelector('[aria-label="全局 Skills 列表"]')?.textContent).toContain("global:release");
    await click(button("工作区", true));
    const row = container.querySelector(".skills-settings-skill-row")!;
    await click(row.querySelector<HTMLButtonElement>(".skills-settings-skill-select")!);

    expect(client.getSkill).toHaveBeenCalledWith("workspace-1", "workspace", "review", expect.any(Object));
    expect(container.textContent).toContain("SELECTED_REVIEW_BODY");
    expect(container.textContent).toContain("SELECTED_RESOURCE");
  });

  it("creates a Skill with metadata and a templated UTF-8 resource", async () => {
    await render();
    await click(button("新建 Skill", true));
    await fill("名称", "safe-review");
    await fill("描述", "Review with explicit evidence");
    await fill("SKILL.md 正文", "# Steps\nInspect the diff.");
    await fill("引用逻辑路径（每行一条）", "references/reference.md");
    await click(button("从模板添加资源", true));
    await fill("UTF-8 内容", "Exact resource text");
    await submit("创建 Skill");

    expect(client.createSkill).toHaveBeenCalledWith("workspace-1", expect.objectContaining({
      scope: "workspace",
      name: "safe-review",
      description: "Review with explicit evidence",
      body: "# Steps\nInspect the diff.",
      overwrite: false,
      references: ["references/reference.md"],
      resources: [expect.objectContaining({
        path: "references/reference.md",
        content: "Exact resource text",
        media_type: "text/markdown",
      })],
    }));
    expect(container.querySelector('[role="dialog"]')).toBeNull();
    expect(container.textContent).toContain("workspace:safe-review");
    expect(container.textContent).toContain("可用于后续挂载");
  });

  it("imports the generated bundle shape and strips only its envelope metadata", async () => {
    const generatedBundle = {
      format: "rove-skill-bundle-v1",
      name: "evidence-research",
      description: "Trace every research conclusion to local Wiki evidence.",
      version: "1.0.0",
      body: "IMPORTED_BODY",
      resources: [{
        path: "references/evidence-checklist.md",
        content: "IMPORTED_RESOURCE",
        media_type: "text/markdown",
      }],
    };
    await render();
    await click(button("导入包或 SKILL.md", true));
    await fill("Bundle JSON 或 SKILL.md 原文", JSON.stringify(generatedBundle));
    await submit("导入 Skill");

    expect(client.importSkill).toHaveBeenCalledWith("workspace-1", expect.objectContaining({
      name: generatedBundle.name,
      description: generatedBundle.description,
      version: generatedBundle.version,
      body: generatedBundle.body,
      resources: generatedBundle.resources,
      tags: [],
      references: [],
      scope: "workspace",
      overwrite: false,
    }));
    const request = vi.mocked(client.importSkill).mock.calls[0]?.[1];
    expect(request).not.toHaveProperty("format");
    expect(container.textContent).toContain("IMPORTED_BODY");
    expect(container.textContent).toContain("IMPORTED_RESOURCE");
  });

  it("edits an existing Skill and durably enables it with a pending state", async () => {
    let resolveEnable!: (skill: SkillView) => void;
    client = makeClient({
      listSkills: vi.fn(async () => ({
        workspace_id: "workspace-1",
        skills: [makeSkill("workspace", "review", {
          enabled: false,
          summary: makeSummary("workspace", "review", { eligible: false, ineligibility_codes: ["disabled"] }),
        })],
      })),
      getSkill: vi.fn(async () => makeDetail("workspace", "review", "Before edit")),
      updateSkill: vi.fn(async (_workspaceId: string, _scope: SkillScope, _name: string, request: SkillWriteRequest) => {
        const detail = detailFromRequest(request);
        return {
          ...detail,
          skill: makeSkill(request.scope, request.name, {
            enabled: false,
            summary: makeSummary(request.scope, request.name, {
              eligible: false,
              ineligibility_codes: ["disabled"],
            }),
          }),
        };
      }),
      setSkillEnabled: vi.fn(() => new Promise<SkillView>((resolve) => { resolveEnable = resolve; })),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render();
    await click(container.querySelector<HTMLButtonElement>(".skills-settings-skill-select")!);
    await click(button("编辑 Skill", true));
    await fill("SKILL.md 正文", "After edit");
    await submit("保存 Skill 更改");

    expect(client.updateSkill).toHaveBeenCalledWith("workspace-1", "workspace", "review", expect.objectContaining({
      name: "review",
      body: "After edit",
      overwrite: true,
    }));
    expect(container.textContent).toContain("After edit");

    await act(async () => {
      button("启用 review", true).click();
      await Promise.resolve();
    });
    expect(button("正在保存启用状态…", true).disabled).toBe(true);
    expect(client.setSkillEnabled).toHaveBeenCalledWith("workspace-1", "workspace", "review", { enabled: true });
    await act(async () => {
      resolveEnable(makeSkill("workspace", "review", { enabled: true }));
      await Promise.resolve();
    });
    await flush();
    expect(container.textContent).toContain("已启用，可在后续轮次按需挂载");
    expect(container.textContent).not.toContain("正在保存启用状态…");
  });

  it("shows explicit Project Trust and ineligibility reasons without implying activation", async () => {
    client = makeClient({
      listSkills: vi.fn(async () => ({
        workspace_id: "workspace-1",
        skills: [makeSkill("workspace", "untrusted", {
          enabled: true,
          blocked_reason: "project_trust_required: grant workspace_instructions for current Skill content",
          summary: makeSummary("workspace", "untrusted", {
            eligible: false,
            ineligibility_codes: ["project_trust_required"],
          }),
        })],
      })),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render();

    const row = container.querySelector(".skills-settings-skill-row")!;
    expect(row.textContent).toContain("需要项目信任");
    expect(row.textContent).toContain("grant workspace_instructions for current Skill content");
    expect(row.textContent).toContain("不可挂载");
    expect(row.textContent).toContain("已启用 · 受阻");
    expect(row.textContent).not.toContain("Active");
    expect(row.textContent).not.toContain("Activated");
  });

  it("edits a session draft and confirms it into the selected library scope", async () => {
    const draft = makeDraft();
    client = makeClient({ listSkillDrafts: vi.fn(async () => ({ drafts: [draft] })) });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render({ sessionId: "session-1" });
    expect(container.textContent).toContain("distilled-review");

    await click(button("编辑草稿", true));
    await fill("描述", "Updated distilled description");
    await fill("SKILL.md 正文", "Updated distilled body");
    await submit("保存草稿");
    expect(client.updateSkillDraft).toHaveBeenCalledWith("draft-1", expect.objectContaining({
      name: "distilled-review",
      description: "Updated distilled description",
      body: "Updated distilled body",
      resources: [expect.objectContaining({ path: "references/checklist.md", content: "Draft checklist" })],
    }));

    await click(button("保存到 Skill 库…", true));
    expect(container.querySelector('[role="dialog"]')?.textContent).toContain("不会把它挂载到当前运行");
    await submit("确认保存到 Skill 库");
    expect(client.saveSkillDraft).toHaveBeenCalledWith("draft-1", {
      scope: "workspace",
      enable: true,
      overwrite: false,
    });
    expect(container.textContent).toContain("可用于后续挂载");
    expect(container.textContent).toContain("未挂载到任何运行");
    expect(container.querySelector('[aria-label="工作区 Skills 列表"]')?.textContent).toContain("workspace:distilled-review");
  });

  it("keeps old frozen body and resources visible and unchanged after a current Skill edit", async () => {
    const summary = makeSnapshotSummary();
    const frozen = makeSnapshot();
    const onOpenSession = vi.fn();
    client = makeClient({
      listSkills: vi.fn(async () => ({ workspace_id: "workspace-1", skills: [makeSkill("workspace", "review")] })),
      getSkill: vi.fn(async () => makeDetail("workspace", "review", "CURRENT_BODY")),
      listSkillSnapshots: vi.fn(async () => ({ session_id: "session-1", snapshots: [summary], total: 1, truncated: false })),
      getSkillSnapshot: vi.fn(async () => frozen),
      updateSkill: vi.fn(async (_workspaceId: string, _scope: SkillScope, _name: string, request: SkillWriteRequest) =>
        detailFromRequest(request),
      ),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render({ sessionId: "session-1", onOpenSession });

    await click(container.querySelector<HTMLButtonElement>(".skills-settings-snapshot-summary")!);
    expect(client.getSkillSnapshot).toHaveBeenCalledWith("session-1", "workspace:review", { runId: "run-old" }, expect.any(Object));
    expect(container.textContent).toContain("已挂载 · 已加载");
    expect(container.textContent).toContain("加载 2 次");
    expect(container.textContent).toContain("OLD_FROZEN_BODY");
    expect(container.textContent).toContain("OLD_FROZEN_RESOURCE");
    expect(container.textContent).toContain("后续对当前 Skill 的任何修改都不会改变此处的正文或资源");
    expect(container.querySelector(".skills-settings-frozen")?.querySelector("button")).toHaveProperty("type", "button");

    await click(container.querySelector<HTMLButtonElement>('[aria-label="工作区 Skills 列表"] .skills-settings-skill-select')!);
    await click(button("编辑 Skill", true));
    await fill("SKILL.md 正文", "NEW_CURRENT_BODY");
    await submit("保存 Skill 更改");

    expect(container.textContent).toContain("NEW_CURRENT_BODY");
    const frozenPanel = container.querySelector(".skills-settings-frozen")!;
    expect(frozenPanel.textContent).toContain("OLD_FROZEN_BODY");
    expect(frozenPanel.textContent).toContain("OLD_FROZEN_RESOURCE");
    expect(frozenPanel.textContent).not.toContain("NEW_CURRENT_BODY");
    expect(Array.from(frozenPanel.querySelectorAll("button")).some((item) => item.textContent?.includes("编辑"))).toBe(false);

    await click(container.querySelector<HTMLButtonElement>('button[aria-label="打开来源会话 session-1"]')!);
    expect(onOpenSession).toHaveBeenCalledWith("session-1");
  });

  it("ignores a stale detail response after selection changes", async () => {
    const requests: Array<{ name: string; resolve: (detail: SkillDetail) => void }> = [];
    client = makeClient({
      listSkills: vi.fn(async () => ({
        workspace_id: "workspace-1",
        skills: [makeSkill("workspace", "first"), makeSkill("workspace", "second")],
      })),
      getSkill: vi.fn((_workspaceId: string, _scope: SkillScope, name: string) =>
        new Promise<SkillDetail>((resolve) => requests.push({ name, resolve })),
      ),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render();
    const rows = container.querySelectorAll(".skills-settings-skill-row");
    await act(async () => { rows[0].querySelector<HTMLButtonElement>(".skills-settings-skill-select")!.click(); });
    await act(async () => { rows[1].querySelector<HTMLButtonElement>(".skills-settings-skill-select")!.click(); });
    await act(async () => { requests[1].resolve(makeDetail("workspace", "second", "SECOND_CURRENT")); });
    await act(async () => { requests[0].resolve(makeDetail("workspace", "first", "FIRST_STALE")); });

    expect(requests.map((request) => request.name)).toEqual(["first", "second"]);
    expect(container.textContent).toContain("SECOND_CURRENT");
    expect(container.textContent).not.toContain("FIRST_STALE");
  });

  it("renders loading then an actionable empty catalog", async () => {
    let resolveList!: (value: { workspace_id: string; skills: SkillView[] }) => void;
    client = makeClient({
      listSkills: vi.fn(() => new Promise<{ workspace_id: string; skills: SkillView[] }>((resolve) => { resolveList = resolve; })),
    });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await act(async () => {
      root.render(
        <CopyProvider>
          <SkillsSettings workspaceId="workspace-1" />
        </CopyProvider>,
      );
    });
    expect(container.textContent).toContain("正在加载已发现的 SKILL.md 元数据");

    await act(async () => { resolveList({ workspace_id: "workspace-1", skills: [] }); });
    await flush();
    expect(container.textContent).toContain("未发现工作区 Skill");
    expect(button("新建 Skill", true)).toBeDefined();
  });

  it("renders catalog errors and retries the durable API", async () => {
    client = makeClient({ listSkills: vi.fn(async () => { throw new Error("Catalog unavailable"); }) });
    vi.mocked(createWorkbenchApiClient).mockReturnValue(client as never);
    await render();
    expect(container.textContent).toContain("Catalog unavailable");

    vi.mocked(client.listSkills).mockResolvedValueOnce({ workspace_id: "workspace-1", skills: [] });
    await click(button("重试", true));
    expect(client.listSkills).toHaveBeenCalledTimes(2);
    expect(container.textContent).toContain("未发现工作区 Skill");
  });
});
