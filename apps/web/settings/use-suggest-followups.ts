"use client";

import { useCallback, useSyncExternalStore } from "react";

/**
 * Whether the reader opted in to model-predicted follow-up suggestions (U15).
 * Off by default: each prediction is a real provider call that spends tokens,
 * so the bubble row only exists once the reader turns it on. A UI-only
 * preference persisted in localStorage under its own `rove.ui-*` key, like the
 * other client-side toggles — never in the product preferences the API owns.
 */
const STORAGE_KEY = "rove.ui-suggest-followups";

function readStoredEnabled(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  try {
    return window.localStorage.getItem(STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

function writeStoredEnabled(enabled: boolean): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(STORAGE_KEY, enabled ? "1" : "0");
  } catch {
    // Optional preference; the in-memory state still applies.
  }
}

let cached: boolean | null = null;
const listeners = new Set<() => void>();

function snapshot(): boolean {
  if (cached === null) {
    cached = readStoredEnabled();
  }
  return cached;
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function publish(next: boolean): void {
  cached = next;
  writeStoredEnabled(next);
  listeners.forEach((listener) => listener());
}

/**
 * Shared preference for the Settings toggle and the composer bubble row: both
 * read the same external store, so flipping the switch in one place gates the
 * fetch in the other without a prop chain.
 */
export function useSuggestFollowups(): {
  enabled: boolean;
  setEnabled: (enabled: boolean) => void;
} {
  const enabled = useSyncExternalStore(subscribe, snapshot, () => false);
  const setEnabled = useCallback((next: boolean) => {
    publish(next);
  }, []);
  return { enabled, setEnabled };
}
