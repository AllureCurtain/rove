import { useCallback, useEffect, useRef, useState } from "react";

import type { ProductApiClient } from "../product/product-client";
import type { ProductMessageAnnotation } from "../product/product-api-types";
import type { QuoteAnnotation, QuoteSelection } from "../chat/annotations";
import { createAnnotationRequest } from "../chat/annotations";

/**
 * U10: one session's quote annotations, loaded with the session and kept
 * through writes.
 *
 * The list is bounded server-side, so the hook fetches it whole rather than
 * paging; a write refetches rather than patching, so the rendered set is
 * always what the store holds — the same shape the other session-scoped
 * surfaces use rather than an optimistic copy that can drift.
 */
export function useMessageAnnotations(
  client: ProductApiClient,
  sessionId: string | null,
): {
  annotations: readonly ProductMessageAnnotation[];
  busy: boolean;
  error: string | null;
  create: (selection: QuoteSelection, note: string) => Promise<boolean>;
  remove: (annotation: QuoteAnnotation) => Promise<boolean>;
  refresh: () => void;
} {
  const [annotations, setAnnotations] = useState<readonly ProductMessageAnnotation[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // A stale load or write must not overwrite a newer session's list: every
  // request names its session, and only the latest request may publish.
  const requestSeq = useRef(0);

  const refresh = useCallback(() => {
    if (!sessionId) {
      setAnnotations([]);
      return;
    }
    const seq = ++requestSeq.current;
    client
      .listMessageAnnotations(sessionId)
      .then((response) => {
        if (requestSeq.current === seq) {
          setAnnotations(response.annotations);
          setError(null);
        }
      })
      .catch(() => {
        if (requestSeq.current === seq) {
          setAnnotations([]);
        }
      });
  }, [client, sessionId]);

  useEffect(() => {
    setAnnotations([]);
    setError(null);
    refresh();
  }, [refresh]);

  const create = useCallback(
    async (selection: QuoteSelection, note: string) => {
      if (!sessionId) {
        return false;
      }
      setBusy(true);
      setError(null);
      try {
        await client.createMessageAnnotation(
          sessionId,
          createAnnotationRequest(selection, note),
        );
        refresh();
        return true;
      } catch {
        setError("annotation_create_failed");
        return false;
      } finally {
        setBusy(false);
      }
    },
    [client, sessionId, refresh],
  );

  const remove = useCallback(
    async (annotation: QuoteAnnotation) => {
      if (!sessionId) {
        return false;
      }
      setBusy(true);
      setError(null);
      try {
        await client.deleteMessageAnnotation(sessionId, annotation.id);
        refresh();
        return true;
      } catch {
        setError("annotation_delete_failed");
        return false;
      } finally {
        setBusy(false);
      }
    },
    [client, sessionId, refresh],
  );

  return { annotations, busy, error, create, remove, refresh };
}
