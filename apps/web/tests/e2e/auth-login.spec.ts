import { readFile } from "node:fs/promises";
import { expect, test } from "@playwright/test";

test.use({ trace: "off" });
test("default local authentication supports login, refresh, SSE and revocation", async ({ page, context, request }) => {
  test.skip(process.env.ROVE_REAL_API_E2E !== "1" || !process.env.ROVE_E2E_TOKEN_FILE, "requires the isolated default-auth API");
  const token = (await readFile(process.env.ROVE_E2E_TOKEN_FILE!, "utf8")).trim();
  expect((await request.get("/api/product/preferences")).status()).toBe(401);
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Connect to local Rove" })).toBeVisible();
  await expect(page.getByText("Sign-in required", { exact: true })).toBeVisible();
  await page.getByLabel("API token").fill("invalid-token");
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.locator("main [role=alert]")).toBeVisible();
  await expect(page.getByLabel("API token")).toHaveValue("");
  // Keep the credential out of locator action names and failure diagnostics.
  await page.evaluate((credential) => { (document.querySelector("#api-token") as HTMLInputElement).value = credential; }, token);
  await page.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Connect to local Rove" })).toHaveCount(0);
  const cookie = (await context.cookies()).find((entry) => entry.name.startsWith("rove_session_"));
  expect(Boolean(cookie?.httpOnly && cookie.sameSite === "Strict" && cookie.path === "/api")).toBe(true);
  expect(cookie?.value === token).toBe(false);
  expect(await page.evaluate((credential) => {
    return document.cookie.includes("rove_session") || Object.values(localStorage).some((value) => value.includes(credential))
      || Object.values(sessionStorage).some((value) => value.includes(credential));
  }, token)).toBe(false);
  await page.reload();
  expect(await page.evaluate(async () => (await fetch("/api/product/preferences", { headers: { "x-rove-session-binding": sessionStorage.getItem("rove.browser-binding.v1")! } })).status)).toBe(200);
  expect(await page.evaluate(async () => {
    const controller = new AbortController();
    try {
      const response = await fetch("/api/product/events", { signal: controller.signal, headers: { "x-rove-session-binding": sessionStorage.getItem("rove.browser-binding.v1")! } });
      return response.status === 200 && response.headers.get("content-type")?.includes("text/event-stream");
    } finally { controller.abort(); }
  })).toBe(true);
  const otherTab = await context.newPage();
  await otherTab.goto("/");
  await expect(otherTab.getByRole("heading", { name: "Connect to local Rove" })).toBeVisible();
  await otherTab.evaluate((credential) => { (document.querySelector("#api-token") as HTMLInputElement).value = credential; }, token);
  await otherTab.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(otherTab.getByRole("heading", { name: "Connect to local Rove" })).toHaveCount(0);
  expect(await page.evaluate(async () => (await fetch("/api/product/preferences", { headers: { "x-rove-session-binding": sessionStorage.getItem("rove.browser-binding.v1")! } })).status)).toBe(200);
  await page.goto("/settings/general");
  await page.getByRole("button", { name: "Sign out", exact: true }).click();
  await page.reload();
  await expect(page.getByRole("heading", { name: "Connect to local Rove" })).toBeVisible();
  expect(await otherTab.evaluate(async () => (await fetch("/api/product/preferences", { headers: { "x-rove-session-binding": sessionStorage.getItem("rove.browser-binding.v1")! } })).status)).toBe(200);
  await otherTab.close();
});
