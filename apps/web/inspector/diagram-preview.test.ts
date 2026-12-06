// @vitest-environment jsdom
import { describe, expect, it } from "vitest";

import {
  createSandboxedSvgDocument,
  DIAGRAM_IFRAME_CSP,
  diagramSourceError,
  MAX_SVG_SOURCE_CHARACTERS,
  normalizeDiagramZoom,
  sanitizeDiagramSvg,
} from "./diagram-preview";

describe("diagram preview SVG sanitization", () => {
  it("removes active, embedded, animated, and external-resource constructs", () => {
    const result = sanitizeDiagramSvg(`
      <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"
        viewBox="0 0 100 100" onload="alert(1)" xml:base="https://attacker.test/">
        <script>alert(1)</script>
        <foreignObject><iframe src="https://attacker.test"></iframe></foreignObject>
        <image href="https://attacker.test/pixel.png" />
        <feImage xlink:href="https://attacker.test/pixel.png" />
        <animate attributeName="href" values="javascript:alert(1)" />
        <a href="javascript:alert(1)"><rect width="10" height="10" /></a>
        <use href="https://attacker.test/sprite.svg#icon" />
        <use href="#safe" />
        <rect id="safe" width="10" height="10" onclick="alert(1)"
          fill="url(#gradient)" style="background:url(https://attacker.test)" />
        <style>@import url(https://attacker.test/style.css);</style>
      </svg>
    `);

    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.svg).toContain('<rect id="safe"');
    expect(result.svg).toContain('fill="url(#gradient)"');
    expect(result.svg).toContain('href="#safe"');
    expect(result.svg).not.toMatch(/script|foreignObject|iframe|image|animate|onload|onclick|xml:base|style=/iu);
    expect(result.svg).not.toMatch(/attacker\.test|javascript:/iu);
  });

  it("preserves safe Mermaid CSS but rejects external or obfuscated CSS", () => {
    const safe = sanitizeDiagramSvg(`
      <svg xmlns="http://www.w3.org/2000/svg">
        <style>@keyframes dash { to { stroke-dashoffset: 0; } } .edge { fill: url(#gradient); }</style>
        <path style="stroke-width: 1; stroke-dasharray: 1,0;" />
      </svg>
    `, { allowStyles: true });
    expect(safe.ok).toBe(true);
    if (safe.ok) {
      expect(safe.svg).toContain("@keyframes dash");
      expect(safe.svg).toContain("url(#gradient)");
      expect(safe.svg).toContain("stroke-width: 1");
    }

    for (const css of [
      '@import "https://attacker.test/style.css";',
      '@im\\70 ort "https://attacker.test/style.css";',
      '.x { background: u\\72 l(https://attacker.test/pixel); }',
      '.x { fill: url(javascript:alert(1)); }',
      '.x { background-image: image-set("relative.png"); }',
    ]) {
      const result = sanitizeDiagramSvg(
        `<svg xmlns="http://www.w3.org/2000/svg"><style>${css}</style><rect /></svg>`,
        { allowStyles: true },
      );
      expect(result.ok).toBe(true);
      if (result.ok) expect(result.svg).not.toContain("<style");
    }
  });

  it("fails closed for malformed XML, non-SVG roots, DTDs, and bounded source", () => {
    for (const source of [
      "<svg><path></svg>",
      "<html xmlns=\"http://www.w3.org/1999/xhtml\"></html>",
      '<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg xmlns="http://www.w3.org/2000/svg"><text>&xxe;</text></svg>',
      '<?xml-stylesheet href="https://attacker.test/payload.css"?><svg xmlns="http://www.w3.org/2000/svg" />',
      "<svg xmlns=\"http://www.w3.org/2000/svg\">" + "x".repeat(MAX_SVG_SOURCE_CHARACTERS) + "</svg>",
    ]) {
      const result = sanitizeDiagramSvg(source);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(result.error.length).toBeGreaterThan(0);
    }
  });

  it("builds an isolated document with a restrictive CSP and bounded zoom", () => {
    const sanitized = sanitizeDiagramSvg('<svg xmlns="http://www.w3.org/2000/svg"><rect /></svg>');
    if (!sanitized.ok) throw new Error(sanitized.error);
    const document = createSandboxedSvgDocument(sanitized.svg, 99);
    expect(document).toContain('http-equiv="Content-Security-Policy"');
    expect(document).toContain(DIAGRAM_IFRAME_CSP);
    expect(document).toContain("default-src 'none'");
    expect(document).toContain("script-src 'none'");
    expect(document).toContain("img-src 'none'");
    expect(document).toContain("width:300%");
    expect(normalizeDiagramZoom(-1)).toBe(0.5);
    expect(normalizeDiagramZoom(Number.NaN)).toBe(1);
  });

  it("reports empty and oversized Mermaid source before rendering", () => {
    expect(diagramSourceError(" \n", "Mermaid", 20)).toBe("Mermaid source is empty.");
    expect(diagramSourceError("x".repeat(21), "Mermaid", 20)).toContain("20 character limit");
    expect(diagramSourceError("flowchart LR", "Mermaid", 20)).toBeNull();
  });
});
