"use client";

import { useEffect, useRef, useState } from "react";
import { useCopy } from "../copy/CopyProvider";
import type { ProductMemoryProcedure, ProductMemoryProcedureDetailResponse } from "./settings-platform-api-types";
import type { SettingsPlatformClient } from "./settings-platform-client";

export function MemoryProceduresSettings({ client, workspaceId }: {
  client: SettingsPlatformClient;
  workspaceId: string;
}) {
  const { t } = useCopy();
  const [rows, setRows] = useState<ProductMemoryProcedure[]>([]);
  const [detail, setDetail] = useState<ProductMemoryProcedureDetailResponse | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [detailBusy, setDetailBusy] = useState(false);
  const [mutation, setMutation] = useState<"promote" | "retire" | null>(null);
  const [error, setError] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  const generation = useRef(0);
  const selection = useRef(0);
  const pending = useRef(false);

  useEffect(() => {
    const current = ++generation.current;
    const controller = new AbortController();
    selection.current += 1;
    pending.current = false;
    setRows([]); setDetail(null); setStatus("loading"); setError(false);
    setNotice(""); setMutation(null); setDetailBusy(false);
    void client.listMemoryProcedures(workspaceId, { signal: controller.signal }).then((result) => {
      if (current !== generation.current) return;
      setRows(result.procedures); setStatus("ready");
    }).catch(() => { if (current === generation.current) setStatus("error"); });
    return () => { generation.current += 1; controller.abort(); };
  }, [client, workspaceId, reload]);

  async function review(slug: string) {
    if (pending.current) return;
    const current = generation.current;
    const chosen = ++selection.current;
    setDetail(null); setDetailBusy(true); setError(false); setNotice("");
    try {
      const result = await client.getMemoryProcedure(workspaceId, slug);
      if (current === generation.current && chosen === selection.current) setDetail(result);
    } catch {
      if (current === generation.current && chosen === selection.current) setError(true);
    } finally {
      if (current === generation.current && chosen === selection.current) setDetailBusy(false);
    }
  }

  async function change(action: "promote" | "retire") {
    if (!detail || pending.current) return;
    pending.current = true;
    const current = generation.current;
    setMutation(action); setError(false); setNotice("");
    try {
      const result = action === "promote"
        ? await client.promoteMemoryProcedure(workspaceId, detail.slug, detail.revision)
        : await client.retireMemoryProcedure(workspaceId, detail.slug);
      if (current !== generation.current) return;
      setDetail(null);
      setRows((previous) => previous.map((row) => row.slug === detail.slug ? { ...row, status: result.status } : row));
      setNotice(action === "promote" && result.status === "promoted"
        ? t("memory.procedurePublished")
        : "file_withdrawn" in result && result.file_withdrawn
          ? t("memory.procedureWithdrawn")
          : t("memory.procedureRetired"));
    } catch {
      if (current === generation.current) {
        setError(true);
        // An ambiguous write or a revision conflict requires a fresh review.
        setDetail(null);
      }
    } finally {
      if (current === generation.current) { pending.current = false; setMutation(null); }
    }
  }

  const busy = status === "loading" || mutation !== null;
  return (
    <section className="settings-card" aria-labelledby="memory-procedures-heading" aria-busy={busy}>
      <div className="settings-card-head">
        <h2 id="memory-procedures-heading">{t("memory.proceduresTitle")}</h2>
        <button type="button" className="secondary" disabled={busy} onClick={() => setReload((value) => value + 1)}>{t("memory.proceduresRefresh")}</button>
      </div>
      <p className="settings-text">{t("memory.proceduresDescription")}</p>
      {status === "loading" ? <p role="status">{t("memory.proceduresLoading")}</p> : null}
      {status === "error" || error ? <p className="error-text" role="alert">{t("memory.proceduresFailed")}</p> : null}
      {status === "ready" && rows.length === 0 ? <p className="settings-text">{t("memory.proceduresEmpty")}</p> : null}
      <ul className="settings-list-plain">
        {rows.map((row) => (
          <li key={row.slug} className="settings-card-head">
            <div>
              <strong>{row.title}</strong>
              <p className="settings-text settings-text--caption">{t(`memory.procedureStatus_${row.status}`)} · {t("memory.procedureSessions", { count: row.contributing_session_count })} · {t(`memory.procedureRisk_${row.risk_level}`)}</p>
            </div>
            <button type="button" className="secondary" disabled={busy} onClick={() => void review(row.slug)} aria-label={t("memory.procedureReviewTitle", { title: row.title })}>{t("memory.procedureReview")}</button>
          </li>
        ))}
      </ul>
      {detailBusy ? <p role="status">{t("memory.proceduresLoading")}</p> : null}
      {detail ? (
        <div>
          <h3>{detail.title}</h3>
          <p className="settings-text">{detail.summary}</p>
          <pre className="memory-content">{detail.body}</pre>
          <details>
            <summary>{t("memory.procedureEvidence", { count: detail.evidence.length })}</summary>
            <ul>{detail.evidence.map((link, index) => <li key={`${link.source_ref}:${index}`}><code>{link.session_id}</code> · {link.role} · {link.offset}–{link.end}</li>)}</ul>
          </details>
          {detail.promoted_path ? <p className="settings-text"><code>{detail.promoted_path}</code></p> : null}
          {detail.status_note ? <p className="settings-text">{detail.status_note}</p> : null}
          {detail.status === "observation" ? <p className="settings-text">{t("memory.procedureObservation")}</p> : null}
          <div className="field-actions">
            {(detail.status === "candidate" || detail.status === "observation") ? <button type="button" disabled={busy} onClick={() => void change("promote")}>{t("memory.procedurePromote")}</button> : null}
            <button type="button" className="secondary" disabled={busy} onClick={() => void change("retire")}>{t(detail.status === "retired" ? "memory.procedureRetryCleanup" : "memory.procedureRetire")}</button>
          </div>
          <p className="settings-text settings-text--caption">{t("memory.procedureBoundary")}</p>
        </div>
      ) : null}
      {mutation ? <p role="status">{t("memory.proceduresSaving")}</p> : null}
      {notice ? <p role="status">{notice}</p> : null}
    </section>
  );
}
