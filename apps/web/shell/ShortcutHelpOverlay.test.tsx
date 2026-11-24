// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { ShortcutHelpOverlay } from "./ShortcutHelpOverlay";
import { buildShortcutHelpGroups } from "./shortcut-help";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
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

async function render(
  props: {
    open?: boolean;
    overrides?: Parameters<typeof buildShortcutHelpGroups>[0];
    sendKey?: Parameters<typeof buildShortcutHelpGroups>[1];
    onClose?: () => void;
  } = {},
) {
  const groups = buildShortcutHelpGroups(
    props.overrides ?? {},
    props.sendKey ?? "enter",
  );
  await act(async () => {
    root.render(
      <CopyProvider>
        <ShortcutHelpOverlay
          open={props.open ?? true}
          groups={groups}
          onClose={props.onClose ?? (() => undefined)}
        />
      </CopyProvider>,
    );
  });
}

describe("buildShortcutHelpGroups", () => {
  it("lists every bindable shortcut plus the help trigger in the global group", () => {
    const [global] = buildShortcutHelpGroups({}, "enter");
    const ids = global.rows.map((row) => row.id);
    expect(ids).toEqual([
      "show-shortcut-help",
      "focus-composer",
      "new-session",
      "open-settings",
      "toggle-inspector",
      "open-command-palette",
    ]);
    expect(global.rows[1].keys).toBe("/");
  });

  it("renders the effective binding when a shortcut is re-bound", () => {
    const [global] = buildShortcutHelpGroups(
      {
        "focus-composer": { key: "j", primary: true, shift: false, alt: false },
      },
      "enter",
    );
    const row = global.rows.find((candidate) => candidate.id === "focus-composer");
    expect(row?.keys).toBe("Ctrl / Cmd + J");
  });

  it("reports a null binding for an explicitly unbound action", () => {
    const [global] = buildShortcutHelpGroups(
      { "focus-composer": null },
      "enter",
    );
    const row = global.rows.find((candidate) => candidate.id === "focus-composer");
    expect(row?.keys).toBeNull();
  });

  it("adapts the composer send and newline rows to the send-key preference", () => {
    const modEnter = buildShortcutHelpGroups({}, "mod-enter")[1];
    const send = modEnter.rows.find((row) => row.id === "composer-send");
    const newline = modEnter.rows.find((row) => row.id === "composer-newline");
    const alias = modEnter.rows.find((row) => row.id === "composer-send-alias");
    expect(send?.keys).toBe("Ctrl / Cmd + Enter");
    expect(newline?.keys).toBe("Enter");
    expect(alias?.keys).toBeNull();
  });
});

describe("ShortcutHelpOverlay", () => {
  it("renders nothing while closed", async () => {
    await render({ open: false });
    expect(container.querySelector("[role='dialog']")).toBeNull();
  });

  it("renders both groups and every bound row when open", async () => {
    await render();
    expect(container.querySelector("[role='dialog']")).not.toBeNull();
    const text = container.textContent ?? "";
    // Global rows: the `?` trigger plus the five registry shortcuts.
    expect(text).toContain("键盘快捷键");
    expect(text).toContain("全局");
    expect(text).toContain("输入框");
    expect(text).toContain("聚焦输入框");
    expect(text).toContain("新建会话");
    // Composer rows verified against Composer.handleKeyDown.
    expect(text).toContain("发送消息");
    expect(text).toContain("插队当前回合");
    expect(text).toContain("召回已发送草稿");
    expect(text).toContain("关闭菜单");
  });

  it("calls onClose on Escape", async () => {
    const onClose = vi.fn();
    await render({ onClose });
    const dialog = container.querySelector("[role='dialog']");
    expect(dialog).not.toBeNull();
    await act(async () => {
      dialog!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
      );
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("calls onClose when the backdrop is clicked", async () => {
    const onClose = vi.fn();
    await render({ onClose });
    const backdrop = container.querySelector(".shortcut-help-backdrop");
    expect(backdrop).not.toBeNull();
    await act(async () => {
      backdrop!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("does not call onClose when the dialog itself is clicked", async () => {
    const onClose = vi.fn();
    await render({ onClose });
    const dialog = container.querySelector("[role='dialog']");
    await act(async () => {
      dialog!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("shows the overridden binding label instead of the default", async () => {
    await render({
      overrides: {
        "focus-composer": { key: "j", primary: true, shift: false, alt: false },
      },
    });
    const keys = [...container.querySelectorAll("kbd")].map(
      (node) => node.textContent,
    );
    expect(keys).toContain("Ctrl / Cmd + J");
    // The unbound row is dropped rather than rendered empty.
    await render({
      overrides: { "focus-composer": null },
    });
    expect(container.textContent).not.toContain("聚焦输入框");
  });
});
