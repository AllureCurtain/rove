// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type {
  ProductFilesResponse,
  ProductFileEntry,
} from "../product/product-api-types";
import { FilesPanel } from "./FilesPanel";

/**
 * U11: the directory browser's ops surface. Mounted in jsdom because the row
 * menu portals to the app frame and the armed delete is a two-click state —
 * both only exist after interaction. The client is mocked; the assertions are
 * that ops go through `applyWorkspaceFileOp` (the authorized path), delete
 * requires the armed second click, and hidden files honor the toggle.
 */

const state = vi.hoisted(() => ({
  entries: [] as ProductFileEntry[],
  ops: [] as Array<Record<string, unknown>>,
  calls: { list: 0 },
}));

vi.mock("../product/product-client", () => ({
  createProductApiClient: () => ({
    async listWorkspaceFiles(): Promise<ProductFilesResponse> {
      state.calls.list += 1;
      return {
        workspace_id: "ws",
        prefix: "",
        entries: state.entries,
        next_cursor: null,
        truncated: false,
      };
    },
    async applyWorkspaceFileOp(_id: string, request: Record<string, unknown>) {
      state.ops.push(request);
      return { workspace_id: "ws", op: request.op, mutations: [], event_seq: 1 };
    },
    async fetchWorkspaceFileDownload() {
      return new Blob(["x"]);
    },
  }),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  state.entries = [];
  state.ops = [];
  state.calls = { list: 0 };
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

function render() {
  return act(async () => {
    root.render(
      <CopyProvider>
        <div className="product-app-frame" data-ui-version="v2">
          <FilesPanel workspaceId="ws" />
        </div>
      </CopyProvider>,
    );
  });
}

function entry(path: string, kind: "file" | "directory" = "file"): ProductFileEntry {
  return { path, kind, size: 1 };
}

describe("FilesPanel U11", () => {
  it("lists fetched entries and hides dotfiles until the hidden toggle", async () => {
    state.entries = [entry("src/main.ts"), entry(".env")];
    await render();

    expect(container.textContent).toContain("src/main.ts");
    expect(container.textContent).not.toContain(".env");

    const toggle = container.querySelector<HTMLButtonElement>(
      'button[aria-pressed]',
    )!;
    await act(async () => {
      toggle.click();
    });
    expect(container.textContent).toContain(".env");
  });

  it("applies the exclude glob renderer-side without refetching", async () => {
    state.entries = [entry("keep.ts"), entry("build/out.js")];
    await render();
    const before = state.calls.list;

    const input = container.querySelector<HTMLInputElement>(
      "input.files-panel__exclude",
    )!;
    await act(async () => {
      setInputValue(input, "*.js");
    });
    expect(container.textContent).toContain("keep.ts");
    expect(container.textContent).not.toContain("out.js");
    expect(state.calls.list).toBe(before);
  });

  it("opens the ⋯ menu and posts a rename through applyWorkspaceFileOp", async () => {
    state.entries = [entry("old-name.txt")];
    await render();

    await act(async () => {
      menuButton(container).click();
    });
    const menu = document.querySelector<HTMLElement>(".files-panel-menu");
    expect(menu).not.toBeNull();

    const rename = menuItem(menu!, /Rename|重命名/);
    await act(async () => {
      rename.click();
    });

    const editor = container.querySelector<HTMLInputElement>(
      ".files-panel__editor input",
    )!;
    await act(async () => {
      setInputValue(editor, "new-name.txt");
    });
    await act(async () => {
      editor.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
      );
    });

    expect(state.ops).toEqual([
      { op: "rename", path: "old-name.txt", to_path: "new-name.txt" },
    ]);
  });

  it("arms delete so the second click posts delete once", async () => {
    state.entries = [entry("victim.txt")];
    await render();

    await act(async () => {
      menuButton(container).click();
    });
    const menu = document.querySelector<HTMLElement>(".files-panel-menu")!;
    const del = menuItem(menu, /Delete|删除/);

    await act(async () => {
      del.click();
    });
    expect(state.ops).toEqual([]); // first click only arms

    const armed = document.querySelector<HTMLElement>(
      '.files-panel-menu [data-armed="true"]',
    );
    expect(armed).not.toBeNull();

    await act(async () => {
      armed!.click();
    });
    expect(state.ops).toEqual([{ op: "delete", path: "victim.txt" }]);
  });

  it("creates a file from the inline editor", async () => {
    state.entries = [];
    await render();

    const newFile = Array.from(
      container.querySelectorAll<HTMLButtonElement>("button"),
    ).find((b) => /New file|新建文件/.test(b.textContent ?? ""))!;
    await act(async () => {
      newFile.click();
    });

    const editor = container.querySelector<HTMLInputElement>(
      ".files-panel__editor input",
    )!;
    await act(async () => {
      setInputValue(editor, "added.md");
    });
    await act(async () => {
      editor.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
      );
    });

    expect(state.ops).toEqual([{ op: "create_file", path: "added.md" }]);
  });
});

function menuButton(scope: ParentNode): HTMLButtonElement {
  return scope.querySelector<HTMLButtonElement>('[aria-haspopup="menu"]')!;
}

function menuItem(menu: ParentNode, pattern: RegExp): HTMLButtonElement {
  const item = Array.from(
    menu.querySelectorAll<HTMLButtonElement>("button"),
  ).find((b) => pattern.test(b.textContent ?? ""));
  if (!item) {
    throw new Error(`menu item ${pattern} not found`);
  }
  return item;
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}
