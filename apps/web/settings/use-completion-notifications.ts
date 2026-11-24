"use client";

import { useCallback, useSyncExternalStore } from "react";

/**
 * Whether the reader opted in to OS notifications for finished turns (U2
 * tier 2). A UI-only preference: it persists in localStorage under its own key
 * alongside the other `rove.ui-*` entries, not in the product preferences the
 * API owns.
 */
const STORAGE_KEY = "rove.ui-completion-notifications";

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
 * Shared preference for the Settings toggle and the shell's signal hook: both
 * read the same external store, so flipping the switch in one place arms the
 * listener in the other without a prop chain.
 */
export function useCompletionNotifications(): {
  enabled: boolean;
  setEnabled: (enabled: boolean) => void;
} {
  const enabled = useSyncExternalStore(subscribe, snapshot, () => false);
  const setEnabled = useCallback((next: boolean) => {
    publish(next);
  }, []);
  return { enabled, setEnabled };
}
