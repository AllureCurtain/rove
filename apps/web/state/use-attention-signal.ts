"use client";

import { useEffect, useRef } from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  attentionEdges,
  fireSystemNotification,
  markDocumentTitle,
  restoreDocumentTitle,
  type AttentionEvent,
  type AttentionSessionLike,
} from "./attention-signal";
import type { SessionStatus } from "./product-types";

export interface UseAttentionSignalOptions {
  /**
   * The whole session catalog, not only the active session: a retained pane's
   * session finishing while another is on screen is exactly the case the signal
   * exists for.
   */
  sessions: ReadonlyArray<AttentionSessionLike>;
  /** Tier 2 opt-in: OS notifications on top of the tab-title marker. */
  notifyEnabled: boolean;
  /**
   * Navigate to the session that signalled. Called from a notification click,
   * so it only ever runs while the window is being focused anyway.
   */
  onOpenSession?: (workspaceId: string | undefined, sessionId: string) => void;
}

function isHidden(): boolean {
  return (
    typeof document !== "undefined" && document.visibilityState !== "visible"
  );
}

/**
 * Tells the reader a turn finished while they were looking elsewhere.
 *
 * Tier 1 needs no permission: while the tab is hidden, `document.title` gains a
 * `●` marker with the finished session's title; returning to the tab restores
 * the original. Tier 2 is the opt-in OS notification, whose click focuses the
 * window and opens that session.
 *
 * Signal decisions come from the catalog alone — the edge table lives in
 * `attention-signal.ts` so it can be tested without a browser.
 */
export function useAttentionSignal({
  sessions,
  notifyEnabled,
  onOpenSession,
}: UseAttentionSignalOptions): void {
  const { t } = useCopy();
  const known = useRef<Map<string, SessionStatus>>(new Map());
  /**
   * The title this signal replaced. Held rather than re-read so a restore is
   * exact even if something else changed the title after the marker went up.
   */
  const originalTitle = useRef<string | null>(null);

  // The latest props reach the `visibilitychange` listener through this ref:
  // the listener is bound once, but the click closure still needs the current
  // navigation handler, preference, and translator.
  const live = useRef({ notifyEnabled, onOpenSession, t });
  live.current = { notifyEnabled, onOpenSession, t };

  /**
   * Deliver one batch of edges. The DOM writes stay in `attention-signal.ts`
   * helpers so this stays the only place that knows the policy: title marker
   * always while hidden, OS notification only when enabled.
   */
  function signalEvents(events: AttentionEvent[]) {
    if (events.length === 0 || typeof document === "undefined") {
      return;
    }
    // Tier 1: the tab title names the most recent session that wants the
    // reader. Only the first marker remembers the original title; a second
    // signal while still hidden just retitles the marker.
    if (originalTitle.current === null) {
      originalTitle.current = document.title;
    }
    markDocumentTitle(events[0].title);

    // Tier 2: one OS notification per event — a background failure and a
    // completion are different news, and batching them loses the session id.
    if (!live.current.notifyEnabled) {
      return;
    }
    for (const event of events) {
      const body =
        event.kind === "needs_attention"
          ? live.current.t("attention.needsInputBody", { title: event.title })
          : live.current.t("attention.completedBody", { title: event.title });
      const notification = fireSystemNotification(event.title, body);
      if (notification) {
        notification.onclick = () => {
          if (typeof window !== "undefined") {
            window.focus();
          }
          live.current.onOpenSession?.(event.workspaceId, event.sessionId);
        };
      }
    }
  }
  // Signal delivery reads live props only; the reference itself is stable for
  // the listener effect below.
  const signalRef = useRef(signalEvents);
  signalRef.current = signalEvents;

  function applyCatalog() {
    const { events, known: next } = attentionEdges(known.current, sessions);
    known.current = next;
    if (isHidden()) {
      signalRef.current(events);
    }
  }
  const applyCatalogRef = useRef(applyCatalog);
  applyCatalogRef.current = applyCatalog;

  useEffect(() => {
    if (typeof document === "undefined") {
      return;
    }
    function onVisibilityChange() {
      if (document.visibilityState === "visible") {
        // The reader is back: the marker has done its job.
        if (originalTitle.current !== null) {
          restoreDocumentTitle(originalTitle.current);
          originalTitle.current = null;
        }
        return;
      }
      // A turn may have ended inside the same polling gap as the hide; edges
      // observed now still count.
      applyCatalogRef.current();
    }
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      document.removeEventListener("visibilitychange", onVisibilityChange);
      if (originalTitle.current !== null) {
        restoreDocumentTitle(originalTitle.current);
        originalTitle.current = null;
      }
    };
  }, []);

  // Catalog updates while already hidden do not go through `visibilitychange`;
  // this effect diffs the sessions prop itself. While visible it only seeds
  // the edge table — the signal path runs on the next hide.
  useEffect(() => {
    applyCatalog();
  });
}
