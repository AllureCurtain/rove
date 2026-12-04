"use client";

import { useEffect, useState } from "react";
import { listApprovalRules, revokeApprovalRule } from "../lib/rove-client";
import type { ApprovalRule } from "../lib/rove-types";

export function ApprovalRulesSettings({ workspaceId }: { workspaceId: string | null }) {
  const [rules, setRules] = useState<ApprovalRule[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    setRules([]); setError(null); setBusy(null);
    if (!workspaceId) { setLoading(false); return; }
    setLoading(true);
    void listApprovalRules(workspaceId, controller.signal).then((next) => {
      if (!controller.signal.aborted) setRules(next);
    }).catch((error: unknown) => {
      if (!controller.signal.aborted) setError(error instanceof Error ? error.message : String(error));
    }).finally(() => { if (!controller.signal.aborted) setLoading(false); });
    return () => controller.abort();
  }, [workspaceId, refresh]);
  // Each workspace owns the component key so late revocations cannot alter a successor view.
  async function revoke(id: string) {
    if (!workspaceId || busy) return;
    setBusy(id); setError(null);
    try {
      await revokeApprovalRule(workspaceId, id);
      setRules((rules) => rules.filter((rule) => rule.id !== id));
    } catch (error) { setError(error instanceof Error ? error.message : String(error)); }
    finally { setBusy(null); }
  }
  return <section className="settings-card" aria-busy={loading || busy !== null}>
    <div className="settings-card__heading"><h2>审批允许规则</h2><button type="button" className="secondary" disabled={loading || busy !== null || !workspaceId} onClick={() => setRefresh((value) => value + 1)}>刷新规则</button></div>
    <p>规则只在审批时创建；会话规则限于原会话，项目规则适用于此项目。</p>
    {!workspaceId ? <p>请选择项目。</p> : loading ? <p role="status">正在读取规则…</p> : error ? <p className="chat-error" role="alert">{error}</p> : rules.length === 0 ? <p>暂无允许规则。</p> : null}
    {rules.map((rule) => <article key={rule.id}>
      <p><strong>{rule.tool}</strong> · {rule.scope === "project" ? "项目" : `会话 ${rule.session_id ?? "未知"}`} · {rule.active ? "有效" : "配置已变化，规则失效"}</p>
      {rule.command_prefix ? <pre>{rule.command_prefix}</pre> : <p>允许此工具的所有调用</p>}
      <button type="button" className="danger" disabled={busy !== null} onClick={() => void revoke(rule.id)}>{busy === rule.id ? "正在撤销…" : "撤销规则"}</button>
    </article>)}
  </section>;
}
