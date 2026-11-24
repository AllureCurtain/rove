/**
 * U15: model-predicted follow-up suggestions for the session composer.
 *
 * Unlike the home surface's static chips (`sidebar/home-suggestions.ts`), these
 * prompts come from `POST /product/sessions/{id}/suggest-followups`: the
 * session's own provider predicts them from the last turn's tail, and the call
 * costs real tokens — which is why the fetch is gated on the Settings opt-in
 * and fires only on the busy→idle edge, never on a render.
 *
 * Everything here is pure so the gating table is testable without a browser:
 * `suggestionFetchKey` decides whether a (session, busy, enabled) triple should
 * fire a fetch, and `visibleSuggestions` decides what the row may show.
 */

/**
 * The fetch identity for one suggestion request.
 *
 * `turnEpoch` counts the busy→idle edges this window has seen for the session:
 * bumping it on every edge is what keeps a second fetch from being deduplicated
 * against the previous turn, while an epoch that did not change refuses a
 * second fire for the same boundary.
 */
export interface SuggestionFetchTarget {
  sessionId: string;
  turnEpoch: number;
}

/**
 * Whether a suggestion fetch should fire for this state triple.
 *
 * All four gates at once: the feature is opted into (it spends tokens), the
 * session exists, the turn just reached idle (`busy === false` on the edge the
 * caller already detected), and no fetch for this exact boundary is in flight
 * or done — the caller passes the last-fired target, or `null` before the first.
 */
export function shouldFetchSuggestions(
  enabled: boolean,
  sessionId: string | null,
  busy: boolean,
  turnEpoch: number,
  lastFired: SuggestionFetchTarget | null,
): boolean {
  if (!enabled || sessionId === null || busy) {
    return false;
  }
  return (
    lastFired === null ||
    lastFired.sessionId !== sessionId ||
    lastFired.turnEpoch !== turnEpoch
  );
}

/**
 * Count the busy→idle edges: the number of completed turns this window saw.
 * `busy` toggling true marks a turn in flight; the epoch only counts when it
 * settles back — the fetch fires once per finished turn, keyed by this count.
 */
export function nextTurnEpoch(previousBusy: boolean, busy: boolean, epoch: number): number {
  return previousBusy && !busy ? epoch + 1 : epoch;
}

/**
 * What the bubble row may render. Suggestions are a hint that collapses the
 * moment the composer already holds text — the row's job is to seed the next
 * draft, and once there is a draft (typed or picked) it has nothing left to do.
 */
export function visibleSuggestions(
  suggestions: readonly string[],
  draftText: string,
): readonly string[] {
  return draftText.trim() === "" ? suggestions : [];
}
