// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { CopyProvider } from "../copy/CopyProvider";
import { MemoryProceduresSettings } from "./MemoryProceduresSettings";
import type { ProductMemoryProcedureDetailResponse } from "./settings-platform-api-types";
import type { SettingsPlatformClient } from "./settings-platform-client";

const detail: ProductMemoryProcedureDetailResponse = {
  slug: "build.fix", status: "candidate", revision: 7, title: "Build safely",
  summary: "Review before use", body: '<script>alert("unsafe")</script>\nRun the checks.',
  mode: "verify", risk_level: "low", evidence: [], contributing_sessions: ["s1", "s2"],
  created_at: "2026-12-04T00:00:00Z", updated_at: "2026-12-04T00:00:00Z",
};
const row = { ...detail, evidence_count: 0, contributing_session_count: 2 };
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}
function clientWith(methods: Partial<SettingsPlatformClient> = {}) {
  return {
    listMemoryProcedures: vi.fn(async () => ({ procedures: [row], total: 1 })),
    getMemoryProcedure: vi.fn(async () => detail),
    promoteMemoryProcedure: vi.fn(async () => ({ path: "procedures/build.fix.md", already_promoted: false, status: "promoted" })),
    retireMemoryProcedure: vi.fn(async () => ({ outcome: "retired", file_withdrawn: true, status: "retired" })),
    ...methods,
  } as unknown as SettingsPlatformClient;
}
let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.clear(); container = document.createElement("div"); document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); });
async function render(client: SettingsPlatformClient, workspaceId = "w1") {
  await act(async () => root.render(<CopyProvider><MemoryProceduresSettings client={client} workspaceId={workspaceId} /></CopyProvider>));
}
function button(text: string) {
  const found = [...container.querySelectorAll("button")].find((node) => node.textContent === text);
  if (!found) throw new Error(`Missing button ${text}: ${container.textContent}`);
  return found;
}
async function review() {
  await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="审阅：Build safely"]')!.click());
}
it("publishes only the reviewed revision, displays hostile body as text, and waits for completion", async () => {
  const pending = deferred<Awaited<ReturnType<SettingsPlatformClient["promoteMemoryProcedure"]>>>();
  const client = clientWith({ promoteMemoryProcedure: vi.fn(() => pending.promise) });
  await render(client); expect(container.querySelector("pre")).toBeNull(); await review();
  expect(container.querySelector("pre")?.textContent).toBe(detail.body);
  expect(container.querySelector("script")).toBeNull();
  await act(async () => { button("启用已审阅技能").click(); button("启用已审阅技能").click(); });
  expect(client.promoteMemoryProcedure).toHaveBeenCalledExactlyOnceWith("w1", "build.fix", 7);
  expect([...container.querySelectorAll("button")].every((node) => node.disabled)).toBe(true);
  await act(async () => pending.resolve({ status: "promoted", path: "procedures/build.fix.md", already_promoted: false }));
  expect(container.querySelector("pre")).toBeNull(); expect(container.textContent).toContain("已启用");
});
it("allows informed observation publication and only retirement for promoted documents", async () => {
  const client = clientWith({ getMemoryProcedure: vi.fn().mockResolvedValueOnce({ ...detail, status: "observation" }).mockResolvedValue({ ...detail, status: "promoted" }) });
  await render(client); await review(); expect(container.textContent).toContain("只有一次会话");
  expect(button("启用已审阅技能").disabled).toBe(false); await review();
  expect(container.textContent).not.toContain("启用已审阅技能");
  await act(async () => button("停用候选技能").click());
  expect(client.retireMemoryProcedure).toHaveBeenCalledExactlyOnceWith("w1", "build.fix");
});
it("requires a fresh review after a conflict without automatically resubmitting", async () => {
  const client = clientWith({ promoteMemoryProcedure: vi.fn().mockRejectedValue(new Error("revision conflict")) });
  await render(client); await review(); await act(async () => button("启用已审阅技能").click());
  expect(container.querySelector('[role="alert"]')).not.toBeNull(); expect(container.querySelector("pre")).toBeNull();
  expect(client.promoteMemoryProcedure).toHaveBeenCalledTimes(1); await review();
  expect(button("启用已审阅技能").disabled).toBe(false);
});
it("ignores a late detail or write after changing workspaces", async () => {
  const pending = deferred<ProductMemoryProcedureDetailResponse>();
  const client = clientWith({ getMemoryProcedure: vi.fn(() => pending.promise) });
  await render(client); await review(); await render(client, "w2");
  await act(async () => pending.resolve(detail)); expect(container.querySelector("pre")).toBeNull();
  const write = deferred<Awaited<ReturnType<SettingsPlatformClient["promoteMemoryProcedure"]>>>();
  const next = clientWith({ promoteMemoryProcedure: vi.fn(() => write.promise) });
  await render(next); await review(); await act(async () => button("启用已审阅技能").click()); await render(next, "w2");
  await act(async () => write.resolve({ status: "promoted", path: "p", already_promoted: false }));
  expect(container.textContent).not.toContain("已启用"); expect(container.querySelector("pre")).toBeNull();
});
it("supports loading, error recovery and empty states", async () => {
  const pending = deferred<Awaited<ReturnType<SettingsPlatformClient["listMemoryProcedures"]>>>();
  const client = clientWith({ listMemoryProcedures: vi.fn().mockRejectedValueOnce(new Error("offline")).mockImplementation(() => pending.promise) });
  await render(client); expect(container.querySelector('[role="alert"]')).not.toBeNull();
  await act(async () => button("刷新候选技能").click()); expect(container.querySelector("section")?.getAttribute("aria-busy")).toBe("true");
  await act(async () => pending.resolve({ procedures: [], total: 0 })); expect(container.textContent).toContain("还没有候选技能");
});

it("allows orphan cleanup after the row has already retired", async () => {
  const client = clientWith({ getMemoryProcedure: vi.fn().mockResolvedValue({ ...detail, status: "retired" }) });
  await render(client); await review();
  expect(container.textContent).not.toContain("启用已审阅技能");
  await act(async () => button("再次检查并清理文件").click());
  expect(client.retireMemoryProcedure).toHaveBeenCalledExactlyOnceWith("w1", "build.fix");
  expect(container.textContent).toContain("自动生成的技能文件已移除");
});
