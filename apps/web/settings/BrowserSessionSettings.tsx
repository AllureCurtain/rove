"use client";

import { useRef, useState } from "react";
import { useCopy } from "../copy/CopyProvider";
import { authenticationGeneration, browserSessionBinding, requireBrowserAuthentication } from "../platform/browser-auth";
import { desktopTransport } from "../platform/desktop-transport";
import { createProductApiClient } from "../product/product-client";

export function BrowserSessionSettings() {
  const { t } = useCopy();
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  if (desktopTransport() || !browserSessionBinding()) return null;

  async function signOut() {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setFailed(false);
    try {
      await createProductApiClient().deleteBrowserSession();
      requireBrowserAuthentication(authenticationGeneration());
    } catch { setFailed(true); }
    finally { pending.current = false; setBusy(false); }
  }

  return <div className="settings-card">
    <h2>{t("apiAuth.session")}</h2>
    <p className="settings-inline-note">{t("apiAuth.storage")}</p>
    {failed ? <p role="alert">{t("apiAuth.signOutFailed")}</p> : null}
    <button type="button" disabled={busy} onClick={() => void signOut()}>{t("apiAuth.signOut")}</button>
  </div>;
}
