"use client";

import {
  type FormEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  createDeliveryApiClient,
  type DeliveryApiClient,
} from "../product/product-client";
import type {
  DeliveryOriginChange,
  DeliveryPreview,
  DeliveryValidationReport,
  DeliveryWorktreeDetail,
  DeliveryWorktreeStatus,
} from "../product/product-api-types";
import {
  DeliveryOperationKeys,
  DeliveryStatusBadge,
  deliveryErrorMessage,
  isReadOnlyDelivery,
} from "./shared";
import "./delivery.css";

export interface WorktreeReviewProps {
  sessionId: string;
  onChanged?: () => void;
  onStatus?: (workspaceId: string, status: DeliveryWorktreeStatus) => void;
  /** Optional injection for isolated unit tests; production uses the same-origin client. */
  client?: DeliveryApiClient;
}

export type DeliveryMergeRequirement =
  | "mergeAgentRequired"
  | "mergeValidationRequired"
  | "mergePreviewRequired"
  | "mergeStaleBlocked"
  | "mergeSyncRequired"
  | "mergeDirtyBlocked"
  | "mergeConflictBlocked";

/**
 * A worktree mutation after a preview makes that preview unsafe to merge. The
 * local invalidated id covers synchronize/recover responses immediately; the
 * timestamp comparison also catches an Agent edit observed on a later reload.
 */
export function isDeliveryPreviewStale(
  detail: DeliveryWorktreeDetail,
  invalidatedPreviewId?: string | null,
): boolean {
  const preview = detail.latest_preview;
  if (!preview || detail.merge_approved || isReadOnlyDelivery(detail.worktree.status)) return false;
  if (invalidatedPreviewId === preview.id) return true;
  if (detail.worktree.status === "needs_review") return true;
  if (!["active", "conflicted"].includes(detail.worktree.status)) {
    return false;
  }
  const changedAt = Date.parse(detail.worktree.updated_at);
  const previewedAt = Date.parse(preview.created_at);
  return Number.isFinite(changedAt) && Number.isFinite(previewedAt) && changedAt > previewedAt;
}

export function deliveryMergeRequirements(
  detail: DeliveryWorktreeDetail,
  invalidatedPreviewId?: string | null,
): DeliveryMergeRequirement[] {
  const requirements: DeliveryMergeRequirement[] = [];
  const preview = detail.latest_preview;
  if (detail.is_batch && !detail.agent_completed) requirements.push("mergeAgentRequired");
  if (requiresDeliveryValidation(detail) && !hasPassedDeliveryDiskValidation(detail)) {
    requirements.push("mergeValidationRequired");
  }
  if (!preview) {
    requirements.push("mergePreviewRequired");
    return requirements;
  }
  if (isDeliveryPreviewStale(detail, invalidatedPreviewId)) {
    requirements.push("mergeStaleBlocked");
  }
  if (preview.target_commit !== detail.worktree.base_commit) requirements.push("mergeSyncRequired");
  if (preview.merge_blockers.length > 0) requirements.push("mergeDirtyBlocked");
  if (preview.conflict_files.length > 0) {
    requirements.push("mergeConflictBlocked");
  }
  return requirements;
}

function requiresDeliveryValidation(detail: DeliveryWorktreeDetail): boolean {
  return detail.is_batch || Boolean(detail.latest_validation || detail.latest_preview?.checks?.length);
}

export function hasPassedDeliveryDiskValidation(detail: DeliveryWorktreeDetail): boolean {
  const report = detail.latest_validation;
  const preview = detail.latest_preview;
  // A batch interrupted before its first report still needs its plan checks.
  if (detail.is_batch && !report?.attempt_id) return false;
  if (report) {
    if (report.status !== "passed") return false;
    if (preview && (
      report.source_tree !== preview.source_tree ||
      report.target_commit !== preview.target_commit ||
      report.worktree_head !== preview.worktree_head
    )) return false;
    return !preview?.checks?.some((check) => check.exit_code !== 0 || check.failure_reason);
  }
  const checks = preview?.checks ?? [];
  return checks.length > 0 && checks.every((check) =>
    check.exit_code === 0 && !check.failure_reason
  );
}

export function canApproveDeliveryMerge(
  detail: DeliveryWorktreeDetail,
  invalidatedPreviewId?: string | null,
): boolean {
  return !detail.merge_approved && !isReadOnlyDelivery(detail.worktree.status) &&
    deliveryMergeRequirements(detail, invalidatedPreviewId).length === 0;
}

const DEFAULT_CHECK_TIMEOUT = 30_000;
interface CheckDraft {
  command: string;
  timeout_ms: number;
}
const MERGE_IN_FLIGHT_STATUSES = new Set(["merge_approved", "merging"]);

export function WorktreeReview({
  sessionId,
  onChanged,
  client: injected,
  onStatus,
}: WorktreeReviewProps) {
  const { t } = useCopy();
  const client = useMemo(() => injected ?? createDeliveryApiClient(), [injected]);
  const id = useId();
  const [detail, setDetail] = useState<DeliveryWorktreeDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const busy = loading || busyAction !== null;
  const [checkCommands, setCheckCommands] = useState<CheckDraft[]>([]);
  const [invalidatedPreviewId, setInvalidatedPreviewId] = useState<string | null>(null);
  const [syncNotice, setSyncNotice] = useState(false);
  const [confirmingMerge, setConfirmingMerge] = useState(false);
  const [confirmingCleanup, setConfirmingCleanup] = useState(false);
  const [confirmingDiscard, setConfirmingDiscard] = useState(false);
  const [discardAcknowledged, setDiscardAcknowledged] = useState(false);
  const loadRequest = useRef(0);
  const operationKeys = useRef(new DeliveryOperationKeys());

  const load = useCallback(async () => {
    const request = ++loadRequest.current;
    setLoading(true);
    setLoadError(null);
    setActionError(null);
    try {
      const response = await client.getSessionDeliveryWorktree(sessionId);
      if (loadRequest.current !== request) return;
      setDetail(response);
      setInvalidatedPreviewId(null);
      setSyncNotice(false);
      setConfirmingMerge(false);
      setConfirmingCleanup(false);
      setConfirmingDiscard(false);
    } catch (error) {
      if (loadRequest.current === request) {
        setLoadError(deliveryErrorMessage(error, t("delivery.worktree.loadError")));
      }
    } finally {
      if (loadRequest.current === request) setLoading(false);
    }
  }, [client, sessionId, t]);

  useEffect(() => {
    if (detail) onStatus?.(detail.worktree.workspace_id, detail.worktree.status);
  }, [detail, onStatus]);

  useEffect(() => {
    setDetail(null);
    setCheckCommands([]);
    void load();
    return () => {
      loadRequest.current += 1;
    };
  }, [load]);

  async function refreshWorktree(worktreeId: string) {
    const refreshed = await client.getDeliveryWorktree(worktreeId);
    setLoadError(null);
    setDetail(refreshed);
  }

  async function reconcileAfterError(previous: DeliveryWorktreeDetail, error: unknown) {
    // A failed request can still leave a durable sync, merge or cleanup intent.
    setActionError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    setConfirmingMerge(false);
    setConfirmingCleanup(false);
    setConfirmingDiscard(false);
    setDiscardAcknowledged(false);
    setInvalidatedPreviewId(previous.latest_preview?.id ?? null);
    try {
      await refreshWorktree(previous.worktree.id);
    } catch (refreshError) {
      setLoadError(deliveryErrorMessage(refreshError, t("delivery.worktree.loadError")));
    }
  }

  async function createPreview(event?: FormEvent<HTMLFormElement>) {
    event?.preventDefault();
    if (!detail || busy) return;
    if (checkCommands.some((check) =>
      !check.command.trim() || !Number.isSafeInteger(check.timeout_ms) ||
      check.timeout_ms < 1 || check.timeout_ms > 3_600_000
    )) {
      setActionError(t("delivery.worktree.invalidChecks"));
      return;
    }
    const worktreeId = detail.worktree.id;
    setBusyAction("preview");
    setActionError(null);
    setSyncNotice(false);
    setConfirmingMerge(false);
    try {
      const preview = await client.createDeliveryPreview(worktreeId, {
        check_commands: checkCommands.map((check) => ({
          ...check,
          command: check.command.trim(),
        })),
      });
      // Keep the batch validation until the server returns its replacement.
      // A successful manual command cannot override a failed batch report.
      setDetail((current) => current ? {
        ...current,
        latest_preview: preview,
        latest_validation: current.latest_validation?.attempt_id ? current.latest_validation : undefined,
      } : current);
      setInvalidatedPreviewId(null);
      onChanged?.();
      try {
        await refreshWorktree(worktreeId);
      } catch (error) {
        setActionError(deliveryErrorMessage(error, t("delivery.actionFailed")));
      }
    } catch (error) {
      await reconcileAfterError(detail, error);
    } finally {
      setBusyAction(null);
    }
  }

  async function performKeyedAction(
    scope: "synchronize" | "recover" | "revalidate",
    action: (key: string) => Promise<DeliveryWorktreeDetail>,
  ) {
    if (!detail || busy) return;
    setBusyAction(scope);
    setActionError(null);
    setConfirmingMerge(false);
    setSyncNotice(false);
    const idempotencyKey = operationKeys.current.get(`${scope}:${detail.worktree.id}`);
    try {
      const previousPreviewId = detail.latest_preview?.id ?? null;
      const updated = await action(idempotencyKey);
      setDetail(updated);
      setInvalidatedPreviewId(scope === "recover" ? null : previousPreviewId);
      setSyncNotice(scope === "synchronize" && updated.worktree.status === "active");
      operationKeys.current.complete(`${scope}:${detail.worktree.id}`);
      onChanged?.();
    } catch (error) {
      await reconcileAfterError(detail, error);
    } finally {
      setBusyAction(null);
    }
  }

  async function approveMerge() {
    const preview = detail?.latest_preview;
    if (!detail || !preview || busy || !canApproveDeliveryMerge(detail, invalidatedPreviewId)) return;
    setBusyAction("merge");
    setActionError(null);
    try {
      const updated = await client.approveDeliveryMerge(detail.worktree.id, {
        preview_id: preview.id,
        preview_fingerprint: preview.fingerprint,
      });
      setDetail(updated);
      setConfirmingMerge(false);
      setInvalidatedPreviewId(null);
      onChanged?.();
    } catch (error) {
      await reconcileAfterError(detail, error);
    } finally {
      setBusyAction(null);
    }
  }

  async function cleanup() {
    if (!detail || busy) return;
    setBusyAction("cleanup");
    setActionError(null);
    try {
      const updated = await client.cleanupDeliveryWorktree(detail.worktree.id, {
        acknowledge_unmerged_changes: false,
      });
      setDetail(updated);
      setConfirmingCleanup(false);
      onChanged?.();
    } catch (error) {
      await reconcileAfterError(detail, error);
    } finally {
      setBusyAction(null);
    }
  }

  async function discard() {
    if (!detail || busy || !discardAcknowledged) return;
    setBusyAction("discard");
    setActionError(null);
    try {
      const updated = await client.discardDeliveryWorktree(detail.worktree.id, {
        acknowledge_unmerged_changes: true,
      });
      setDetail(updated);
      setConfirmingDiscard(false);
      setDiscardAcknowledged(false);
      onChanged?.();
    } catch (error) {
      await reconcileAfterError(detail, error);
    } finally {
      setBusyAction(null);
    }
  }

  const preview = detail?.latest_preview ?? null;
  const validation = detail?.latest_validation ?? null;
  const stale = detail ? isDeliveryPreviewStale(detail, invalidatedPreviewId) : false;
  const mergeRequirements = detail ? deliveryMergeRequirements(detail, invalidatedPreviewId) : [];
  const status = detail?.worktree.status;
  const needsMergeRecovery = detail?.merge_approved && (
    status === "needs_review" || MERGE_IN_FLIGHT_STATUSES.has(detail.worktree.status)
  );
  const canEdit = detail && !detail.merge_approved && !isReadOnlyDelivery(detail.worktree.status);
  const pendingCleanup = status === "cleaning" ? detail?.worktree.cleanup_status : null;

  return (
    <section className="worktree-review" aria-labelledby={`${id}-title`} aria-busy={busy}>
      <header className="delivery-header">
        <div>
          <h1 id={`${id}-title`}>{t("delivery.worktree.title")}</h1>
          {detail ? <p className="delivery-lede">{t(detail.is_batch ? "delivery.worktree.lede" : "delivery.worktree.manualLede")}</p> : null}
        </div>
        <button type="button" className="secondary" onClick={() => void load()} disabled={busy}>
          {loading ? t("delivery.refreshing") : t("delivery.worktree.refresh")}
        </button>
      </header>
      {loading ? <p className="delivery-empty" role="status">{t("delivery.worktree.loading")}</p> : null}
      {loadError ? (
        <div className="delivery-error" role="alert">
          <span>{loadError}</span>
          <button type="button" className="secondary" onClick={() => void load()} disabled={busy}>{t("delivery.retryLoad")}</button>
        </div>
      ) : null}
      {actionError ? <div className="delivery-error" role="alert">{actionError}</div> : null}

      {detail ? (
        <>
          <section className="delivery-card" aria-label={t("delivery.worktree.title")}>
            <div className="delivery-card__heading">
              <h2>{detail.worktree.workspace_name}</h2>
              <DeliveryStatusBadge kind="worktree" status={detail.worktree.status} />
            </div>
            <dl className="delivery-facts">
              <Fact label={t("delivery.worktree.originalProject")} value={detail.worktree.origin_root} path />
              <Fact label={t("delivery.worktree.targetBranch")} value={detail.worktree.target_branch} />
              <Fact label={t("delivery.worktree.baseCommit")} value={detail.worktree.base_commit} mono />
              <Fact label={t("delivery.worktree.worktreeBranch")} value={detail.worktree.worktree_branch} />
              <Fact label={t("delivery.worktree.worktreePath")} value={detail.worktree.worktree_path} path />
              {detail.worktree.delivered_commit ? <Fact label={t("delivery.worktree.deliveredCommit")} value={detail.worktree.delivered_commit} mono /> : null}
              {detail.worktree.cleanup_status ? <Fact label={t("delivery.worktree.cleanupStatus")} value={detail.worktree.cleanup_status} /> : null}
            </dl>
            {detail.worktree.recovery_reason ? (
              <p className="delivery-error delivery-wrap">{t("delivery.worktree.recoveryReason")}: {detail.worktree.recovery_reason}</p>
            ) : null}
          </section>

          <DeliveryPhases detail={detail} stale={stale} />

          {detail.is_batch ? (
            <section className="delivery-card">
              <h2>{t("delivery.worktree.phaseAgent")}</h2>
              <p>{detail.agent_completed ? t("delivery.worktree.agentComplete") : t("delivery.worktree.agentIncomplete")}</p>
            </section>
          ) : null}

          {needsMergeRecovery ? (
            <div className="delivery-actions">
              <button type="button" disabled={busy} onClick={() => void performKeyedAction("recover", (key) => client.recoverDeliveryWorktree(detail.worktree.id, { idempotency_key: key }))}>
                {busyAction === "recover" ? t("delivery.worktree.recovering") : t("delivery.worktree.recover")}
              </button>
            </div>
          ) : null}

          {canEdit ? (
            <form className="delivery-card" onSubmit={(event) => void createPreview(event)}>
              <div className="delivery-section-heading">
                <div>
                  <h2>{t("delivery.worktree.checkCommands")}</h2>
                  <p>{t("delivery.worktree.checkCommandsHint")}</p>
                  <p className="delivery-meta">{t("delivery.plan.checkPolicy")}</p>
                </div>
                <button type="button" className="secondary" disabled={busy || checkCommands.length >= 16} onClick={() => setCheckCommands((current) => [...current, { command: "", timeout_ms: DEFAULT_CHECK_TIMEOUT }])}>
                  {t("delivery.worktree.addCheck")}
                </button>
              </div>
              <fieldset disabled={busy}>
                {checkCommands.map((check, index) => (
                  <div className="delivery-check-editor" key={index}>
                    <div className="delivery-form-grid">
                      <div className="delivery-field delivery-field--wide">
                        <label htmlFor={`${id}-check-command-${index}`}>{t("delivery.worktree.checkCommand")}</label>
                        <input className="delivery-code-input" id={`${id}-check-command-${index}`} value={check.command} onChange={(event) => setCheckCommands((current) => current.map((entry, entryIndex) => entryIndex === index ? { ...entry, command: event.target.value } : entry))} />
                      </div>
                      <div className="delivery-field">
                        <label htmlFor={`${id}-check-timeout-${index}`}>{t("delivery.worktree.checkTimeout")}</label>
                        <input id={`${id}-check-timeout-${index}`} type="number" min={1} max={3_600_000} value={check.timeout_ms} onChange={(event) => setCheckCommands((current) => current.map((entry, entryIndex) => entryIndex === index ? { ...entry, timeout_ms: Number(event.target.value) } : entry))} />
                      </div>
                    </div>
                    <button type="button" className="danger" onClick={() => setCheckCommands((current) => current.filter((_, entryIndex) => entryIndex !== index))}>
                      {t("delivery.worktree.removeCheck", { index: index + 1 })}
                    </button>
                  </div>
                ))}
              </fieldset>
              <div className="delivery-actions">
                <button type="submit" disabled={busy}>
                  {busyAction === "preview" ? t("delivery.worktree.creatingPreview") : t("delivery.worktree.createPreview")}
                </button>
                <button type="button" className="secondary" disabled={busy} onClick={() => void performKeyedAction("synchronize", (key) => client.synchronizeDeliveryWorktree(detail.worktree.id, { idempotency_key: key }))}>
                  {busyAction === "synchronize" ? t("delivery.worktree.syncing") : t("delivery.worktree.syncTarget")}
                </button>
              </div>
              {detail.can_revalidate ? (
                <div className="delivery-notice">
                  <p>{t("delivery.worktree.revalidateDescription")}</p>
                  <button type="button" className="secondary" disabled={busy} onClick={() => void performKeyedAction("revalidate", (key) => client.revalidateDeliveryWorktree(detail.worktree.id, { idempotency_key: key }))}>
                    {busyAction === "revalidate" ? t("delivery.worktree.revalidating") : t("delivery.worktree.revalidate")}
                  </button>
                </div>
              ) : null}
            </form>
          ) : null}

          {syncNotice ? <p className="delivery-notice" role="status">{t("delivery.worktree.syncThenPreview")}</p> : null}
          {status === "cleaned" ? (
            <p className="delivery-notice">{t("delivery.worktree.historyAfterCleanup")}</p>
          ) : null}

          <section className="delivery-card" aria-labelledby={`${id}-preview-title`}>
            <div className="delivery-section-heading">
              <div>
                <h2 id={`${id}-preview-title`}>{t("delivery.worktree.previewTitle")}</h2>
                <p>{t("delivery.worktree.previewDescription")}</p>
              </div>
              {stale ? <span className="delivery-status" data-tone="danger">{t("delivery.worktree.stale")}</span> : null}
            </div>
            {stale ? <p className="delivery-error">{t("delivery.worktree.staleBody")}</p> : null}
            {preview ? <PreviewEvidence preview={preview} /> : <p className="delivery-empty">{t("delivery.worktree.noPreview")}</p>}
          </section>

          {requiresDeliveryValidation(detail) ? <ValidationEvidence validation={validation} preview={preview} /> : null}

          {canEdit ? (
            <section className="delivery-card delivery-merge" aria-labelledby={`${id}-merge-title`}>
              <h2 id={`${id}-merge-title`}>{t("delivery.worktree.mergeTitle")}</h2>
              <p>{t("delivery.worktree.mergeDescription")}</p>
              {mergeRequirements.length > 0 ? (
                <ul className="delivery-requirements">
                  {mergeRequirements.map((requirement) => <li key={requirement}>{t(`delivery.worktree.${requirement}`)}</li>)}
                </ul>
              ) : <p className="delivery-success">{t("delivery.worktree.mergeReady")}</p>}
              {!confirmingMerge ? (
                <button type="button" disabled={busy || mergeRequirements.length > 0} onClick={() => {
                  setConfirmingMerge(true);
                  setConfirmingCleanup(false);
                  setConfirmingDiscard(false);
                }}>
                  {t("delivery.worktree.approveMerge")}
                </button>
              ) : (
                <div className="delivery-confirmation" role="group" aria-label={t("delivery.worktree.confirmMerge")}>
                  <strong>{t("delivery.worktree.confirmMerge")}</strong>
                  <p>{t("delivery.worktree.confirmMergeBody", { preview: preview?.id ?? "", branch: detail.worktree.target_branch })}</p>
                  <div className="delivery-actions">
                    <button type="button" className="secondary" disabled={busy} onClick={() => setConfirmingMerge(false)}>{t("delivery.cancel")}</button>
                    <button type="button" className="danger" disabled={busy || !preview} onClick={() => void approveMerge()}>
                      {busyAction === "merge" ? t("delivery.worktree.merging") : t("delivery.worktree.confirmMergeSubmit")}
                    </button>
                  </div>
                </div>
              )}
            </section>
          ) : null}

          {status === "delivered" || pendingCleanup === "cleaning" ? (
            <section className="delivery-card">
              <h2>{t("delivery.worktree.cleanup")}</h2>
              <p>{t("delivery.worktree.cleanupBody")}</p>
              {!confirmingCleanup ? (
                <button type="button" className="secondary" disabled={busy} onClick={() => {
                  setConfirmingCleanup(true);
                  setConfirmingMerge(false);
                  setConfirmingDiscard(false);
                }}>{t("delivery.worktree.cleanup")}</button>
              ) : (
                <ConfirmationActions
                  label={t("delivery.worktree.confirmCleanup")}
                  busy={busy}
                  busyLabel={t("delivery.worktree.cleaning")}
                  confirmLabel={t("delivery.worktree.confirmCleanup")}
                  onCancel={() => setConfirmingCleanup(false)}
                  onConfirm={() => void cleanup()}
                />
              )}
            </section>
          ) : null}

          {canEdit || pendingCleanup === "discarding" ? (
            <section className="delivery-card delivery-danger-zone">
              <h2>{t("delivery.worktree.discard")}</h2>
              <p>{t("delivery.worktree.discardBody")}</p>
              {!confirmingDiscard ? (
                <button type="button" className="danger" disabled={busy} onClick={() => {
                  setConfirmingDiscard(true);
                  setConfirmingMerge(false);
                  setConfirmingCleanup(false);
                  setDiscardAcknowledged(false);
                }}>{t("delivery.worktree.discard")}</button>
              ) : (
                <div className="delivery-confirmation">
                  <label className="delivery-checkbox" htmlFor={`${id}-discard-acknowledge`}>
                    <input id={`${id}-discard-acknowledge`} type="checkbox" checked={discardAcknowledged} disabled={busy} onChange={(event) => setDiscardAcknowledged(event.target.checked)} />
                    <span>{t("delivery.worktree.acknowledgeDiscard")}</span>
                  </label>
                  <ConfirmationActions
                    label={t("delivery.worktree.confirmDiscard")}
                    busy={busy}
                    confirmDisabled={!discardAcknowledged}
                    busyLabel={t("delivery.worktree.discarding")}
                    confirmLabel={t("delivery.worktree.confirmDiscard")}
                    onCancel={() => {
                      setConfirmingDiscard(false);
                      setDiscardAcknowledged(false);
                    }}
                    onConfirm={() => void discard()}
                  />
                </div>
              )}
            </section>
          ) : null}
        </>
      ) : null}
    </section>
  );
}

function Fact({ label, value, path = false, mono = false }: { label: string; value: string; path?: boolean; mono?: boolean }) {
  return (
    <div className="delivery-fact">
      <dt>{label}</dt>
      <dd className={`${path ? "delivery-path " : ""}${mono ? "delivery-mono " : ""}delivery-wrap`}>{value}</dd>
    </div>
  );
}

function DeliveryPhases({ detail, stale }: { detail: DeliveryWorktreeDetail; stale: boolean }) {
  const { t } = useCopy();
  const delivered = detail.worktree.status === "delivered" || detail.worktree.status === "cleaned" || Boolean(detail.worktree.delivered_commit);
  const merged = delivered || detail.merge_approved || MERGE_IN_FLIGHT_STATUSES.has(detail.worktree.status);
  const validated = !stale && hasPassedDeliveryDiskValidation(detail);
  const phases = [
    detail.is_batch
      ? { key: "phaseAgent", done: detail.agent_completed }
      : { key: "phasePreview", done: Boolean(detail.latest_preview) && !stale },
    { key: "phaseValidation", done: validated, optional: !requiresDeliveryValidation(detail) },
    { key: "phaseMerge", done: merged },
    { key: "phaseDelivered", done: delivered },
  ];
  const current = phases.findIndex((phase) => !phase.done && !phase.optional);
  return (
    <section className="delivery-card">
      <h2>{t("delivery.worktree.phasesTitle")}</h2>
      <ol className="delivery-phases">
        {phases.map((phase, index) => {
          let label = t("delivery.worktree.phasePending");
          if (phase.optional) label = t("delivery.worktree.checksOptional");
          else if (phase.done) label = t("delivery.worktree.phaseDone");
          else if (index === current) label = t("delivery.worktree.phaseCurrent");
          return (
            <li key={phase.key} data-done={phase.done ? "true" : undefined} aria-current={index === current ? "step" : undefined}>
              <strong>{t(`delivery.worktree.${phase.key}`)}</strong>
              <span>{label}</span>
            </li>
          );
        })}
      </ol>
    </section>
  );
}

function PreviewEvidence({ preview }: { preview: DeliveryPreview }) {
  const { t } = useCopy();
  return (
    <div className="delivery-preview">
      <section>
        <h3>{t("delivery.worktree.files", { count: preview.files.length })}</h3>
        {preview.files.length === 0 ? <p className="delivery-empty">{t("delivery.worktree.noFiles")}</p> : (
          <ul className="delivery-file-list">
            {preview.files.map((file) => (
              <li key={file.path}>
                <span className="delivery-path delivery-wrap">{file.path}</span>
                <span>{file.status} · +{file.additions} −{file.deletions}{file.binary ? ` · ${t("delivery.worktree.binary")}` : ""}</span>
              </li>
            ))}
          </ul>
        )}
      </section>
      <section>
        <h3>{t("delivery.worktree.diff")}</h3>
        {preview.diff ? <pre className="delivery-diff delivery-wrap" tabIndex={0}>{preview.diff}</pre> : <p className="delivery-empty">{t("delivery.worktree.noDiff")}</p>}
        {preview.diff_truncated ? <p className="delivery-notice">{t("delivery.worktree.diffTruncated")}</p> : null}
      </section>
      <OriginChanges title={t("delivery.worktree.dirtyTitle")} body={t("delivery.worktree.dirtyBody")} changes={preview.origin_changes} />
      <OriginChanges title={t("delivery.worktree.blockersTitle")} changes={preview.merge_blockers} />
      {preview.conflict_files.length > 0 ? (
        <section className="delivery-subsection">
          <h3>{t("delivery.worktree.conflictsTitle")}</h3>
          <p>{t("delivery.worktree.conflictsBody")}</p>
          <ul className="delivery-path-list">{preview.conflict_files.map((path) => <li className="delivery-path delivery-wrap" key={path}>{path}</li>)}</ul>
        </section>
      ) : null}
    </div>
  );
}

function OriginChanges({ title, body, changes }: { title: string; body?: string; changes: readonly DeliveryOriginChange[] }) {
  const { t } = useCopy();
  if (changes.length === 0) return null;
  return (
    <section className="delivery-subsection">
      <h3>{title}</h3>
      {body ? <p>{body}</p> : null}
      <ul className="delivery-file-list">
        {changes.map((change) => (
          <li key={change.path}>
            <span className="delivery-path delivery-wrap">{change.path}</span>
            <span>{[
              change.staged ? t("delivery.worktree.staged") : null,
              change.unstaged ? t("delivery.worktree.unstaged") : null,
              change.untracked ? t("delivery.worktree.untracked") : null,
            ].filter(Boolean).join(" · ")}</span>
          </li>
        ))}
      </ul>
    </section>
  );
}

function ValidationEvidence({ validation, preview }: { validation: DeliveryValidationReport | null; preview: DeliveryPreview | null }) {
  const { t } = useCopy();
  const checks = validation && validation.checks.length > 0 ? validation.checks : preview?.checks ?? [];
  const hasEvidence = validation !== null || checks.length > 0;
  return (
    <section className="delivery-card" aria-label={t("delivery.worktree.validationTitle")}>
      <div className="delivery-section-heading">
        <h2>{t("delivery.worktree.validationTitle")}</h2>
        {validation ? <DeliveryStatusBadge kind="validation" status={validation.status} /> : null}
      </div>
      {!hasEvidence ? <p className="delivery-empty">{t("delivery.worktree.noValidation")}</p> : (
        <>
          {validation && validation.failure_reasons.length > 0 ? (
            <div className="delivery-error">
              <strong>{t("delivery.worktree.validationFailure")}</strong>
              <ul>{validation.failure_reasons.map((reason) => <li className="delivery-wrap" key={reason}>{reason}</li>)}</ul>
            </div>
          ) : null}
          <section className="delivery-subsection">
            <h3>{t("delivery.worktree.artifactsTitle")}</h3>
            {!validation || validation.artifacts.length === 0 ? <p>{t("delivery.worktree.noArtifacts")}</p> : validation.artifacts.map((artifact) => (
              <details className="delivery-output" key={artifact.path}>
                <summary className="delivery-wrap">{artifact.path}</summary>
                <p>{!artifact.exists || !artifact.regular_file ? t("delivery.worktree.artifactMissing") : artifact.changed_from_baseline ? t("delivery.worktree.artifactChanged") : t("delivery.worktree.artifactUnchanged")}</p>
                {artifact.failure_reasons.length > 0 ? <ul>{artifact.failure_reasons.map((reason) => <li key={reason}>{reason}</li>)}</ul> : null}
                {artifact.content ? <pre className="delivery-code-block delivery-wrap">{artifact.content}</pre> : null}
              </details>
            ))}
          </section>
          <section className="delivery-subsection">
            <h3>{t("delivery.worktree.checksTitle")}</h3>
            {checks.length === 0 ? <p>{t("delivery.worktree.noChecks")}</p> : checks.map((check) => (
              <details className="delivery-output" key={check.command} open={check.exit_code !== 0}>
                <summary className="delivery-wrap">{check.command}</summary>
                <p>{check.exit_code == null ? t("delivery.worktree.checkNoExit") : t("delivery.worktree.checkExit", { code: check.exit_code })}{check.truncated ? ` · ${t("delivery.worktree.outputTruncated")}` : ""}</p>
                {check.failure_reason ? <p className="delivery-error delivery-wrap">{check.failure_reason}</p> : null}
                <h4>{t("delivery.worktree.stdout")}</h4>
                <pre className="delivery-code-block delivery-wrap" tabIndex={0}>{check.stdout}</pre>
                <h4>{t("delivery.worktree.stderr")}</h4>
                <pre className="delivery-code-block delivery-wrap" tabIndex={0}>{check.stderr}</pre>
              </details>
            ))}
          </section>
        </>
      )}
    </section>
  );
}

function ConfirmationActions({
  label,
  busy,
  confirmDisabled = false,
  busyLabel,
  confirmLabel,
  onCancel,
  onConfirm,
}: {
  label: string;
  busy: boolean;
  confirmDisabled?: boolean;
  busyLabel: string;
  confirmLabel: string;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const { t } = useCopy();
  return (
    <div className="delivery-confirmation" role="group" aria-label={label}>
      <strong>{label}</strong>
      <div className="delivery-actions">
        <button type="button" className="secondary" disabled={busy} onClick={onCancel}>{t("delivery.cancel")}</button>
        <button type="button" className="danger" disabled={busy || confirmDisabled} onClick={onConfirm}>{busy ? busyLabel : confirmLabel}</button>
      </div>
    </div>
  );
}
