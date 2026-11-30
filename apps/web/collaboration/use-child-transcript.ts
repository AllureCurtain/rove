"use client";

import { useEffect, useMemo, useRef, useState } from "react";

import { createProductApiClient } from "../product/product-client";
import {
  projectProductTranscript,
  type TranscriptRestoreState,
} from "../state/transcript-projection";
import type { WorkbenchState } from "../lib/rove-state";

/** Polls the canonical child-session transcript. Attempt switches change the
 * childSessionId, so old attempt content can never leak into the new one. */
export function useChildTranscript({
  childSessionId,
  active,
  pollMs = 1_500,
  refreshToken = 0,
}: {
  childSessionId: string | null;
  active: boolean;
  pollMs?: number;
  refreshToken?: number;
}) {
  const client = useMemo(() => createProductApiClient(), []);
  const [state, setState] = useState<WorkbenchState | null>(null);
  const [restore, setRestore] = useState<TranscriptRestoreState>({
    status: "idle",
  });
  const [error, setError] = useState<string | null>(null);
  const requestRef = useRef(0);

  useEffect(() => {
    if (!childSessionId) {
      setState(null);
      return;
    }
    let disposed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;
    let inFlight = false;
    const generation = ++requestRef.current;

    setState(null);
    setError(null);
    setRestore({ status: "loading", sessionId: childSessionId });

    async function load() {
      if (inFlight || disposed || !childSessionId) return;
      inFlight = true;
      try {
        const transcript = await client.getTranscript(childSessionId);
        if (disposed || generation !== requestRef.current) return;
        setState(projectProductTranscript(transcript));
        setError(null);
        setRestore({
          status: transcript.partial_reasons.length > 0 ? "partial" : "complete",
          sessionId: childSessionId,
          ...(transcript.partial_reasons.length > 0
            ? { reasons: transcript.partial_reasons }
            : {}),
        } as TranscriptRestoreState);
      } catch (caught) {
        if (disposed || generation !== requestRef.current) return;
        setError(caught instanceof Error ? caught.message : "无法加载子任务对话");
        setRestore({
          status: "error",
          sessionId: childSessionId,
          error: caught instanceof Error ? caught.message : "无法加载子任务对话",
        });
      } finally {
        inFlight = false;
        if (!disposed && active) {
          timer = setTimeout(() => void load(), pollMs);
        }
      }
    }

    void load();
    return () => {
      disposed = true;
      if (timer) clearTimeout(timer);
    };
  }, [active, childSessionId, client, pollMs, refreshToken]);

  return { transcript: state, restore, error };
}
