"use client";

import {
  type FormEvent,
  type KeyboardEvent,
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
  DeliveryBatch,
  DeliveryBatchItem,
  DeliveryCompareResponse,
  DeliveryGroup,
  DeliveryItemStatus,
  DeliveryPlan,
  DeliveryPlanInput,
  DeliveryPlanRepositoryInput,
  DeliveryRolloutPolicy,
  ProductApprovalPreference,
} from "../product/product-api-types";
import type { WorkspaceRecord } from "../state/product-types";
import {
  canStopDeliveryItem,
  createDeliveryOperationKey,
  currentDeliveryAttempt,
  DeliveryOperationKeys,
  DeliveryStatusBadge,
  deliveryErrorMessage,
  isDeliveryItemRetryable,
  triggerDeliveryDownload,
} from "./shared";
import "./delivery.css";

type DeliveryTab = "plans" | "batches" | "compare";

interface RepositoryDraft {
  workspace_id: string;
  target_branch: string;
  parametersJson: string;
  approval_policy: ProductApprovalPreference | "";
}

interface ArtifactDraft {
  path: string;
  required_text: string[];
  must_change: boolean;
  max_bytes: number;
}

interface CheckDraft {
  command: string;
  timeout_ms: number;
}

interface PlanDraft {
  planId: string | null;
  revision: number;
  name: string;
  task: string;
  skillRefs: string;
  artifacts: ArtifactDraft[];
  checks: CheckDraft[];
  repositories: RepositoryDraft[];
}

interface LaunchItemDraft {
  workspace_id: string;
  included: boolean;
  group: DeliveryGroup;
  target_branch: string;
}

interface LaunchDraft {
  plan: DeliveryPlan;
  concurrency: string;
  rolloutPolicy: DeliveryRolloutPolicy;
  items: LaunchItemDraft[];
  idempotencyKey: string;
}

export interface DeliveryCenterProps {
  workspaces: readonly WorkspaceRecord[];
  onOpenSession: (workspaceId: string, sessionId: string) => void;
  initialBatchId?: string;
  /** Optional injection for isolated unit tests; production uses the same-origin client. */
  client?: DeliveryApiClient;
}

const DELIVERY_TABS: readonly DeliveryTab[] = ["plans", "batches", "compare"];
const MAX_DELIVERY_CONCURRENCY = 16;
const DEFAULT_CHECK_TIMEOUT = 30_000;
const DEFAULT_ARTIFACT_MAX_BYTES = 1024 * 1024;

function newPlanDraft(workspaces: readonly WorkspaceRecord[]): PlanDraft {
  return {
    planId: null,
    revision: 0,
    name: "",
    task: "",
    skillRefs: "",
    artifacts: [],
    checks: [],
    repositories: workspaces[0]
      ? [{
          workspace_id: workspaces[0].id,
          target_branch: "main",
          parametersJson: "{}",
          approval_policy: "",
        }]
      : [],
  };
}

function draftFromPlan(plan: DeliveryPlan): PlanDraft {
  return {
    planId: plan.id,
    revision: plan.revision,
    name: plan.name,
    task: plan.task,
    skillRefs: plan.skill_refs.join("\n"),
    artifacts: plan.artifacts.map((artifact) => ({
      ...artifact,
      required_text: [...(artifact.required_text ?? [])],
      must_change: artifact.must_change ?? false,
      max_bytes: artifact.max_bytes ?? DEFAULT_ARTIFACT_MAX_BYTES,
    })),
    checks: plan.checks.map((check) => ({
      command: check.command,
      timeout_ms: check.timeout_ms ?? DEFAULT_CHECK_TIMEOUT,
    })),
    repositories: plan.repositories.map((repository) => ({
      workspace_id: repository.workspace_id,
      target_branch: repository.target_branch,
      parametersJson: JSON.stringify(repository.parameters ?? {}, null, 2),
      approval_policy: repository.approval_policy ?? "",
    })),
  };
}

function splitLines(value: string): string[] {
  return [...new Set(value.split("\n").map((line) => line.trim()).filter(Boolean))];
}

function upsertBatch(batches: readonly DeliveryBatch[], next: DeliveryBatch): DeliveryBatch[] {
  const exists = batches.some((batch) => batch.id === next.id);
  const updated = exists
    ? batches.map((batch) => batch.id === next.id ? next : batch)
    : [next, ...batches];
  return [...updated].sort((left, right) => right.updated_at.localeCompare(left.updated_at));
}

export function DeliveryCenter({
  workspaces,
  onOpenSession,
  initialBatchId,
  client: injected,
}: DeliveryCenterProps) {
  const { t } = useCopy();
  const client = useMemo(() => injected ?? createDeliveryApiClient(), [injected]);
  const tabId = useId();
  const [activeTab, setActiveTab] = useState<DeliveryTab>(initialBatchId ? "batches" : "plans");
  const [plans, setPlans] = useState<DeliveryPlan[]>([]);
  const [batches, setBatches] = useState<DeliveryBatch[]>([]);
  const [catalogLoading, setCatalogLoading] = useState(true);
  const [catalogLoaded, setCatalogLoaded] = useState(false);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const catalogRequest = useRef(0);

  const [planDraft, setPlanDraft] = useState<PlanDraft | null>(null);
  const [planBusy, setPlanBusy] = useState(false);
  const [planError, setPlanError] = useState<string | null>(null);
  const [planNotice, setPlanNotice] = useState<string | null>(null);
  const [launchDraft, setLaunchDraft] = useState<LaunchDraft | null>(null);
  const [launchBusy, setLaunchBusy] = useState(false);
  const [launchError, setLaunchError] = useState<string | null>(null);

  const [selectedBatchId, setSelectedBatchId] = useState<string | null>(initialBatchId ?? null);
  const [selectedBatch, setSelectedBatch] = useState<DeliveryBatch | null>(null);
  const [batchDetailLoading, setBatchDetailLoading] = useState(false);
  const [batchDetailError, setBatchDetailError] = useState<string | null>(null);
  const batchRequest = useRef(0);
  const initialBatchHandled = useRef(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const operationKeys = useRef(new DeliveryOperationKeys());
  const [selectedRetryIds, setSelectedRetryIds] = useState<string[]>([]);
  const retryKey = useRef<string | null>(null);

  const [compareLeft, setCompareLeft] = useState("");
  const [compareRight, setCompareRight] = useState("");
  const [compareLoading, setCompareLoading] = useState(false);
  const [compareError, setCompareError] = useState<string | null>(null);
  const [compareResult, setCompareResult] = useState<DeliveryCompareResponse | null>(null);

  const workspaceNames = useMemo(
    () => new Map(workspaces.map((workspace) => [workspace.id, workspace.displayName])),
    [workspaces],
  );

  const loadCatalog = useCallback(async () => {
    const request = ++catalogRequest.current;
    setCatalogLoading(true);
    setCatalogError(null);
    try {
      const [planResponse, batchResponse] = await Promise.all([
        client.listDeliveryPlans(),
        client.listDeliveryBatches(),
      ]);
      if (catalogRequest.current !== request) return;
      setPlans(planResponse.plans);
      setBatches(batchResponse.batches);
      setCatalogLoaded(true);
    } catch (error) {
      if (catalogRequest.current === request) {
        setCatalogError(deliveryErrorMessage(error, t("delivery.loadError")));
      }
    } finally {
      if (catalogRequest.current === request) setCatalogLoading(false);
    }
  }, [client, t]);

  useEffect(() => {
    void loadCatalog();
    return () => {
      catalogRequest.current += 1;
    };
  }, [loadCatalog]);

  const applyBatch = useCallback((batch: DeliveryBatch) => {
    batchRequest.current += 1;
    setBatches((current) => upsertBatch(current, batch));
    setSelectedBatchId(batch.id);
    setSelectedBatch(batch);
    setBatchDetailError(null);
    setBatchDetailLoading(false);
  }, []);

  const openBatch = useCallback(async (batchId: string, silent = false) => {
    const request = ++batchRequest.current;
    if (!silent) {
      setActiveTab("batches");
      setSelectedBatchId(batchId);
      setSelectedBatch((current) => current?.id === batchId ? current : null);
      setBatchDetailLoading(true);
      setActionError(null);
    }
    setBatchDetailError(null);
    try {
      const batch = await client.getDeliveryBatch(batchId);
      if (batchRequest.current !== request) return;
      setSelectedBatch(batch);
      setBatches((current) => upsertBatch(current, batch));
    } catch (error) {
      if (batchRequest.current === request) {
        setBatchDetailError(deliveryErrorMessage(error, t("delivery.batch.detailError")));
      }
    } finally {
      if (!silent && batchRequest.current === request) setBatchDetailLoading(false);
    }
  }, [client, t]);

  useEffect(() => {
    if (!catalogLoaded || activeTab !== "batches" || initialBatchHandled.current) return;
    const batchId = selectedBatchId ?? batches[0]?.id;
    if (!batchId) return;
    initialBatchHandled.current = true;
    if (!selectedBatch) void openBatch(batchId);
  }, [activeTab, batches, catalogLoaded, selectedBatchId, selectedBatch, openBatch]);

  useEffect(() => {
    if (activeTab !== "batches" || !selectedBatchId || batchDetailLoading || busyAction ||
      selectedBatch?.status === "completed") return;
    let stopped = false;
    let inFlight = false;
    const refresh = async () => {
      if (stopped || inFlight || document.hidden) return;
      inFlight = true;
      try {
        await openBatch(selectedBatchId, true);
      } finally {
        inFlight = false;
      }
    };
    const timer = window.setInterval(() => void refresh(), 1000);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [activeTab, openBatch, selectedBatchId, selectedBatch?.status, batchDetailLoading, busyAction]);

  useEffect(() => {
    setSelectedRetryIds([]);
    retryKey.current = null;
  }, [selectedBatchId]);

  useEffect(() => {
    setCompareLeft((current) =>
      batches.some((batch) => batch.id === current) ? current : batches[0]?.id ?? "",
    );
    setCompareRight((current) =>
      batches.some((batch) => batch.id === current) && current !== compareLeft
        ? current
        : batches.find((batch) => batch.id !== (compareLeft || batches[0]?.id))?.id ?? "",
    );
  }, [batches, compareLeft]);

  async function savePlan(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!planDraft || planBusy) return;
    const parsed = planRequestFromDraft(planDraft, t);
    if ("error" in parsed) {
      setPlanError(parsed.error);
      return;
    }
    setPlanBusy(true);
    setPlanError(null);
    setPlanNotice(null);
    try {
      const saved = planDraft.planId
        ? await client.updateDeliveryPlan(planDraft.planId, parsed.request)
        : await client.createDeliveryPlan(parsed.request);
      setPlans((current) => {
        const exists = current.some((plan) => plan.id === saved.id);
        return exists
          ? current.map((plan) => plan.id === saved.id ? saved : plan)
          : [saved, ...current];
      });
      setPlanDraft(null);
      setPlanNotice(t("delivery.plan.saved"));
    } catch (error) {
      setPlanError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    } finally {
      setPlanBusy(false);
    }
  }

  function startLaunch(plan: DeliveryPlan) {
    setPlanDraft(null);
    setLaunchDraft({
      plan,
      concurrency: "2",
      rolloutPolicy: "manual",
      items: plan.repositories.map((repository, index) => ({
        workspace_id: repository.workspace_id,
        included: true,
        group: index === 0 ? "pilot" : "rollout",
        target_branch: repository.target_branch,
      })),
      idempotencyKey: createDeliveryOperationKey(`launch:${plan.id}`),
    });
    setLaunchError(null);
  }

  async function startBatch(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!launchDraft || launchBusy) return;
    const items = launchDraft.items.filter((item) => item.included);
    if (items.length === 0) {
      setLaunchError(t("delivery.launch.validationEmpty"));
      return;
    }
    const concurrency = Number(launchDraft.concurrency);
    if (!Number.isSafeInteger(concurrency) || concurrency < 1 || concurrency > MAX_DELIVERY_CONCURRENCY) {
      setLaunchError(t("delivery.launch.validationConcurrency", { max: MAX_DELIVERY_CONCURRENCY }));
      return;
    }
    setLaunchBusy(true);
    setLaunchError(null);
    setActionError(null);
    try {
      const batch = await client.createDeliveryBatch({
        plan_id: launchDraft.plan.id,
        expected_revision: launchDraft.plan.revision,
        concurrency_limit: concurrency,
        rollout_policy: launchDraft.rolloutPolicy,
        items: items.map((item) => ({
          workspace_id: item.workspace_id,
          group: item.group,
          target_branch: item.target_branch,
        })),
        idempotency_key: launchDraft.idempotencyKey,
      });
      applyBatch(batch);
      setLaunchDraft(null);
      setActiveTab("batches");
    } catch (error) {
      // launchDraft, including its key and every field, remains untouched.
      setLaunchError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    } finally {
      setLaunchBusy(false);
    }
  }

  async function performBatchAction(
    scope: string,
    action: (idempotencyKey: string) => Promise<DeliveryBatch>,
  ) {
    if (busyAction) return;
    setBusyAction(scope);
    setActionError(null);
    const idempotencyKey = operationKeys.current.get(scope);
    try {
      const updated = await action(idempotencyKey);
      applyBatch(updated);
      operationKeys.current.complete(scope);
    } catch (error) {
      // Do not complete the key: a repeated click retries the same operation.
      setActionError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    } finally {
      setBusyAction(null);
    }
  }

  function changeRetrySelection(next: string[]) {
    const normalized = [...new Set(next)].sort();
    setSelectedRetryIds(normalized);
    retryKey.current = normalized.length
      ? createDeliveryOperationKey(`retry:${selectedBatchId ?? "batch"}`)
      : null;
  }

  async function retrySelected() {
    if (!selectedBatch || selectedRetryIds.length === 0 || busyAction) return;
    const scope = `retry:${selectedBatch.id}`;
    setBusyAction(scope);
    setActionError(null);
    const idempotencyKey = retryKey.current ?? createDeliveryOperationKey(scope);
    retryKey.current = idempotencyKey;
    try {
      const updated = await client.retryDeliveryItems(selectedBatch.id, {
        item_ids: selectedRetryIds,
        idempotency_key: idempotencyKey,
      });
      applyBatch(updated);
      setSelectedRetryIds([]);
      retryKey.current = null;
    } catch (error) {
      setActionError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    } finally {
      setBusyAction(null);
    }
  }

  async function exportBatch(format: "html" | "json") {
    if (!selectedBatch || busyAction) return;
    const scope = `export:${selectedBatch.id}:${format}`;
    setBusyAction(scope);
    setActionError(null);
    try {
      const download = await client.exportDeliveryBatch(selectedBatch.id, format);
      triggerDeliveryDownload(download);
    } catch (error) {
      setActionError(deliveryErrorMessage(error, t("delivery.actionFailed")));
    } finally {
      setBusyAction(null);
    }
  }

  async function compareBatches() {
    if (!compareLeft || !compareRight) {
      setCompareError(t("delivery.compare.select"));
      return;
    }
    if (compareLeft === compareRight) {
      setCompareError(t("delivery.compare.selectDistinct"));
      return;
    }
    setCompareLoading(true);
    setCompareError(null);
    setCompareResult(null);
    try {
      setCompareResult(await client.compareDeliveryBatches(compareLeft, compareRight));
    } catch (error) {
      setCompareError(deliveryErrorMessage(error, t("delivery.compare.error")));
    } finally {
      setCompareLoading(false);
    }
  }

  function handleTabKeyDown(event: KeyboardEvent<HTMLButtonElement>, tab: DeliveryTab) {
    const index = DELIVERY_TABS.indexOf(tab);
    const nextIndex = event.key === "ArrowRight"
      ? (index + 1) % DELIVERY_TABS.length
      : event.key === "ArrowLeft"
        ? (index + DELIVERY_TABS.length - 1) % DELIVERY_TABS.length
        : event.key === "Home"
          ? 0
          : event.key === "End"
            ? DELIVERY_TABS.length - 1
            : null;
    if (nextIndex === null) return;
    event.preventDefault();
    const next = DELIVERY_TABS[nextIndex]!;
    setActiveTab(next);
    const buttons = event.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>("[role=tab]");
    buttons?.[nextIndex]?.focus();
  }

  const busy = busyAction !== null;
  const retryableItems = selectedBatch?.items.filter((item) => isDeliveryItemRetryable(item.status)) ?? [];

  return (
    <section className="delivery-center" aria-labelledby={`${tabId}-title`}>
      <header className="delivery-header">
        <div>
          <h1 id={`${tabId}-title`}>{t("delivery.title")}</h1>
          <p className="delivery-lede">{t("delivery.lede")}</p>
        </div>
        <button type="button" className="secondary" onClick={() => void loadCatalog()} disabled={catalogLoading}>
          {catalogLoading ? t("delivery.refreshing") : t("delivery.refresh")}
        </button>
      </header>

      <div className="delivery-tabs" role="tablist" aria-label={t("delivery.title")}>
        {DELIVERY_TABS.map((tab) => (
          <button
            key={tab}
            id={`${tabId}-${tab}-tab`}
            type="button"
            role="tab"
            aria-selected={activeTab === tab}
            aria-controls={`${tabId}-${tab}-panel`}
            tabIndex={activeTab === tab ? 0 : -1}
            onKeyDown={(event) => handleTabKeyDown(event, tab)}
            onClick={() => setActiveTab(tab)}
          >
            {t(`delivery.${tab}Tab`)}
          </button>
        ))}
      </div>

      {catalogLoading && !catalogLoaded ? (
        <p className="delivery-empty" role="status">{t("delivery.loading")}</p>
      ) : null}
      {catalogError ? (
        <div className="delivery-error" role="alert">
          <span>{catalogError}</span>
          <button type="button" className="secondary" onClick={() => void loadCatalog()} disabled={catalogLoading}>
            {t("delivery.retryLoad")}
          </button>
        </div>
      ) : null}
      {workspaces.length === 0 && catalogLoaded ? (
        <p className="delivery-notice">{t("delivery.noWorkspaces")}</p>
      ) : null}

      {activeTab === "plans" ? (
        <div id={`${tabId}-plans-panel`} role="tabpanel" aria-labelledby={`${tabId}-plans-tab`} className="delivery-tab-panel">
          <div className="delivery-section-heading">
            <h2>{t("delivery.plan.listTitle")}</h2>
            <button
              type="button"
              onClick={() => {
                setLaunchDraft(null);
                setPlanDraft(newPlanDraft(workspaces));
                setPlanError(null);
                setPlanNotice(null);
              }}
              disabled={planBusy || workspaces.length === 0}
            >
              {t("delivery.plan.new")}
            </button>
          </div>
          {planNotice ? <p className="delivery-success" role="status">{planNotice}</p> : null}
          {planDraft ? (
            <PlanEditor
              draft={planDraft}
              workspaces={workspaces}
              busy={planBusy}
              error={planError}
              onChange={setPlanDraft}
              onSubmit={(event) => void savePlan(event)}
              onCancel={() => {
                if (!planBusy) {
                  setPlanDraft(null);
                  setPlanError(null);
                }
              }}
            />
          ) : null}
          {launchDraft ? (
            <LaunchEditor
              draft={launchDraft}
              workspaceNames={workspaceNames}
              busy={launchBusy}
              error={launchError}
              onChange={(draft) => setLaunchDraft({
                ...draft,
                idempotencyKey: createDeliveryOperationKey(`launch:${draft.plan.id}`),
              })}
              onSubmit={(event) => void startBatch(event)}
              onCancel={() => {
                if (!launchBusy) {
                  setLaunchDraft(null);
                  setLaunchError(null);
                }
              }}
            />
          ) : null}
          {catalogLoaded && plans.length === 0 && !planDraft ? (
            <div className="delivery-empty">
              <strong>{t("delivery.plan.empty")}</strong>
              <p>{t("delivery.plan.emptyBody")}</p>
            </div>
          ) : null}
          <div className="delivery-card-list">
            {plans.map((plan) => (
              <article className="delivery-card" key={plan.id}>
                <div className="delivery-card__heading">
                  <div>
                    <h3>{plan.name}</h3>
                    <p className="delivery-wrap">{plan.task}</p>
                  </div>
                  <div className="delivery-actions">
                    <button type="button" className="secondary" onClick={() => {
                      setLaunchDraft(null);
                      setPlanDraft(draftFromPlan(plan));
                      setPlanError(null);
                      setPlanNotice(null);
                    }} disabled={planBusy}>
                      {t("delivery.plan.edit")}
                    </button>
                    <button type="button" onClick={() => startLaunch(plan)} disabled={launchBusy || plan.repositories.length === 0}>
                      {t("delivery.plan.use")}
                    </button>
                  </div>
                </div>
                <p className="delivery-meta">
                  {t("delivery.plan.revision", { revision: plan.revision })} · {t("delivery.plan.repositories")}: {plan.repositories.length} · {t("delivery.plan.checks")}: {plan.checks.length}
                </p>
              </article>
            ))}
          </div>
        </div>
      ) : null}

      {activeTab === "batches" ? (
        <div id={`${tabId}-batches-panel`} role="tabpanel" aria-labelledby={`${tabId}-batches-tab`} className="delivery-tab-panel">
          <div className="delivery-batch-layout">
            <aside className="delivery-batch-list" aria-label={t("delivery.batch.listTitle")}>
              <h2>{t("delivery.batch.listTitle")}</h2>
              {catalogLoaded && batches.length === 0 ? (
                <div className="delivery-empty">
                  <strong>{t("delivery.batch.empty")}</strong>
                  <p>{t("delivery.batch.emptyBody")}</p>
                </div>
              ) : null}
              {batches.map((batch) => (
                <button
                  type="button"
                  className="delivery-batch-choice"
                  data-active={selectedBatchId === batch.id ? "true" : undefined}
                  key={batch.id}
                  onClick={() => void openBatch(batch.id)}
                  disabled={batchDetailLoading && selectedBatchId === batch.id}
                >
                  <strong>{batch.snapshot.plan.name}</strong>
                  <DeliveryStatusBadge kind="batch" status={batch.status} />
                  <span className="delivery-id delivery-wrap">{batch.id}</span>
                </button>
              ))}
            </aside>
            <div className="delivery-batch-detail">
              {batchDetailLoading ? <p className="delivery-empty" role="status">{t("delivery.batch.detailLoading")}</p> : null}
              {batchDetailError ? <div className="delivery-error" role="alert">{batchDetailError}</div> : null}
              {actionError ? <div className="delivery-error" role="alert">{actionError}</div> : null}
              {selectedBatch ? (
                <BatchBoard
                  batch={selectedBatch}
                  busyAction={busyAction}
                  selectedRetryIds={selectedRetryIds}
                  retryableItems={retryableItems}
                  onRetrySelection={changeRetrySelection}
                  onRetry={() => void retrySelected()}
                  onAction={performBatchAction}
                  onExport={(format) => void exportBatch(format)}
                  onOpenSession={onOpenSession}
                  client={client}
                />
              ) : null}
            </div>
          </div>
        </div>
      ) : null}

      {activeTab === "compare" ? (
        <div id={`${tabId}-compare-panel`} role="tabpanel" aria-labelledby={`${tabId}-compare-tab`} className="delivery-tab-panel">
          <h2>{t("delivery.compare.title")}</h2>
          <div className="delivery-compare-controls">
            <div className="delivery-field">
              <label htmlFor={`${tabId}-compare-left`}>{t("delivery.compare.left")}</label>
              <select id={`${tabId}-compare-left`} value={compareLeft} onChange={(event) => setCompareLeft(event.target.value)} disabled={compareLoading}>
                <option value="">{t("delivery.compare.select")}</option>
                {batches.map((batch) => <option key={batch.id} value={batch.id}>{batch.snapshot.plan.name} · {batch.id}</option>)}
              </select>
            </div>
            <div className="delivery-field">
              <label htmlFor={`${tabId}-compare-right`}>{t("delivery.compare.right")}</label>
              <select id={`${tabId}-compare-right`} value={compareRight} onChange={(event) => setCompareRight(event.target.value)} disabled={compareLoading}>
                <option value="">{t("delivery.compare.select")}</option>
                {batches.map((batch) => <option key={batch.id} value={batch.id}>{batch.snapshot.plan.name} · {batch.id}</option>)}
              </select>
            </div>
            <button type="button" onClick={() => void compareBatches()} disabled={compareLoading}>
              {compareLoading ? t("delivery.compare.loading") : t("delivery.compare.run")}
            </button>
          </div>
          {compareError ? <div className="delivery-error" role="alert">{compareError}</div> : null}
          {compareLoading ? <p className="delivery-empty" role="status">{t("delivery.compare.loading")}</p> : null}
          {compareResult && !compareLoading ? (
            compareResult.rows.length === 0 ? (
              <p className="delivery-empty">{t("delivery.compare.empty")}</p>
            ) : (
              <div className="delivery-compare-table">
                <div className="delivery-compare-table__header">
                  <span>{t("delivery.plan.repository")}</span>
                  <span>{t("delivery.compare.leftColumn")}</span>
                  <span>{t("delivery.compare.rightColumn")}</span>
                </div>
                {compareResult.rows.map((row) => (
                  <div className="delivery-compare-row" key={row.workspace_id}>
                    <div>
                      <strong>{row.workspace_name}</strong>
                      <span className="delivery-id delivery-wrap">{row.workspace_id}</span>
                    </div>
                    <CompareSide item={row.left} onOpenSession={onOpenSession} />
                    <CompareSide item={row.right} onOpenSession={onOpenSession} />
                  </div>
                ))}
              </div>
            )
          ) : null}
        </div>
      ) : null}
    </section>
  );
}

function planRequestFromDraft(
  draft: PlanDraft,
  t: (path: string, params?: Record<string, string | number>) => string,
): { request: DeliveryPlanInput } | { error: string } {
  if (!draft.name.trim()) return { error: t("delivery.plan.validationName") };
  if (!draft.task.trim()) return { error: t("delivery.plan.validationTask") };
  if (draft.repositories.length === 0) return { error: t("delivery.plan.validationRepositories") };
  const repositoryIds = new Set<string>();
  const repositories: DeliveryPlanRepositoryInput[] = [];
  for (const [index, repository] of draft.repositories.entries()) {
    if (!repository.workspace_id || !repository.target_branch.trim()) {
      return { error: t("delivery.plan.validationRepository") };
    }
    if (repositoryIds.has(repository.workspace_id)) {
      return { error: t("delivery.plan.validationDuplicateRepository") };
    }
    repositoryIds.add(repository.workspace_id);
    let rawParameters: unknown;
    try {
      rawParameters = JSON.parse(repository.parametersJson);
    } catch {
      return { error: t("delivery.plan.validationParameters", { index: index + 1 }) };
    }
    if (
      typeof rawParameters !== "object" || rawParameters === null || Array.isArray(rawParameters) ||
      Object.entries(rawParameters).some(([key, value]) => !key.trim() || typeof value !== "string")
    ) {
      return { error: t("delivery.plan.validationParameters", { index: index + 1 }) };
    }
    repositories.push({
      workspace_id: repository.workspace_id,
      target_branch: repository.target_branch.trim(),
      parameters: rawParameters as Record<string, string>,
      approval_policy: repository.approval_policy || undefined,
    });
  }
  if (draft.artifacts.some((artifact) =>
    !artifact.path.trim() || artifact.path.startsWith("/") || artifact.path.includes("\\") ||
    !Number.isSafeInteger(artifact.max_bytes) || artifact.max_bytes < 1 || artifact.max_bytes > DEFAULT_ARTIFACT_MAX_BYTES
  )) {
    return { error: t("delivery.plan.validationArtifacts") };
  }
  if (draft.checks.some((check) =>
    !check.command.trim() || !Number.isSafeInteger(check.timeout_ms) || check.timeout_ms < 1 || check.timeout_ms > 3_600_000
  )) {
    return { error: t("delivery.plan.validationChecks") };
  }
  return {
    request: {
      name: draft.name.trim(),
      task: draft.task.trim(),
      skill_refs: splitLines(draft.skillRefs),
      artifacts: draft.artifacts.map((artifact) => ({
        ...artifact,
        path: artifact.path.trim(),
        required_text: splitLines(artifact.required_text.join("\n")),
      })),
      checks: draft.checks.map((check) => ({ ...check, command: check.command.trim() })),
      repositories,
      ...(draft.planId ? { expected_revision: draft.revision } : {}),
    },
  };
}

function PlanEditor({
  draft,
  workspaces,
  busy,
  error,
  onChange,
  onSubmit,
  onCancel,
}: {
  draft: PlanDraft;
  workspaces: readonly WorkspaceRecord[];
  busy: boolean;
  error: string | null;
  onChange: (draft: PlanDraft) => void;
  onSubmit: (event: FormEvent<HTMLFormElement>) => void;
  onCancel: () => void;
}) {
  const { t } = useCopy();
  const id = useId();
  const updateRepository = (index: number, patch: Partial<RepositoryDraft>) => {
    onChange({
      ...draft,
      repositories: draft.repositories.map((repository, repositoryIndex) =>
        repositoryIndex === index ? { ...repository, ...patch } : repository,
      ),
    });
  };
  return (
    <form className="delivery-editor" onSubmit={onSubmit} aria-busy={busy}>
      <div className="delivery-section-heading">
        <h2>{draft.planId ? t("delivery.plan.editTitle") : t("delivery.plan.createTitle")}</h2>
        <button type="button" className="secondary" onClick={onCancel} disabled={busy}>{t("delivery.cancel")}</button>
      </div>
      <fieldset disabled={busy}>
        <div className="delivery-form-grid">
          <div className="delivery-field">
            <label htmlFor={`${id}-name`}>{t("delivery.plan.name")}</label>
            <input autoFocus id={`${id}-name`} value={draft.name} maxLength={160} onChange={(event) => onChange({ ...draft, name: event.target.value })} />
          </div>
          <div className="delivery-field delivery-field--wide">
            <label htmlFor={`${id}-task`}>{t("delivery.plan.task")}</label>
            <textarea id={`${id}-task`} rows={4} value={draft.task} onChange={(event) => onChange({ ...draft, task: event.target.value })} />
          </div>
          <div className="delivery-field delivery-field--wide">
            <label htmlFor={`${id}-skills`}>{t("delivery.plan.skillRefs")}</label>
            <textarea id={`${id}-skills`} rows={2} value={draft.skillRefs} onChange={(event) => onChange({ ...draft, skillRefs: event.target.value })} />
            <small>{t("delivery.plan.skillRefsHint")}</small>
          </div>
        </div>

        <section className="delivery-subsection" aria-labelledby={`${id}-repositories`}>
          <div className="delivery-section-heading">
            <h3 id={`${id}-repositories`}>{t("delivery.plan.repositories")}</h3>
            <button type="button" className="secondary" onClick={() => onChange({
              ...draft,
              repositories: [...draft.repositories, {
                workspace_id: workspaces.find((workspace) => !draft.repositories.some((repository) => repository.workspace_id === workspace.id))?.id ?? "",
                target_branch: "main",
                parametersJson: "{}",
                approval_policy: "",
              }],
            })} disabled={draft.repositories.length >= 64 || workspaces.length === 0}>
              {t("delivery.plan.addRepository")}
            </button>
          </div>
          {draft.repositories.map((repository, index) => (
            <div className="delivery-repository-editor" key={`${index}-${repository.workspace_id}`}>
              <div className="delivery-form-grid">
                <div className="delivery-field">
                  <label htmlFor={`${id}-repository-${index}`}>{t("delivery.plan.repository")}</label>
                  <select id={`${id}-repository-${index}`} value={repository.workspace_id} onChange={(event) => updateRepository(index, { workspace_id: event.target.value })}>
                    <option value="">{t("delivery.plan.repository")}</option>
                    {workspaces.map((workspace) => <option key={workspace.id} value={workspace.id}>{workspace.displayName}</option>)}
                  </select>
                </div>
                <div className="delivery-field">
                  <label htmlFor={`${id}-branch-${index}`}>{t("delivery.plan.targetBranch")}</label>
                  <input id={`${id}-branch-${index}`} value={repository.target_branch} onChange={(event) => updateRepository(index, { target_branch: event.target.value })} />
                </div>
                <div className="delivery-field">
                  <label htmlFor={`${id}-approval-${index}`}>{t("delivery.plan.approval")}</label>
                  <select id={`${id}-approval-${index}`} value={repository.approval_policy} onChange={(event) => updateRepository(index, { approval_policy: event.target.value as ProductApprovalPreference | "" })}>
                    <option value="">{t("delivery.plan.approvalInherit")}</option>
                    <option value="ask">{t("delivery.plan.approvalAsk")}</option>
                    <option value="auto">{t("delivery.plan.approvalAuto")}</option>
                    <option value="never">{t("delivery.plan.approvalNever")}</option>
                  </select>
                </div>
                <div className="delivery-field delivery-field--wide">
                  <label htmlFor={`${id}-parameters-${index}`}>{t("delivery.plan.parameters")}</label>
                  <textarea className="delivery-code-input" id={`${id}-parameters-${index}`} rows={3} value={repository.parametersJson} onChange={(event) => updateRepository(index, { parametersJson: event.target.value })} />
                </div>
              </div>
              <button type="button" className="danger" onClick={() => onChange({ ...draft, repositories: draft.repositories.filter((_, repositoryIndex) => repositoryIndex !== index) })}>
                {t("delivery.plan.removeRepository", { index: index + 1 })}
              </button>
            </div>
          ))}
        </section>

        <section className="delivery-subsection" aria-labelledby={`${id}-artifacts`}>
          <div className="delivery-section-heading">
            <h3 id={`${id}-artifacts`}>{t("delivery.plan.artifacts")}</h3>
            <button type="button" className="secondary" onClick={() => onChange({
              ...draft,
              artifacts: [...draft.artifacts, { path: "", required_text: [], must_change: true, max_bytes: DEFAULT_ARTIFACT_MAX_BYTES }],
            })} disabled={draft.artifacts.length >= 64}>{t("delivery.plan.addArtifact")}</button>
          </div>
          {draft.artifacts.map((artifact, index) => (
            <div className="delivery-rule-editor" key={index}>
              <div className="delivery-form-grid">
                <div className="delivery-field">
                  <label htmlFor={`${id}-artifact-path-${index}`}>{t("delivery.plan.artifactPath")}</label>
                  <input id={`${id}-artifact-path-${index}`} value={artifact.path} onChange={(event) => onChange({ ...draft, artifacts: draft.artifacts.map((entry, entryIndex) => entryIndex === index ? { ...entry, path: event.target.value } : entry) })} />
                </div>
                <div className="delivery-field">
                  <label htmlFor={`${id}-artifact-max-${index}`}>{t("delivery.plan.artifactMaxBytes")}</label>
                  <input id={`${id}-artifact-max-${index}`} type="number" min={1} max={DEFAULT_ARTIFACT_MAX_BYTES} value={artifact.max_bytes} onChange={(event) => onChange({ ...draft, artifacts: draft.artifacts.map((entry, entryIndex) => entryIndex === index ? { ...entry, max_bytes: Number(event.target.value) } : entry) })} />
                </div>
                <div className="delivery-field delivery-field--wide">
                  <label htmlFor={`${id}-artifact-text-${index}`}>{t("delivery.plan.artifactRequiredText")}</label>
                  <textarea id={`${id}-artifact-text-${index}`} rows={2} value={artifact.required_text.join("\n")} onChange={(event) => onChange({ ...draft, artifacts: draft.artifacts.map((entry, entryIndex) => entryIndex === index ? { ...entry, required_text: event.target.value.split("\n") } : entry) })} />
                </div>
                <label className="delivery-checkbox" htmlFor={`${id}-artifact-change-${index}`}>
                  <input id={`${id}-artifact-change-${index}`} type="checkbox" checked={artifact.must_change} onChange={(event) => onChange({ ...draft, artifacts: draft.artifacts.map((entry, entryIndex) => entryIndex === index ? { ...entry, must_change: event.target.checked } : entry) })} />
                  <span>{t("delivery.plan.artifactMustChange")}</span>
                </label>
              </div>
              <button type="button" className="danger" onClick={() => onChange({ ...draft, artifacts: draft.artifacts.filter((_, entryIndex) => entryIndex !== index) })}>
                {t("delivery.plan.removeArtifact", { index: index + 1 })}
              </button>
            </div>
          ))}
        </section>

        <CheckRulesEditor
          checks={draft.checks}
          onChange={(checks) => onChange({ ...draft, checks })}
        />
      </fieldset>
      {error ? <div className="delivery-error" role="alert">{error}</div> : null}
      <div className="delivery-actions">
        <button type="submit" disabled={busy}>{busy ? t("delivery.plan.saving") : draft.planId ? t("delivery.plan.save") : t("delivery.plan.create")}</button>
      </div>
    </form>
  );
}

function CheckRulesEditor({
  checks,
  onChange,
}: {
  checks: CheckDraft[];
  onChange: (checks: CheckDraft[]) => void;
}) {
  const { t } = useCopy();
  const id = useId();
  return (
    <section className="delivery-subsection" aria-labelledby={`${id}-checks`}>
      <div className="delivery-section-heading">
        <h3 id={`${id}-checks`}>{t("delivery.plan.checks")}</h3>
        <button type="button" className="secondary" onClick={() => onChange([...checks, { command: "", timeout_ms: DEFAULT_CHECK_TIMEOUT }])} disabled={checks.length >= 16}>
          {t("delivery.plan.addCheck")}
        </button>
      </div>
      <p className="delivery-meta">{t("delivery.plan.checkPolicy")}</p>
      {checks.map((check, index) => (
        <div className="delivery-check-editor" key={index}>
          <div className="delivery-form-grid">
            <div className="delivery-field delivery-field--wide">
              <label htmlFor={`${id}-command-${index}`}>{t("delivery.plan.checkCommand")}</label>
              <input className="delivery-code-input" id={`${id}-command-${index}`} value={check.command} onChange={(event) => onChange(checks.map((entry, entryIndex) => entryIndex === index ? { ...entry, command: event.target.value } : entry))} />
            </div>
            <div className="delivery-field">
              <label htmlFor={`${id}-timeout-${index}`}>{t("delivery.plan.checkTimeout")}</label>
              <input id={`${id}-timeout-${index}`} type="number" min={1} max={3_600_000} value={check.timeout_ms} onChange={(event) => onChange(checks.map((entry, entryIndex) => entryIndex === index ? { ...entry, timeout_ms: Number(event.target.value) } : entry))} />
            </div>
          </div>
          <button type="button" className="danger" onClick={() => onChange(checks.filter((_, entryIndex) => entryIndex !== index))}>
            {t("delivery.plan.removeCheck", { index: index + 1 })}
          </button>
        </div>
      ))}
    </section>
  );
}

function LaunchEditor({
  draft,
  workspaceNames,
  busy,
  error,
  onChange,
  onSubmit,
  onCancel,
}: {
  draft: LaunchDraft;
  workspaceNames: ReadonlyMap<string, string>;
  busy: boolean;
  error: string | null;
  onChange: (draft: LaunchDraft) => void;
  onSubmit: (event: FormEvent<HTMLFormElement>) => void;
  onCancel: () => void;
}) {
  const { t } = useCopy();
  const id = useId();
  return (
    <form className="delivery-editor" onSubmit={onSubmit} aria-busy={busy}>
      <div className="delivery-section-heading">
        <div>
          <h2>{t("delivery.launch.title")}: {draft.plan.name}</h2>
          <p>{t("delivery.launch.description")}</p>
        </div>
        <button type="button" className="secondary" onClick={onCancel} disabled={busy}>{t("delivery.cancel")}</button>
      </div>
      <fieldset disabled={busy}>
        <div className="delivery-form-grid">
          <div className="delivery-field">
            <label htmlFor={`${id}-concurrency`}>{t("delivery.launch.concurrency")}</label>
            <input autoFocus id={`${id}-concurrency`} type="number" min={1} max={MAX_DELIVERY_CONCURRENCY} step={1} value={draft.concurrency} onChange={(event) => onChange({ ...draft, concurrency: event.target.value })} />
          </div>
          <div className="delivery-field">
            <label htmlFor={`${id}-rollout-policy`}>{t("delivery.launch.rolloutPolicy")}</label>
            <select id={`${id}-rollout-policy`} value={draft.rolloutPolicy} onChange={(event) => onChange({ ...draft, rolloutPolicy: event.target.value as DeliveryRolloutPolicy })}>
              <option value="manual">{t("delivery.launch.manual")}</option>
              <option value="automatic">{t("delivery.launch.automatic")}</option>
            </select>
          </div>
        </div>
        <h3>{t("delivery.launch.repositories")}</h3>
        <div className="delivery-card-list">
          {draft.items.map((item, index) => {
            const name = workspaceNames.get(item.workspace_id) ?? item.workspace_id;
            return (
              <div className="delivery-launch-repository" key={item.workspace_id}>
                <label className="delivery-checkbox" htmlFor={`${id}-included-${index}`}>
                  <input id={`${id}-included-${index}`} type="checkbox" checked={item.included} onChange={(event) => onChange({ ...draft, items: draft.items.map((entry, entryIndex) => entryIndex === index ? { ...entry, included: event.target.checked } : entry) })} />
                  <span>{t("delivery.launch.selectRepository", { name })}</span>
                </label>
                <div className="delivery-form-grid">
                  <div className="delivery-field">
                    <label htmlFor={`${id}-group-${index}`}>{t("delivery.launch.group")}</label>
                    <select id={`${id}-group-${index}`} value={item.group} onChange={(event) => onChange({ ...draft, items: draft.items.map((entry, entryIndex) => entryIndex === index ? { ...entry, group: event.target.value as DeliveryGroup } : entry) })}>
                      <option value="pilot">{t("delivery.launch.pilot")}</option>
                      <option value="rollout">{t("delivery.launch.rollout")}</option>
                    </select>
                  </div>
                  <div className="delivery-field">
                    <label htmlFor={`${id}-target-${index}`}>{t("delivery.launch.targetBranch")}</label>
                    <input id={`${id}-target-${index}`} value={item.target_branch} onChange={(event) => onChange({ ...draft, items: draft.items.map((entry, entryIndex) => entryIndex === index ? { ...entry, target_branch: event.target.value } : entry) })} />
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </fieldset>
      {error ? <div className="delivery-error" role="alert">{error}</div> : null}
      <div className="delivery-actions">
        <button type="submit" disabled={busy}>{busy ? t("delivery.launch.starting") : t("delivery.launch.start")}</button>
      </div>
    </form>
  );
}

function BatchBoard({
  batch,
  busyAction,
  selectedRetryIds,
  retryableItems,
  onRetrySelection,
  onRetry,
  onAction,
  onExport,
  onOpenSession,
  client,
}: {
  batch: DeliveryBatch;
  busyAction: string | null;
  selectedRetryIds: readonly string[];
  retryableItems: readonly DeliveryBatchItem[];
  onRetrySelection: (ids: string[]) => void;
  onRetry: () => void;
  onAction: (scope: string, action: (key: string) => Promise<DeliveryBatch>) => void;
  onExport: (format: "html" | "json") => void;
  onOpenSession: (workspaceId: string, sessionId: string) => void;
  client: DeliveryApiClient;
}) {
  const { t } = useCopy();
  const busy = busyAction !== null;
  const hasRollout = batch.items.some((item) => item.group === "rollout");
  const statusCounts = new Map<DeliveryItemStatus, number>();
  for (const item of batch.items) statusCounts.set(item.status, (statusCounts.get(item.status) ?? 0) + 1);
  return (
    <section className="delivery-board" aria-label={batch.snapshot.plan.name} aria-busy={busy}>
      <div className="delivery-section-heading">
        <div>
          <h2>{batch.snapshot.plan.name}</h2>
          <p className="delivery-meta">{t("delivery.plan.revision", { revision: batch.plan_revision })} · {t("delivery.batch.concurrency", { count: batch.concurrency_limit })}</p>
          <p className="delivery-id delivery-wrap">{batch.id}</p>
        </div>
        <DeliveryStatusBadge kind="batch" status={batch.status} />
      </div>
      <div className="delivery-actions delivery-batch-actions">
        {batch.status === "running" || batch.status === "awaiting_rollout" ? (
          <button type="button" className="secondary" disabled={busy} onClick={() => onAction(`pause:${batch.id}`, (key) => client.pauseDeliveryBatch(batch.id, { idempotency_key: key }))}>
            {busyAction === `pause:${batch.id}` ? t("delivery.loadingOperation") : t("delivery.batch.pause")}
          </button>
        ) : null}
        {batch.status === "paused" ? (
          <button type="button" className="secondary" disabled={busy} onClick={() => onAction(`resume:${batch.id}`, (key) => client.resumeDeliveryBatch(batch.id, { idempotency_key: key }))}>
            {busyAction === `resume:${batch.id}` ? t("delivery.loadingOperation") : t("delivery.batch.resume")}
          </button>
        ) : null}
        {hasRollout && batch.rollout_policy === "manual" && !batch.rollout_released && batch.status === "awaiting_rollout" ? (
          <button type="button" disabled={busy} onClick={() => onAction(`release:${batch.id}`, (key) => client.releaseDeliveryBatch(batch.id, { idempotency_key: key }))}>
            {busyAction === `release:${batch.id}` ? t("delivery.loadingOperation") : t("delivery.batch.release")}
          </button>
        ) : null}
        <button type="button" className="secondary" disabled={busy} onClick={() => onExport("html")}>
          {busyAction === `export:${batch.id}:html` ? t("delivery.batch.exporting") : t("delivery.batch.exportHtml")}
        </button>
        <button type="button" className="secondary" disabled={busy} onClick={() => onExport("json")}>
          {busyAction === `export:${batch.id}:json` ? t("delivery.batch.exporting") : t("delivery.batch.exportJson")}
        </button>
      </div>
      {hasRollout ? (
        <p className="delivery-meta">
          {t(`delivery.launch.${batch.rollout_policy}`)} · {batch.rollout_released ? t("delivery.batch.rolloutReleased") : t("delivery.batch.rolloutNotReleased")}
        </p>
      ) : null}
      {statusCounts.size > 0 ? (
        <div className="delivery-status-summary" aria-label={t("delivery.batchesTab")}>
          {[...statusCounts.entries()].map(([status, count]) => (
            <span key={status}><DeliveryStatusBadge kind="item" status={status} /> {count}</span>
          ))}
        </div>
      ) : null}
      {batch.items.length === 0 ? <div className="delivery-empty">{t("delivery.batch.emptyItems")}</div> : (
        <>
          <div className="delivery-retry-toolbar">
            <button type="button" className="secondary" disabled={busy || retryableItems.length === 0} onClick={() => onRetrySelection(
              selectedRetryIds.length === retryableItems.length ? [] : retryableItems.map((item) => item.id),
            )}>
              {t("delivery.batch.selectRetryable")}
            </button>
            <span>{t("delivery.batch.selectedCount", { count: selectedRetryIds.length })}</span>
            <button type="button" disabled={busy || selectedRetryIds.length === 0} onClick={onRetry}>
              {busyAction === `retry:${batch.id}` ? t("delivery.batch.retrying") : t("delivery.batch.retrySelected")}
            </button>
          </div>
          {retryableItems.length === 0 ? <p className="delivery-meta">{t("delivery.batch.noRetryable")}</p> : null}
          <div className="delivery-board-grid">
            {batch.items.map((item) => {
              const attempt = currentDeliveryAttempt(item);
              const retryable = isDeliveryItemRetryable(item.status);
              return (
                <article className="delivery-item-card" key={item.id} data-status={item.status}>
                  <div className="delivery-card__heading">
                    <div>
                      <h3>{item.workspace_name}</h3>
                      <p className="delivery-path delivery-wrap">{item.origin_root}</p>
                    </div>
                    <DeliveryStatusBadge kind="item" status={item.status} />
                  </div>
                  <p className="delivery-meta">
                    {t(`delivery.launch.${item.group}`)} · {item.target_branch}
                    {attempt ? ` · ${t("delivery.batch.currentAttempt", { count: attempt.attempt_no })}` : ""}
                  </p>
                  {Object.keys(item.parameters).length > 0 ? (
                    <details>
                      <summary>{t("delivery.batch.parameters")}</summary>
                      <pre className="delivery-code-block">{JSON.stringify(item.parameters, null, 2)}</pre>
                    </details>
                  ) : null}
                  {attempt?.error_message ? (
                    <p className="delivery-error delivery-wrap">{t("delivery.batch.error")}: {attempt.error_message}</p>
                  ) : null}
                  {retryable ? (
                    <label className="delivery-checkbox">
                      <input type="checkbox" checked={selectedRetryIds.includes(item.id)} disabled={busy} onChange={(event) => onRetrySelection(
                        event.target.checked ? [...selectedRetryIds, item.id] : selectedRetryIds.filter((id) => id !== item.id),
                      )} />
                      <span>{t("delivery.batch.selectItem", { name: item.workspace_name })}</span>
                    </label>
                  ) : null}
                  <div className="delivery-actions">
                    <button type="button" className="secondary" disabled={!attempt} onClick={() => {
                      if (attempt) onOpenSession(item.workspace_id, attempt.product_session_id);
                    }}>
                      {attempt ? t("delivery.batch.openSession") : t("delivery.batch.noSession")}
                    </button>
                    {canStopDeliveryItem(item.status) ? (
                      <button type="button" className="danger" disabled={busy} onClick={() => onAction(`stop:${item.id}`, async (key) => {
                        const stopped = await client.stopDeliveryItem(item.id, { idempotency_key: key });
                        return {
                          ...batch,
                          items: batch.items.map((entry) => entry.id === stopped.id ? stopped : entry),
                        };
                      })}>
                        {busyAction === `stop:${item.id}` ? t("delivery.batch.stopping") : t("delivery.batch.stop")}
                      </button>
                    ) : null}
                  </div>
                </article>
              );
            })}
          </div>
        </>
      )}
    </section>
  );
}

function CompareSide({
  item,
  onOpenSession,
}: {
  item: DeliveryBatchItem | null | undefined;
  onOpenSession: (workspaceId: string, sessionId: string) => void;
}) {
  const { t } = useCopy();
  if (!item) return <div className="delivery-empty">{t("delivery.compare.notPresent")}</div>;
  const attempt = currentDeliveryAttempt(item);
  return (
    <div className="delivery-compare-side">
      <DeliveryStatusBadge kind="item" status={item.status} />
      <span>{t(`delivery.launch.${item.group}`)}</span>
      <span className="delivery-wrap">{item.target_branch}</span>
      {attempt ? (
        <>
          <button type="button" className="secondary" onClick={() => onOpenSession(item.workspace_id, attempt.product_session_id)}>
            {t("delivery.batch.openSession")}
          </button>
          <details className="delivery-compare-evidence">
            <summary>{t("delivery.compare.evidence", { revision: attempt.plan_snapshot.plan.revision })}</summary>
            <dl>
              <dt>{t("delivery.compare.planRevision")}</dt>
              <dd>{attempt.plan_snapshot.plan.revision}</dd>
              <dt>{t("delivery.compare.attempt")}</dt>
              <dd>{attempt.attempt_no}</dd>
              <dt>{t("delivery.compare.validation")}</dt>
              <dd>{attempt.validation ? t(`delivery.validationStatus.${attempt.validation.status}`) : t("delivery.compare.noValidation")}</dd>
              <dt>{t("delivery.compare.commit")}</dt>
              <dd className="delivery-wrap"><code>{attempt.delivered_commit ?? "—"}</code></dd>
            </dl>
            {attempt.validation?.failure_reasons.length ? (
              <pre className="delivery-error delivery-wrap">{attempt.validation.failure_reasons.join("\n")}</pre>
            ) : null}
            {attempt.validation?.checks.map((check) => (
              <details key={`${check.command}:${check.duration_ms}`}>
                <summary>{check.command} · {check.exit_code ?? "—"}</summary>
                <pre>{check.stdout}{check.stderr}</pre>
              </details>
            ))}
            {attempt.error_message ? <p className="delivery-error">{attempt.error_message}</p> : null}
          </details>
        </>
      ) : null}
    </div>
  );
}
