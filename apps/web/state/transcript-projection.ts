import {
  createWorkbenchState,
  workbenchReducer,
  type ChatMessage,
  type WorkbenchState,
} from "../lib/rove-state";
import type {
  ProductStreamEvent,
  ProductTranscriptPartialReason,
  ProductTranscriptResponse,
  ProductTranscriptRunSegment,
} from "../product/product-api-types";
import type { StreamEvent } from "../lib/rove-types";

export type TranscriptRestoreState =
  | { status: "idle" }
  | { status: "loading"; sessionId: string }
  | { status: "complete"; sessionId: string }
  | {
      status: "partial";
      sessionId: string;
      reasons: ProductTranscriptPartialReason[];
    }
  | { status: "error"; sessionId: string; error: string };

/**
 * Every run segment the client has loaded so far, ascending by `ordinal`,
 * together with the partial reasons those pages reported.
 */
export interface LoadedTranscriptHistory {
  productSessionId: string;
  workspaceId: string;
  segments: ProductTranscriptRunSegment[];
  partialReasons: ProductTranscriptPartialReason[];
}

export function loadedTranscriptHistory(
  transcript: ProductTranscriptResponse,
): LoadedTranscriptHistory {
  return {
    productSessionId: transcript.product_session_id,
    workspaceId: transcript.workspace_id,
    segments: transcript.segments,
    partialReasons: transcript.partial_reasons,
  };
}

/**
 * Prepend an older page to the loaded history. The cursor is exclusive, so
 * overlap is only possible if the server regressed; the already-loaded segment
 * wins and the result stays ascending by `binding.ordinal`.
 */
export function prependTranscriptPage(
  loaded: LoadedTranscriptHistory,
  page: ProductTranscriptResponse,
): LoadedTranscriptHistory {
  const byOrdinal = new Map<number, ProductTranscriptRunSegment>();
  for (const segment of [...loaded.segments, ...page.segments]) {
    if (!byOrdinal.has(segment.binding.ordinal)) {
      byOrdinal.set(segment.binding.ordinal, segment);
    }
  }
  return {
    ...loaded,
    segments: [...byOrdinal.values()].sort(
      (left, right) => left.binding.ordinal - right.binding.ordinal,
    ),
    partialReasons: mergeTranscriptPartialReasons(
      loaded.partialReasons,
      page.partial_reasons,
    ),
  };
}

/**
 * The loaded history as one transcript response, so the canonical projection
 * sees exactly what a single unpaginated response would have carried.
 */
export function transcriptProjectionInput(
  history: LoadedTranscriptHistory,
): ProductTranscriptResponse {
  return {
    product_session_id: history.productSessionId,
    workspace_id: history.workspaceId,
    status: history.partialReasons.length === 0 ? "complete" : "partial",
    partial_reasons: history.partialReasons,
    segments: history.segments,
  };
}

function mergeTranscriptPartialReasons(
  ...pages: ProductTranscriptPartialReason[][]
): ProductTranscriptPartialReason[] {
  const merged = new Map<string, ProductTranscriptPartialReason>();
  for (const reason of pages.flat()) {
    const key = JSON.stringify([
      reason.code,
      reason.run_ordinal ?? null,
      reason.run_id ?? null,
      reason.expected_seq ?? null,
      reason.observed_seq ?? null,
    ]);
    if (!merged.has(key)) {
      merged.set(key, reason);
    }
  }
  return [...merged.values()];
}

export interface ObservedTerminalRun {
  sessionId: string;
  jobId: string;
  runId: string | null;
  status?: string;
}

export function projectProductTranscript(
  transcript: ProductTranscriptResponse,
  terminal?: ObservedTerminalRun | null,
): WorkbenchState {
  let state = createWorkbenchState();

  for (const [index, segment] of transcript.segments.entries()) {
    if (index > 0) {
      state = workbenchReducer(state, {
        type: "prepare_turn",
        preserveTools: true,
      });
    }
    state = workbenchReducer(state, {
      type: "job_created",
      jobId: segment.binding.runtime_job_id,
      runId: segment.binding.runtime_run_id,
      resumedFromRunId: segment.binding.resumed_from_run_id ?? null,
      runOrdinal: segment.binding.ordinal,
    });
    for (const stored of segment.events) {
      state = workbenchReducer(state, {
        type: "stream_event",
        event: toWorkbenchStreamEvent(stored.event),
        seq: stored.seq,
      });
    }
    if (segment.fallback?.summary) {
      state = workbenchReducer(state, {
        type: "append_report_fallback",
        runId: segment.binding.runtime_run_id,
        runOrdinal: segment.binding.ordinal,
        content: segment.fallback.summary,
      });
    }
    const confirmedStatus = terminal?.sessionId === transcript.product_session_id
      && terminal.jobId === segment.binding.runtime_job_id
      && terminal.runId === segment.binding.runtime_run_id
      && !segment.inherited
      && (segment.run_status === "init" || segment.run_status === "running")
      && ["done", "error", "cancelled", "interrupted"].includes(terminal.status ?? "")
      ? terminal.status : undefined;
    state = settleRestoredSegment(state, segment, confirmedStatus);
    state = applySegmentLineage(state, segment);
  }

  return {
    ...state,
    error: null,
    lastSignal: transcript.segments.length > 0 ? "Transcript restored" : "Idle",
  };
}

function applySegmentLineage(
  state: WorkbenchState,
  segment: ProductTranscriptRunSegment,
): WorkbenchState {
  if (!segment.inherited) {
    return state;
  }
  const sourceSessionId =
    segment.source_product_session_id ?? segment.binding.product_session_id;
  return {
    ...state,
    timeline: state.timeline.map((entry) =>
      entry.runId === segment.binding.runtime_run_id
        ? { ...entry, inherited: true, sourceSessionId }
        : entry,
    ),
  };
}

export function toWorkbenchStreamEvent(event: ProductStreamEvent): StreamEvent {
  switch (event.type) {
    case "tool_call_completed":
      return {
        type: event.type,
        call_id: event.call_id,
        result: {
          call_id: event.result.call_id,
          output: event.result.output,
          mutations: event.result.mutations,
          metadata: event.result.metadata,
          // The envelope carries the runtime's own measurement of the call.
          envelope: event.result.envelope,
        },
      };
    case "tool_call_skipped":
      return event;
    case "tool_call_failed":
      return {
        type: event.type,
        call_id: event.call_id,
        error: event.error,
        metadata: event.metadata,
      };
    case "prompt_built":
      return {
        type: event.type,
        metadata: {
          ...event.metadata,
          prompt_cache_key:
            event.metadata.prompt_cache_key ?? event.metadata.prompt_hash,
        },
      };
    default:
      return event;
  }
}

export function describeTranscriptPartialReason(
  reason: ProductTranscriptPartialReason,
): string {
  const location = reason.run_ordinal
    ? `run ${reason.run_ordinal}${reason.run_id ? ` (${shortId(reason.run_id)})` : ""}`
    : reason.run_id
      ? `run ${shortId(reason.run_id)}`
      : "session history";
  const detail = PARTIAL_REASON_LABELS[reason.code];
  const sequence =
    reason.expected_seq !== undefined || reason.observed_seq !== undefined
      ? ` Expected event ${reason.expected_seq ?? "?"}, observed ${reason.observed_seq ?? "?"}.`
      : "";
  return `${location}: ${detail}.${sequence}`;
}

const PARTIAL_REASON_LABELS: Record<ProductTranscriptPartialReason["code"], string> = {
  missing_run_mapping: "a durable run mapping is missing",
  runtime_run_missing: "the mapped runtime run is unavailable",
  runtime_state_unavailable: "the runtime state store could not be read",
  runtime_identity_mismatch: "the durable runtime identity does not match",
  missing_event_range: "part of the canonical event range is missing",
  corrupt_event: "a canonical event could not be decoded",
  corrupt_artifact: "a durable runtime artifact is corrupt",
  cleaned_history: "part of the history has been cleaned up",
  response_limit_reached: "the transcript response reached its safety limit",
  unknown_event_type: "an event newer than this client was skipped",
};

function settleRestoredSegment(
  state: WorkbenchState,
  segment: ProductTranscriptRunSegment,
  confirmedStatus?: string,
): WorkbenchState {
  const status = confirmedStatus ?? segment.run_status;
  const busy = status === "init" || status === "running";
  const tools = busy
    ? state.tools
    : state.tools.map((tool) => ({
        ...tool,
        status: tool.status === "waiting" || tool.status === "running" ? ("error" as const) : tool.status,
        pendingApproval: undefined,
      }));
  // A restored terminal run cannot hold a child still mid-flight: the runtime
  // drains the wrapped stream before the parent `task` call resolves, so any
  // subagent the replay left `running` belongs to a call that failed or was
  // stopped before it reported — the same shape the live reducer settles.
  const subagents = busy
    ? state.subagents
    : state.subagents.map((subagent) =>
        subagent.status === "running"
          ? { ...subagent, status: "error" as const }
          : subagent,
      );

  return {
    ...state,
    subagents,
    activeJobId: segment.binding.runtime_job_id,
    activeRunId: segment.binding.runtime_run_id,
    resumedFromRunId: segment.binding.resumed_from_run_id ?? null,
    eventCount: segment.observed_through_seq,
    busy,
    statusText: restoredStatusText(status),
    tools,
    pendingPlanApproval: busy ? state.pendingPlanApproval : null,
    pendingInputs: busy ? state.pendingInputs : [],
    transcriptInputs: busy
      ? state.transcriptInputs
      : state.transcriptInputs.map((input) =>
          input.status === "waiting"
            ? { ...input, status: "closed" as const }
            : input,
        ),
    messages: busy ? state.messages : finalizeRestoredMessages(state.messages),
  };
}

function finalizeRestoredMessages(messages: ChatMessage[]): ChatMessage[] {
  return messages.map((message) =>
    message.status === "streaming" ? { ...message, status: "final" } : message,
  );
}

function restoredStatusText(status: ProductTranscriptRunSegment["run_status"]): string {
  switch (status) {
    case "init":
      return "Job queued";
    case "running":
      return "Streaming run events";
    case "done":
      return "Run completed";
    case "error":
      return "Run failed";
    case "cancelled":
      return "Run cancelled";
    case "interrupted":
      return "Run interrupted";
    default:
      return "Run ended";
  }
}

function shortId(value: string): string {
  return value.length <= 12 ? value : value.slice(0, 12);
}
