// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { ProjectTrustSettings } from "./ProjectTrustSettings";
import type { SettingsPlatformClient } from "./settings-platform-client";
import type { ProductTrustStatus } from "./settings-platform-api-types";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

describe("ProjectTrustSettings selection lifecycle", () => {
  it("does not let a late status response overwrite the operator's capability selection", async () => {
    let resolveTrust!: (status: ProductTrustStatus) => void;
    const client = {
      getProjectTrust: vi.fn(() => new Promise<ProductTrustStatus>((resolve) => {
        resolveTrust = resolve;
      })),
    } as unknown as SettingsPlatformClient;
    await act(async () => {
      root.render(
        <CopyProvider>
          <ProjectTrustSettings client={client} workspaceId="workspace-1" />
        </CopyProvider>,
      );
    });
    const checkboxes = () => Array.from(container.querySelectorAll<HTMLInputElement>(".trust-capabilities input"));
    expect(checkboxes()).toHaveLength(6);
    expect(checkboxes().every((input) => !input.checked)).toBe(true);
    expect(checkboxes()[0]!.matches(":disabled")).toBe(true);
    const resolveOld = resolveTrust;
    await act(async () => {
      root.render(
        <CopyProvider>
          <ProjectTrustSettings client={client} workspaceId="workspace-2" />
        </CopyProvider>,
      );
    });
    await act(async () => {
      resolveTrust({
        workspace_id: "workspace-2",
        state: "trusted",
        identity_digest: "sha256:current",
        invalidated_capabilities: ["workspace_instructions"],
        granted_capabilities: ["project_configuration"],
      });
    });
    expect(checkboxes()[0]!.checked).toBe(true);
    expect(checkboxes()[1]!.checked).toBe(false);
    expect(container.textContent).toContain("已更改");
    await act(async () => { checkboxes()[0]!.click(); checkboxes()[2]!.click(); });
    await act(async () => {
      resolveOld({
        workspace_id: "workspace-1", state: "trusted", identity_digest: "sha256:old",
        invalidated_capabilities: [], granted_capabilities: ["project_configuration"],
      });
    });
    expect(checkboxes()[0]!.checked).toBe(false);
    expect(checkboxes()[2]!.checked).toBe(true);
    expect(container.textContent).not.toContain("sha256:old");
  });
});
