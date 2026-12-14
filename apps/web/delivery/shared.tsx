"use client";

import { useCopy } from "../copy/CopyProvider";
import type {
  DeliveryAttempt,
  DeliveryBatchItem,
  DeliveryItemStatus,
  DeliveryWorktreeStatus,
} from "../product/product-api-types";
import type { DeliveryBatchDownload } from "../product/product-client";

export type DeliveryTone = "neutral" | "active" | "success" | "warning" | "danger";

const STATUS_TONES: Record<string, DeliveryTone> = {
  pending: "neutral",
  waiting_pilot: "neutral",
  dispatched: "active",
  running: "active",
  waiting_approval: "warning",
  validating: "active",
  awaiting_review: "warning",
  validation_failed: "danger",
  failed: "danger",
  stopping: "warning",
  stopped: "neutral",
  interrupted: "danger",
  needs_review: "danger",
  no_change: "success",
  delivered: "success",
  skipped: "neutral",
  paused: "warning",
  awaiting_rollout: "warning",
  completed: "success",
  creating: "active",
  cleaning: "active",
  synchronizing: "active",
  active: "active",
  conflicted: "danger",
  merge_approved: "warning",
  merging: "active",
  discarded: "neutral",
  cleaned: "neutral",
  passed: "success",
};

const RETRYABLE_STATUSES = new Set<DeliveryItemStatus>([
  "validation_failed",
  "failed",
  "stopped",
  "interrupted",
  "needs_review",
]);

const STOPPABLE_STATUSES = new Set<DeliveryItemStatus>([
  "pending",
  "waiting_pilot",
  "dispatched",
  "running",
  "waiting_approval",
  "validating",
]);

export function isReadOnlyDelivery(status: DeliveryWorktreeStatus): boolean {
  return !["active", "conflicted", "awaiting_review", "needs_review"].includes(status);
}

export function deliveryStatusTone(status: string): DeliveryTone {
  return STATUS_TONES[status] ?? "neutral";
}

export function isDeliveryItemRetryable(status: DeliveryItemStatus): boolean {
  return RETRYABLE_STATUSES.has(status);
}

export function canStopDeliveryItem(status: DeliveryItemStatus): boolean {
  return STOPPABLE_STATUSES.has(status);
}

export function currentDeliveryAttempt(
  item: DeliveryBatchItem,
): DeliveryAttempt | null {
  return (
    item.attempts.find((attempt) => attempt.id === item.current_attempt_id) ??
    item.attempts[item.attempts.length - 1] ??
    null
  );
}

export function DeliveryStatusBadge({
  kind,
  status,
}: {
  kind: "item" | "batch" | "worktree" | "validation";
  status: string;
}) {
  const { t } = useCopy();
  return (
    <span className="delivery-status" data-tone={deliveryStatusTone(status)}>
      {t(`delivery.${kind}Status.${status}`)}
    </span>
  );
}

export function deliveryErrorMessage(
  error: unknown,
  fallback: string,
): string {
  return error instanceof Error && error.message.trim()
    ? error.message
    : fallback;
}

let operationSequence = 0;

/** A form owns this key for its lifetime; retries never mint a fresh identity. */
export function createDeliveryOperationKey(prefix: string): string {
  const safePrefix = prefix.replace(/[^A-Za-z0-9_.:-]/gu, "-").slice(0, 48);
  const uuid = globalThis.crypto?.randomUUID?.();
  if (uuid) {
    return `delivery:${safePrefix}:${uuid}`;
  }
  operationSequence += 1;
  return `delivery:${safePrefix}:${Date.now().toString(36)}:${operationSequence.toString(36)}`;
}

/** Immediate actions retain their key only until the server accepts the action. */
export class DeliveryOperationKeys {
  private readonly keys = new Map<string, string>();

  get(scope: string): string {
    const existing = this.keys.get(scope);
    if (existing) return existing;
    const created = createDeliveryOperationKey(scope);
    this.keys.set(scope, created);
    return created;
  }

  complete(scope: string): void {
    this.keys.delete(scope);
  }

  reset(scope?: string): void {
    if (scope === undefined) this.keys.clear();
    else this.keys.delete(scope);
  }
}

/** Programmatic download keeps the API bearer inside product-client. */
export function triggerDeliveryDownload(
  download: DeliveryBatchDownload,
  doc: Document = document,
): void {
  const url = URL.createObjectURL(download.content);
  const anchor = doc.createElement("a");
  anchor.href = url;
  anchor.download = download.filename;
  anchor.hidden = true;
  doc.body.appendChild(anchor);
  anchor.click();
  anchor.remove();
  const schedule = doc.defaultView?.setTimeout.bind(doc.defaultView) ?? setTimeout;
  schedule(() => URL.revokeObjectURL(url), 0);
}
