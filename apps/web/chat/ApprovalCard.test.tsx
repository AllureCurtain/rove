// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CopyProvider } from "../copy/CopyProvider";
import type { ToolCallView } from "../lib/rove-state";
import { ApprovalCard } from "./Transcript";
let container: HTMLDivElement;
let root: Root;
let tool: ToolCallView;
const approve = vi.fn();
beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  approve.mockReset();
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
  tool = { id: "call-1", name: "run_shell", status: "waiting", details: "approval", pendingApproval: {
    call_id: "call-1", name: "run_shell", args: { command: "cargo test --lib" }, reason: "approval", supports_rules: true,
  } };
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); });
async function render() { await act(async () => root.render(<CopyProvider><ApprovalCard tool={tool} busy={false} onApproval={approve} /></CopyProvider>)); }
async function scope(value: string) { await act(async () => {
  const select = container.querySelector("select")!; select.value = value; select.dispatchEvent(new Event("change", { bubbles: true }));
}); }
async function click(selector: string) { await act(async () => container.querySelector<HTMLButtonElement>(selector)!.click()); }
describe("scoped operator approval", () => {
  it("defaults to once, forwards explicit scope and never grants on reject", async () => {
    await render(); await click(".field-actions button");
    expect(approve).toHaveBeenLastCalledWith(tool, "approve", undefined);
    await scope("session"); await click(".field-actions button");
    expect(approve).toHaveBeenLastCalledWith(tool, "approve", { scope: "session" });
    await scope("project"); await click(".field-actions button.danger");
    expect(approve).toHaveBeenLastCalledWith(tool, "reject");
  });
  it("requires a nonempty literal prefix and resets for a new request", async () => {
    await render(); await scope("project"); await click("input[type=checkbox]");
    expect(container.querySelector<HTMLButtonElement>(".field-actions button")!.disabled).toBe(true);
    await act(async () => {
      const input = container.querySelector<HTMLInputElement>('input[aria-label="命令前缀"]')!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "cargo test");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await click(".field-actions button");
    expect(approve).toHaveBeenLastCalledWith(tool, "approve", { scope: "project", command_prefix: "cargo test" });
    tool = { ...tool, id: "call-2" }; await render();
    expect(container.querySelector<HTMLSelectElement>("select")!.value).toBe("once");
  });
  it("does not reuse scope after rule availability disappears", async () => {
    await render(); await scope("project");
    tool = { ...tool, pendingApproval: { ...tool.pendingApproval!, supports_rules: false } };
    await render(); expect(container.querySelector("select")).toBeNull();
    await click(".field-actions button");
    expect(approve).toHaveBeenLastCalledWith(tool, "approve", undefined);
  });
});
