// @vitest-environment jsdom
import { act, type ReactElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createTranslator } from "../copy";
import type {
  CreateDeliveryBatchRequest,
  DeliveryBatch,
  DeliveryBatchActionRequest,
  DeliveryBatchItem,
  DeliveryItemStatus,
  DeliveryPlan,
  RetryDeliveryItemsRequest,
} from "../product/product-api-types";
import type { DeliveryApiClient } from "../product/product-client";
import type { WorkspaceRecord } from "../state/product-types";
import { DeliveryCenter } from "./DeliveryCenter";
import {
  canStopDeliveryItem,
  deliveryStatusTone,
  isDeliveryItemRetryable,
} from "./shared";

const t = createTranslator("zh-CN");
const workspaces: WorkspaceRecord[] = [{
  id: "workspace-1",
  rootPath: "/repo",
  kind: "repo",
  displayName: "Repository one",
  pinned: false,
  lastOpenedAt: "2026-12-01T00:00:00Z",
}];

function makePlan(overrides: Partial<DeliveryPlan> = {}): DeliveryPlan {
  return {
    id: "plan-1",
    name: "Upgrade dependencies",
    task: "Update the shared library",
    skill_refs: ["workspace:upgrade"],
    artifacts: [],
    checks: [],
    repositories: [{
      workspace_id: "workspace-1",
      target_branch: "main",
      parameters: { channel: "stable" },
      approval_policy: "ask",
    }],
    revision: 4,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function makeItem(overrides: Partial<DeliveryBatchItem> = {}): DeliveryBatchItem {
  return {
    id: "item-1",
    batch_id: "batch-1",
    workspace_id: "workspace-1",
    workspace_name: "Repository one",
    origin_root: "/repo",
    group: "pilot",
    target_branch: "main",
    parameters: {},
    status: "failed",
    attempts: [],
    revision: 1,
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function makeBatch(
  items: DeliveryBatchItem[] = [],
  overrides: Partial<DeliveryBatch> = {},
): DeliveryBatch {
  const plan = makePlan();
  return {
    id: "batch-1",
    plan_id: plan.id,
    plan_revision: plan.revision,
    snapshot: { plan, resolved_skills: [], snapshot_digest: "snapshot" },
    concurrency_limit: 2,
    rollout_policy: "manual",
    rollout_released: false,
    status: "running",
    items,
    idempotency_key: "server-key",
    created_at: "2026-12-01T00:00:00Z",
    updated_at: "2026-12-01T00:00:00Z",
    ...overrides,
  };
}

function makeClient(
  batches: DeliveryBatch[],
  overrides: Partial<DeliveryApiClient> = {},
): DeliveryApiClient {
  return {
    listDeliveryPlans: vi.fn(async () => ({ plans: [makePlan()] })),
    listDeliveryBatches: vi.fn(async () => ({ batches })),
    getDeliveryBatch: vi.fn(async (id: string) =>
      batches.find((batch) => batch.id === id) ?? makeBatch(),
    ),
    exportDeliveryBatch: vi.fn(async () => ({
      filename: "delivery.html",
      mediaType: "text/html",
      content: new Blob(["<html>evidence</html>"], { type: "text/html" }),
    })),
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

function renderCenter(client: DeliveryApiClient, initialBatchId?: string) {
  return mount(
    <DeliveryCenter
      workspaces={workspaces}
      initialBatchId={initialBatchId}
      onOpenSession={vi.fn()}
      client={client}
    />,
  );
}

describe("delivery status mapping", () => {
  it("maps every mixed board state to localized copy and an intentional tone", () => {
    const statuses: DeliveryItemStatus[] = [
      "pending", "waiting_pilot", "dispatched", "running", "waiting_approval",
      "validating", "awaiting_review", "validation_failed", "failed", "stopping",
      "stopped", "interrupted", "needs_review", "no_change", "delivered", "skipped",
    ];
    for (const status of statuses) {
      expect(t(`delivery.itemStatus.${status}`)).not.toBe(`delivery.itemStatus.${status}`);
      expect(["neutral", "active", "success", "warning", "danger"]).toContain(deliveryStatusTone(status));
    }
    expect(deliveryStatusTone("running")).toBe("active");
    expect(deliveryStatusTone("delivered")).toBe("success");
    expect(deliveryStatusTone("no_change")).toBe("success");
    expect(deliveryStatusTone("waiting_approval")).toBe("warning");
    expect(deliveryStatusTone("failed")).toBe("danger");
    expect(isDeliveryItemRetryable("validation_failed")).toBe(true);
    expect(isDeliveryItemRetryable("interrupted")).toBe(true);
    expect(isDeliveryItemRetryable("needs_review")).toBe(true);
    expect(isDeliveryItemRetryable("running")).toBe(false);
    expect(canStopDeliveryItem("waiting_pilot")).toBe(true);
    expect(canStopDeliveryItem("running")).toBe(true);
    expect(canStopDeliveryItem("delivered")).toBe(false);
  });
});

describe("DeliveryCenter", () => {
  it("stays on plans until the batch tab is opened, even with prior batches", async () => {
    const batch = makeBatch([]);
    const client = makeClient([batch]);
    await renderCenter(client);
    expect(button(t("delivery.plan.use"))).toBeDefined();
    expect(client.getDeliveryBatch).not.toHaveBeenCalled();
    await click(button(t("delivery.batchesTab")));
    expect(client.getDeliveryBatch).toHaveBeenCalledWith(batch.id);
    expect(container.textContent).toContain(t("delivery.batch.emptyItems"));
  });

  it("renders an empty batch without inventing repository rows", async () => {
    const batch = makeBatch([]);
    await renderCenter(makeClient([batch]), batch.id);
    expect(container.textContent).toContain(t("delivery.batch.emptyItems"));
    expect(container.querySelectorAll(".delivery-item-card")).toHaveLength(0);
    expect(button(t("delivery.batch.exportHtml")).disabled).toBe(false);
  });

  it("does not offer pause once the batch is awaiting review", async () => {
    const batch = makeBatch([makeItem({ status: "awaiting_review" })], { status: "awaiting_review" });
    await renderCenter(makeClient([batch]), batch.id);
    expect(container.querySelector(".delivery-batch-actions")?.textContent).not.toContain(t("delivery.batch.pause"));
  });

  it("retains the launch idempotency key and form after a failed request", async () => {
    const requests: CreateDeliveryBatchRequest[] = [];
    const createDeliveryBatch = vi.fn()
      .mockRejectedValueOnce(new Error("connection lost"))
      .mockImplementationOnce(async (request: CreateDeliveryBatchRequest) => makeBatch());
    const client = makeClient([], { createDeliveryBatch });
    await renderCenter(client);

    await click(button(t("delivery.plan.use")));
    const concurrency = container.querySelector<HTMLInputElement>("input[id$=-concurrency]")!;
    expect(concurrency.min).toBe("1");
    expect(concurrency.max).toBe("16");
    await click(button(t("delivery.launch.start")));
    expect(container.textContent).toContain("connection lost");
    expect(button(t("delivery.launch.start"))).toBeDefined();
    await click(button(t("delivery.launch.start")));

    expect(createDeliveryBatch).toHaveBeenCalledTimes(2);
    for (const call of createDeliveryBatch.mock.calls) requests.push(call[0] as CreateDeliveryBatchRequest);
    expect(requests[0]).toEqual(requests[1]);
    expect(requests[0]?.idempotency_key).toBeTruthy();
    expect(requests[0]?.items).toEqual([{
      workspace_id: "workspace-1",
      group: "pilot",
      target_branch: "main",
    }]);
  });

  it("retains a selected retry request identity across a visible failure", async () => {
    const batch = makeBatch([makeItem()]);
    const requests: RetryDeliveryItemsRequest[] = [];
    const retryDeliveryItems = vi.fn()
      .mockRejectedValueOnce(new Error("retry unavailable"))
      .mockImplementationOnce(async () => makeBatch([makeItem({ status: "pending" })]));
    await renderCenter(makeClient([batch], { retryDeliveryItems }), batch.id);

    const checkbox = container.querySelector<HTMLInputElement>("input[type=checkbox]");
    expect(checkbox).not.toBeNull();
    await click(checkbox!);
    await click(button(t("delivery.batch.retrySelected")));
    expect(container.textContent).toContain("retry unavailable");
    await click(button(t("delivery.batch.retrySelected")));

    expect(retryDeliveryItems).toHaveBeenCalledTimes(2);
    for (const call of retryDeliveryItems.mock.calls) requests.push(call[1] as RetryDeliveryItemsRequest);
    expect(requests[0]).toEqual(requests[1]);
    expect(requests[0]?.item_ids).toEqual(["item-1"]);
  });

  it("reuses an immediate pause operation key only until it succeeds", async () => {
    const batch = makeBatch([]);
    const requests: DeliveryBatchActionRequest[] = [];
    const pauseDeliveryBatch = vi.fn()
      .mockRejectedValueOnce(new Error("pause conflict"))
      .mockImplementationOnce(async () => makeBatch([], { status: "paused" }));
    await renderCenter(makeClient([batch], { pauseDeliveryBatch }), batch.id);

    await click(button(t("delivery.batch.pause")));
    expect(container.textContent).toContain("pause conflict");
    await click(button(t("delivery.batch.pause")));
    expect(pauseDeliveryBatch).toHaveBeenCalledTimes(2);
    for (const call of pauseDeliveryBatch.mock.calls) requests.push(call[1] as DeliveryBatchActionRequest);
    expect(requests[0]).toEqual(requests[1]);
    expect(button(t("delivery.batch.resume"))).toBeDefined();
  });

  it("keeps the frozen revision visible and omits rollout actions for a pilot-only batch", async () => {
    const batch = makeBatch([makeItem({ status: "no_change" })], { status: "completed" });
    await renderCenter(makeClient([batch]), batch.id);
    expect(container.textContent).toContain(t("delivery.plan.revision", { revision: batch.plan_revision }));
    expect(container.textContent).not.toContain(t("delivery.batch.rolloutNotReleased"));
    expect(container.textContent).not.toContain(t("delivery.batch.release"));
  });

  it("silently refreshes the selected batch without a manual reload", async () => {
    const pending = makeBatch([makeItem({ status: "pending" })], { status: "running" });
    const completed = makeBatch([makeItem({ status: "no_change" })], { status: "awaiting_rollout" });
    const getDeliveryBatch = vi.fn()
      .mockResolvedValueOnce(pending)
      .mockResolvedValue(completed);
    await renderCenter(makeClient([pending], { getDeliveryBatch }), pending.id);
    expect(getDeliveryBatch).toHaveBeenCalledTimes(1);
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 1100));
    });
    await settle();
    expect(getDeliveryBatch.mock.calls.length).toBeGreaterThanOrEqual(2);
    expect(container.textContent).toContain(t("delivery.itemStatus.no_change"));
  });

  it("triggers a real HTML anchor download from the returned Blob", async () => {
    const batch = makeBatch([]);
    const createObjectURL = vi.fn((_blob: Blob) => "blob:delivery-html");
    const revokeObjectURL = vi.fn();
    const originalCreate = Object.getOwnPropertyDescriptor(URL, "createObjectURL");
    const originalRevoke = Object.getOwnPropertyDescriptor(URL, "revokeObjectURL");
    Object.defineProperty(URL, "createObjectURL", { configurable: true, value: createObjectURL });
    Object.defineProperty(URL, "revokeObjectURL", { configurable: true, value: revokeObjectURL });
    let downloaded = "";
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
      downloaded = this.download;
    });
    try {
      await renderCenter(makeClient([batch]), batch.id);
      await click(button(t("delivery.batch.exportHtml")));
      expect(createObjectURL).toHaveBeenCalledOnce();
      expect(createObjectURL.mock.calls[0]?.[0]).toBeInstanceOf(Blob);
      expect(downloaded).toBe("delivery.html");
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 5));
      });
      expect(revokeObjectURL).toHaveBeenCalledWith("blob:delivery-html");
    } finally {
      if (originalCreate) Object.defineProperty(URL, "createObjectURL", originalCreate);
      else Reflect.deleteProperty(URL, "createObjectURL");
      if (originalRevoke) Object.defineProperty(URL, "revokeObjectURL", originalRevoke);
      else Reflect.deleteProperty(URL, "revokeObjectURL");
    }
  });
});
