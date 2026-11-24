"use client";

import { ChatBubbleIcon, PaperPlaneIcon, TrashIcon } from "@radix-ui/react-icons";
import { useEffect, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import type { QuoteAnnotation } from "./annotations";

/**
 * U10: the annotation layer for one transcript.
 *
 * Three pieces, all anchored by `entry_id` rather than a DOM node (the
 * transcript's windowing releases rows from the DOM, but the annotation lives
 * on the session):
 *
 * - `SelectionAnnotateButton` — the floating affordance over the current text
 *   selection inside a transcript message, which opens the note form.
 * - `AnnotationNoteForm` — the bounded note input whose submit creates the
 *   annotation; rendered where the selection was captured.
 * - `AnnotationMarker` — the quiet badge on an annotated entry; opens a popover
 *   with the quote, the note, "send as question" (fills the composer draft,
 *   never sends), and delete.
 */

export function SelectionAnnotateButton({
  anchorRect,
  containerRef,
  onAnnotate,
}: {
  /** Viewport rect the button floats next to; from the selection's range. */
  anchorRect: DOMRect;
  /** The transcript scroller the position is measured against. */
  containerRef: React.RefObject<HTMLElement | null>;
  onAnnotate: () => void;
}) {
  const { t } = useCopy();
  const container = containerRef.current;
  if (!container) {
    return null;
  }
  const containerRect = container.getBoundingClientRect();
  return (
    <button
      type="button"
      className="annotation-affordance"
      style={{
        // The frame (not the scroller) is the positioned ancestor, so the
        // offset is the selection's viewport distance from the scroller's top
        // edge — scrollTop is already inside the viewport rect.
        top: anchorRect.top - containerRect.top - 8,
        left: anchorRect.right - containerRect.left + 8,
      }}
      // The selection collapses on mousedown; the affordance must claim the
      // gesture before the browser clears the text selection.
      onMouseDown={(event) => event.preventDefault()}
      onClick={onAnnotate}
    >
      <ChatBubbleIcon />
      {t("chat.annotation.annotate")}
    </button>
  );
}

export function AnnotationNoteForm({
  anchorRect,
  containerRef,
  busy,
  onSubmit,
  onCancel,
}: {
  anchorRect: DOMRect;
  containerRef: React.RefObject<HTMLElement | null>;
  busy: boolean;
  onSubmit: (note: string) => void;
  onCancel: () => void;
}) {
  const { t } = useCopy();
  const [note, setNote] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const container = containerRef.current;
  useEffect(() => {
    inputRef.current?.focus();
  }, []);
  if (!container) {
    return null;
  }
  const containerRect = container.getBoundingClientRect();
  const submit = () => {
    const trimmed = note.trim();
    if (trimmed) {
      onSubmit(trimmed);
    }
  };
  return (
    <div
      className="annotation-form"
      role="dialog"
      aria-label={t("chat.annotation.formTitle")}
      style={{
        top: anchorRect.bottom - containerRect.top + 8,
        left: Math.max(0, anchorRect.left - containerRect.left),
      }}
    >
      <input
        ref={inputRef}
        className="annotation-form__input"
        value={note}
        maxLength={4000}
        placeholder={t("chat.annotation.notePlaceholder")}
        aria-label={t("chat.annotation.notePlaceholder")}
        disabled={busy}
        onChange={(event) => setNote(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            submit();
          } else if (event.key === "Escape") {
            onCancel();
          }
        }}
      />
      <div className="field-actions">
        <button type="button" disabled={busy || !note.trim()} onClick={submit}>
          {t("chat.annotation.save")}
        </button>
        <button type="button" className="secondary" disabled={busy} onClick={onCancel}>
          {t("chat.annotation.cancel")}
        </button>
      </div>
    </div>
  );
}

/**
 * The marker shown on an entry that carries annotations, plus its popover.
 * One marker per entry, count included when the entry has more than one note.
 */
export function AnnotationMarker({
  annotations,
  busy,
  onSendAsQuestion,
  onDelete,
}: {
  annotations: readonly QuoteAnnotation[];
  busy: boolean;
  /** Fill the composer draft with `> ` quote lines + the note. Never sends. */
  onSendAsQuestion: (annotation: QuoteAnnotation) => void;
  onDelete: (annotation: QuoteAnnotation) => void;
}) {
  const { t } = useCopy();
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLSpanElement>(null);

  // The same dismiss idiom as the other disclosure surfaces: an outside
  // pointer or Escape closes the popover and the trigger stays put.
  useEffect(() => {
    if (!open) {
      return;
    }
    function outside(event: PointerEvent) {
      if (event.target instanceof Node && !rootRef.current?.contains(event.target)) {
        setOpen(false);
      }
    }
    function escape(event: globalThis.KeyboardEvent) {
      if (event.key === "Escape") {
        setOpen(false);
      }
    }
    document.addEventListener("pointerdown", outside);
    document.addEventListener("keydown", escape);
    return () => {
      document.removeEventListener("pointerdown", outside);
      document.removeEventListener("keydown", escape);
    };
  }, [open]);

  if (annotations.length === 0) {
    return null;
  }
  const label =
    annotations.length === 1
      ? t("chat.annotation.marker")
      : t("chat.annotation.markerCount", { n: annotations.length });
  return (
    <span className="annotation-root" ref={rootRef}>
      <button
        type="button"
        className="ghost icon-button annotation-marker"
        aria-label={label}
        aria-expanded={open}
        aria-haspopup="dialog"
        title={label}
        onClick={() => setOpen((value) => !value)}
      >
        <ChatBubbleIcon />
      </button>
      {open ? (
        <div
          className="annotation-popover"
          role="dialog"
          aria-label={t("chat.annotation.popoverTitle")}
        >
          {annotations.map((annotation) => (
            <article className="annotation-card" key={annotation.id}>
              <blockquote className="annotation-card__quote">
                {annotation.quote}
              </blockquote>
              <p className="annotation-card__note">{annotation.note}</p>
              <div className="field-actions">
                <button
                  type="button"
                  className="secondary"
                  disabled={busy}
                  title={t("chat.annotation.sendAsQuestionHint")}
                  onClick={() => {
                    onSendAsQuestion(annotation);
                    setOpen(false);
                  }}
                >
                  <PaperPlaneIcon />
                  {t("chat.annotation.sendAsQuestion")}
                </button>
                <button
                  type="button"
                  className="ghost icon-button danger"
                  aria-label={t("chat.annotation.delete")}
                  title={t("chat.annotation.delete")}
                  disabled={busy}
                  onClick={() => onDelete(annotation)}
                >
                  <TrashIcon />
                </button>
              </div>
              {annotation.resolved_message_id ? (
                <p className="annotation-card__resolved">
                  {t("chat.annotation.resolved")}
                </p>
              ) : null}
            </article>
          ))}
        </div>
      ) : null}
    </span>
  );
}
