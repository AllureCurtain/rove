import { expect, test } from "@playwright/test";
import type { FinalizationRecord, StreamEvent } from "../../lib/rove-types";
import { completedTranscript, createMockSession, createMockWorkspace, installMockProductApi } from "./product-api-mock";

const output = "Goal: inspect files\noutcome: success\nEvidence: tool_call:read-1\nWorkspace mutations: none";

test("runtime results stay readable after refresh and preserve the full copy", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const workspace = createMockWorkspace();
  const session = createMockSession("session-result", workspace.id, "Execution result");
  const transcript = completedTranscript(workspace, session, "Inspect files", "Model answer stays visible.");
  const segment = transcript.segments[0]!;
  const events = segment.events as Array<{ seq: number; event: StreamEvent }>;
  const record: FinalizationRecord = {
    finalization_id: "final-1", phase: "completed", mode: "deterministic",
    finish_reason: "completed", started_at: "2026-11-09T00:00:00Z", output, outcome: "success",
  };
  events.splice(-1, 1,
    { seq: 4, event: { type: "finalization_completed", record } },
    { seq: 5, event: { type: "run_completed", reason: "final", output } });
  segment.last_event_seq = segment.observed_through_seq = 5;
  await installMockProductApi(page, {
    workspaces: [workspace], sessions: [session], transcripts: { [session.id]: transcript },
    activeWorkspaceId: workspace.id, activeSessionId: session.id,
  });
  await page.goto(`/w/${workspace.id}/s/${session.id}`);
  for (let pass = 0; pass < 2; pass += 1) {
    if (pass) await page.reload();
    await expect(page.getByText("Model answer stays visible.", { exact: true })).toBeVisible();
    const result = page.getByRole("region", { name: "执行结果", exact: true });
    await expect(result).toContainText("本轮执行已完成。");
    await expect(result.locator("pre")).toHaveCount(0);
    const details = result.getByRole("button", { name: "执行详情", exact: true });
    await details.focus();
    await page.keyboard.press("Enter");
    await expect(details).toHaveAttribute("aria-expanded", "true");
    await expect(result.locator("pre")).toHaveText(output);
    await details.click();
    await expect(result.locator("pre")).toHaveCount(0);
  }
  await page.getByRole("button", { name: "复制", exact: true }).last().click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(output);
});

test("the turn receipt opens only that turn's recorded changes", async ({ page }) => {
  const workspace = createMockWorkspace();
  const session = createMockSession("session-changes", workspace.id, "Recorded changes");
  const transcript = completedTranscript(workspace, session);
  const first = transcript.segments[0]!;
  const second = completedTranscript(workspace, session, "Second question", "Second answer").segments[0]!;
  const secondBinding = second.binding as Record<string, unknown>;
  second.binding = { ...secondBinding, ordinal: 2, runtime_run_id: "run-restored-2", runtime_job_id: "job-restored-2" };
  session.runtime_binding!.ordinal = 2;
  session.runtime_binding!.latest_run_id = "run-restored-2";
  session.runtime_binding!.latest_job_id = "job-restored-2";
  for (const [segment, path] of [[first, "first.txt"], [second, "second.txt"]] as const) {
    const events = segment.events as Array<{ seq: number; event: StreamEvent }>;
    const binding = segment.binding as Record<string, unknown>;
    events[0]!.event = {
      type: "run_started", job_id: binding.runtime_job_id as string,
      run_id: binding.runtime_run_id as string, user_message: path,
    };
    events.splice(1, 0,
      { seq: 0, event: { type: "tool_call_started", call_id: path, name: "write_file", args: { path } } },
      { seq: 0, event: { type: "tool_call_completed", call_id: path, result: {
        call_id: path, output: "Written", mutations: [
          { operation: "create", path, diff: "@@ -0,0 +1 @@\n+" + path + " content" },
        ],
      } } },
    );
    events.forEach((event, index) => { event.seq = index + 1; });
    segment.last_event_seq = segment.observed_through_seq = events.length;
  }
  transcript.segments.push(second);
  await installMockProductApi(page, {
    workspaces: [workspace], sessions: [session], transcripts: { [session.id]: transcript },
    activeWorkspaceId: workspace.id, activeSessionId: session.id,
  });
  await page.goto('/w/' + workspace.id + '/s/' + session.id);
  const receipts = page.locator(".turn-outcome");
  await expect(receipts).toHaveCount(2);
  const firstReceipt = receipts.first();
  const secondReceipt = receipts.last();
  await firstReceipt.getByText("查看本轮改动", { exact: true }).click();
  await expect(firstReceipt.getByText("first.txt content")).toBeVisible();
  await expect(firstReceipt).not.toContainText("second.txt");
  await expect(firstReceipt.locator(".change-card__rollback")).toHaveCount(0);
  await expect(secondReceipt.locator(".change-card")).toHaveCount(0);
});
