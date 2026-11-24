import type {
  CreateProductMessageAnnotationRequest,
  ProductMessageAnnotation,
} from "../product/product-api-types";

/**
 * The annotation's durable shape the composer draft needs: the quote the user
 * selected plus their note, which together become the follow-up text.
 */
export type QuoteAnnotation = Pick<
  ProductMessageAnnotation,
  "id" | "entry_id" | "quote" | "note" | "resolved_message_id"
>;

/**
 * A pending selection the "Annotate" affordance captured: the text and the
 * transcript entry it came from, before the note exists.
 */
export type QuoteSelection = Readonly<{
  entryId: string;
  quote: string;
}>;

/** The bounded create body the client sends; `entry_id`/`quote` verbatim. */
export function createAnnotationRequest(
  selection: QuoteSelection,
  note: string,
): CreateProductMessageAnnotationRequest {
  return {
    entry_id: selection.entryId,
    quote: selection.quote,
    note,
  };
}

/**
 * One quote line per line of the selected text, `> `-prefixed — the markdown
 * convention the transcript and every chat client already renders as a block
 * quote, so the follow-up reads as a quote without any contract change.
 */
export function quoteBlock(quote: string): string {
  return quote
    .split("\n")
    .map((line) => `> ${line}`)
    .join("\n");
}

/**
 * The composer text "send as question" fills: the quote block, a blank line,
 * then the note — so the model sees the quoted span before the question and
 * the send rides the normal interject/followup channel.
 */
export function annotationDraftText(annotation: QuoteAnnotation): string {
  return `${quoteBlock(annotation.quote)}\n\n${annotation.note}`;
}

/** The `entry_id` set a transcript pane holds, keyed for O(1) lookup. */
export function annotationsByEntryId(
  annotations: readonly QuoteAnnotation[],
): Map<string, QuoteAnnotation[]> {
  const map = new Map<string, QuoteAnnotation[]>();
  for (const annotation of annotations) {
    const list = map.get(annotation.entry_id);
    if (list) {
      list.push(annotation);
    } else {
      map.set(annotation.entry_id, [annotation]);
    }
  }
  return map;
}

/**
 * Extract the annotatable span from the current DOM selection.
 *
 * The selection is only accepted when it lives inside exactly one rendered
 * transcript entry (the element carrying `data-entry-id`): a selection that
 * starts in one bubble and ends in another has no single `entry_id` to anchor
 * against, and a selection outside the transcript has nothing to do with the
 * transcript at all. `null` means "no affordance".
 */
export function selectionForAnnotation(
  selection: Selection | null,
): QuoteSelection | null {
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) {
    return null;
  }
  const range = selection.getRangeAt(0);
  const anchor = elementAt(range.startContainer);
  const focus = elementAt(range.endContainer);
  if (!anchor || !focus || anchor !== focus) {
    // A selection spanning two transcript entries is ambiguous: quoting it
    // would silently attribute text from one message to another's entry id.
    return null;
  }
  const entry = anchor.closest<HTMLElement>("[data-entry-id]");
  if (!entry || !entry.contains(focus)) {
    return null;
  }
  const quote = selection.toString();
  // A whitespace-only selection produces a quote the server would refuse; the
  // affordance never offers it.
  if (!quote.trim()) {
    return null;
  }
  return { entryId: entry.dataset.entryId!, quote };
}

/** Climb from a possibly-text node to the element carrying it. */
function elementAt(node: Node): HTMLElement | null {
  if (node instanceof HTMLElement) {
    return node;
  }
  return node.parentElement;
}
