// @vitest-environment jsdom
import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createTranslator } from "../copy";
import type {
  DeliveryBatchActionRequest,
  DeliveryPreview,
  DeliveryValidationReport,
  DeliveryWorktreeDetail,
} from "../product/product-api-types";
import type { DeliveryApiClient } from "../product/product-client";
import {
  canApproveDeliveryMerge,
  deliveryMergeRequirements,
  hasPassedDeliveryDiskValidation,
  isDeliveryPreviewStale,
  WorktreeReview,
} from "./WorktreeReview";

const t = createTranslator("zh-CN");

function makePreview(overrides: Partial<DeliveryPreview> = {}): DeliveryPreview {
  return {
    id: "preview-1",
    worktree_id: "worktree-1",
    target_commit: "target-1",
    worktree_head: "head-1",
    source_tree: "tree-1",
    fingerprint: "fingerprint-1",
    files: [{
      path: "src/very/long/path/to/a/file/that/must/wrap/instead/of/overflowing/narrow/screens/index.ts",
      status: "modified",
      additions: 3,
      deletions: 1,
      binary: false,
    }],
    diff: "diff --git a/index.ts b/index.ts\n-old\n+new",
    diff_truncated: false,
    origin_changes: [],
    merge_blockers: [],
    conflict_files: [],
    checks: [],
    created_at: "2026-12-01T01:00:00Z",
    ...overrides,
  };
}

function makeValidation(overrides: Partial<DeliveryValidationReport> = {}): DeliveryValidationReport {
  return {
    id: "validation-1",
    attempt_id: "attempt-1",
    status: "passed",
    artifacts: [],
    checks: [],
    failure_reasons: [],
    no_change: false,
    source_tree: "tree-1",
    target_commit: "target-1",
    worktree_head: "head-1",
    started_at: "2026-12-01T00:30:00Z",
    finished_at: "2026-12-01T01:00:00Z",
    ...overrides,
  };
}

function makeDetail(overrides: Partial<DeliveryWorktreeDetail> = {}): DeliveryWorktreeDetail {
  return {
    worktree: {
      id: "worktree-1",
      origin_workspace_id: "workspace-1",
      workspace_id: "isolated-workspace-1",
      workspace_name: "Repository one",
      product_session_id: "session-1",
      origin_root: "/home/user/projects/repository-one",
      worktree_path: "/home/user/.rove/delivery/worktrees/a/very/long/path/that/must/wrap/on/a/narrow/display/worktree-1",
      target_branch: "main",
      base_commit: "target-1",
      worktree_branch: "rove/delivery/worktree-1",
      status: "awaiting_review",
      revision: 2,
      created_at: "2026-12-01T00:00:00Z",
      updated_at: "2026-12-01T00:00:00Z",
    },
    latest_preview: makePreview(),
    latest_validation: makeValidation(),
    agent_completed: true,
    is_batch: true,
    can_revalidate: false,
    merge_approved: false,
    ...overrides,
  };
}

function makeClient(
  detail: DeliveryWorktreeDetail,
  overrides: Partial<DeliveryApiClient> = {},
): DeliveryApiClient {
  return {
    getSessionDeliveryWorktree: vi.fn(async () => detail),
    getDeliveryWorktree: vi.fn(async () => detail),
    ...overrides,
  } as DeliveryApiClient;
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.appendChild(container);
});

afterEach(async () => {
  if (root) await act(async () => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function settle() {
  await act(async () => {
    for (let index = 0; index < 5; index += 1) await Promise.resolve();
  });
}

async function mount(element: ReactElement) {
  root = createRoot(container);
  await act(async () => root.render(element));
  await settle();
}

async function click(element: Element) {
  await act(async () => {
    (element as HTMLElement).click();
    await Promise.resolve();
  });
  await settle();
}

function button(label: string): HTMLButtonElement {
  const found = [...container.querySelectorAll("button")].find(
    (entry) => entry.textContent?.trim() === label,
  );
  if (!found) throw new Error(`Button not found: ${label}`);
  return found;
}

async function renderReview(client: DeliveryApiClient, onChanged = vi.fn()) {
  await mount(<WorktreeReview sessionId="session-1" client={client} onChanged={onChanged} />);
  return onChanged;
}

describe("worktree merge preconditions", () => {
  it("does not treat Agent output as disk acceptance", () => {
    const detail = makeDetail({
      agent_completed: true,
      latest_validation: makeValidation({ status: "failed" }),
    });
    expect(canApproveDeliveryMerge(detail)).toBe(false);
    expect(deliveryMergeRequirements(detail)).toContain("mergeValidationRequired");
    expect(deliveryMergeRequirements(makeDetail({ agent_completed: false }))).toContain("mergeAgentRequired");
  });

  it("blocks stale, dirty-overlap, and conflicted previews independently", () => {
    expect(deliveryMergeRequirements(makeDetail(), "preview-1")).toContain("mergeStaleBlocked");
    expect(isDeliveryPreviewStale(makeDetail(), "preview-1")).toBe(true);
    const outdatedBase = makeDetail({ worktree: { ...makeDetail().worktree, base_commit: "older" } });
    expect(deliveryMergeRequirements(outdatedBase)).toContain("mergeSyncRequired");

    const dirty = makeDetail({
      latest_preview: makePreview({
        origin_changes: [{ path: "README.md", staged: false, unstaged: true, untracked: false }],
        merge_blockers: [{ path: "index.ts", staged: true, unstaged: false, untracked: false }],
      }),
    });
    expect(deliveryMergeRequirements(dirty)).toContain("mergeDirtyBlocked");

    const conflicted = makeDetail({
      latest_preview: makePreview({ conflict_files: ["src/conflict.ts"] }),
    });
    expect(deliveryMergeRequirements(conflicted)).toContain("mergeConflictBlocked");

    const nonOverlappingDirty = makeDetail({
      latest_preview: makePreview({
        origin_changes: [{ path: "notes.local", staged: false, unstaged: true, untracked: false }],
      }),
    });
    expect(canApproveDeliveryMerge(nonOverlappingDirty)).toBe(true);
  });

  it("accepts real successful preview checks when no attempt report exists", () => {
    const detail = makeDetail({
      is_batch: false,
      latest_validation: undefined,
      latest_preview: makePreview({
        checks: [{
          command: "pnpm test",
          exit_code: 0,
          stdout: "ok",
          stderr: "",
          truncated: false,
          duration_ms: 10,
          failure_reason: null,
        }],
      }),
    });
    expect(hasPassedDeliveryDiskValidation(detail)).toBe(true);
    expect(canApproveDeliveryMerge(detail)).toBe(true);
    expect(canApproveDeliveryMerge({ ...detail, is_batch: true })).toBe(false);
    expect(canApproveDeliveryMerge({ ...detail, is_batch: true, can_revalidate: true })).toBe(false);
    expect(canApproveDeliveryMerge({
      ...detail,
      latest_preview: makePreview({ checks: [{ ...detail.latest_preview!.checks![0]!, exit_code: 1 }] }),
    })).toBe(false);
    for (const report of [
      makeValidation({ status: "failed" }),
      makeValidation({ status: "needs_review" }),
      makeValidation({ source_tree: "different-tree" }),
      makeValidation({ target_commit: "changed-target" }),
      makeValidation({ worktree_head: "changed-head" }),
    ]) {
      expect(canApproveDeliveryMerge({ ...detail, latest_validation: report })).toBe(false);
    }
  });
});

describe("WorktreeReview", () => {
  it("allows a manual standalone merge without running an Agent or local commands", async () => {
    const manual = makeDetail({ is_batch: false, agent_completed: false, latest_validation: null });
    const approveDeliveryMerge = vi.fn(async () => makeDetail({
      ...manual, worktree: { ...manual.worktree, status: "delivered" },
    }));
    await renderReview(makeClient(manual, { approveDeliveryMerge }));
    expect(container.textContent).not.toContain(t("delivery.worktree.agentIncomplete"));
    expect(container.textContent).toContain(t("delivery.worktree.checksOptional"));
    await click(button(t("delivery.worktree.approveMerge")));
    expect(approveDeliveryMerge).not.toHaveBeenCalled();
    await click(button(t("delivery.worktree.confirmMergeSubmit")));
    expect(approveDeliveryMerge).toHaveBeenCalledWith("worktree-1", {
      preview_id: "preview-1", preview_fingerprint: "fingerprint-1",
    });
  });

  it("wraps long paths and renders check output from the preview itself", async () => {
    const detail = makeDetail({
      latest_preview: makePreview({
        checks: [{
          command: "pnpm test:disk",
          exit_code: 0,
          stdout: "disk checks passed",
          stderr: "",
          truncated: false,
          duration_ms: 12,
          failure_reason: null,
        }],
      }),
    });
    await renderReview(makeClient(detail));
    expect([...container.querySelectorAll(".delivery-path.delivery-wrap")].some((entry) =>
      entry.textContent?.includes("/home/user/.rove/delivery")
    )).toBe(true);
    expect(container.textContent).toContain("src/very/long/path");
    expect(container.textContent).toContain("pnpm test:disk");
    expect(container.textContent).toContain("disk checks passed");
  });

  it("revalidates conflicts with a retained key before enabling merge", async () => {
    const conflicted = makeDetail({
      can_revalidate: true,
      worktree: {
        ...makeDetail().worktree,
        status: "conflicted",
        updated_at: "2026-12-01T02:00:00Z",
      },
      latest_preview: makePreview({ conflict_files: ["src/conflict.ts"] }),
      latest_validation: makeValidation({ status: "failed", failure_reasons: ["conflict"] }),
    });
    const revalidated = makeDetail({
      worktree: { ...makeDetail().worktree, status: "active" },
      latest_preview: makePreview({ id: "preview-2", fingerprint: "fingerprint-2" }),
      latest_validation: makeValidation({ id: "validation-2" }),
    });
    const requests: DeliveryBatchActionRequest[] = [];
    const revalidateDeliveryWorktree = vi.fn()
      .mockRejectedValueOnce(new Error("validation still running"))
      .mockResolvedValueOnce(revalidated);
    await renderReview(makeClient(conflicted, { revalidateDeliveryWorktree }));

    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(true);
    await click(button(t("delivery.worktree.revalidate")));
    expect(container.textContent).toContain("validation still running");
    await click(button(t("delivery.worktree.revalidate")));
    expect(revalidateDeliveryWorktree).toHaveBeenCalledTimes(2);
    for (const call of revalidateDeliveryWorktree.mock.calls) requests.push(call[1] as DeliveryBatchActionRequest);
    expect(requests[0]).toEqual(requests[1]);
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(false);
  });

  it("can resume the first validation after the Agent finished without a report", async () => {
    const interrupted = makeDetail({
      can_revalidate: true,
      latest_validation: null,
      latest_preview: null,
    });
    const revalidateDeliveryWorktree = vi.fn(async () => makeDetail());
    await renderReview(makeClient(interrupted, { revalidateDeliveryWorktree }));
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(true);
    await click(button(t("delivery.worktree.revalidate")));
    expect(revalidateDeliveryWorktree).toHaveBeenCalledWith("worktree-1", { idempotency_key: expect.any(String) });
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(false);
  });

  it("uses the server's revalidation eligibility for a failed attempt", async () => {
    await renderReview(makeClient(makeDetail({
      latest_validation: makeValidation({ status: "failed" }),
      can_revalidate: false,
    })));
    expect(container.textContent).not.toContain(t("delivery.worktree.revalidate"));
  });

  it("reloads a failed sync and requires a fresh preview even after reopening needs_review", async () => {
    const initial = makeDetail();
    const interrupted = makeDetail({ worktree: { ...initial.worktree, status: "needs_review" } });
    const refreshed = makeDetail({ latest_preview: makePreview({ id: "preview-2" }) });
    const getDeliveryWorktree = vi.fn().mockResolvedValueOnce(interrupted).mockResolvedValueOnce(refreshed);
    const getSessionDeliveryWorktree = vi.fn().mockResolvedValueOnce(initial).mockResolvedValueOnce(interrupted);
    await renderReview(makeClient(initial, {
      getDeliveryWorktree,
      getSessionDeliveryWorktree,
      synchronizeDeliveryWorktree: vi.fn().mockRejectedValue(new Error("synchronization incomplete")),
      createDeliveryPreview: vi.fn().mockResolvedValue(refreshed.latest_preview),
    }));
    await click(button(t("delivery.worktree.syncTarget")));
    expect(container.textContent).toContain("synchronization incomplete");
    expect(container.textContent).toContain(t("delivery.worktreeStatus.needs_review"));
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(true);
    await click(button(t("delivery.worktree.refresh")));
    expect(container.textContent).not.toContain(t("delivery.worktree.recover"));
    expect(button(t("delivery.worktree.syncTarget")).disabled).toBe(false);
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(true);
    await click(button(t("delivery.worktree.createPreview")));
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(false);
  });

  it.each(["merging", "merge_approved", "needs_review"] as const)("resumes only the approved merge for %s", async (status) => {
    const interrupted = makeDetail({
      worktree: { ...makeDetail().worktree, status },
      merge_approved: true,
    });
    const delivered = makeDetail({
      worktree: { ...interrupted.worktree, status: "delivered", delivered_commit: "commit-1" },
      merge_approved: true,
    });
    const recoverDeliveryWorktree = vi.fn(async () => delivered);
    await renderReview(makeClient(interrupted, { recoverDeliveryWorktree }));
    expect(canApproveDeliveryMerge(interrupted)).toBe(false);
    for (const key of ["createPreview", "syncTarget", "approveMerge", "discard"]) {
      expect(container.textContent).not.toContain(t(`delivery.worktree.${key}`));
    }
    await click(button(t("delivery.worktree.recover")));
    expect(recoverDeliveryWorktree).toHaveBeenCalledWith("worktree-1", { idempotency_key: expect.any(String) });
    expect(container.textContent).not.toContain(t("delivery.worktree.recover"));
    expect(button(t("delivery.worktree.cleanup")).disabled).toBe(false);
  });

  it("marks a synchronized preview stale and requires a new preview", async () => {
    const initial = makeDetail();
    const synchronized = makeDetail({
      worktree: {
        ...initial.worktree,
        status: "active",
        updated_at: "2026-12-01T02:00:00Z",
      },
    });
    const nextPreview = makePreview({
      id: "preview-2",
      fingerprint: "fingerprint-2",
      diff: "diff --git a/new.ts b/new.ts\n+fresh",
      created_at: "2026-12-01T03:00:00Z",
    });
    const refreshed = makeDetail({
      worktree: { ...synchronized.worktree, updated_at: "2026-12-01T02:00:00Z" },
      latest_preview: nextPreview,
    });
    const synchronizeDeliveryWorktree = vi.fn(async () => synchronized);
    const createDeliveryPreview = vi.fn(async () => nextPreview);
    const getDeliveryWorktree = vi.fn(async () => refreshed);
    await renderReview(makeClient(initial, {
      synchronizeDeliveryWorktree,
      createDeliveryPreview,
      getDeliveryWorktree,
    }));

    await click(button(t("delivery.worktree.syncTarget")));
    expect(container.textContent).toContain(t("delivery.worktree.staleBody"));
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(true);
    await click(button(t("delivery.worktree.createPreview")));
    expect(createDeliveryPreview).toHaveBeenCalledOnce();
    expect(getDeliveryWorktree).toHaveBeenCalledWith("worktree-1");
    expect(container.textContent).toContain("+fresh");
    expect(button(t("delivery.worktree.approveMerge")).disabled).toBe(false);
  });

  it.each(["delivered", "cleaning"] as const)("retains historical evidence when cleaning a %s worktree", async (status) => {
    const delivered = makeDetail({
      worktree: { ...makeDetail().worktree, status, delivered_commit: "commit-1", cleanup_status: status === "cleaning" ? "cleaning" : null },
    });
    const cleaned = makeDetail({
      worktree: { ...delivered.worktree, status: "cleaned", cleanup_status: "removed" },
    });
    const cleanupDeliveryWorktree = vi.fn(async () => cleaned);
    const onChanged = await renderReview(makeClient(delivered, { cleanupDeliveryWorktree }));

    expect(container.textContent).not.toContain(t("delivery.worktree.discard"));
    await click(button(t("delivery.worktree.cleanup")));
    await click(button(t("delivery.worktree.confirmCleanup")));
    expect(cleanupDeliveryWorktree).toHaveBeenCalledWith("worktree-1", { acknowledge_unmerged_changes: false });
    expect(onChanged).toHaveBeenCalledOnce();
    expect(container.textContent).toContain(t("delivery.worktree.historyAfterCleanup"));
    expect(container.textContent).toContain("src/very/long/path");
    expect([...container.querySelectorAll("button")].some((entry) => entry.textContent === t("delivery.worktree.discard"))).toBe(false);
  });

  it.each(["active", "cleaning"] as const)("requires acknowledged discard of a %s worktree", async (status) => {
    const active = makeDetail({
      worktree: { ...makeDetail().worktree, status, cleanup_status: status === "cleaning" ? "discarding" : null },
    });
    const discarded = makeDetail({ worktree: { ...active.worktree, status: "discarded" } });
    const discardDeliveryWorktree = vi.fn(async () => discarded);
    await renderReview(makeClient(active, { discardDeliveryWorktree }));

    expect(container.textContent).not.toContain(t("delivery.worktree.cleanup"));
    await click(button(t("delivery.worktree.discard")));
    const confirm = button(t("delivery.worktree.confirmDiscard"));
    expect(confirm.disabled).toBe(true);
    const acknowledge = container.querySelector<HTMLInputElement>("input[type=checkbox]");
    expect(acknowledge).not.toBeNull();
    await click(acknowledge!);
    await click(button(t("delivery.worktree.confirmDiscard")));
    expect(discardDeliveryWorktree).toHaveBeenCalledWith("worktree-1", { acknowledge_unmerged_changes: true });
    expect(container.textContent).toContain(t("delivery.worktreeStatus.discarded"));
  });
});
