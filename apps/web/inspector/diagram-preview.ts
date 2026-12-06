export const MAX_MERMAID_SOURCE_CHARACTERS = 20_000;
export const MAX_SVG_SOURCE_CHARACTERS = 200_000;
export const MAX_MERMAID_RENDER_CHARACTERS = 500_000;

export const DIAGRAM_ZOOM_MIN = 0.5;
export const DIAGRAM_ZOOM_MAX = 3;
export const DIAGRAM_ZOOM_STEP = 0.25;

const SVG_NAMESPACE = "http://www.w3.org/2000/svg";
const SAFE_FRAGMENT = /^#[^\s"'()<>\\]+$/u;
const CSS_URL = /url\s*\(\s*(?:"([^"]*)"|'([^']*)'|([^)]*))\s*\)/giu;

/** No scripts, navigation, subdocuments, fonts, images, or network access. */
export const DIAGRAM_IFRAME_CSP = [
  "default-src 'none'",
  "script-src 'none'",
  "object-src 'none'",
  "base-uri 'none'",
  "form-action 'none'",
  "connect-src 'none'",
  "img-src 'none'",
  "media-src 'none'",
  "font-src 'none'",
  "frame-src 'none'",
  "worker-src 'none'",
  "style-src 'unsafe-inline'",
].join("; ");

/**
 * Static, non-scripted SVG only. In particular, animation elements are omitted:
 * they can mutate a sanitized href or event attribute after parsing.
 */
const ALLOWED_SVG_ELEMENTS = new Set([
  "svg", "g", "defs", "desc", "title", "symbol", "use", "switch",
  "path", "rect", "circle", "ellipse", "line", "polyline", "polygon",
  "text", "tspan", "textpath", "marker", "clippath", "mask", "pattern",
  "lineargradient", "radialgradient", "stop", "filter", "style",
  "feblend", "fecolormatrix", "fecomponenttransfer", "fecomposite",
  "feconvolvematrix", "fediffuselighting", "fedisplacementmap",
  "fedistantlight", "fedropshadow", "feflood", "fefunca", "fefuncb",
  "fefuncg", "fefuncr", "fegaussianblur", "femerge", "femergenode",
  "femorphology", "feoffset", "fepointlight", "fespecularlighting",
  "fespotlight", "fetile", "feturbulence",
]);

const BLOCKED_ATTRIBUTES = new Set([
  "src", "srcset", "data", "action", "formaction", "poster", "ping",
  "target", "xml:base", "base",
]);

export type DiagramKind = "Mermaid" | "SVG";

export type SanitizeSvgResult =
  | { ok: true; svg: string }
  | { ok: false; error: string };

export function diagramSourceError(
  source: string,
  kind: DiagramKind,
  maximum: number,
): string | null {
  if (!source.trim()) return `${kind} source is empty.`;
  if (source.length > maximum) {
    return `${kind} source exceeds the ${maximum.toLocaleString("en-US")} character limit. Only the first ${maximum.toLocaleString("en-US")} characters are shown in source view.`;
  }
  return null;
}

/**
 * Parse as XML, fail closed on a non-SVG root, then retain only static SVG
 * elements. Direct SVG drops all author CSS; Mermaid may retain CSS only when it
 * contains no imports, external URLs, script URLs, or legacy executable CSS.
 */
export function sanitizeDiagramSvg(
  source: string,
  {
    allowStyles = false,
    maximum = MAX_SVG_SOURCE_CHARACTERS,
  }: { allowStyles?: boolean; maximum?: number } = {},
): SanitizeSvgResult {
  const sourceError = diagramSourceError(source, "SVG", maximum);
  if (sourceError) return { ok: false, error: sourceError };
  // Reject DTDs/entities rather than relying on browser-specific entity behavior.
  if (/<!(?:DOCTYPE|ENTITY)\b/i.test(source) || /<\?xml-stylesheet\b/i.test(source)) {
    return { ok: false, error: "SVG document types, entities, and stylesheets are not allowed." };
  }

  try {
    const document = new DOMParser().parseFromString(source, "image/svg+xml");
    if (document.querySelector("parsererror")) {
      return { ok: false, error: "SVG is not well-formed XML." };
    }
    const root = document.documentElement;
    if (!root || root.localName.toLowerCase() !== "svg" || !isSvgNamespace(root)) {
      return { ok: false, error: "The document root must be an SVG element." };
    }

    for (const element of [root, ...Array.from(root.querySelectorAll("*"))]) {
      if (!element.isConnected) continue;
      const name = element.localName.toLowerCase();
      if (!isSvgNamespace(element) || !ALLOWED_SVG_ELEMENTS.has(name) || (name === "style" && !allowStyles)) {
        element.remove();
        continue;
      }

      for (const attribute of Array.from(element.attributes)) {
        const name = attribute.name.toLowerCase();
        const value = attribute.value.trim();
        if (
          name.startsWith("on") ||
          BLOCKED_ATTRIBUTES.has(name) ||
          (name === "style" && (!allowStyles || !isSafeSvgCss(value))) ||
          ((name === "href" || name === "xlink:href") && !SAFE_FRAGMENT.test(value)) ||
          (name !== "href" && name !== "xlink:href" && name !== "style" && hasUnsafeCssUrl(value))
        ) {
          element.removeAttribute(attribute.name);
        }
      }

      if (name === "style" && !isSafeSvgCss(element.textContent ?? "")) {
        element.remove();
      }
    }

    // Comments and processing instructions have no rendering value in a preview.
    removeCommentsAndProcessingInstructions(root);
    return { ok: true, svg: new XMLSerializer().serializeToString(root) };
  } catch {
    return { ok: false, error: "SVG could not be sanitized safely." };
  }
}

/** The input must be the output of sanitizeDiagramSvg, never raw workspace SVG. */
export function createSandboxedSvgDocument(sanitizedSvg: string, zoom = 1): string {
  const width = normalizeDiagramZoom(zoom) * 100;
  return `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${DIAGRAM_IFRAME_CSP}"><style>html,body{margin:0;min-height:100%;background:transparent;}body{overflow:auto;}.diagram-preview-isolated-canvas{box-sizing:border-box;width:${width}%;min-height:100%;margin:0 auto;padding:12px;}.diagram-preview-isolated-canvas svg{display:block;width:100%;height:auto;margin:0 auto;}</style></head><body><div class="diagram-preview-isolated-canvas">${sanitizedSvg}</div></body></html>`;
}

export function normalizeDiagramZoom(value: number): number {
  if (!Number.isFinite(value)) return 1;
  const bounded = Math.min(DIAGRAM_ZOOM_MAX, Math.max(DIAGRAM_ZOOM_MIN, value));
  return Math.round(bounded * 100) / 100;
}

export function diagramErrorMessage(caught: unknown, fallback: string): string {
  if (!(caught instanceof Error) || !caught.message.trim()) return fallback;
  return caught.message.trim().slice(0, 800);
}

function isSvgNamespace(element: Element): boolean {
  // Namespace-less SVG snippets become SVG elements when the sanitized markup is
  // parsed in the iframe's HTML document. Foreign namespaces are never retained.
  return element.namespaceURI === SVG_NAMESPACE || element.namespaceURI === null;
}

function removeCommentsAndProcessingInstructions(root: Element): void {
  for (const node of Array.from(root.childNodes)) {
    if (node.nodeType === 7 || node.nodeType === 8) {
      node.remove();
    } else if (node.nodeType === 1) {
      removeCommentsAndProcessingInstructions(node as Element);
    }
  }
}

function isSafeSvgCss(value: string): boolean {
  const normalized = normalizeCss(value);
  const lower = normalized.toLowerCase();
  if (
    /@(?:import|font-face)\b/u.test(lower) ||
    /(?:javascript|vbscript|data|https?):/u.test(lower) ||
    /(?:expression|image-set)\s*\(/u.test(lower) ||
    /(?:-moz-binding|behavior)\s*:/u.test(lower) ||
    /(?:^|[^:])\/\//u.test(lower)
  ) {
    return false;
  }
  return !hasUnsafeCssUrl(normalized);
}

function hasUnsafeCssUrl(value: string): boolean {
  const normalized = normalizeCss(value);
  let safe = true;
  const remainder = normalized.replace(
    CSS_URL,
    (_match, doubleQuoted: string | undefined, singleQuoted: string | undefined, bare: string | undefined) => {
      const target = (doubleQuoted ?? singleQuoted ?? bare ?? "").trim();
      if (!SAFE_FRAGMENT.test(target)) safe = false;
      return "";
    },
  );
  // A malformed or obfuscated remaining url() is rejected rather than repaired.
  return !safe || /url\s*\(/iu.test(remainder);
}

function normalizeCss(value: string): string {
  return value
    .replace(/\/\*[\s\S]*?\*\//gu, "")
    .replace(/\\([0-9a-f]{1,6})(?:\r\n|[\t\n\f\r ])?|\\(.)/giu, (_match, hex: string | undefined, escaped: string | undefined) => {
      if (!hex) return escaped ?? "";
      const codePoint = Number.parseInt(hex, 16);
      return codePoint <= 0x10ffff ? String.fromCodePoint(codePoint) : "";
    });
}
