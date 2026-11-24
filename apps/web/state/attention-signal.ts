/**
 * Which catalog status changes deserve an attention signal while the tab is
 * hidden, and the small DOM helpers that deliver it.
 *
 * The decision itself is pure so it can be tested without a browser: a session
 * first seen at its current status is not news, and only a transition into an
 * "agent finished, come look" state is a signal. `needs_attention` counts both
 * on arrival and on the settle back to `idle` only when it left through a
 * running state — the edge table below says which.
 */

import type { SessionRecord, SessionStatus } from "./product-types";

export interface AttentionSessionLike {
  id: string;
  title: string;
  status: SessionStatus;
  workspaceId?: string;
}

export interface AttentionEvent {
  kind: "completed" | "needs_attention";
  sessionId: string;
  workspaceId: string | undefined;
  title: string;
}

/**
 * Statuses that mean the agent is working or waiting on the reader. An edge out
 * of one of these into `idle` means the turn finished; an edge into
 * `needs_attention` from anywhere else means input is now required.
 */
const BUSY_STATUSES: ReadonlySet<SessionStatus> = new Set([
  "running",
  "needs_attention",
]);

/**
 * Sessions whose status just asked for the reader's attention, given the
 * statuses this window last observed.
 *
 * A session first seen in the catalog is not signalled: the status may predate
 * this window entirely. After that, `running → idle` (and
 * `needs_attention → idle`, which the settle refresh reports) is a completion,
 * and any transition *into* `needs_attention` is a request for input.
 */
export function attentionEdges(
  known: ReadonlyMap<string, SessionStatus>,
  sessions: ReadonlyArray<AttentionSessionLike>,
): { events: AttentionEvent[]; known: Map<string, SessionStatus> } {
  const events: AttentionEvent[] = [];
  const next = new Map<string, SessionStatus>();
  for (const session of sessions) {
    next.set(session.id, session.status);
    const previous = known.get(session.id);
    if (previous === undefined) {
      continue;
    }
    const toAttention = session.status === "needs_attention";
    const finished =
      session.status === "idle" && BUSY_STATUSES.has(previous);
    if (toAttention && previous !== "needs_attention") {
      events.push({
        kind: "needs_attention",
        sessionId: session.id,
        workspaceId: session.workspaceId,
        title: session.title,
      });
    } else if (finished) {
      events.push({
        kind: "completed",
        sessionId: session.id,
        workspaceId: session.workspaceId,
        title: session.title,
      });
    }
  }
  return { events, known: next };
}

/**
 * The tab-title marker. Only meaningful while hidden — `mark` returns the
 * restore callback so the caller can keep the one that was active.
 */
export function markDocumentTitle(title: string): void {
  if (typeof document === "undefined") {
    return;
  }
  document.title = `● ${title}`;
}

/**
 * Replace the title text only when this signal put the marker up. A title the
 * reader (or another tab surface) changed since is left alone.
 */
export function restoreDocumentTitle(original: string): void {
  if (typeof document === "undefined") {
    return;
  }
  if (document.title.startsWith("● ")) {
    document.title = original;
  }
}

/**
 * The OS-level notification for one attention event. Returns the created
 * notification so the caller can wire its click target; returns `null` when
 * the API is absent or permission is not granted.
 */
export function fireSystemNotification(
  title: string,
  body: string,
): Notification | null {
  if (typeof Notification === "undefined") {
    return null;
  }
  if (Notification.permission !== "granted") {
    return null;
  }
  try {
    return new Notification(title, { body });
  } catch {
    // Some environments expose Notification but refuse construction.
    return null;
  }
}
