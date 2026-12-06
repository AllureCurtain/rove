import { expect, test, type Page } from "@playwright/test";

import { createMockSession, createMockWorkspace, installMockProductApi } from "./product-api-mock";

async function openTable(page: Page, name: string, text: string, truncated = false) {
  const workspace = createMockWorkspace();
  const session = createMockSession("session-table", workspace.id, "Table preview");
  await installMockProductApi(page, {
    workspaces: [workspace], sessions: [session],
    activeWorkspaceId: workspace.id, activeSessionId: session.id,
  });
  await page.route(/\/api\/product\/sessions\/[^/]+\/task-groups$/, async (route) => {
    await route.fulfill({ json: { groups: [] } });
  });
  await page.route(/\/api\/product\/sessions\/[^/]+\/controls(?:\?|$)/, async (route) => {
    await route.fulfill({ json: { controls: [] } });
  });
  await page.route(/\/api\/product\/workspaces\/[^/]+\/files(?:\?|$)/, async (route) => {
    await route.fulfill({ json: {
      workspace_id: workspace.id, truncated: false, scan_limit_reached: false,
      entries: [{ path: name, kind: "file", size: text.length }],
    } });
  });
  await page.route(/\/api\/product\/workspaces\/[^/]+\/files\/content\?/, async (route) => {
    await route.fulfill({ json: {
      path: name, mime: "text/plain", size: text.length, text, truncated, preview_allowed: false,
    } });
  });
  await page.goto(`/w/${workspace.id}/s/${session.id}`);
  await page.getByRole("button", { name: "展开详情面板", exact: true }).click();
  await page.getByRole("button", { name: "打开一个页签", exact: true }).click();
  await page.getByRole("tabpanel").getByRole("button", { name: "文件", exact: true }).click();
  await page.getByRole("region", { name: "文件", exact: true })
    .locator(".evidence-file-list__open").filter({ hasText: name }).click();
  return page.locator(".file-viewer");
}

for (const width of [1440, 860]) {
  test(`CSV search, filtering, paging and source survive reload at ${width}px`, async ({ page }, testInfo) => {
    await page.setViewportSize({ width, height: 900 });
    const csv = ["name,team,score,notes", ...Array.from({ length: 65 }, (_, i) =>
      `row-${i + 1},${i % 2 ? "blue" : "red"},${65 - i},"A quoted, multiline value"`)].join("\n");
    const viewer = await openTable(page, "metrics.csv", csv);
    const table = viewer.getByRole("table", { name: "metrics.csv", exact: true });
    await expect(table.locator("tbody tr")).toHaveCount(50);
    await viewer.getByRole("button", { name: "下一页", exact: true }).click();
    await expect(table.locator("tbody tr")).toHaveCount(15);
    await viewer.getByRole("searchbox", { name: "搜索所有列", exact: true }).fill("row-6");
    await expect(table.locator("tbody tr")).toHaveCount(7);
    await viewer.getByRole("searchbox", { name: "筛选 team", exact: true }).fill("blue");
    await expect(table.locator("tbody tr")).toHaveCount(4);
    await viewer.getByRole("button", { name: "按 score 排序", exact: true }).click();
    await expect(table.locator("tbody tr").first()).toContainText("row-64");
    await page.screenshot({ path: testInfo.outputPath(`table-${width}.png`) });
    const region = viewer.locator(".idt-table-region");
    await expect(region).toBeVisible();
    const bounds = await region.boundingBox();
    expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(width + 1);
    await viewer.getByRole("button", { name: "查看源码", exact: true }).click();
    await expect(viewer.locator(".evidence-preview__text")).toContainText("name,team,score,notes");
    await page.reload();
    await expect(page.locator(".idt-table tbody tr")).toHaveCount(50);
  });
}

test("truncated data offers source without presenting partial rows as a complete table", async ({ page }) => {
  const viewer = await openTable(page, "partial.csv", "name,score\nAda,2", true);
  await expect(viewer.getByRole("alert")).toContainText("文件预览已截断");
  await expect(viewer.getByRole("table")).toHaveCount(0);
  await viewer.getByRole("button", { name: "查看源码", exact: true }).click();
  await expect(viewer.locator(".evidence-preview__text")).toContainText("Ada,2");
});

test("JSON cells remain plain text and table controls work from the keyboard", async ({ page }) => {
  const viewer = await openTable(page, "records.json", JSON.stringify({ rows: [
    { name: "<img src=x onerror=alert(1)>", metrics: { score: 2 } },
    { name: "Ada", metrics: { score: 10 } },
  ] }));
  const table = viewer.getByRole("table");
  await expect(table).toContainText("metrics.score");
  await expect(table.locator("img")).toHaveCount(0);
  await viewer.getByRole("button", { name: "按 metrics.score 排序", exact: true }).focus();
  await page.keyboard.press("Enter");
  await expect(table.getByRole("columnheader", { name: "按 metrics.score 排序", exact: false }))
    .toHaveAttribute("aria-sort", "ascending");
  const region = viewer.locator(".idt-table-region");
  await region.focus();
  await expect(region).toBeFocused();
});

test("SVG diagrams render inside a sandboxed iframe with zoom and source toggle", async ({ page }) => {
  const viewer = await openTable(
    page,
    "diagrams/architecture.svg",
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><script>window.__xss=1</script><rect id="node" width="12" height="12"/></svg>',
  );
  const diagram = viewer.locator(".diagram-preview-root");
  await expect(diagram).toHaveAttribute("data-kind", "svg");
  await expect(diagram).toHaveAttribute("data-state", "ready");
  const frame = diagram.locator("iframe.diagram-preview-frame");
  await expect(frame).toHaveAttribute("sandbox", "");
  const srcdoc = await frame.getAttribute("srcdoc");
  expect(srcdoc).toContain('<rect id="node"');
  expect(srcdoc).not.toContain("<script");
  await diagram.getByRole("button", { name: "放大", exact: true }).click();
  await expect(diagram.locator(".diagram-preview-zoom")).toHaveText("125%");
  await diagram.getByRole("button", { name: "重置缩放", exact: true }).click();
  await expect(diagram.locator(".diagram-preview-zoom")).toHaveText("100%");
  await diagram.getByRole("button", { name: "查看图形源码", exact: true }).click();
  await expect(diagram.locator(".diagram-preview-source")).toContainText("<rect id=\"node\"");
});
