// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { QuoteAnnotation } from "./annotations";
import {
  AnnotationMarker,
  AnnotationNoteForm,
} from "./AnnotationLayer";

/**
 * U10: the marker is the reader's handle on a session's annotations — it
 * renders nothing for a bare entry, opens a popover that lists each card's
 * quote and note, and "send as question" hands the annotation to the composer
 * callback without ever sending itself.
 */

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

function annotation(overrides: Partial<QuoteAnnotation> = {}): QuoteAnnotation {
  return {
    id: "a1",
    entry_id: "entry:1",
    quote: "const answer = 42;",
    note: "why a constant here?",
    resolved_message_id: null,
    ...overrides,
  };
}

async function click(element: Element) {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("AnnotationMarker", () => {
  it("renders nothing when the entry has no annotations", async () => {
    await act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationMarker
            annotations={[]}
            busy={false}
            onSendAsQuestion={() => {}}
            onDelete={() => {}}
          />
        </CopyProvider>,
      );
    });
    expect(container.querySelector(".annotation-marker")).toBeNull();
  });

  it("opens a popover listing each annotation's quote and note", async () => {
    await act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationMarker
            annotations={[
              annotation({ id: "a1" }),
              annotation({ id: "a2", quote: "return early;", note: "second" }),
            ]}
            busy={false}
            onSendAsQuestion={() => {}}
            onDelete={() => {}}
          />
        </CopyProvider>,
      );
    });
    const marker = container.querySelector<HTMLButtonElement>(".annotation-marker");
    expect(marker).not.toBeNull();
    await click(marker!);
    const cards = container.querySelectorAll(".annotation-card");
    expect(cards).toHaveLength(2);
    expect(container.querySelector(".annotation-card__quote")?.textContent).toBe(
      "const answer = 42;",
    );
    expect(container.querySelector(".annotation-card__note")?.textContent).toBe(
      "why a constant here?",
    );
  });

  it("shows the resolved tag only when the annotation carries a message id", async () => {
    await act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationMarker
            annotations={[
              annotation({ resolved_message_id: "m1" }),
            ]}
            busy={false}
            onSendAsQuestion={() => {}}
            onDelete={() => {}}
          />
        </CopyProvider>,
      );
    });
    await click(container.querySelector(".annotation-marker")!);
    expect(
      container.querySelector(".annotation-card__resolved"),
    ).not.toBeNull();
  });

  it("hands the annotation to send-as-question and closes the popover", async () => {
    let sent: QuoteAnnotation | null = null;
    const target = annotation();
    await act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationMarker
            annotations={[target]}
            busy={false}
            onSendAsQuestion={(a) => {
              sent = a;
            }}
            onDelete={() => {}}
          />
        </CopyProvider>,
      );
    });
    await click(container.querySelector(".annotation-marker")!);
    const send = container.querySelector<HTMLButtonElement>(
      ".annotation-card .field-actions .secondary",
    );
    expect(send).not.toBeNull();
    await click(send!);
    expect(sent).toEqual(target);
    expect(container.querySelector(".annotation-popover")).toBeNull();
  });

  it("forwards delete with the annotation", async () => {
    let deleted: QuoteAnnotation | null = null;
    const target = annotation();
    await act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationMarker
            annotations={[target]}
            busy={false}
            onSendAsQuestion={() => {}}
            onDelete={(a) => {
              deleted = a;
            }}
          />
        </CopyProvider>,
      );
    });
    await click(container.querySelector(".annotation-marker")!);
    const remove = container.querySelector<HTMLButtonElement>(
      ".annotation-card .field-actions .danger",
    );
    await click(remove!);
    expect(deleted).toEqual(target);
  });
});

describe("AnnotationNoteForm", () => {
  function mountForm(onSubmit: (note: string) => void) {
    const scroller = document.createElement("div");
    document.body.append(scroller);
    const containerRef = { current: scroller };
    const rect = new DOMRect(10, 20, 30, 10);
    return act(async () => {
      root.render(
        <CopyProvider>
          <AnnotationNoteForm
            anchorRect={rect}
            containerRef={containerRef}
            busy={false}
            onSubmit={onSubmit}
            onCancel={() => {}}
          />
        </CopyProvider>,
      );
    });
  }

  it("submits the trimmed note on Enter", async () => {
    let submitted: string | null = null;
    await mountForm((note) => {
      submitted = note;
    });
    const input = container.querySelector<HTMLInputElement>(
      ".annotation-form__input",
    );
    expect(input).not.toBeNull();
    await act(async () => {
      // React's controlled input only sees a change through the native value
      // setter, not a direct assignment.
      Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value",
      )!.set!.call(input, "  a question  ");
      input!.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      input!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
      );
    });
    expect(submitted).toBe("a question");
  });

  it("does not submit an empty note", async () => {
    let submitted: string | null = null;
    await mountForm((note) => {
      submitted = note;
    });
    const input = container.querySelector<HTMLInputElement>(
      ".annotation-form__input",
    );
    await act(async () => {
      input!.dispatchEvent(
        new KeyboardEvent("keydown", { key: "Enter", bubbles: true }),
      );
    });
    expect(submitted).toBeNull();
  });
});
