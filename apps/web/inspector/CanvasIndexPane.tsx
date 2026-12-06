"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { formatCanvasTimestamp } from "../canvas/canvas-utils";
import { useCopy } from "../copy/CopyProvider";
import {
  createWorkbenchApiClient,
  type WorkbenchCanvasRecord,
} from "../product/product-client";
import { InspectorEmpty } from "./InspectorEmpty";

export interface CanvasIndexPaneProps {
  workspaceId: string;
  sessionId: string;
  onOpenCanvas: (canvasId: string) => void;
}

/** Session-scoped Canvas launcher. Versions remain inside each Canvas tab. */
export function CanvasIndexPane({
  workspaceId,
  sessionId,
  onOpenCanvas,
}: CanvasIndexPaneProps) {
  const { t } = useCopy();
  const client = useMemo(() => createWorkbenchApiClient(), []);
  const [canvases, setCanvases] = useState<WorkbenchCanvasRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const generationRef = useRef(0);

  const load = useCallback(async () => {
    const generation = ++generationRef.current;
    setLoading(true);
    setError(null);
    try {
      const response = await client.listSessionCanvases(sessionId);
      if (generation !== generationRef.current) return;
      if (
        response.workspace_id !== workspaceId ||
        response.product_session_id !== sessionId ||
        response.canvases.some((canvas) =>
          canvas.workspace_id !== workspaceId || canvas.product_session_id !== sessionId
        )
      ) {
        throw new Error(t("canvas.index.mismatchError"));
      }
      setCanvases(response.canvases);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(caught instanceof Error ? caught.message : t("canvas.index.loadErrorFallback"));
      }
    } finally {
      if (generation === generationRef.current) setLoading(false);
    }
  }, [client, sessionId, t, workspaceId]);

  useEffect(() => {
    setCanvases([]);
    void load();
    return () => {
      generationRef.current += 1;
    };
  }, [load, sessionId, workspaceId]);

  return (
    <section
      className="inspector-section canvas-index"
      aria-label={t("canvas.index.ariaLabel")}
    >
      <div className="inspector-section__heading">
        <h3>{t("canvas.index.title")}</h3>
        <button type="button" className="ghost" disabled={loading} onClick={() => void load()}>
          {loading ? t("canvas.index.refreshing") : t("canvas.index.refresh")}
        </button>
      </div>
      {error ? <p className="inspector-empty-line" role="alert">{error}</p> : null}
      {loading && canvases.length === 0 ? (
        <p className="inspector-empty-line" role="status">{t("canvas.index.loadingStatus")}</p>
      ) : null}
      {!loading && !error && canvases.length === 0 ? (
        <InspectorEmpty
          title={t("canvas.index.emptyTitle")}
          body={t("canvas.index.emptyBody")}
        />
      ) : null}
      <ul className="evidence-file-list canvas-index__list">
        {canvases.map((canvas) => (
          <li key={canvas.canvas_id}>
            <button
              type="button"
              className="ghost evidence-file-list__open canvas-index__open"
              onClick={() => onOpenCanvas(canvas.canvas_id)}
            >
              <span>{canvas.title}</span>
              <small>
                {t("canvas.index.versionMeta", {
                  version: canvas.current_version,
                  updatedAt: formatCanvasTimestamp(canvas.updated_at),
                })}
              </small>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
