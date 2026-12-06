"use client";

import {
  FileTextIcon,
  ResetIcon,
  ZoomInIcon,
  ZoomOutIcon,
} from "@radix-ui/react-icons";
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type Ref,
} from "react";
import type { MermaidConfig } from "mermaid";

import { useCopy } from "../copy/CopyProvider";

import {
  createSandboxedSvgDocument,
  DIAGRAM_ZOOM_STEP,
  diagramErrorMessage,
  diagramSourceError,
  MAX_MERMAID_RENDER_CHARACTERS,
  MAX_MERMAID_SOURCE_CHARACTERS,
  MAX_SVG_SOURCE_CHARACTERS,
  normalizeDiagramZoom,
  sanitizeDiagramSvg,
  type DiagramKind,
} from "./diagram-preview";

export type DiagramPreviewProps = {
  source: string;
  title?: string;
};

type RenderState =
  | { status: "idle" }
  | { status: "loading" }
  | { status: "ready"; svg: string }
  | { status: "error"; error: string };

/** Mermaid is dynamically imported and rendered only after the preview nears view. */
export function MermaidPreview({
  source,
  title,
}: DiagramPreviewProps) {
  const { t } = useCopy();
  const resolvedTitle = title ?? t("diagramPreview.mermaidTitle");
  const reactId = useId();
  const { rootRef, isNearViewport } = useNearViewport<HTMLElement>();
  const [themeRevision, setThemeRevision] = useState(0);
  const [state, setState] = useState<RenderState>({ status: "idle" });
  const sourceError = diagramSourceError(
    source,
    "Mermaid",
    MAX_MERMAID_SOURCE_CHARACTERS,
  );

  useEffect(() => {
    const observer = new MutationObserver(() => {
      setThemeRevision((revision) => revision + 1);
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
    const frame = rootRef.current?.closest(".product-app-frame");
    if (frame) {
      observer.observe(frame, {
        attributes: true,
        attributeFilter: ["data-skin"],
      });
    }
    return () => observer.disconnect();
  }, [rootRef]);

  useEffect(() => {
    let active = true;
    if (sourceError) {
      setState({ status: "error", error: sourceError });
      return () => { active = false; };
    }
    if (!isNearViewport) {
      setState({ status: "idle" });
      return () => { active = false; };
    }

    setState({ status: "loading" });
    const renderId = `diagram-preview-${reactId.replace(/[^A-Za-z0-9_-]/gu, "")}`;
    void import("mermaid")
      .then(async ({ default: mermaid }) => {
        if (!active) return;
        const theme = readMermaidTheme(rootRef.current);
        const config: MermaidConfig = {
          startOnLoad: false,
          securityLevel: "strict",
          suppressErrorRendering: true,
          htmlLabels: false,
          flowchart: { htmlLabels: false },
          maxTextSize: MAX_MERMAID_SOURCE_CHARACTERS,
          ...theme,
        };
        mermaid.initialize(config);
        const rendered = await mermaid.render(renderId, source);
        if (!active) return;
        const sanitized = sanitizeDiagramSvg(rendered.svg, {
          allowStyles: true,
          maximum: MAX_MERMAID_RENDER_CHARACTERS,
        });
        if (!active) return;
        if (sanitized.ok) {
          setState({ status: "ready", svg: sanitized.svg });
        } else {
          setState({ status: "error", error: sanitized.error });
        }
      })
      .catch((caught: unknown) => {
        if (active) {
          setState({
            status: "error",
            error: diagramErrorMessage(caught, t("diagramPreview.mermaidRenderError")),
          });
        }
      });

    return () => { active = false; };
  }, [isNearViewport, reactId, rootRef, source, sourceError, t, themeRevision]);

  return (
    <DiagramPreviewLayout
      rootRef={rootRef}
      kind="Mermaid"
      source={source}
      title={resolvedTitle}
      state={state}
    />
  );
}

/** Raw SVG is sanitized, then rendered in an opaque-origin, no-script iframe. */
export function SvgPreview({
  source,
  title,
}: DiagramPreviewProps) {
  const { t } = useCopy();
  const resolvedTitle = title ?? t("diagramPreview.svgTitle");
  const [state, setState] = useState<RenderState>({ status: "loading" });

  useEffect(() => {
    let active = true;
    setState({ status: "loading" });
    const sanitized = sanitizeDiagramSvg(source);
    if (active) {
      if (sanitized.ok) {
        setState({ status: "ready", svg: sanitized.svg });
      } else {
        setState({ status: "error", error: sanitized.error });
      }
    }
    return () => { active = false; };
  }, [source]);

  return (
    <DiagramPreviewLayout
      kind="SVG"
      source={source}
      title={resolvedTitle}
      state={state}
    />
  );
}

function DiagramPreviewLayout({
  rootRef,
  kind,
  source,
  title,
  state,
}: Omit<DiagramPreviewProps, "title"> & {
  title: string;
  rootRef?: Ref<HTMLElement>;
  kind: DiagramKind;
  state: RenderState;
}) {
  const { t } = useCopy();
  const [sourceView, setSourceView] = useState(false);
  const [zoom, setZoom] = useState(1);
  const error = state.status === "error" ? state.error : null;
  const ready = state.status === "ready" && !error;
  const canZoom = ready && !sourceView;
  const maximum = kind === "Mermaid"
    ? MAX_MERMAID_SOURCE_CHARACTERS
    : MAX_SVG_SOURCE_CHARACTERS;
  const visibleSource = source.slice(0, maximum);
  const srcDoc = useMemo(
    () => state.status === "ready"
      ? createSandboxedSvgDocument(state.svg, zoom)
      : null,
    [state, zoom],
  );

  useEffect(() => setZoom(1), [source]);

  function adjustZoom(amount: number) {
    setZoom((current) => normalizeDiagramZoom(current + amount));
  }

  function handleZoomKey(event: KeyboardEvent<HTMLDivElement>) {
    if (event.altKey || event.ctrlKey || event.metaKey || !canZoom) return;
    if (event.key === "+" || event.key === "=") {
      event.preventDefault();
      adjustZoom(DIAGRAM_ZOOM_STEP);
    } else if (event.key === "-" || event.key === "_") {
      event.preventDefault();
      adjustZoom(-DIAGRAM_ZOOM_STEP);
    } else if (event.key === "0") {
      event.preventDefault();
      setZoom(1);
    }
  }

  const dataState = error ? "error" : sourceView ? "source" : state.status;
  return (
    <section
      ref={rootRef}
      className="diagram-preview-root"
      aria-label={title}
      data-kind={kind.toLowerCase()}
      data-state={dataState}
    >
      <div className="diagram-preview-toolbar">
        <span className="diagram-preview-kind">{kind}</span>
        <div className="diagram-preview-controls" role="group" aria-label={t("diagramPreview.controls", { title })}>
          <button
            type="button"
            className="diagram-preview-control"
            aria-label={sourceView ? t("diagramPreview.showRendered") : t("diagramPreview.showSource")}
            aria-pressed={sourceView}
            title={sourceView ? t("diagramPreview.showRendered") : t("diagramPreview.showSource")}
            onClick={() => setSourceView((visible) => !visible)}
          >
            <FileTextIcon aria-hidden="true" />
          </button>
          <span className="diagram-preview-divider" aria-hidden="true" />
          <button
            type="button"
            className="diagram-preview-control"
            aria-label={t("diagramPreview.zoomOut")}
            title={t("diagramPreview.zoomOutTitle")}
            disabled={!canZoom || zoom <= 0.5}
            onClick={() => adjustZoom(-DIAGRAM_ZOOM_STEP)}
          >
            <ZoomOutIcon aria-hidden="true" />
          </button>
          <output className="diagram-preview-zoom" aria-label={t("diagramPreview.zoomLevel")} aria-live="polite">
            {Math.round(zoom * 100)}%
          </output>
          <button
            type="button"
            className="diagram-preview-control"
            aria-label={t("diagramPreview.zoomIn")}
            title={t("diagramPreview.zoomInTitle")}
            disabled={!canZoom || zoom >= 3}
            onClick={() => adjustZoom(DIAGRAM_ZOOM_STEP)}
          >
            <ZoomInIcon aria-hidden="true" />
          </button>
          <button
            type="button"
            className="diagram-preview-control"
            aria-label={t("diagramPreview.resetZoom")}
            title={t("diagramPreview.resetZoomTitle")}
            disabled={!canZoom || zoom === 1}
            onClick={() => setZoom(1)}
          >
            <ResetIcon aria-hidden="true" />
          </button>
        </div>
      </div>

      {error ? (
        <div className="diagram-preview-error" role="alert">
          <strong>{t("diagramPreview.unavailable", { kind })}</strong>
          <span>{error}</span>
        </div>
      ) : null}

      {sourceView ? (
        <pre className="diagram-preview-source" aria-label={t("diagramPreview.sourceLabel", { kind })} tabIndex={0}>
          {visibleSource}
        </pre>
      ) : null}

      {!sourceView && !error && !ready ? (
        <div className="diagram-preview-status" role="status">
          {state.status === "idle"
            ? t("diagramPreview.waitingViewport")
            : t("diagramPreview.rendering", { kind })}
        </div>
      ) : null}

      {!sourceView && !error && ready && srcDoc ? (
        <div
          className="diagram-preview-stage"
          tabIndex={0}
          aria-label={t("diagramPreview.stageLabel", { title })}
          onKeyDown={handleZoomKey}
        >
          <iframe
            className="diagram-preview-frame"
            title={t("diagramPreview.frameTitle", { title })}
            srcDoc={srcDoc}
            sandbox=""
            loading="lazy"
            referrerPolicy="no-referrer"
          />
        </div>
      ) : null}
    </section>
  );
}

function useNearViewport<T extends HTMLElement>() {
  const rootRef = useRef<T>(null);
  const [isNearViewport, setIsNearViewport] = useState(false);

  useEffect(() => {
    const node = rootRef.current;
    if (!node) return;
    if (typeof IntersectionObserver === "undefined") {
      setIsNearViewport(true);
      return;
    }
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) {
        setIsNearViewport(true);
        observer.disconnect();
      }
    }, { rootMargin: "240px" });
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  return { rootRef, isNearViewport };
}

function readMermaidTheme(host: HTMLElement | null): Pick<MermaidConfig, "theme" | "themeVariables"> {
  const themeRoot = host?.closest<HTMLElement>(".product-app-frame") ?? document.documentElement;
  const styles = window.getComputedStyle(themeRoot);
  const tokenNames = {
    background: "--cp-surface-raised",
    primaryColor: "--cp-surface-raised",
    primaryTextColor: "--cp-fg",
    primaryBorderColor: "--cp-border-strong",
    lineColor: "--cp-fg-2",
    secondaryColor: "--cp-surface",
    tertiaryColor: "--cp-bg",
  } as const;
  const themeVariables = Object.fromEntries(
    Object.entries(tokenNames).map(([name, token]) => [name, styles.getPropertyValue(token).trim()]),
  );
  if (Object.values(themeVariables).every(Boolean)) {
    return { theme: "base", themeVariables };
  }
  return { theme: document.documentElement.dataset.theme === "dark" ? "dark" : "default" };
}

