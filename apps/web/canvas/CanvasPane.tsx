"use client";

import {
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import type { components } from "../generated/api-types";
import { useCopy } from "../copy/CopyProvider";
import { RichText } from "../product-v2/RichText";
import { CanvasChart } from "./CanvasChart";
import {
  boundedLabel,
  boundedText,
  CANVAS_TEXT_PREVIEW_LIMIT,
  canvasBlockKey,
  formatCanvasTimestamp,
  sanitizeCanvasComparisonCell,
} from "./canvas-utils";

export type CanvasResponse = components["schemas"]["CanvasResponse"];
export type CanvasVersionMetadata = components["schemas"]["CanvasVersionMetadata"];
export type CanvasDocument = components["schemas"]["CanvasDocument"];
export type CanvasBlock = components["schemas"]["CanvasBlock"];
export type CanvasEvidence = components["schemas"]["CanvasEvidence"];
type CanvasComparisonRowView = Extract<CanvasBlock, { kind: "comparison" }>["rows"][number];
type CanvasTimelineEntryView = Extract<CanvasBlock, { kind: "timeline" }>["entries"][number];

export interface CanvasPaneProps {
  response: CanvasResponse | null;
  versions: readonly CanvasVersionMetadata[];
  loading?: boolean;
  error?: string | null;
  onSelectVersion: (version: number) => void | Promise<void>;
  onExportDownload: (version: number) => void | Promise<void>;
  onExportPreview: (version: number) => void | Promise<void>;
  onOpenEvidence: (evidence: CanvasEvidence) => void;
}

type PendingExport = {
  readonly kind: "download" | "preview";
  readonly version: number;
};

/**
 * Controlled Canvas document surface. The parent owns identity, multiple
 * canvases, fetching, version selection, export transport, and evidence routing.
 */
export function CanvasPane({
  response,
  versions,
  loading = false,
  error = null,
  onSelectVersion,
  onExportDownload,
  onExportPreview,
  onOpenEvidence,
}: CanvasPaneProps) {
  const { t } = useCopy();
  const [versionPending, setVersionPending] = useState<number | null>(null);
  const [exportPending, setExportPending] = useState<PendingExport | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const versionRequestRef = useRef(0);
  const exportRequestRef = useRef(0);
  const selectedVersion = response?.version.version ?? null;
  const canvasId = response?.canvas.canvas_id ?? null;

  useEffect(() => {
    setActionError(null);
  }, [canvasId, selectedVersion]);

  useEffect(() => () => {
    versionRequestRef.current += 1;
    exportRequestRef.current += 1;
  }, []);

  const versionOptions = useMemo(() => {
    if (!response) return [];
    return Array.from(new Set([
      ...versions.map((version) => version.version),
      response.version.version,
      response.canvas.current_version,
    ])).filter((version) => Number.isSafeInteger(version) && version > 0)
      .sort((left, right) => right - left);
  }, [response, versions]);

  async function selectVersion(version: number): Promise<void> {
    if (
      !response ||
      version === response.version.version ||
      versionPending !== null ||
      !Number.isSafeInteger(version) ||
      version < 1
    ) return;
    const request = ++versionRequestRef.current;
    setActionError(null);
    setVersionPending(version);
    try {
      await onSelectVersion(version);
    } catch (caught) {
      if (versionRequestRef.current === request) {
        setActionError(errorMessage(caught, t("canvas.pane.versionLoadFallback")));
      }
    } finally {
      if (versionRequestRef.current === request) setVersionPending(null);
    }
  }

  async function exportSnapshot(kind: PendingExport["kind"]): Promise<void> {
    if (!response || exportPending !== null) return;
    // Capture the selected immutable snapshot before awaiting anything.
    const version = response.version.version;
    const request = ++exportRequestRef.current;
    setActionError(null);
    setExportPending({ kind, version });
    try {
      await (kind === "download" ? onExportDownload(version) : onExportPreview(version));
    } catch (caught) {
      if (exportRequestRef.current === request) {
        setActionError(errorMessage(caught, t("canvas.pane.exportFallback", { version })));
      }
    } finally {
      if (exportRequestRef.current === request) setExportPending(null);
    }
  }

  if (!response) {
    return (
      <section className="canvas-pane canvas-pane--state" aria-label={t("canvas.pane.emptyAriaLabel")}>
        {loading ? <p role="status">{t("canvas.pane.loadingStatus")}</p> : null}
        {error ? <p className="canvas-pane__error" role="alert">{error}</p> : null}
        {!loading && !error ? (
          <div className="canvas-pane__empty">
            <strong>{t("canvas.pane.emptyTitle")}</strong>
            <p>{t("canvas.pane.emptyBody")}</p>
          </div>
        ) : null}
      </section>
    );
  }

  const currentVersion = response.canvas.current_version;
  const selected = response.version.version;
  const viewingOldVersion = selected < currentVersion;
  const previousVersion = previousAvailableVersion(selected, versionOptions);
  const nextVersion = nextAvailableVersion(selected, currentVersion, versionOptions);
  const document = response.document;
  const evidence = (document.evidence ?? []).slice(0, 200);
  const evidenceById = new Map<string, CanvasEvidence>(
    evidence.map((item: CanvasEvidence): [string, CanvasEvidence] => [item.id, item]),
  );
  const blocks = (document.blocks ?? []).slice(0, 100);
  const selectedSummary = response.version.change_summary.trim() ||
    t("canvas.pane.noChangeSummary");

  return (
    <section
      className="canvas-pane"
      aria-label={`${t("canvas.pane.eyebrow")}: ${boundedLabel(document.title, 200)}`}
      aria-busy={loading || versionPending !== null}
      data-canvas-id={response.canvas.canvas_id}
      data-version={selected}
      data-current-version={currentVersion}
    >
      <header className="canvas-header">
        <div className="canvas-header__identity">
          <p className="canvas-header__eyebrow">{t("canvas.pane.eyebrow")}</p>
          <h1>{boundedText(document.title, 200)}</h1>
          {document.summary ? (
            <p className="canvas-header__summary">{boundedText(document.summary, 4_000)}</p>
          ) : null}
        </div>
        <div className="canvas-export" aria-label={t("canvas.pane.exportAriaLabel", { version: selected })}>
          <button
            type="button"
            className="canvas-export__preview secondary"
            disabled={exportPending !== null || versionPending !== null}
            aria-busy={exportPending?.kind === "preview"}
            onClick={() => void exportSnapshot("preview")}
          >
            {exportPending?.kind === "preview"
              ? t("canvas.pane.preparingPreview", { version: exportPending.version })
              : t("canvas.pane.previewExport")}
          </button>
          <button
            type="button"
            className="canvas-export__download"
            disabled={exportPending !== null || versionPending !== null}
            aria-busy={exportPending?.kind === "download"}
            onClick={() => void exportSnapshot("download")}
          >
            {exportPending?.kind === "download"
              ? t("canvas.pane.downloadingSnapshot", { version: exportPending.version })
              : t("canvas.pane.downloadSnapshot")}
          </button>
        </div>
      </header>

      <section className="canvas-version" aria-label={t("canvas.pane.versionsAriaLabel")}>
        <div className="canvas-version__controls">
          <button
            type="button"
            className="canvas-version__previous secondary"
            disabled={previousVersion === null || versionPending !== null}
            onClick={() => void selectVersion(previousVersion!)}
          >
            {t("canvas.pane.previousVersion")}
          </button>
          <label className="canvas-version__select">
            <span>{t("canvas.pane.versionSelectLabel")}</span>
            <select
              value={selected}
              disabled={versionPending !== null}
              onChange={(event) => void selectVersion(Number(event.target.value))}
            >
              {versionOptions.map((version) => {
                const metadata = versions.find((item: CanvasVersionMetadata) => item.version === version);
                const summary = version === selected
                  ? response.version.change_summary
                  : metadata?.change_summary;
                return (
                  <option value={version} key={version}>
                    {`v${version}${version === currentVersion ? t("canvas.pane.latestTag") : ""}${summary?.trim() ? ` — ${boundedLabel(summary, 100)}` : ""}`}
                  </option>
                );
              })}
            </select>
          </label>
          <button
            type="button"
            className="canvas-version__next secondary"
            disabled={nextVersion === null || versionPending !== null}
            onClick={() => void selectVersion(nextVersion!)}
          >
            {t("canvas.pane.nextVersion")}
          </button>
          <span className="canvas-version__current">
            {t("canvas.pane.versionCounter", { selected, current: currentVersion })}
          </span>
        </div>
        <p className="canvas-version__summary" data-testid="canvas-version-summary">
          {boundedText(selectedSummary, 4_000)}
        </p>
        <p className="canvas-version__timestamp">
          {t("canvas.pane.snapshotCreatedPrefix")}
          <time dateTime={response.version.created_at}>
            {formatCanvasTimestamp(response.version.created_at)}
          </time>
        </p>
        {viewingOldVersion ? (
          <p className="canvas-version__older" role="note">
            {t("canvas.pane.olderSnapshotNote", { current: currentVersion, selected })}
          </p>
        ) : null}
        {versionPending !== null ? (
          <p className="canvas-version__pending" role="status">
            {t("canvas.pane.loadingVersionStatus", { version: versionPending })}
          </p>
        ) : null}
      </section>

      {loading ? <p className="canvas-pane__refresh" role="status">{t("canvas.pane.refreshingStatus")}</p> : null}
      {error ? <p className="canvas-pane__error" role="alert">{error}</p> : null}
      {actionError ? <p className="canvas-pane__error" role="alert">{actionError}</p> : null}

      <div className="canvas-blocks">
        {blocks.length === 0 ? (
          <div className="canvas-pane__empty">
            <strong>{t("canvas.pane.noBlocksTitle")}</strong>
            <p>{t("canvas.pane.noBlocksBody")}</p>
          </div>
        ) : null}
        {blocks.map((block: CanvasBlock, index: number) => (
          <CanvasBlockView
            key={canvasBlockKey(block, index)}
            block={block}
            evidenceById={evidenceById}
            onOpenEvidence={onOpenEvidence}
            t={t}
          />
        ))}
      </div>

      {versions.length > 0 ? (
        <details className="canvas-history">
          <summary>{t("canvas.pane.versionHistoryTitle")}</summary>
          <ol className="canvas-history__list">
            {[...versions]
              .sort((left, right) => right.version - left.version)
              .slice(0, 50)
              .map((metadata) => (
                <li
                  key={`${metadata.canvas_id}:${metadata.version}`}
                  className="canvas-history__entry"
                  data-active={metadata.version === selected || undefined}
                >
                  <button
                    type="button"
                    disabled={versionPending !== null || metadata.version === selected}
                    aria-current={metadata.version === selected ? "true" : undefined}
                    onClick={() => void selectVersion(metadata.version)}
                  >
                    v{metadata.version}
                  </button>
                  <div>
                    <p>{boundedText(metadata.change_summary || t("canvas.pane.noChangeSummary"), 4_000)}</p>
                    <time dateTime={metadata.created_at}>
                      {formatCanvasTimestamp(metadata.created_at)}
                    </time>
                  </div>
                </li>
              ))}
          </ol>
          {versions.length > 50 ? <p>{t("canvas.pane.historyLimitNote")}</p> : null}
        </details>
      ) : null}
    </section>
  );
}

function CanvasBlockView({
  block,
  evidenceById,
  onOpenEvidence,
  t,
}: {
  block: CanvasBlock;
  evidenceById: ReadonlyMap<string, CanvasEvidence>;
  onOpenEvidence: (evidence: CanvasEvidence) => void;
  t: (key: string, params?: Record<string, string | number>) => string;
}) {
  switch (block.kind) {
    case "metric":
      return (
        <article
          className="canvas-block canvas-metric"
          data-tone={block.tone ?? "neutral"}
          aria-label={boundedLabel(block.label, 200)}
        >
          <span className="canvas-metric__label">{boundedText(block.label, 200)}</span>
          <strong className="canvas-metric__value">{boundedText(block.value, 500)}</strong>
          {block.delta ? (
            <span className="canvas-metric__delta">{boundedText(block.delta, 200)}</span>
          ) : null}
        </article>
      );
    case "comparison":
      return (
        <section className="canvas-block canvas-comparison" aria-label={t("canvas.pane.comparisonTitle")}>
          <h3>{t("canvas.pane.comparisonTitle")}</h3>
          <div className="canvas-comparison__scroll">
            <table>
              <thead>
                <tr>
                  {block.columns.slice(0, 12).map((column: string, index: number) => (
                    <th scope="col" key={`${index}:${column}`}>
                      {boundedLabel(column, 200) || t("canvas.pane.columnFallback", { index: index + 1 })}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.slice(0, 100).map((row: CanvasComparisonRowView, rowIndex: number) => (
                  <tr key={rowIndex}>
                    {block.columns.slice(0, 12).map((_: string, cellIndex: number) => (
                      <td key={cellIndex}>
                        {boundedText(sanitizeCanvasComparisonCell(row.cells[cellIndex] ?? "—"), 2_000)}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </section>
      );
    case "chart":
      return <div className="canvas-block canvas-block--chart"><CanvasChart block={block} /></div>;
    case "timeline":
      return (
        <section className="canvas-block canvas-timeline" aria-label={t("canvas.pane.timelineTitle")}>
          <h3>{t("canvas.pane.timelineTitle")}</h3>
          {block.entries.length === 0 ? <p>{t("canvas.pane.timelineEmpty")}</p> : null}
          <ol className="canvas-timeline__list">
            {block.entries.slice(0, 100).map((entry: CanvasTimelineEntryView, index: number) => (
              <li className="canvas-timeline__entry" key={`${entry.date}:${index}`}>
                <time dateTime={entry.date}>{entry.date}</time>
                <div className="canvas-timeline__content">
                  <h4>{boundedText(entry.title, 200)}</h4>
                  {entry.description ? <p>{boundedText(entry.description, 4_000)}</p> : null}
                  {(entry.evidence_ids ?? []).length > 0 ? (
                    <div className="canvas-timeline__evidence" aria-label={t("canvas.pane.timelineEvidenceAria")}>
                      {(entry.evidence_ids ?? []).slice(0, 100).map((id: string) => {
                        const item = evidenceById.get(id);
                        return item ? (
                          <button
                            type="button"
                            className="canvas-evidence-link"
                            key={id}
                            onClick={() => onOpenEvidence(item)}
                          >
                            {boundedLabel(item.label, 200)}
                          </button>
                        ) : null;
                      })}
                    </div>
                  ) : null}
                </div>
              </li>
            ))}
          </ol>
        </section>
      );
    case "evidence_gallery": {
      const items = (block.evidence_ids ?? []).slice(0, 100).flatMap((id: string) => {
        const item = evidenceById.get(id);
        return item ? [item] : [];
      });
      return (
        <section className="canvas-block canvas-evidence" aria-label={t("canvas.pane.evidenceTitle")}>
          <h3>{t("canvas.pane.evidenceTitle")}</h3>
          {items.length === 0 ? <p>{t("canvas.pane.evidenceEmpty")}</p> : null}
          <div className="canvas-evidence__grid">
            {items.map((item: CanvasEvidence) => (
              <EvidenceCard evidence={item} onOpen={onOpenEvidence} key={item.id} t={t} />
            ))}
          </div>
        </section>
      );
    }
    case "text":
      return <TextBlock format={block.format} text={block.text} t={t} />;
    default:
      return (
        <section className="canvas-block canvas-block--unsupported" role="note">
          {t("canvas.pane.unsupportedBlock")}
        </section>
      );
  }
}

function TextBlock({
  format,
  text,
  t,
}: {
  format: string;
  text: string;
  t: (key: string, params?: Record<string, string | number>) => string;
}) {
  const bounded = boundedText(text, CANVAS_TEXT_PREVIEW_LIMIT);
  const truncated = bounded !== text;
  return (
    <article className="canvas-block canvas-text" data-format={format}>
      {format === "markdown" ? (
        <div className="canvas-text__markdown"><RichText content={bounded} /></div>
      ) : (
        <pre className="canvas-text__plain" tabIndex={0}>{bounded}</pre>
      )}
      {truncated ? <p role="note">{t("canvas.pane.textTruncatedNote")}</p> : null}
    </article>
  );
}

function EvidenceCard({
  evidence,
  onOpen,
  t,
}: {
  evidence: CanvasEvidence;
  onOpen: (evidence: CanvasEvidence) => void;
  t: (key: string, params?: Record<string, string | number>) => string;
}) {
  return (
    <button
      type="button"
      className="canvas-evidence-card"
      data-evidence-kind={evidence.kind}
      onClick={() => onOpen(evidence)}
      aria-label={t("canvas.pane.openEvidenceAria", { label: boundedLabel(evidence.label, 200) })}
    >
      <span className="canvas-evidence-card__kind">{evidenceKindLabel(evidence.kind, t)}</span>
      <strong>{boundedText(evidence.label, 200)}</strong>
      <code>{boundedText(evidence.reference, 1_000)}</code>
      {evidence.excerpt ? <span>{boundedText(evidence.excerpt, 4_000)}</span> : null}
    </button>
  );
}

function evidenceKindLabel(
  value: string,
  t: (key: string, params?: Record<string, string | number>) => string,
): string {
  switch (value) {
    case "wiki_page":
      return t("canvas.pane.evidenceKindWikiPage");
    case "knowledge_source":
      return t("canvas.pane.evidenceKindKnowledgeSource");
    case "workspace_file":
      return t("canvas.pane.evidenceKindWorkspaceFile");
    case "subtask":
      return t("canvas.pane.evidenceKindSubtask");
    default:
      return humanizeKind(value);
  }
}

function previousAvailableVersion(selected: number, options: readonly number[]): number | null {
  const previous = options.filter((version) => version < selected).sort((a, b) => b - a)[0];
  if (previous !== undefined) return previous;
  return selected > 1 ? selected - 1 : null;
}

function nextAvailableVersion(
  selected: number,
  current: number,
  options: readonly number[],
): number | null {
  const next = options.filter((version) => version > selected).sort((a, b) => a - b)[0];
  if (next !== undefined) return next;
  return selected < current ? selected + 1 : null;
}

function errorMessage(caught: unknown, fallback: string): string {
  return caught instanceof Error && caught.message.trim() ? caught.message : fallback;
}

function humanizeKind(value: string): string {
  return value.split("_").map((part) => part.charAt(0).toUpperCase() + part.slice(1)).join(" ");
}

