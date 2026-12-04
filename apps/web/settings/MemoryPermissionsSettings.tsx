"use client";

import { useEffect, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import type { ProductMemoryPermissions } from "./settings-platform-api-types";
import type { SettingsPlatformClient } from "./settings-platform-client";

const PURPOSES = ["automatic_recall", "tool_retrieval", "model_proposals", "session_retrieval", "background_extraction"] as const;

export function MemoryPermissionsSettings({ client, workspaceId }: {
  client: SettingsPlatformClient;
  workspaceId: string;
}) {
  const { t } = useCopy();
  const [permissions, setPermissions] = useState<ProductMemoryPermissions | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "legacy" | "saving" | "error">("loading");
  const [reload, setReload] = useState(0);
  const generation = useRef(0);
  const pending = useRef(false);

  useEffect(() => {
    const current = ++generation.current;
    const controller = new AbortController();
    pending.current = false;
    setStatus("loading");
    setPermissions(null);
    void client.getMemoryPermissions(workspaceId, { signal: controller.signal }).then((result) => {
      if (current !== generation.current) return;
      setPermissions(result.permissions ?? null);
      setStatus(result.permissions ? "ready" : "legacy");
    }).catch(() => {
      if (current === generation.current) setStatus("error");
    });
    return () => { generation.current += 1; controller.abort(); };
  }, [client, workspaceId, reload]);

  async function update(purpose: typeof PURPOSES[number], allowed: boolean) {
    if (status !== "ready" || !permissions || pending.current) return;
    pending.current = true;
    const current = generation.current;
    setStatus("saving");
    try {
      const result = await client.setMemoryPermissions(workspaceId, {
        automatic_recall: permissions.automatic_recall,
        tool_retrieval: permissions.tool_retrieval,
        model_proposals: permissions.model_proposals,
        session_retrieval: permissions.session_retrieval ?? false,
        background_extraction: permissions.background_extraction ?? false,
        expected_revision: permissions.revision,
        [purpose]: allowed,
      });
      if (current !== generation.current) return;
      if (!result.permissions) throw new Error("permission update returned no permissions");
      setPermissions(result.permissions);
      setStatus("ready");
    } catch {
      if (current === generation.current) setStatus("error");
    } finally {
      if (current === generation.current) pending.current = false;
    }
  }

  return (
    <section className="settings-card" aria-labelledby="memory-permissions-heading" aria-busy={status === "loading" || status === "saving"}>
      <div className="settings-card-head">
        <h2 id="memory-permissions-heading">{t("memory.permissionsTitle")}</h2>
        <button type="button" className="secondary" disabled={status === "loading" || status === "saving"} onClick={() => setReload((value) => value + 1)}>{t("memory.refreshPermissions")}</button>
      </div>
      <p className="settings-text">{t("memory.permissionsDescription")}</p>
      {status === "loading" ? <p role="status">{t("memory.permissionsLoading")}</p> : null}
      {status === "legacy" ? <p className="settings-text">{t("memory.permissionsLegacy")}</p> : null}
      {status === "error" ? <p className="error-text" role="alert">{t("memory.permissionsFailed")}</p> : null}
      {permissions ? (
        <div className="field-grid">
          {PURPOSES.map((purpose) => (
            <div className="memory-permission-row" key={purpose}>
              <label>
                <input type="checkbox" checked={Boolean(permissions[purpose])} disabled={status !== "ready"} onChange={(event) => void update(purpose, event.target.checked)} />
                {t(`memory.permission_${purpose}`)}
              </label>
            </div>
          ))}
        </div>
      ) : null}
      <p className="settings-text settings-text--caption">{t("memory.permissionsBoundary")}</p>
      {status === "saving" ? <p role="status">{t("memory.permissionsSaving")}</p> : null}
    </section>
  );
}
