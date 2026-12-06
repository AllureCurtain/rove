"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { CanvasPane } from "../canvas/CanvasPane";
import type { CanvasEvidence, CanvasResponse } from "../canvas/CanvasPane";
import { formatCanvasTimestamp } from "../canvas/canvas-utils";
import { useCopy } from "../copy/CopyProvider";
import {
  createProductApiClient,
  createWorkbenchApiClient,
} from "../product/product-client";
import type { ProductPreviewSession } from "../product/product-api-types";
import { downloadEvidenceFile } from "../product/evidence-export";

export interface CanvasHostPaneProps {
  workspaceId: string;
  sessionId: string;
  canvasId: string;
  onOpenWikiPage: (pageId: string) => void;
  onOpenKnowledgeSource: (sourceId: string) => void;
  onOpenFile: (path: string) => void;
  onOpenPreview?: (path: string) => void;
  onOpenSubtask: (taskId: string, taskLabel?: string) => void;
}

/** Owns one Canvas's current/version reads and explicit export side effects. */
export function CanvasHostPane({
  workspaceId,
  sessionId,
  canvasId,
  onOpenWikiPage,
  onOpenKnowledgeSource,
  onOpenFile,
  onOpenPreview,
  onOpenSubtask,
}: CanvasHostPaneProps) {
  const { t } = useCopy();
  const client = useMemo(() => createWorkbenchApiClient(), []);
  const previewClient = useMemo(() => createProductApiClient(), []);
  const [response, setResponse] = useState<CanvasResponse | null>(null);
  const [versions, setVersions] = useState<CanvasResponse["version"][]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const generationRef = useRef(0);
  const previewRef = useRef<ProductPreviewSession | null>(null);

  const current = useCallback(async () => {
    const generation = ++generationRef.current;
    setLoading(true);
    setError(null);
    try {
      const [next, history] = await Promise.all([
        client.getCanvas(workspaceId, canvasId),
        client.listCanvasVersions(workspaceId, canvasId),
      ]);
      if (generation !== generationRef.current) return;
      assertCanvasOwnership(next, workspaceId, sessionId, canvasId, t("canvas.host.mismatchError"));
      setResponse(next);
      setVersions(history.versions);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("canvas.host.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLoading(false);
    }
  }, [canvasId, client, sessionId, t, workspaceId]);

  useEffect(() => {
    setResponse(null);
    setVersions([]);
    void current();
    return () => {
      generationRef.current += 1;
    };
  }, [canvasId, current, sessionId, workspaceId]);

  useEffect(() => () => {
    const preview = previewRef.current;
    if (preview) {
      void previewClient.closeWorkspacePreview(preview.workspace_id, preview.preview_id)
        .catch(() => undefined);
    }
  }, [previewClient]);

  async function selectVersion(version: number): Promise<void> {
    const generation = ++generationRef.current;
    setLoading(true);
    setError(null);
    try {
      const next = await client.getCanvasVersion(workspaceId, canvasId, version);
      if (generation !== generationRef.current) return;
      assertCanvasOwnership(next, workspaceId, sessionId, canvasId, t("canvas.host.mismatchError"));
      if (next.version.version !== version || next.document.version !== version) {
        throw new Error(t("canvas.host.versionMismatchError"));
      }
      setResponse(next);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("canvas.host.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLoading(false);
    }
  }

  async function exportDownload(version: number): Promise<void> {
    const exported = await client.getCanvasExport(workspaceId, canvasId, version);
    assertCanvasExport(exported, canvasId, version, t("canvas.host.exportMismatchError"));
    downloadEvidenceFile({
      filename: exported.suggested_filename,
      mediaType: exported.preview_content_type,
      content: new Blob([exported.html], { type: exported.preview_content_type }),
    });
  }

  async function exportPreview(version: number): Promise<void> {
    // Open the blank popup synchronously inside the click gesture BEFORE any
    // async requests so popup blockers cannot reject the delayed navigation.
    let opened: Window | null = null;
    try {
      opened = window.open("about:blank", "_blank");
      if (opened) opened.opener = null;
    } catch {
      opened = null;
    }

    let savedPath = "";
    try {
      const saved = await client.saveCanvasExport(workspaceId, canvasId, { version });
      assertCanvasExport(saved, canvasId, version, t("canvas.host.exportMismatchError"));
      const path = saved.preview_path ?? saved.path;
      if (!path) throw new Error(t("canvas.host.missingPreviewPathError"));
      savedPath = path;

      if (!opened && onOpenPreview) {
        onOpenPreview(path);
        return;
      }

      const preview = await previewClient.createWorkspacePreview(workspaceId, { path });
      if (preview.workspace_id !== workspaceId) {
        void previewClient.closeWorkspacePreview(preview.workspace_id, preview.preview_id)
          .catch(() => undefined);
        throw new Error(t("canvas.host.previewWorkspaceMismatchError"));
      }
      if (!opened) {
        await previewClient.closeWorkspacePreview(preview.workspace_id, preview.preview_id)
          .catch(() => undefined);
        throw new Error(t("canvas.host.previewBlockedError", { path }));
      }
      try {
        opened.opener = null;
        opened.location.replace(preview.url);
      } catch (navError) {
        await previewClient.closeWorkspacePreview(preview.workspace_id, preview.preview_id)
          .catch(() => undefined);
        throw new Error(
          t("canvas.host.previewOpenError", {
            path,
            error: errorMessage(navError, t("canvas.host.loadErrorFallback")),
          }),
        );
      }
      const previous = previewRef.current;
      previewRef.current = preview;
      if (previous) {
        void previewClient.closeWorkspacePreview(previous.workspace_id, previous.preview_id)
          .catch(() => undefined);
      }
    } catch (caught) {
      opened?.close();
      if (caught instanceof Error) throw caught;
      throw new Error(
        savedPath
          ? t("canvas.host.previewOpenError", { path: savedPath, error: String(caught) })
          : errorMessage(caught, t("canvas.host.loadErrorFallback")),
      );
    }
  }

  function openEvidence(evidence: CanvasEvidence): void {
    switch (evidence.kind) {
      case "wiki_page":
        onOpenWikiPage(evidence.reference);
        break;
      case "knowledge_source":
        onOpenKnowledgeSource(evidence.reference);
        break;
      case "workspace_file":
        onOpenFile(evidence.reference);
        break;
      case "subtask":
        onOpenSubtask(evidence.reference, evidence.label);
        break;
    }
  }

  return (
    <section className="inspector-section canvas-host" aria-label={t("canvas.host.ariaLabel")}>
      <div className="inspector-section__heading canvas-host__toolbar">
        <span className="inspector-empty-line">
          {response
            ? t("canvas.host.updatedAt", { time: formatCanvasTimestamp(response.canvas.updated_at) })
            : canvasId}
        </span>
        <button
          type="button"
          className="ghost"
          disabled={loading}
          onClick={() => void current()}
        >
          {loading ? t("canvas.host.refreshing") : t("canvas.host.refresh")}
        </button>
      </div>
      <CanvasPane
        response={response}
        versions={versions}
        loading={loading}
        error={error}
        onSelectVersion={selectVersion}
        onExportDownload={exportDownload}
        onExportPreview={exportPreview}
        onOpenEvidence={openEvidence}
      />
    </section>
  );
}

function assertCanvasOwnership(
  response: CanvasResponse,
  workspaceId: string,
  sessionId: string,
  canvasId: string,
  message: string,
): void {
  if (
    response.canvas.canvas_id !== canvasId ||
    response.canvas.workspace_id !== workspaceId ||
    response.canvas.product_session_id !== sessionId ||
    response.version.canvas_id !== response.canvas.canvas_id ||
    response.version.version !== response.document.version
  ) {
    throw new Error(message);
  }
}

function assertCanvasExport(
  exported: { canvas_id: string; version: number },
  canvasId: string,
  version: number,
  message: string,
): void {
  if (exported.canvas_id !== canvasId || exported.version !== version) {
    throw new Error(message);
  }
}

function errorMessage(caught: unknown, fallback: string): string {
  return caught instanceof Error ? caught.message : fallback;
}
