"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import { downloadEvidenceFile } from "../product/evidence-export";
import {
  createWorkbenchApiClient,
  type WorkbenchKnowledgeSourceDetailResponse,
} from "../product/product-client";
import { InspectorEmpty } from "./InspectorEmpty";

const SOURCE_TEXT_PREVIEW_LIMIT = 64 * 1024;

function boundedText(value: string, limit: number): string {
  return value.length <= limit ? value : value.slice(0, limit);
}

export interface KnowledgeSourcePaneProps {
  workspaceId: string;
  sourceId: string;
}

/** Source provenance, extraction diagnostics, bounded text, and raw bytes. */
export function KnowledgeSourcePane({
  workspaceId,
  sourceId,
}: KnowledgeSourcePaneProps) {
  const { t } = useCopy();
  const client = useMemo(() => createWorkbenchApiClient(), []);
  const [response, setResponse] = useState<WorkbenchKnowledgeSourceDetailResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [downloading, setDownloading] = useState(false);
  const generationRef = useRef(0);

  const load = useCallback(async () => {
    const generation = ++generationRef.current;
    setLoading(true);
    setError(null);
    try {
      const next = await client.getKnowledgeSource(workspaceId, sourceId);
      if (generation !== generationRef.current) return;
      if (
        next.source.source.source_id !== sourceId ||
        next.source.source.workspace_id !== workspaceId
      ) {
        throw new Error(t("knowledge.source.mismatchError"));
      }
      setResponse(next);
    } catch (caught) {
      if (generation === generationRef.current) {
        setError(errorMessage(caught, t("knowledge.source.loadErrorFallback")));
      }
    } finally {
      if (generation === generationRef.current) setLoading(false);
    }
  }, [client, sourceId, t, workspaceId]);

  useEffect(() => {
    setResponse(null);
    void load();
    return () => {
      generationRef.current += 1;
    };
  }, [load, sourceId, workspaceId]);

  async function downloadRaw(): Promise<void> {
    if (downloading || !response) return;
    setDownloading(true);
    setError(null);
    try {
      const content = await client.downloadKnowledgeSource(workspaceId, sourceId);
      const source = response.source.source;
      downloadEvidenceFile({
        filename: source.path.split(/[\\/]/u).pop() || `${source.display_name}.bin`,
        mediaType: content.type || "application/octet-stream",
        content,
      });
    } catch (caught) {
      setError(errorMessage(caught, t("knowledge.source.loadErrorFallback")));
    } finally {
      setDownloading(false);
    }
  }

  const source = response?.source.source ?? null;
  const extraction = response?.extraction ?? null;
  const failure = response?.source.failure ?? null;
  const extractionText = extraction?.text === null || extraction?.text === undefined
    ? null
    : boundedText(extraction.text, SOURCE_TEXT_PREVIEW_LIMIT);
  const textTruncated = extraction?.text !== null && extraction?.text !== undefined &&
    extractionText !== extraction.text;

  return (
    <section
      className="inspector-section knowledge-source"
      aria-label={t("knowledge.source.ariaLabel")}
      aria-busy={loading}
    >
      <div className="inspector-section__heading">
        <h3>{source?.display_name || t("knowledge.source.defaultTitle")}</h3>
        <div className="field-actions">
          <button type="button" className="ghost" disabled={loading} onClick={() => void load()}>
            {loading ? t("knowledge.source.refreshing") : t("knowledge.source.refresh")}
          </button>
          {source ? (
            <button
              type="button"
              className="secondary knowledge-source__download"
              disabled={downloading}
              aria-busy={downloading}
              onClick={() => void downloadRaw()}
            >
              {downloading ? t("knowledge.source.downloadingRaw") : t("knowledge.source.downloadRaw")}
            </button>
          ) : null}
        </div>
      </div>
      {error ? <p className="inspector-empty-line" role="alert">{error}</p> : null}
      {loading && !response ? <p role="status">{t("knowledge.source.loadingStatus")}</p> : null}
      {!loading && !response && !error ? (
        <InspectorEmpty
          title={t("knowledge.source.unavailableTitle")}
          body={t("knowledge.source.unavailableBody")}
        />
      ) : null}

      {source ? (
        <>
          <dl className="inspector-facts knowledge-source__metadata">
            <Fact label={t("knowledge.source.idLabel")} value={source.source_id} mono />
            <Fact label={t("knowledge.source.groupLabel")} value={source.group_name} />
            <Fact label={t("knowledge.source.pathLabel")} value={source.path} mono />
            <Fact label={t("knowledge.source.storageLabel")} value={source.storage_kind} />
            <Fact label={t("knowledge.source.formatLabel")} value={source.format} />
            <Fact label={t("knowledge.source.mediaLabel")} value={source.media_kind} />
            <Fact label={t("knowledge.source.statusLabel")} value={source.status} />
            <Fact label={t("knowledge.source.bytesLabel")} value={source.byte_size.toLocaleString("en-US")} />
            <Fact label={t("knowledge.source.currentRevisionLabel")} value={String(source.current_revision)} />
            <Fact label={t("knowledge.source.currentHashLabel")} value={source.current_hash} mono />
            <Fact label={t("knowledge.source.parserLabel")} value={source.parser} mono />
            <Fact label={t("knowledge.source.updatedLabel")} value={source.updated_at} />
          </dl>

          {response!.source.dirty ? (
            <p className="knowledge-source__dirty" role="note">
              {t("knowledge.source.dirtyNote")}
            </p>
          ) : null}
          {failure ? (
            <section
              className="knowledge-source__error"
              aria-label={t("knowledge.source.failureAriaLabel")}
              role="alert"
            >
              <strong>{failure.code}</strong>
              <p>{failure.reason}</p>
              <small>
                {[failure.job_id, failure.attempt_id, failure.run_id]
                  .filter(Boolean)
                  .join(" · ")}
              </small>
            </section>
          ) : null}
          {source.error_code || source.error_message ? (
            <section className="knowledge-source__error" role="alert">
              <strong>{source.error_code ?? t("knowledge.source.sourceErrorTitle")}</strong>
              <p>{source.error_message ?? t("knowledge.source.sourceErrorFallback")}</p>
            </section>
          ) : null}

          <section
            className="knowledge-source__extraction"
            aria-label={t("knowledge.source.extractionAriaLabel")}
          >
            <h4>{t("knowledge.source.extractionTitle")}</h4>
            {extraction ? (
              <>
                <dl className="inspector-facts">
                  <Fact label={t("knowledge.source.statusLabel")} value={extraction.status} />
                  <Fact label={t("knowledge.source.extractionRevisionLabel")} value={String(extraction.source_revision)} />
                  <Fact label={t("knowledge.source.extractionHashLabel")} value={extraction.source_hash} mono />
                  <Fact label={t("knowledge.source.parserLabel")} value={extraction.parser} mono />
                  <Fact label={t("knowledge.source.updatedLabel")} value={extraction.updated_at} />
                </dl>
                {extraction.error_code || extraction.error_message ? (
                  <p className="knowledge-source__error" role="alert">
                    {extraction.error_code ?? t("knowledge.source.extractionFailedFallback")}:{" "}
                    {extraction.error_message ?? t("knowledge.source.extractionNoDiagnostic")}
                  </p>
                ) : null}
                {extractionText !== null ? (
                  <pre className="knowledge-source__text" tabIndex={0}>{extractionText}</pre>
                ) : (
                  <p>{t("knowledge.source.extractionNoText")}</p>
                )}
                {textTruncated ? (
                  <p role="note">{t("knowledge.source.extractionTruncated")}</p>
                ) : null}
              </>
            ) : (
              <p>{t("knowledge.source.extractionMissing")}</p>
            )}
          </section>
        </>
      ) : null}
    </section>
  );
}

function Fact({
  label,
  value,
  mono = false,
}: {
  label: string;
  value: string;
  mono?: boolean;
}) {
  return (
    <div>
      <dt>{label}</dt>
      <dd>{mono ? <code>{value}</code> : value}</dd>
    </div>
  );
}

function errorMessage(caught: unknown, fallback: string): string {
  return caught instanceof Error ? caught.message : fallback;
}
