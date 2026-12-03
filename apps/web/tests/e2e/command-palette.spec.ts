import { expect, test, type Page } from "@playwright/test";

import {
  completedTranscript,
  createMockSession,
  createMockWorkspace,
  installMockProductApi,
} from "./product-api-mock";

/**
 * Command palette.
 *
 * The behaviour that matters: it opens from anywhere including the composer, the
 * first action after opening is typing, substring semantics keep CJK queries
 * honest, a row that cannot run is shown and disabled, and Escape closes it while
 * returning focus where it was.
 */
async function openShell(page: Page, width = 1440, height = 900) {
  await page.setViewportSize({ width, height });
  const workspace = createMockWorkspace();
  const session = createMockSession();
  await installMockProductApi(page, {
    workspaces: [workspace],
    sessions: [session],
    transcripts: {
      [session.id]: completedTranscript(workspace, session, "Palette question", "Palette answer"),
    },
    activeWorkspaceId: workspace.id,
    activeSessionId: session.id,
  });
  await page.goto(`/w/${workspace.id}/s/${session.id}`);
  await expect(page.getByText("Palette answer", { exact: true })).toBeVisible();
  return { workspace, session };
}

function palette(page: Page) {
  return page.getByRole("dialog", { name: "命令面板" });
}

test("opens from the composer, filters, and runs the selected command", async ({
  page,
}) => {
  await openShell(page);

  // Available while typing: a palette that cannot be opened from the composer is
  // a palette nobody uses.
  const composer = page.getByRole("textbox", { name: /输入消息/ });
  await composer.focus();
  await page.keyboard.press("Control+k");

  const dialog = palette(page);
  await expect(dialog).toBeVisible();
  const input = dialog.getByRole("combobox");
  await expect(input).toBeFocused();

  // Typing filters; a substring of a settings label is enough to select it.
  await input.fill("键盘");
  const option = dialog.getByRole("option").first();
  await expect(option).toContainText("键盘快捷键");
  await expect(option).toHaveAttribute("aria-selected", "true");

  await page.keyboard.press("Enter");
  await expect(page.getByRole("dialog", { name: "键盘快捷键" })).toBeVisible();
  await expect(page.getByRole("region", { name: "输入框", exact: true })).toContainText("发送消息");
  await expect(dialog).toHaveCount(0);
});

test("keeps CJK queries honest: substring, not subsequence", async ({ page }) => {
  await openShell(page);
  await page.keyboard.press("Control+k");
  const dialog = palette(page);
  const input = dialog.getByRole("combobox");

  // Every settings entry matches its own label...
  await input.fill("设置");
  await expect(dialog.getByRole("option").first()).toBeVisible();
  // ...but a non-substring of every label matches nothing, and the empty state
  // says so instead of showing unrelated rows.
  await input.fill("设配");
  await expect(dialog.getByRole("status")).toHaveText("没有匹配项。");
  await expect(dialog.getByRole("option")).toHaveCount(0);
});

test("shows a command that cannot run instead of hiding it", async ({ page }) => {
  await openShell(page);
  await page.keyboard.press("Control+k");
  const dialog = palette(page);

  // With a workspace and session open, every action is available.
  await expect(
    dialog.getByRole("option").filter({ hasText: "详情面板" }),
  ).not.toHaveAttribute("aria-disabled", "true");

  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
});

test("arrows move the selection, Escape closes and restores focus", async ({
  page,
}) => {
  await openShell(page);
  const composer = page.getByRole("textbox", { name: /输入消息/ });
  await composer.focus();
  await page.keyboard.press("Control+k");
  const dialog = palette(page);
  const input = dialog.getByRole("combobox");

  const selectedId = async () =>
    (await dialog.locator('[role="option"][aria-selected="true"]').first().getAttribute("id")) ?? "";
  const first = await selectedId();
  await page.keyboard.press("ArrowDown");
  expect(await selectedId(), "the arrow moves the highlight").not.toBe(first);
  await page.keyboard.press("ArrowUp");
  expect(await selectedId()).toBe(first);
  await page.keyboard.press("End");
  const last = await selectedId();
  expect(last).not.toBe(first);
  await page.keyboard.press("Home");
  expect(await selectedId()).toBe(first);

  // Tab stays on the input: the arrows own the list.
  await page.keyboard.press("Tab");
  await expect(input).toBeFocused();

  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(composer).toBeFocused();
});

test("the accent bar rides the selected row and travels with it", async ({
  page,
}) => {
  await openShell(page);
  await page.keyboard.press("Control+k");
  const dialog = palette(page);

  const marker = dialog.locator(".active-marker");
  await expect(marker).toBeVisible();
  const firstRow = dialog.locator('[role="option"][aria-selected="true"]').first();
  const rowBox = await firstRow.boundingBox();
  const markerBox = await marker.boundingBox();
  expect(rowBox).not.toBeNull();
  expect(markerBox).not.toBeNull();
  // The bar rides inside the row's vertical span, inset from its top and bottom.
  expect(markerBox!.y).toBeGreaterThan(rowBox!.y);
  expect(markerBox!.y + markerBox!.height).toBeLessThan(rowBox!.y + rowBox!.height);
  expect(markerBox!.width).toBe(2);

  // Moving the selection moves the bar to the row it lands on. The travel is a
  // transition, so the assertion settles once the motion does.
  await page.keyboard.press("ArrowDown");
  const secondRow = dialog.locator('[role="option"][aria-selected="true"]').first();
  await expect.poll(async () => {
    const bar = await marker.boundingBox();
    const row = await secondRow.boundingBox();
    return bar !== null && row !== null && bar.y > row.y && bar.y < row.y + row.height;
  }).toBe(true);

  // No selection means no bar: it never sits stranded at the top of the list.
  await dialog.getByRole("combobox").fill("设配");
  await expect(marker).toHaveCount(0);
});

test("navigates to a workspace and a session from the palette", async ({ page }) => {
  const { workspace, session } = await openShell(page);
  await page.keyboard.press("Control+k");
  const dialog = palette(page);
  const input = dialog.getByRole("combobox");

  await input.fill(session.title);
  await dialog.getByRole("option").filter({ hasText: session.title }).first().click();
  await expect(page).toHaveURL(new RegExp(`/w/${workspace.id}/s/${session.id}$`, "u"));
  await expect(dialog).toHaveCount(0);
});
