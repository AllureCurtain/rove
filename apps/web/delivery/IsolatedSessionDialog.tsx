"use client";

import { type FormEvent, useEffect, useMemo, useRef, useState } from "react";
import { Cross2Icon } from "@radix-ui/react-icons";

import { useCopy } from "../copy/CopyProvider";
import {
  createDeliveryApiClient,
  type DeliveryApiClient,
} from "../product/product-client";
import type { DeliveryWorktree } from "../product/product-api-types";
import type { WorkspaceRecord } from "../state/product-types";
import { createDeliveryOperationKey, deliveryErrorMessage } from "./shared";
import "./delivery.css";

export function IsolatedSessionDialog({
  workspace,
  onClose,
  onCreated,
  client: injected,
}: {
  workspace: WorkspaceRecord;
  onClose: () => void;
  onCreated: (worktree: DeliveryWorktree) => void;
  client?: DeliveryApiClient;
}) {
  const { t } = useCopy();
  const client = useMemo(() => injected ?? createDeliveryApiClient(), [injected]);
  const [title, setTitle] = useState(() => t("delivery.isolated.defaultTitle", { name: workspace.displayName }));
  const [branch, setBranch] = useState("main");
  const [approval, setApproval] = useState<"" | "ask" | "auto" | "never">("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [idempotencyKey, setIdempotencyKey] = useState(() => createDeliveryOperationKey("isolated-session"));
  const dialogRef = useRef<HTMLDialogElement>(null);
  const titleRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    const dialog = dialogRef.current;
    dialog?.showModal();
    titleRef.current?.focus();
    return () => dialog?.close();
  }, []);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || !branch.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const worktree = await client.createIsolatedSession(workspace.id, {
        title: title.trim() || null,
        target_branch: branch.trim(),
        approval_policy: approval || null,
        idempotency_key: idempotencyKey,
      });
      onCreated(worktree);
    } catch (cause) {
      setError(deliveryErrorMessage(cause, t("delivery.isolated.createError")));
      setBusy(false);
    }
  }

  return (
    <dialog
      ref={dialogRef}
      className="modal-card isolated-session-dialog"
      aria-labelledby="isolated-session-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
    >
      <div className="inspector-section__heading">
        <h2 id="isolated-session-title">{t("delivery.isolated.title")}</h2>
        <button type="button" className="ghost icon-button" onClick={onClose} disabled={busy} aria-label={t("common.close")}>
          <Cross2Icon />
        </button>
      </div>
      <p>{t("delivery.isolated.description", { name: workspace.displayName })}</p>
      <form
        onSubmit={(event) => void submit(event)}
        onChange={() => {
          setError(null);
          setIdempotencyKey(createDeliveryOperationKey("isolated-session"));
        }}
      >
        <label className="delivery-field">
          <span>{t("delivery.isolated.sessionTitle")}</span>
          <input ref={titleRef} value={title} onChange={(event) => setTitle(event.target.value)} disabled={busy} maxLength={160} />
        </label>
        <label className="delivery-field">
          <span>{t("delivery.launch.targetBranch")}</span>
          <input value={branch} onChange={(event) => setBranch(event.target.value)} disabled={busy} required spellCheck={false} />
        </label>
        <label className="delivery-field">
          <span>{t("delivery.plan.approval")}</span>
          <select value={approval} onChange={(event) => setApproval(event.target.value as typeof approval)} disabled={busy}>
            <option value="">{t("delivery.plan.approvalInherit")}</option>
            <option value="ask">{t("delivery.plan.approvalAsk")}</option>
            <option value="auto">{t("delivery.plan.approvalAuto")}</option>
            <option value="never">{t("delivery.plan.approvalNever")}</option>
          </select>
        </label>
        <p className="delivery-meta">{t("delivery.isolated.trustHint")}</p>
        {error ? <div className="delivery-error" role="alert">{error}</div> : null}
        <div className="delivery-actions">
          <button type="button" className="secondary" onClick={onClose} disabled={busy}>{t("common.cancel")}</button>
          <button type="submit" disabled={busy || !branch.trim()}>
            {busy ? t("delivery.isolated.creating") : t("delivery.isolated.create")}
          </button>
        </div>
      </form>
    </dialog>
  );
}
