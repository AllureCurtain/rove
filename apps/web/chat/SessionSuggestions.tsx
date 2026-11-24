"use client";

import { useEffect, useRef, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import { useComposerDraft } from "../state/use-composer-draft";
import type { ComposerDraftBinding } from "../state/composer-draft-store";
import type { ProductSessionFollowupSuggestions } from "../product/product-api-types";
import { useSuggestFollowups } from "../settings/use-suggest-followups";
import {
  nextTurnEpoch,
  shouldFetchSuggestions,
  visibleSuggestions,
} from "./session-suggestions";

/**
 * U15: predicted follow-up prompts as bubbles directly above the session
 * composer — the session-context sibling of the home surface's static chips.
 * A click fills the draft and focuses the composer; it never sends.
 *
 * The fetch fires once per busy→idle edge and only while the reader opted in
 * (each call is a real provider request that spends tokens). Every failure
 * mode the endpoint can still produce — offline, a stale route — collapses to
 * no row: a missing suggestion is not a state the reader needs named.
 */
export function SessionSuggestions({
  sessionId,
  busy,
  draftBinding,
  fetchSuggestions,
  onPick,
}: {
  /** The session on screen; `null` renders nothing. */
  sessionId: string | null;
  /** Whether this session's turn is live — the fetch only fires on its edge. */
  busy: boolean;
  /** The session composer's draft binding: chips fill this and watch its text. */
  draftBinding: ComposerDraftBinding;
  /** The product client's suggest call, bound by the shell. */
  fetchSuggestions: (sessionId: string) => Promise<ProductSessionFollowupSuggestions>;
  /** A bubble was clicked: the shell fills the draft and focuses the composer. */
  onPick: (prompt: string) => void;
}) {
  const { t } = useCopy();
  const { enabled } = useSuggestFollowups();
  const draft = useComposerDraft(draftBinding);
  const [suggestions, setSuggestions] = useState<readonly string[]>([]);
  /**
   * The boundary bookkeeping lives in one ref so a session swap resets it
   * atomically inside the effect below — `epoch` counts busy→idle edges for
   * the *current* session and `fired` dedups the fetch to one per boundary.
   */
  const edge = useRef<{
    sessionId: string | null;
    epoch: number;
    previousBusy: boolean;
    fired: { sessionId: string; turnEpoch: number } | null;
  }>({ sessionId, epoch: 0, previousBusy: busy, fired: null });

  useEffect(() => {
    const state = edge.current;
    if (state.sessionId !== sessionId) {
      // A different session gets a fresh boundary count and no carried-over
      // row: the previous session's predictions describe a conversation that
      // is no longer open.
      state.sessionId = sessionId;
      state.epoch = 0;
      state.fired = null;
      state.previousBusy = busy;
      setSuggestions([]);
      return;
    }
    state.epoch = nextTurnEpoch(state.previousBusy, busy, state.epoch);
    state.previousBusy = busy;

    if (busy) {
      // A turn starting clears the row outright: the predictions belonged to
      // the boundary that just ended.
      if (suggestions.length > 0) {
        setSuggestions([]);
      }
      return;
    }
    if (
      sessionId === null ||
      // Epoch zero means this window never saw a turn settle: an idle session
      // just opened does not spend a prediction call.
      state.epoch === 0 ||
      !shouldFetchSuggestions(enabled, sessionId, busy, state.epoch, state.fired)
    ) {
      return;
    }
    const fired = { sessionId, turnEpoch: state.epoch };
    state.fired = fired;
    let cancelled = false;
    fetchSuggestions(sessionId)
      .then((response) => {
        if (cancelled || edge.current.sessionId !== sessionId) {
          return;
        }
        setSuggestions(response.suggestions ?? []);
      })
      .catch(() => {
        // Fail silent like the endpoint does: a missing suggestion is never an
        // error the reader sees.
      });
    return () => {
      cancelled = true;
    };
  }, [busy, enabled, sessionId, fetchSuggestions, suggestions.length]);

  const visible = visibleSuggestions(suggestions, draft.text);
  if (visible.length === 0) {
    return null;
  }
  return (
    <div
      className="session-suggestions"
      role="group"
      aria-label={t("chat.suggestionLabel")}
    >
      {visible.map((prompt) => (
        <button
          key={prompt}
          type="button"
          className="session-suggestion"
          title={prompt}
          onClick={() => onPick(prompt)}
        >
          {prompt}
        </button>
      ))}
    </div>
  );
}
