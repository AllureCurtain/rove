"use client";

import {
  CheckIcon,
  Cross2Icon,
  LockClosedIcon,
  ReloadIcon,
} from "@radix-ui/react-icons";
import { useEffect, useMemo, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  PRODUCT_TRUST_CAPABILITIES,
  type ProductTrustCapability,
  type ProductTrustDecision,
  type ProductTrustStatus,
} from "./settings-platform-api-types";
import type { SettingsPlatformClient } from "./settings-platform-client";

type TrustProps = {
  client: SettingsPlatformClient;
  workspaceId: string | null;
  workspace?: { id: string; displayName: string; rootPath: string };
};

export function ProjectTrustSettings(props: TrustProps) {
  return <WorkspaceTrust key={props.workspaceId} {...props} />;
}

function WorkspaceTrust({
  client,
  workspaceId,
  workspace,
}: TrustProps) {
  const { t } = useCopy();
  const [status, setStatus] = useState<ProductTrustStatus | null>(null);
  const [selected, setSelected] = useState<ReadonlySet<ProductTrustCapability>>(
    () => new Set(),
  );
  const [loading, setLoading] = useState(false);
  const [decision, setDecision] = useState<ProductTrustDecision | null>(null);
  const [error, setError] = useState<string | null>(null);
  const request = useRef(0);

  function applyStatus(next: ProductTrustStatus) {
    if (next.workspace_id !== workspaceId || !next.identity_digest) {
      throw new Error(t("trust.unavailable"));
    }
    setStatus(next);
    setSelected(new Set(PRODUCT_TRUST_CAPABILITIES.filter((capability) =>
      next.state === "trusted" && next.granted_capabilities.includes(capability) &&
      !next.invalidated_capabilities.includes(capability),
    )));
  }

  async function load(signal?: AbortSignal) {
    if (!workspaceId) {
      setStatus(null);
      return;
    }
    const generation = ++request.current;
    setStatus(null);
    setSelected(new Set());
    setLoading(true);
    setError(null);
    try {
      const next = await client.getProjectTrust(workspaceId, { signal });
      if (request.current === generation) applyStatus(next);
    } catch (loadError) {
      if (request.current === generation) {
        setError(loadError instanceof Error ? loadError.message : String(loadError));
      }
    } finally {
      if (request.current === generation) {
        setLoading(false);
      }
    }
  }

  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    return () => { ++request.current; controller.abort(); };
  }, [client, workspaceId]);

  const selectedCapabilities = useMemo(
    () => PRODUCT_TRUST_CAPABILITIES.filter((capability) => selected.has(capability)),
    [selected],
  );

  async function decide(nextDecision: ProductTrustDecision) {
    if (!workspaceId || !status || loading || decision !== null) {
      return;
    }
    if (nextDecision === "grant" && selectedCapabilities.length === 0) {
      return;
    }
    const generation = ++request.current;
    setDecision(nextDecision);
    setError(null);
    try {
      const next = await client.decideProjectTrust(workspaceId, {
        decision: nextDecision,
        capabilities: nextDecision === "grant" ? selectedCapabilities : [],
      });
      if (request.current === generation) applyStatus(next);
    } catch (decisionError) {
      if (request.current !== generation) return;
      setStatus(null);
      setSelected(new Set());
      setError(
        decisionError instanceof Error
          ? decisionError.message
          : String(decisionError),
      );
    } finally {
      setDecision(null);
    }
  }

  function toggleCapability(capability: ProductTrustCapability) {
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(capability)) {
        next.delete(capability);
      } else {
        next.add(capability);
      }
      return next;
    });
  }

  const busy = loading || decision !== null;
  const stateLabel = status ? t("trust." + status.state) : t(loading ? "common.loading" : "trust.unavailable");

  return (
    <div className="settings-card" aria-busy={busy}>
      <div className="settings-card__heading">
        <div>
          <h2>{t("trust.title")}</h2>
          {workspace && workspace.id === workspaceId ? (
            <p className="trust-workspace">
              <strong>{workspace.displayName}</strong> · {workspace.rootPath}
            </p>
          ) : null}
          <p className="placeholder-note">
            {workspaceId ? stateLabel : t("trust.selectWorkspace")}
            {status ? " · " + status.identity_digest.slice(0, 18) : null}
          </p>
        </div>
        {workspaceId ? (
          <button
            type="button"
            className="secondary"
            aria-label={t("trust.refresh")}
            title={t("trust.refresh")}
            disabled={busy}
            onClick={() => void load()}
          >
            <ReloadIcon />
          </button>
        ) : null}
      </div>

      {workspaceId ? (
        <>
          <fieldset className="trust-capabilities" disabled={busy || !status}>
            <legend>{t("trust.capabilities")}</legend>
            {PRODUCT_TRUST_CAPABILITIES.map((capability) => (
              <label key={capability}>
                <input
                  type="checkbox"
                  checked={selected.has(capability)}
                  onChange={() => toggleCapability(capability)}
                />
                <span>{t("trust." + capability)}</span>
                {status?.invalidated_capabilities.includes(capability) ? (
                  <small>{t("trust.changed")}</small>
                ) : status?.granted_capabilities.includes(capability) ? (
                  <small>{t(selected.has(capability) ? "trust.granted" : "trust.removed")}</small>
                ) : selected.has(capability) ? <small>{t("trust.added")}</small> : null}
              </label>
            ))}
          </fieldset>

          <div className="field-actions">
            <button
              type="button"
              disabled={busy || !status || selectedCapabilities.length === 0}
              onClick={() => void decide("grant")}
            >
              <CheckIcon /> {t(decision === "grant" ? "common.loading" : "trust.grant")}
            </button>
            <button
              type="button"
              className="secondary"
              disabled={busy || !status}
              onClick={() => void decide("deny")}
            >
              <Cross2Icon /> {t(decision === "deny" ? "common.loading" : "trust.deny")}
            </button>
            <button
              type="button"
              className="danger"
              disabled={busy || !status}
              onClick={() => void decide("revoke")}
            >
              <LockClosedIcon /> {t(decision === "revoke" ? "common.loading" : "trust.revoke")}
            </button>
          </div>
        </>
      ) : null}

      {error ? (
        <div className="chat-error" role="alert">
          {error}
        </div>
      ) : null}
    </div>
  );
}
