// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApprovalRulesSettings } from "./ApprovalRulesSettings";
const client = vi.hoisted(() => ({ listApprovalRules: vi.fn(), revokeApprovalRule: vi.fn() }));
vi.mock("../lib/rove-client", () => client);
let container: HTMLDivElement;
let root: Root;
const rule = { id: "rule-1", tool: "run_shell", scope: "project", active: true, command_prefix: "cargo test" };
beforeEach(() => {
  vi.resetAllMocks();
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); });
async function render(id: string) { await act(async () => root.render(<ApprovalRulesSettings key={id} workspaceId={id} />)); }
async function revoke() { await act(async () => container.querySelector<HTMLButtonElement>("button.danger")!.click()); }
describe("operator rule management", () => {
  it("shows loading, empty, error and retry states", async () => {
    let resolve!: (rules: unknown[]) => void;
    client.listApprovalRules.mockReturnValue(new Promise((done) => { resolve = done; }));
    await render("one"); expect(container.textContent).toContain("正在读取规则");
    await act(async () => resolve([])); expect(container.textContent).toContain("暂无允许规则");
    client.listApprovalRules.mockRejectedValue(new Error("Storage unavailable"));
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.querySelector('[role="alert"]')!.textContent).toContain("Storage unavailable");
    client.listApprovalRules.mockResolvedValue([rule]);
    await act(async () => container.querySelector<HTMLButtonElement>("button")!.click());
    expect(container.textContent).toContain("cargo test");
  });
  it("preserves a rule after a failed revoke, removes it after success", async () => {
    client.listApprovalRules.mockResolvedValue([rule]); await render("one");
    client.revokeApprovalRule.mockRejectedValue(new Error("Busy")); await revoke();
    expect(container.textContent).toContain("cargo test"); expect(container.textContent).toContain("Busy");
    client.revokeApprovalRule.mockResolvedValue(true); await revoke();
    expect(client.revokeApprovalRule).toHaveBeenLastCalledWith("one", "rule-1");
    expect(container.textContent).toContain("暂无允许规则");
  });
  it("does not apply a delayed revoke to another workspace", async () => {
    client.listApprovalRules.mockResolvedValue([rule]); await render("one");
    let resolve!: (value: boolean) => void;
    client.revokeApprovalRule.mockReturnValue(new Promise((done) => { resolve = done; }));
    await revoke(); await render("two"); await act(async () => resolve(true));
    expect(container.textContent).toContain("cargo test");
  });
});
