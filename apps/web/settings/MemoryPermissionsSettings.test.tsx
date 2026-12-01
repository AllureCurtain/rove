// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { MemoryPermissionsSettings } from "./MemoryPermissionsSettings";
import type {
  ProductMemoryPermissions,
  ProductMemoryPermissionsResponse,
} from "./settings-platform-api-types";
import type { SettingsPlatformClient } from "./settings-platform-client";

const denied: ProductMemoryPermissions = {
  revision: 0,
  automatic_recall: false,
  tool_retrieval: false,
  model_proposals: false,
  session_retrieval: false,
  background_extraction: false,
};

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve };
}

function clientWith(
  methods: Partial<Pick<SettingsPlatformClient, "getMemoryPermissions" | "setMemoryPermissions">> = {},
): SettingsPlatformClient {
  return {
    getMemoryPermissions: vi.fn(async () => ({ permissions: denied })),
    setMemoryPermissions: vi.fn(),
    ...methods,
  } as unknown as SettingsPlatformClient;
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  localStorage.clear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
});

async function render(client: SettingsPlatformClient, workspaceId = "workspace-1") {
  await act(async () => {
    root.render(
      <CopyProvider>
        <MemoryPermissionsSettings client={client} workspaceId={workspaceId} />
      </CopyProvider>,
    );
  });
}

function controls() {
  return [...container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
}

describe("MemoryPermissionsSettings", () => {
  it("changes current-session evidence independently from durable memory grants", async () => {
    const setMemoryPermissions = vi.fn(async () => ({ permissions: { ...denied, revision: 1, session_retrieval: true } }));
    await render(clientWith({ setMemoryPermissions }));
    await act(async () => { controls()[3].click(); });
    expect(setMemoryPermissions).toHaveBeenCalledExactlyOnceWith("workspace-1", {
      expected_revision: 0, automatic_recall: false, tool_retrieval: false,
      model_proposals: false, session_retrieval: true, background_extraction: false,
    });
    expect(controls().map((control) => control.checked)).toEqual([false, false, false, true, false]);
  });

  it("toggles background extraction independently and sends the whole set", async () => {
    const setMemoryPermissions = vi.fn(async () => ({ permissions: { ...denied, revision: 1, background_extraction: true } }));
    await render(clientWith({ setMemoryPermissions }));
    await act(async () => { controls()[4].click(); });
    expect(setMemoryPermissions).toHaveBeenCalledExactlyOnceWith("workspace-1", {
      expected_revision: 0, automatic_recall: false, tool_retrieval: false,
      model_proposals: false, session_retrieval: false, background_extraction: true,
    });
    expect(controls().map((control) => control.checked)).toEqual([false, false, false, false, true]);
  });

  it("waits for authoritative grants and labels legacy storage as unmanaged", async () => {
    const response = deferred<ProductMemoryPermissionsResponse>();
    const client = clientWith({ getMemoryPermissions: vi.fn(() => response.promise) });
    await render(client);
    expect(container.textContent).toContain("正在读取记忆授权");
    expect(controls()).toHaveLength(0);
    expect(container.querySelector("section")?.getAttribute("aria-busy")).toBe("true");

    await act(async () => { response.resolve({ permissions: null }); });
    expect(container.textContent).toContain("未启用用途授权的 Markdown 存储");
    expect(controls()).toHaveLength(0);
    expect(client.setMemoryPermissions).not.toHaveBeenCalled();
  });

  it("commits only the selected purpose with CAS and waits for the server", async () => {
    const response = deferred<ProductMemoryPermissionsResponse>();
    const setMemoryPermissions = vi.fn(() => response.promise);
    await render(clientWith({ setMemoryPermissions }));
    expect(controls().map((control) => control.checked)).toEqual([false, false, false, false, false]);

    await act(async () => { controls()[2].click(); });
    expect(setMemoryPermissions).toHaveBeenCalledExactlyOnceWith("workspace-1", {
      expected_revision: 0,
      automatic_recall: false,
      tool_retrieval: false,
      model_proposals: true,
      session_retrieval: false,
      background_extraction: false,
    });
    expect(controls().every((control) => control.disabled)).toBe(true);
    expect(controls().map((control) => control.checked)).toEqual([false, false, false, false, false]);
    expect(container.textContent).toContain("正在保存授权");

    await act(async () => {
      response.resolve({ permissions: { ...denied, revision: 1, model_proposals: true } });
    });
    expect(controls().map((control) => control.checked)).toEqual([false, false, true, false, false]);
    expect(controls().every((control) => !control.disabled)).toBe(true);
  });

  it("ignores a late read from a previously selected workspace", async () => {
    const oldRead = deferred<ProductMemoryPermissionsResponse>();
    const getMemoryPermissions = vi.fn()
      .mockImplementationOnce(() => oldRead.promise)
      .mockResolvedValue({ permissions: { ...denied, revision: 8, automatic_recall: true } });
    const client = clientWith({ getMemoryPermissions });
    await render(client);
    await render(client, "workspace-2");
    expect(controls()[0].checked).toBe(true);

    await act(async () => { oldRead.resolve({ permissions: denied }); });
    expect(controls()[0].checked).toBe(true);
  });

  it("does not let an old save block or unlock a new workspace's save", async () => {
    const oldSave = deferred<ProductMemoryPermissionsResponse>();
    const newSave = deferred<ProductMemoryPermissionsResponse>();
    const setMemoryPermissions = vi.fn()
      .mockImplementationOnce(() => oldSave.promise)
      .mockImplementationOnce(() => newSave.promise);
    const getMemoryPermissions = vi.fn(async (workspaceId: string) => ({
      permissions: { ...denied, revision: workspaceId === "workspace-1" ? 0 : 8 },
    }));
    const client = clientWith({ getMemoryPermissions, setMemoryPermissions });
    await render(client);
    await act(async () => { controls()[2].click(); });
    await render(client, "workspace-2");
    await act(async () => { controls()[0].click(); });
    expect(setMemoryPermissions).toHaveBeenCalledTimes(2);
    expect(setMemoryPermissions.mock.calls[1]).toEqual(["workspace-2", {
      expected_revision: 8,
      automatic_recall: true,
      tool_retrieval: false,
      model_proposals: false,
      session_retrieval: false,
      background_extraction: false,
    }]);

    await act(async () => {
      oldSave.resolve({ permissions: { ...denied, revision: 1, model_proposals: true } });
    });
    expect(controls().every((control) => control.disabled)).toBe(true);
    expect(controls().map((control) => control.checked)).toEqual([false, false, false, false, false]);
    await act(async () => { controls()[2].click(); });
    expect(setMemoryPermissions).toHaveBeenCalledTimes(2);

    await act(async () => {
      newSave.resolve({ permissions: { ...denied, revision: 9, automatic_recall: true } });
    });
    expect(controls().map((control) => control.checked)).toEqual([true, false, false, false, false]);
    expect(controls().every((control) => !control.disabled)).toBe(true);
  });

  it("requires a refresh after a failed update and never displays an untrusted error", async () => {
    const getMemoryPermissions = vi.fn()
      .mockResolvedValueOnce({ permissions: denied })
      .mockResolvedValue({ permissions: { ...denied, revision: 2, tool_retrieval: true } });
    const setMemoryPermissions = vi.fn(async () => { throw new Error("private-canary"); });
    await render(clientWith({ getMemoryPermissions, setMemoryPermissions }));
    await act(async () => { controls()[0].click(); });
    expect(container.querySelector('[role="alert"]')?.textContent).toContain("无法读取或更新记忆授权");
    expect(container.textContent).not.toContain("private-canary");
    expect(controls().every((control) => control.disabled)).toBe(true);
    expect(setMemoryPermissions).toHaveBeenCalledTimes(1);

    await act(async () => { container.querySelector<HTMLButtonElement>("button")!.click(); });
    expect(controls().map((control) => control.checked)).toEqual([false, true, false, false, false]);
    expect(controls().every((control) => !control.disabled)).toBe(true);
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it("recovers from a failed read without exposing the server error", async () => {
    const getMemoryPermissions = vi.fn()
      .mockRejectedValueOnce(new Error("private-canary"))
      .mockResolvedValue({ permissions: denied });
    await render(clientWith({ getMemoryPermissions }));
    expect(container.querySelector('[role="alert"]')).not.toBeNull();
    expect(container.textContent).not.toContain("private-canary");
    expect(controls()).toHaveLength(0);

    await act(async () => { container.querySelector<HTMLButtonElement>("button")!.click(); });
    expect(controls()).toHaveLength(5);
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });
});
