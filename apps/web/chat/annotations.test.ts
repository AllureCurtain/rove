// @vitest-environment jsdom
import { describe, expect, it } from "vitest";

import {
  annotationDraftText,
  annotationsByEntryId,
  createAnnotationRequest,
  quoteBlock,
  selectionForAnnotation,
  type QuoteAnnotation,
} from "./annotations";

/**
 * U10: the annotation model is the contract between the selection gesture and
 * the durable row — the quote must be `> `-prefixed markdown (what every chat
 * surface already renders), the draft must carry quote + note and nothing
 * else, and a selection is only annotatable when it lives inside exactly one
 * transcript entry.
 */

function annotation(overrides: Partial<QuoteAnnotation> = {}): QuoteAnnotation {
  return {
    id: "a1",
    entry_id: "entry:1",
    quote: "quoted text",
    note: "a note",
    resolved_message_id: null,
    ...overrides,
  };
}

describe("quoteBlock", () => {
  it("prefixes every line with `> `", () => {
    expect(quoteBlock("one\ntwo\nthree")).toBe("> one\n> two\n> three");
  });

  it("keeps blank lines inside the quote", () => {
    expect(quoteBlock("one\n\nthree")).toBe("> one\n> \n> three");
  });
});

describe("annotationDraftText", () => {
  it("is the quote block, a blank line, then the note", () => {
    expect(
      annotationDraftText(annotation({ quote: "the code", note: "why this?" })),
    ).toBe("> the code\n\nwhy this?");
  });

  it("quotes multi-line selections line by line", () => {
    expect(
      annotationDraftText(annotation({ quote: "a\nb", note: "n" })),
    ).toBe("> a\n> b\n\nn");
  });
});

describe("createAnnotationRequest", () => {
  it("carries entry id, quote and note verbatim", () => {
    expect(
      createAnnotationRequest({ entryId: "e:1", quote: "q" }, "n"),
    ).toEqual({ entry_id: "e:1", quote: "q", note: "n" });
  });
});

describe("annotationsByEntryId", () => {
  it("groups annotations under their entry id preserving order", () => {
    const a1 = annotation({ id: "a1", entry_id: "e1" });
    const a2 = annotation({ id: "a2", entry_id: "e1" });
    const a3 = annotation({ id: "a3", entry_id: "e2" });
    const map = annotationsByEntryId([a1, a2, a3]);
    expect(map.get("e1")).toEqual([a1, a2]);
    expect(map.get("e2")).toEqual([a3]);
    expect(map.get("e3")).toBeUndefined();
  });
});

describe("selectionForAnnotation", () => {
  function entryWithText(text: string): HTMLElement {
    const article = document.createElement("article");
    article.dataset.entryId = "entry:9";
    const span = document.createElement("span");
    span.textContent = text;
    article.append(span);
    document.body.append(article);
    return article;
  }

  function selectText(node: Node, start: number, end: number): Selection {
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    const range = document.createRange();
    range.setStart(node, start);
    range.setEnd(node, end);
    selection.addRange(range);
    return selection;
  }

  it("captures a selection fully inside one entry", () => {
    const article = entryWithText("hello world");
    const text = article.firstElementChild!.firstChild!;
    const selection = selectText(text, 0, 5);
    expect(selectionForAnnotation(selection)).toEqual({
      entryId: "entry:9",
      quote: "hello",
    });
  });

  it("rejects a collapsed selection", () => {
    const article = entryWithText("hello");
    const text = article.firstElementChild!.firstChild!;
    const selection = selectText(text, 2, 2);
    expect(selectionForAnnotation(selection)).toBeNull();
  });

  it("rejects a whitespace-only selection", () => {
    const article = entryWithText("a   b");
    const text = article.firstElementChild!.firstChild!;
    const selection = selectText(text, 1, 4);
    expect(selectionForAnnotation(selection)).toBeNull();
  });

  it("rejects a selection outside any entry", () => {
    const div = document.createElement("div");
    div.textContent = "outside";
    document.body.append(div);
    const selection = selectText(div.firstChild!, 0, 3);
    expect(selectionForAnnotation(selection)).toBeNull();
  });

  it("rejects a selection spanning two entries", () => {
    const first = entryWithText("first entry");
    const second = entryWithText("second entry");
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    const range = document.createRange();
    range.setStart(first.firstElementChild!.firstChild!, 0);
    range.setEnd(second.firstElementChild!.firstChild!, 6);
    selection.addRange(range);
    expect(selectionForAnnotation(selection)).toBeNull();
  });

  it("accepts a selection that ends on the entry element boundary", () => {
    const article = entryWithText("hello world");
    const selection = window.getSelection()!;
    selection.removeAllRanges();
    const range = document.createRange();
    range.selectNodeContents(article.firstElementChild!);
    selection.addRange(range);
    expect(selectionForAnnotation(selection)?.entryId).toBe("entry:9");
  });
});
