"use client";

import { useRef, useState, type FormEvent } from "react";
import { useCopy } from "../copy/CopyProvider";
import { browserAuthenticationAvailable, browserAuthenticated, createBrowserSessionBinding, saveBrowserSessionBinding, browserSessionBinding } from "../platform/browser-auth";
import { createProductApiClient } from "../product/product-client";

export function ApiLogin({ onAuthenticated }: { onAuthenticated: () => void }) {
  const { t } = useCopy();
  const input = useRef<HTMLInputElement>(null);
  const submitting = useRef(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const available = browserAuthenticationAvailable();

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (submitting.current || !available) return;
    const token = input.current?.value.trim() ?? "";
    if (!token) return;
    submitting.current = true;
    setBusy(true);
    if (input.current) input.current.value = "";
    setFailed(false);
    try {
      const binding = browserSessionBinding() ?? createBrowserSessionBinding();
      await createProductApiClient({ apiToken: token }).createBrowserSession(binding);
      saveBrowserSessionBinding(binding);
      browserAuthenticated();
      if (input.current) input.current.value = "";
      onAuthenticated();
    } catch {
      setFailed(true);
    } finally {
      submitting.current = false;
      setBusy(false);
    }
  }

  return (
    <main className="boot-state">
      <h1>{t("apiAuth.title")}</h1>
      <p>{t("apiAuth.description")}</p>
      {available ? <form className="stack" onSubmit={(event) => void submit(event)}>
        <label htmlFor="api-token">{t("apiAuth.token")}</label>
        <input ref={input} id="api-token" type="password" autoComplete="off" maxLength={4096} required disabled={busy} />
        <p>{t("apiAuth.storage")}</p>
        {failed ? <p role="alert">{t("apiAuth.invalid")}</p> : null}
        <button type="submit" disabled={busy}>{t(busy ? "apiAuth.connecting" : "apiAuth.submit")}</button>
      </form> : <p role="alert">{t("apiAuth.insecure")}</p>}
    </main>
  );
}
