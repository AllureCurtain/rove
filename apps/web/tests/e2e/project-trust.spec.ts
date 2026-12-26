import { expect, test } from "@playwright/test";

import { createMockWorkspace, installMockProductApi } from "./product-api-mock";

test("project trust exposes every state, capability decisions, and digest invalidation", async ({
  page,
}) => {
  const workspace = createMockWorkspace(
    "workspace-trust",
    "D:/private/operator/workspace-trust",
  );
  const api = await installMockProductApi(page, {
    workspaces: [workspace],
    activeWorkspaceId: workspace.id,
  });
  await page.goto("/settings/workspace");

  const trustCard = page.locator(".settings-card").filter({
    has: page.getByRole("heading", { name: "项目信任" }),
  });
  await expect(trustCard).toContainText("尚未授权");
  await expect(trustCard).toContainText(workspace.canonical_root);

  const capabilityInputs = trustCard.locator(".trust-capabilities input");
  await expect(capabilityInputs).toHaveCount(6);
  await expect(trustCard.locator(".trust-capabilities input:checked")).toHaveCount(0);
  await expect(trustCard.getByRole("button", { name: "授权所选能力" })).toBeDisabled();
  await capabilityInputs.nth(0).check();
  await capabilityInputs.nth(1).check();
  await trustCard.getByRole("button", { name: "授权所选能力" }).click();
  await expect(trustCard).toContainText("已信任");
  await expect.poll(() => api.trustStatuses[workspace.id]?.granted_capabilities).toEqual([
    "project_configuration",
    "workspace_instructions",
  ]);

  const grantRequest = api.trustRequests.find(
    (request) => request.method === "PUT" && request.body?.includes('"grant"'),
  );
  expect(grantRequest?.body).toContain("project_configuration");
  expect(grantRequest?.body).toContain("workspace_instructions");
  expect(grantRequest?.body).not.toContain(workspace.canonical_root);
  for (const request of api.trustRequests) {
    expect(request.workspaceId).toBe(workspace.id);
  }

  api.trustStatuses[workspace.id] = {
    ...api.trustStatuses[workspace.id]!,
    state: "trusted",
    invalidated_capabilities: ["workspace_instructions"],
    granted_capabilities: ["project_configuration"],
  };
  await trustCard.getByRole("button", { name: "刷新项目信任" }).click();
  await expect(trustCard).toContainText("已更改");
  await expect(trustCard).toContainText("已信任");

  await trustCard.getByRole("button", { name: "拒绝信任" }).click();
  await expect(trustCard).toContainText("已限制");
  await capabilityInputs.nth(0).check();
  await trustCard.getByRole("button", { name: "授权所选能力" }).click();
  await expect(trustCard).toContainText("已信任");
  await trustCard.getByRole("button", { name: "撤销授权" }).click();
  await expect(trustCard).toContainText("已撤销");

  expect(api.trustRequests.filter((request) => request.method === "PUT")).toHaveLength(4);
});
