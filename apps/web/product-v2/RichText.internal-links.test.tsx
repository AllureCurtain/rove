// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  RichText,
  parseRoveInternalLink,
  safeRichTextUrl,
  type RoveInternalLink,
} from "./RichText";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

describe("controlled Rove citations", () => {
  it("admits only exact bounded wiki/canvas/source references", () => {
    expect(parseRoveInternalLink("rove:wiki/page-1")).toEqual({ kind: "wiki", id: "page-1" });
    expect(parseRoveInternalLink("rove:canvas/canvas_1")).toEqual({ kind: "canvas", id: "canvas_1" });
    expect(parseRoveInternalLink("rove:source/source.1")).toEqual({ kind: "source", id: "source.1" });
    expect(safeRichTextUrl("rove:wiki/page-1")).toBe("rove:wiki/page-1");
    for (const value of [
      "rove:wiki/",
      "rove:canvas/id/extra",
      "rove:other/id",
      "rove:wiki/id?next=javascript:alert(1)",
      "rove:wiki/id#fragment",
      "rove:wiki/id with space",
    ]) {
      expect(parseRoveInternalLink(value)).toBeNull();
      expect(safeRichTextUrl(value)).toBe("");
    }
    expect(safeRichTextUrl("javascript:alert(1)")).toBe("");
    expect(safeRichTextUrl("data:text/html,hello")).toBe("");
    expect(safeRichTextUrl("file:///tmp/private.txt")).toBe("");
    expect(safeRichTextUrl("https://example.test/docs")).toBe("https://example.test/docs");
  });

  it("reports typed citations without allowing unknown-scheme navigation", async () => {
    const onInternalLink = vi.fn<(link: RoveInternalLink) => void>();
    await act(async () => {
      root.render(
        <RichText
          content="[Wiki](rove:wiki/page-1) and [Canvas](rove:canvas/canvas-1)"
          onInternalLink={onInternalLink}
        />,
      );
    });
    const wiki = container.querySelector<HTMLAnchorElement>('a[data-rove-kind="wiki"]')!;
    await act(async () => {
      wiki.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
    });
    expect(onInternalLink).toHaveBeenCalledWith({ kind: "wiki", id: "page-1" });
    expect(wiki.getAttribute("target")).toBeNull();
    expect(wiki.getAttribute("rel")).toBeNull();

    const canvas = container.querySelector<HTMLAnchorElement>('a[data-rove-kind="canvas"]')!;
    const event = new MouseEvent("click", { bubbles: true, cancelable: true });
    await act(async () => {
      canvas.dispatchEvent(event);
    });
    expect(event.defaultPrevented).toBe(true);
    expect(onInternalLink).toHaveBeenLastCalledWith({ kind: "canvas", id: "canvas-1" });
  });
});
