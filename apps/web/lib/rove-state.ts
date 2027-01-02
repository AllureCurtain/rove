import type {
  ApprovalDecision,
  PendingInput,
  PlanApprovalAction,
  PlanDecisionRecord,
  PlanRevision,
  PlanSessionState,
  PlanStep,
  PromptBuildMetadata,
  PromptCompactionState,
  PendingApproval,
  StepRecord,
  FinalizationRecord,
  StreamEvent,
  TaskPlan,
  ToolArtifactRef,
  ToolExecutionMetadata,
  ToolError,
  ToolMutation,
  ToolProtocolMetadata,
  ToolResultOutcome,
  Usage,
  JobStateResponse,
  UserInputOption,
} from "./rove-types";
import { readPromptBuildMetadata } from "./rove-types";

export interface ChatMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  /**
   * Provider chain-of-thought accumulated beside the answer (the
   * `thinking_delta` stream). It renders as a collapsible region above the
   * answer and is never merged into `content`, so copying the message copies
   * only what the model wrote as its reply.
   */
  thinking?: string;
  status: "streaming" | "final";
  usage?: Usage;
  promptBuild?: PromptBuildMetadata;
  promptCompaction?: PromptCompactionState;
  /**
   * R2b abort salvage: the runtime kept this assistant text from a cancelled
   * turn instead of dropping it. The run is still cancelled; the marker only
   * says the message is a partial. Absent means a complete response.
   */
  aborted?: boolean;
  /** Only attached to a distinct runtime-authored final output, never model prose. */
  runtimeFinalization?: FinalizationRecord;
}

export type ToolExecutionViewMetadata = Omit<
  ToolExecutionMetadata,
  "affected_paths" | "diff_summary"
> & {
  affected_paths: string[];
  diff_summary: string[];
};

export interface ToolCallView {
  id: string;
  /** Stable run-qualified identity used by the ordered transcript projection. */
  timelineId?: string;
  name: string;
  hook?: Extract<StreamEvent, { type: "tool_call_started" }>["hook"];
  status: "running" | "waiting" | "done" | "error";
  details: string;
  args?: unknown;
  output?: string;
  error?: ToolError;
  mutations?: ToolMutation[];
  metadata?: ToolExecutionViewMetadata;
  /** Runtime-published protocol identity and timing, when the call has one. */
  protocolMetadata?: ToolProtocolMetadata;
  reason?: string;
  pendingApproval?: PendingApproval;
  /** Durable artifacts this call produced, in the order they were stored. */
  artifacts?: ToolArtifactRef[];
  /** Artifacts a quota refused, kept so a UI can explain a missing payload. */
  rejectedArtifacts?: RejectedArtifactView[];
  /** Rich outcome when the tool produced an envelope. */
  outcome?: ToolResultOutcome;
  /**
   * Live children delegated under this call — set only on `task` rows. The
   * reducer stamps the count of running/done subagents it has projected for
   * `id`, so the topology card reads the marker off the row it already renders
   * instead of re-deriving it from `state.subagents`. Absent means the call
   * orchestrates nothing.
   */
  subagentCount?: number;
}

export interface RejectedArtifactView {
  blockOrdinal: number;
  reason: string;
  observedBytes: number;
}

/**
 * One delegated child run, keyed by the parent `task` call that spawned it.
 *
 * The runtime wraps every child `StreamEvent` in `subagent_event` carrying the
 * parent's `call_id`, so attribution is one id — there is no separate child
 * session to join. The view mirrors the parent's own projection at child
 * scope: `messages` holds the child's assistant text and reasoning exactly the
 * way `state.messages` holds the parent's, and `tools` holds the child's own
 * calls so the work-panel mini-transcript reads the same shapes the top-level
 * transcript does.
 *
 * `status` is what the topology card draws. A child reports no lifecycle event
 * of its own — `run_started`/`run_completed` belong to the parent run — so the
 * reducer opens a child `running` on the first wrapped event and settles it
 * from the parent `task` call's own terminal outcome: `tool_call_completed`
 * means the child returned its answer, `tool_call_failed` means it errored or
 * was stopped through the per-subagent cancel endpoint.
 */
export interface SubagentView {
  /** The parent `task` tool call id; the attribution edge to the transcript row. */
  parentCallId: string;
  status: "running" | "done" | "error" | "cancelled";
  /** Stream seq of the first wrapped event, for ordering the topology card. */
  startedSeq?: number;
  /** The child's projected assistant messages (chunks, thinking, finals). */
  messages: ChatMessage[];
  /** The child's own tool calls. */
  tools: ToolCallView[];
  /** Wrapped child events observed — the topology row's step count. */
  eventCount: number;
  /** Child model identity, if an inner event ever surfaces one. */
  model?: string;
  lastSignal?: string;
}

export interface TraceEntry {
  id: string;
  label: string;
  detail: string;
}

export type TranscriptTimelineEntryKind = "message" | "tool" | "input";

/**
 * Stable presentation index over canonical reducer state. Event payloads remain
 * owned by messages/tools/inputs; this index only records their canonical order.
 */
export interface TranscriptTimelineEntry {
  id: string;
  kind: TranscriptTimelineEntryKind;
  entityId: string;
  runId: string | null;
  runOrdinal: number | null;
  eventSeq: number | null;
  /** A forked session projects these facts from an immutable parent run. */
  inherited: boolean;
  sourceSessionId: string | null;
}

export interface TranscriptInputView {
  id: string;
  timelineId: string;
  prompt: string;
  /** Single-choice options carried on the pending-input contract, if any. */
  options?: UserInputOption[] | null;
  status: "waiting" | "submitted" | "closed";
}

export type TranscriptTimelineItem =
  | {
      entry: TranscriptTimelineEntry;
      kind: "message";
      message: ChatMessage;
    }
  | {
      entry: TranscriptTimelineEntry;
      kind: "tool";
      tool: ToolCallView;
    }
  | {
      entry: TranscriptTimelineEntry;
      kind: "input";
      input: TranscriptInputView;
    };

export interface TranscriptRunGroup {
  id: string;
  runId: string | null;
  runOrdinal: number | null;
  inherited: boolean;
  sourceSessionId: string | null;
  items: TranscriptTimelineItem[];
}

export interface WorkbenchState {
  activeJobId: string | null;
  activeRunId: string | null;
  activeRunOrdinal: number | null;
  resumedFromRunId: string | null;
  statusText: string;
  eventCount: number;
  seenEventSeqs: number[];
  lastSignal: string;
  busy: boolean;
  error: string | null;
  messages: ChatMessage[];
  timeline: TranscriptTimelineEntry[];
  /** Optimistic user bubble awaiting its canonical run_started identity. */
  pendingUserMessageId: string | null;
  /** Run identities whose canonical user bubble has already been projected. */
  seenUserMessageRunIds: string[];
  runUsage: Usage;
  promptBuild: PromptBuildMetadata | null;
  promptCompaction: PromptCompactionState | null;
  plan: TaskPlan | null;
  /** A plan gate awaiting an approve/revise/end_discussion/reject decision on this run, or null. */
  pendingPlanApproval: {
    approvalId: string;
    plan: TaskPlan;
    offeredModes: string[];
    actions?: PlanApprovalAction[];
  } | null;
  /** Shared-loop Plan Mode state updated by `plan_mode_updated`. */
  planSession?: PlanSessionState | null;
  planDecisions: PlanDecisionRecord[];
  planRevisions: PlanRevision[];
  stepRecords: StepRecord[];
  finalization?: FinalizationRecord | null;
  /** Terminal tool cards retained from earlier product-session runs. */
  historicalTools: ToolCallView[];
  tools: ToolCallView[];
  /** Delegated child runs, keyed implicitly by `SubagentView.parentCallId`. */
  subagents: SubagentView[];
  trace: TraceEntry[];
  pendingInputs: PendingInput[];
  transcriptInputs: TranscriptInputView[];
}

export type WorkbenchAction =
  | { type: "reset" }
  | { type: "hydrate"; state: WorkbenchState; preserveObservedTerminal?: boolean }
  /** Clear run-scoped view state while optionally retaining terminal product tool history. */
  | { type: "prepare_turn"; preserveTools?: boolean }
  /** Reset stale run identity before following a different durable job. */
  | { type: "prepare_job_attachment"; jobId: string; runId?: string | null }
  | { type: "append_user_message"; content: string }
  | {
      type: "job_created";
      jobId: string;
      runId: string;
      resumedFromRunId?: string | null;
      runOrdinal?: number | null;
    }
  | {
      type: "append_report_fallback";
      runId: string;
      runOrdinal?: number | null;
      content: string;
    }
  | { type: "set_busy"; busy: boolean }
  | { type: "set_status"; statusText: string }
  | { type: "set_error"; error: string | null }
  | { type: "approval_decision"; callId: string; decision: ApprovalDecision }
  | { type: "input_submitted"; inputId: string }
  | { type: "job_state_synced"; state: JobStateResponse }
  | { type: "stream_event"; event: StreamEvent; seq?: number };

export function createWorkbenchState(): WorkbenchState {
  return {
    activeJobId: null,
    activeRunId: null,
    activeRunOrdinal: null,
    resumedFromRunId: null,
    statusText: "No active run",
    eventCount: 0,
    seenEventSeqs: [],
    lastSignal: "Idle",
    busy: false,
    error: null,
    messages: [],
    timeline: [],
    pendingUserMessageId: null,
    seenUserMessageRunIds: [],
    runUsage: emptyUsage(),
    promptBuild: null,
    promptCompaction: null,
    plan: null,
    pendingPlanApproval: null,
    planSession: null,
    planDecisions: [],
    planRevisions: [],
    stepRecords: [],
    finalization: null,
    historicalTools: [],
    tools: [],
    subagents: [],
    trace: [],
    pendingInputs: [],
    transcriptInputs: [],
  };
}

/**
 * The delegated children of the current run, in the order their first wrapped
 * event arrived. The topology card reads this directly; ordering by
 * `startedSeq` is the stream's own arrival order.
 */
export function selectSubagents(state: WorkbenchState): SubagentView[] {
  return state.subagents;
}

/**
 * The child delegated under one parent `task` call id, or `undefined` when the
 * call never produced a wrapped event. The work-panel mini-transcript tab and
 * the topology row both key off this edge.
 */
export function selectSubagentForCall(
  state: WorkbenchState,
  parentCallId: string,
): SubagentView | undefined {
  return state.subagents.find(
    (subagent) => subagent.parentCallId === parentCallId,
  );
}

export function selectTranscriptTimeline(
  state: WorkbenchState,
): TranscriptRunGroup[] {
  const messages = new Map(state.messages.map((message) => [message.id, message]));
  const tools = new Map<string, ToolCallView>();
  for (const tool of [...state.historicalTools, ...state.tools]) {
    tools.set(tool.timelineId ?? tool.id, tool);
  }
  const inputs = new Map(
    state.transcriptInputs.map((input) => [input.timelineId, input]),
  );
  const groups: TranscriptRunGroup[] = [];

  const orderedTimeline = state.timeline
    .map((entry, originalIndex) => ({ entry, originalIndex }))
    .sort(compareTimelineEntries)
    .map(({ entry }) => entry);

  for (const entry of orderedTimeline) {
    let item: TranscriptTimelineItem | null = null;
    switch (entry.kind) {
      case "message": {
        const message = messages.get(entry.entityId);
        if (message) {
          item = { entry, kind: "message", message };
        }
        break;
      }
      case "tool": {
        const tool = tools.get(entry.entityId);
        if (tool) {
          item = { entry, kind: "tool", tool };
        }
        break;
      }
      case "input": {
        const input = inputs.get(entry.entityId);
        if (input) {
          item = { entry, kind: "input", input };
        }
        break;
      }
    }
    if (!item) {
      continue;
    }

    const groupId = entry.runId
      ? `run:${entry.runId}`
      : entry.runOrdinal
        ? `ordinal:${entry.runOrdinal}`
        : "run:unbound";
    const lastGroup = groups.at(-1);
    if (lastGroup?.id === groupId) {
      lastGroup.items.push(item);
    } else {
      groups.push({
        id: groupId,
        runId: entry.runId,
        runOrdinal: entry.runOrdinal,
        inherited: entry.inherited,
        sourceSessionId: entry.sourceSessionId,
        items: [item],
      });
    }
  }

  return groups;
}

function compareTimelineEntries(
  left: { entry: TranscriptTimelineEntry; originalIndex: number },
  right: { entry: TranscriptTimelineEntry; originalIndex: number },
): number {
  const leftEntry = left.entry;
  const rightEntry = right.entry;
  if (
    leftEntry.runOrdinal !== null &&
    rightEntry.runOrdinal !== null &&
    leftEntry.runOrdinal !== rightEntry.runOrdinal
  ) {
    return leftEntry.runOrdinal - rightEntry.runOrdinal;
  }
  const sameRun =
    (leftEntry.runId !== null && leftEntry.runId === rightEntry.runId) ||
    (leftEntry.runOrdinal !== null &&
      leftEntry.runOrdinal === rightEntry.runOrdinal);
  if (sameRun && leftEntry.eventSeq !== rightEntry.eventSeq) {
    if (leftEntry.eventSeq === null) {
      return 1;
    }
    if (rightEntry.eventSeq === null) {
      return -1;
    }
    return leftEntry.eventSeq - rightEntry.eventSeq;
  }
  return left.originalIndex - right.originalIndex;
}

export function workbenchReducer(
  state: WorkbenchState,
  action: WorkbenchAction,
): WorkbenchState {
  switch (action.type) {
    case "reset":
      return createWorkbenchState();
    case "hydrate":
      return action.preserveObservedTerminal
        ? hydrateWithObservedTerminal(state, action.state)
        : action.state;
    case "prepare_turn":
      return prepareRunScopedState(
        state,
        action.preserveTools ?? false,
        "Preparing turn",
      );
    case "prepare_job_attachment":
      if (
        !state.activeJobId ||
        (state.activeJobId === action.jobId &&
          (!action.runId || state.activeRunId === action.runId))
      ) {
        return {
          ...state,
          activeJobId: action.jobId,
          activeRunId: action.runId ?? state.activeRunId,
          statusText: "Connecting to active run",
          lastSignal: "Connecting to active run",
          busy: true,
          error: null,
        };
      }
      return {
        ...prepareRunScopedState(state, true, "Connecting to active run"),
        activeJobId: action.jobId,
        activeRunId: action.runId ?? null,
        busy: true,
      };
    case "append_user_message": {
      const userMessageId = crypto.randomUUID();
      const timelineEntry = transcriptTimelineEntry(
        state,
        "message",
        userMessageId,
        undefined,
        `optimistic:${userMessageId}`,
      );
      return {
        ...state,
        messages: [
          ...state.messages,
          {
            id: userMessageId,
            role: "user",
            content: action.content,
            status: "final",
          },
        ],
        timeline: appendTimelineEntry(state.timeline, timelineEntry),
        pendingUserMessageId: userMessageId,
      };
    }
    case "job_created":
      return {
        ...state,
        activeJobId: action.jobId,
        activeRunId: action.runId,
        activeRunOrdinal: action.runOrdinal ?? null,
        resumedFromRunId: action.resumedFromRunId ?? null,
        busy: true,
        statusText: "Streaming run events",
        lastSignal: action.resumedFromRunId ? "Resumed run" : "Job created",
        error: null,
      };
    case "append_report_fallback": {
      const messageId = `fallback-${action.runId}`;
      if (state.messages.some((message) => message.id === messageId)) {
        return state;
      }
      const entry = transcriptTimelineEntry(
        {
          ...state,
          activeRunId: action.runId,
          activeRunOrdinal: action.runOrdinal ?? null,
        },
        "message",
        messageId,
        undefined,
        `run:${action.runId}:fallback`,
      );
      return {
        ...state,
        messages: [
          ...state.messages,
          {
            id: messageId,
            role: "assistant",
            content: `Report summary: ${action.content}`,
            status: "final",
          },
        ],
        timeline: appendTimelineEntry(state.timeline, entry),
      };
    }
    case "set_busy":
      return {
        ...state,
        busy: action.busy,
      };
    case "set_status":
      return {
        ...state,
        statusText: action.statusText,
      };
    case "set_error":
      return {
        ...state,
        error: action.error,
        statusText: action.error ? "Run interrupted" : state.statusText,
        lastSignal: action.error ? "Error" : state.lastSignal,
      };
    case "approval_decision":
      return {
        ...state,
        tools: state.tools.map((tool) =>
          tool.id === action.callId
            ? {
                ...tool,
                status: action.decision === "approve" ? "running" : "error",
                details:
                  action.decision === "approve" ? "Approval submitted" : "Rejected by user",
                pendingApproval: undefined,
              }
            : tool,
        ),
      };
    case "input_submitted":
      return {
        ...state,
        pendingInputs: state.pendingInputs.filter(
          (input) => input.input_id !== action.inputId,
        ),
        transcriptInputs: state.transcriptInputs.map((input) =>
          input.id === action.inputId && input.status === "waiting"
            ? { ...input, status: "submitted" as const }
            : input,
        ),
      };
    case "job_state_synced":
      return applyJobState(state, action.state);
    case "stream_event":
      return applyStreamEvent(state, action.event, action.seq);
  }
}

function hydrateWithObservedTerminal(observed: WorkbenchState, restored: WorkbenchState): WorkbenchState {
  if (observed.busy || !observed.activeRunId) return restored;
  const sameRun = observed.activeRunId === restored.activeRunId
    && observed.activeJobId === restored.activeJobId;
  const olderOrMissing = !restored.activeRunId
    || (restored.activeRunId !== observed.activeRunId
      && restored.resumedFromRunId !== observed.activeRunId
      && (observed.timeline.some((entry) => entry.runId === restored.activeRunId)
        || (observed.activeRunOrdinal !== null && restored.activeRunOrdinal !== null
          && restored.activeRunOrdinal < observed.activeRunOrdinal)));
  if (!(sameRun && observed.eventCount > restored.eventCount) && !olderOrMissing) return restored;

  // Keep the observed tail, but also accept newly loaded historical runs.
  const currentEntries = observed.timeline.filter((entry) => entry.runId === observed.activeRunId);
  const messageIds = new Set(currentEntries.filter((entry) => entry.kind === "message").map((entry) => entry.entityId));
  const toolIds = new Set(observed.tools.map((tool) => tool.timelineId ?? tool.id));
  const merge = <T,>(items: T[], key: (item: T) => string): T[] => [...new Map(items.map((item) => [key(item), item])).values()];
  return {
    ...observed,
    activeRunOrdinal: observed.activeRunOrdinal ?? (sameRun ? restored.activeRunOrdinal : null),
    timeline: merge([
      ...restored.timeline.filter((entry) => entry.runId !== observed.activeRunId),
      ...observed.timeline,
    ], (entry) => entry.id),
    messages: merge([
      ...observed.messages,
      ...restored.messages.filter((message) => !messageIds.has(message.id)),
    ], (message) => message.id).map((message) => ({ ...message, status: "final" })),
    historicalTools: merge([
      ...observed.historicalTools, ...restored.historicalTools,
      ...restored.tools.filter((tool) => !toolIds.has(tool.timelineId ?? tool.id)),
    ], (tool) => tool.timelineId ?? tool.id),
    tools: observed.tools.map((tool) => ({
      ...tool,
      status: tool.status === "running" || tool.status === "waiting" ? "error" : tool.status,
      pendingApproval: undefined,
    })),
    subagents: observed.subagents.map((child) => child.status === "running" ? { ...child, status: "error" } : child),
    pendingInputs: [],
    transcriptInputs: merge([...restored.transcriptInputs, ...observed.transcriptInputs], (input) => input.timelineId)
      .map((input) => input.status === "waiting" ? { ...input, status: "closed" } : input),
    seenUserMessageRunIds: [...new Set([...restored.seenUserMessageRunIds, ...observed.seenUserMessageRunIds])],
  };
}

function prepareRunScopedState(
  state: WorkbenchState,
  preserveTools: boolean,
  statusText: string,
): WorkbenchState {
  return {
    ...state,
    activeJobId: null,
    activeRunId: null,
    activeRunOrdinal: null,
    resumedFromRunId: null,
    statusText,
    eventCount: 0,
    seenEventSeqs: [],
    lastSignal: statusText,
    busy: false,
    error: null,
    messages: state.messages.map((message) =>
      message.status === "streaming"
        ? { ...message, status: "final" as const }
        : message,
    ),
    pendingUserMessageId: null,
    runUsage: emptyUsage(),
    promptBuild: null,
    promptCompaction: null,
    plan: null,
    pendingPlanApproval: null,
    planSession: null,
    planDecisions: [],
    planRevisions: [],
    stepRecords: [],
    finalization: null,
    historicalTools: preserveTools
      ? [
          ...state.tools
            .filter((tool) => tool.status === "done" || tool.status === "error")
            // A historical `task` row stays a record of the call, but the
            // live-orchestration marker is run-scoped state: the children it
            // counted are gone from `subagents`, so the marker goes with them.
            .map(stripSubagentMarker),
          ...state.historicalTools,
        ]
      : [],
    tools: [],
    // Children belong to the run that delegated them; a new turn starts with
    // none, and the previous run's tools carry no marker once they are
    // historical because `subagentCount` describes live orchestration.
    subagents: [],
    // Keep a short run trace for the inspector; product chat is the transcript.
    trace: [],
    pendingInputs: [],
    transcriptInputs: state.transcriptInputs.map((input) =>
      input.status === "waiting"
        ? { ...input, status: "closed" as const }
        : input,
    ),
  };
}

function runScopeId(state: WorkbenchState): string {
  if (state.activeRunId) {
    return `run:${state.activeRunId}`;
  }
  if (state.activeJobId) {
    return `job:${state.activeJobId}`;
  }
  return "unbound";
}

function transcriptTimelineEntry(
  state: WorkbenchState,
  kind: TranscriptTimelineEntryKind,
  entityId: string,
  eventSeq?: number,
  explicitId?: string,
): TranscriptTimelineEntry {
  const sequenceIdentity = eventSeq === undefined ? "unsequenced" : String(eventSeq);
  return {
    id:
      explicitId ??
      `${runScopeId(state)}:${kind}:${sequenceIdentity}:${entityId}`,
    kind,
    entityId,
    runId: state.activeRunId,
    runOrdinal: state.activeRunOrdinal,
    eventSeq: eventSeq ?? null,
    inherited: false,
    sourceSessionId: null,
  };
}

function canonicalTimelineEntry(
  kind: TranscriptTimelineEntryKind,
  entityId: string,
  runId: string | null,
  runOrdinal: number | null,
  eventSeq: number | undefined,
  factIdentity: string,
): TranscriptTimelineEntry {
  const scope = runId ? `run:${runId}` : "run:unbound";
  const sequenceIdentity = eventSeq === undefined ? "unsequenced" : String(eventSeq);
  return {
    id: `${scope}:${kind}:${sequenceIdentity}:${factIdentity}`,
    kind,
    entityId,
    runId,
    runOrdinal,
    eventSeq: eventSeq ?? null,
    inherited: false,
    sourceSessionId: null,
  };
}

function appendTimelineEntry(
  timeline: TranscriptTimelineEntry[],
  entry: TranscriptTimelineEntry,
): TranscriptTimelineEntry[] {
  const existing = timeline.find(
    (candidate) =>
      candidate.id === entry.id ||
      (candidate.kind === entry.kind && candidate.entityId === entry.entityId),
  );
  return existing ? timeline : [...timeline, entry];
}

function bindTimelineEntry(
  timeline: TranscriptTimelineEntry[],
  entry: TranscriptTimelineEntry,
): TranscriptTimelineEntry[] {
  const index = timeline.findIndex(
    (candidate) =>
      candidate.id === entry.id ||
      (candidate.kind === entry.kind && candidate.entityId === entry.entityId),
  );
  if (index === -1) {
    return [...timeline, entry];
  }
  const existing = timeline[index]!;
  if (
    entry.eventSeq === null ||
    (existing.eventSeq !== null && existing.eventSeq <= entry.eventSeq)
  ) {
    return timeline;
  }
  return [
    ...timeline.slice(0, index),
    entry,
    ...timeline.slice(index + 1),
  ];
}

function toolTimelineEntityId(state: WorkbenchState, callId: string): string {
  return `${runScopeId(state)}:tool:${callId}`;
}

function inputTimelineEntityId(state: WorkbenchState, inputId: string): string {
  return `${runScopeId(state)}:input:${inputId}`;
}

function applyJobState(
  state: WorkbenchState,
  jobState: JobStateResponse,
): WorkbenchState {
  // Interaction responses can arrive after the SSE stream has already advanced.
  if (
    state.activeJobId === jobState.job_id &&
    state.activeRunId === jobState.run_id &&
    jobState.event_count < state.eventCount
  ) {
    return state;
  }

  const hydrated = jobState.events.reduce(
    (current, stored) => applyStreamEvent(current, stored.event, stored.seq),
    state,
  );
  const busy = jobState.status === "init" || jobState.status === "running";
  const terminalDetail = statusDetail(jobState.status);
  const jobScopedState = {
    ...hydrated,
    activeJobId: jobState.job_id,
    activeRunId: jobState.run_id,
  };
  const tools = syncPendingApprovals(
    hydrated.tools,
    busy ? jobState.pending_approvals : [],
    jobScopedState,
    busy ? undefined : terminalDetail,
  );
  const pendingInputs = busy ? jobState.pending_inputs : [];
  const transcriptInputs = syncTranscriptInputs(
    hydrated.transcriptInputs,
    pendingInputs,
    jobScopedState,
  );
  // The server's pending-plan snapshot is authoritative: a live gate
  // restores after refresh/reconnect the same way pending tool approvals
  // do, and a resolved/absent gate clears whatever the stream projected.
  const pendingPlanApproval = busy && jobState.pending_plan_approvals?.[0]
    ? {
        approvalId: jobState.pending_plan_approvals[0].approval_id,
        plan: jobState.pending_plan_approvals[0].plan,
        offeredModes: jobState.pending_plan_approvals[0].offered_modes,
        ...(jobState.pending_plan_approvals[0].actions?.length
          ? { actions: jobState.pending_plan_approvals[0].actions }
          : {}),
      }
    : null;
  let timeline = hydrated.timeline;
  for (const tool of tools) {
    if (!tool.timelineId) {
      continue;
    }
    timeline = appendTimelineEntry(
      timeline,
      transcriptTimelineEntry(jobScopedState, "tool", tool.timelineId),
    );
  }
  for (const input of transcriptInputs) {
    timeline = appendTimelineEntry(
      timeline,
      transcriptTimelineEntry(jobScopedState, "input", input.timelineId),
    );
  }

  return {
    ...jobScopedState,
    activeJobId: jobState.job_id,
    activeRunId: jobState.run_id,
    resumedFromRunId: jobState.resumed_from_run_id ?? hydrated.resumedFromRunId,
    eventCount: jobState.event_count,
    busy,
    error: jobState.status === "error" ? (state.error ?? "Run failed") : state.error,
    statusText: statusText(jobState.status),
    lastSignal: "Job state synced",
    pendingInputs,
    transcriptInputs,
    pendingPlanApproval,
    tools,
    timeline,
  };
}

/** A tool outcome that no later projection may overwrite. */
function isTerminalToolStatus(status: ToolCallView["status"]): boolean {
  return status === "done" || status === "error";
}

function syncPendingApprovals(
  tools: ToolCallView[],
  pendingApprovals: PendingApproval[],
  state: WorkbenchState,
  terminalDetail?: string,
): ToolCallView[] {
  const pendingById = new Map(
    pendingApprovals.map((approval) => [approval.call_id, approval]),
  );
  const existingIds = new Set(tools.map((tool) => tool.id));
  const synced = tools.map((tool) => {
    const pending = pendingById.get(tool.id);
    if (pending) {
      return toolFromPendingApproval(pending, state, tool);
    }
    if (tool.pendingApproval && isTerminalToolStatus(tool.status)) {
      // A tool that already reached a terminal outcome keeps that outcome.
      // A stale pendingApproval left behind by the reducer must never be
      // rewritten back into an in-flight status by a later state snapshot.
      const { pendingApproval: _settledApproval, ...settled } = tool;
      return settled;
    }
    if (tool.pendingApproval && terminalDetail) {
      return {
        ...tool,
        status: "error" as const,
        details: terminalDetail,
        pendingApproval: undefined,
      };
    }
    if (tool.pendingApproval) {
      return {
        ...tool,
        status: "running" as const,
        details: "Approval state synced",
        pendingApproval: undefined,
      };
    }
    return tool;
  });
  const inserted = pendingApprovals
    .filter((approval) => !existingIds.has(approval.call_id))
    .map((approval) => toolFromPendingApproval(approval, state));
  return [...inserted, ...synced];
}

function toolFromPendingApproval(
  pendingApproval: PendingApproval,
  state: WorkbenchState,
  existing?: ToolCallView,
): ToolCallView {
  return {
    ...existing,
    id: pendingApproval.call_id,
    timelineId:
      existing?.timelineId ?? toolTimelineEntityId(state, pendingApproval.call_id),
    name: pendingApproval.name,
    status: "waiting",
    details: pendingApproval.reason,
    args: pendingApproval.args,
    reason: pendingApproval.reason,
    pendingApproval,
  };
}

function syncTranscriptInputs(
  existing: TranscriptInputView[],
  pending: PendingInput[],
  state: WorkbenchState,
): TranscriptInputView[] {
  const pendingById = new Map(pending.map((input) => [input.input_id, input]));
  const synced = existing.map((input) => {
    const current = pendingById.get(input.id);
    if (current) {
      return {
        ...input,
        prompt: current.prompt,
        options: current.options,
        status: "waiting" as const,
      };
    }
    return input.status === "waiting"
      ? { ...input, status: "closed" as const }
      : input;
  });
  const existingIds = new Set(existing.map((input) => input.id));
  return [
    ...synced,
    ...pending
      .filter((input) => !existingIds.has(input.input_id))
      .map((input) => ({
        id: input.input_id,
        timelineId: inputTimelineEntityId(state, input.input_id),
        prompt: input.prompt,
        options: input.options,
        status: "waiting" as const,
      })),
  ];
}

const CANCELLED_STATUS_TEXT = "Run cancelled";
const INTERRUPTED_STATUS_TEXT = "Run interrupted";

/**
 * Canceled and interrupted jobs are terminal without an error string, so
 * summaries must distinguish them from completed runs. The status texts are
 * produced by the same module (statusText below) after a job state sync.
 */
export function isTerminalRunCanceled(
  state: Pick<WorkbenchState, "statusText" | "busy" | "error">,
): boolean {
  return (
    !state.busy &&
    state.error === null &&
    (state.statusText === CANCELLED_STATUS_TEXT ||
      state.statusText === INTERRUPTED_STATUS_TEXT)
  );
}
function statusText(status: JobStateResponse["status"]): string {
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

function statusDetail(status: JobStateResponse["status"]): string {
  switch (status) {
    case "init":
      return "Job queued";
    case "running":
      return "Run still active";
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

function applyStreamEvent(
  state: WorkbenchState,
  event: StreamEvent,
  seq?: number,
): WorkbenchState {
  if (seq !== undefined && state.seenEventSeqs.includes(seq)) {
    return state;
  }

  const next = {
    ...state,
    eventCount: seq === undefined ? state.eventCount + 1 : Math.max(state.eventCount, seq),
    seenEventSeqs:
      seq === undefined ? state.seenEventSeqs : [...state.seenEventSeqs, seq],
    lastSignal: humanizeEventName(event.type),
  };

  switch (event.type) {
    case "run_started": {
      const runStartedAlreadySeen = state.seenUserMessageRunIds.includes(
        event.run_id,
      );
      const userProjection = runStartedAlreadySeen
        ? null
        : applyCanonicalUserMessage(
            state.messages,
            event.user_message,
            state.pendingUserMessageId,
            event.run_id,
          );
      const userTimelineEntry = userProjection
        ? canonicalTimelineEntry(
            "message",
            userProjection.messageId,
            event.run_id,
            state.activeRunOrdinal,
            seq,
            "user",
          )
        : null;
      return {
        ...next,
        activeJobId: event.job_id,
        activeRunId: event.run_id,
        finalization: runStartedAlreadySeen ? state.finalization : null,
        busy: true,
        error: null,
        statusText: "Run started",
        messages: runStartedAlreadySeen
          ? state.messages
          : userProjection!.messages,
        timeline: userTimelineEntry
          ? bindTimelineEntry(state.timeline, userTimelineEntry)
          : state.timeline,
        pendingUserMessageId: null,
        seenUserMessageRunIds: runStartedAlreadySeen
          ? state.seenUserMessageRunIds
          : [...state.seenUserMessageRunIds, event.run_id],
        trace: prependTrace(state.trace, event.type, `${event.user_message}`),
      };
    }
    case "agent_profile_activated":
      return {
        ...next,
        statusText: `Agent ${event.identity.display_name} activated`,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.identity.selector.source}:${event.identity.selector.agent_id} ${event.identity.profile_hash}`,
        ),
      };
    case "workspace_instructions_resolved":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.layer_count} layer(s), ${event.rejected_count} rejected`,
        ),
      };
    case "instruction_overlay_applied":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.scope} -> ${event.target_path}`,
        ),
      };
    case "procedures_selected":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.selected?.length ?? 0} selected, ${event.excluded_count} excluded`,
        ),
      };
    case "procedure_hydrated":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.reference.id}@${event.reference.version}${event.truncated ? " (truncated)" : ""}`,
        ),
      };
    case "llm_chunk": {
      const projection = appendAssistantDelta(
        state.messages,
        event.delta,
        state.activeRunId,
        seq ?? next.eventCount,
      );
      return {
        ...next,
        messages: projection.messages,
        timeline: projection.created
          ? appendTimelineEntry(
              state.timeline,
              canonicalTimelineEntry(
                "message",
                projection.messageId,
                state.activeRunId,
                state.activeRunOrdinal,
                seq,
                "assistant",
              ),
            )
          : state.timeline,
      };
    }
    case "thinking_delta": {
      // Reasoning rides the same streaming assistant message the answer will
      // finalize, but lands in `thinking` — never in `content` — so the reply
      // text stays exactly what the model wrote.
      const projection = appendAssistantThinking(
        state.messages,
        event.delta,
        state.activeRunId,
        seq ?? next.eventCount,
      );
      return {
        ...next,
        messages: projection.messages,
        timeline: projection.created
          ? appendTimelineEntry(
              state.timeline,
              canonicalTimelineEntry(
                "message",
                projection.messageId,
                state.activeRunId,
                state.activeRunOrdinal,
                seq,
                "assistant",
              ),
            )
          : state.timeline,
      };
    }
    case "model_status":
      return {
        ...next,
        statusText: event.message,
        trace: prependTrace(state.trace, event.type, event.message),
      };
    case "provider_retry": {
      // The runtime owns the retry budget and reports only facts, so the shell
      // narrates exactly what it was given: a deployment that disabled retry
      // simply never produces this frame.
      const wait =
        event.delay_ms >= 1000
          ? `${(event.delay_ms / 1000).toFixed(1)}s`
          : `${event.delay_ms}ms`;
      const message = `Retrying ${event.phase.replace(/_/g, " ")} (attempt ${event.attempt}/${event.max_attempts}) in ${wait}: ${event.reason.replace(/_/g, " ")}.`;
      return {
        ...next,
        statusText: message,
        trace: prependTrace(state.trace, event.type, message),
      };
    }
    case "llm_message": {
      const projection = finalizeAssistantMessage(
        state.messages,
        event.full,
        state.activeRunId,
        seq ?? next.eventCount,
        {
          usage: event.usage,
          promptBuild: state.promptBuild,
          promptCompaction: state.promptCompaction,
          aborted: event.aborted === true,
        },
      );
      return {
        ...next,
        runUsage: addUsage(state.runUsage, event.usage),
        messages: projection.messages,
        timeline: projection.created
          ? appendTimelineEntry(
              state.timeline,
              canonicalTimelineEntry(
                "message",
                projection.messageId,
                state.activeRunId,
                state.activeRunOrdinal,
                seq,
                "assistant",
              ),
            )
          : state.timeline,
      };
    }
    case "tool_call_started": {
      const timelineId = toolTimelineEntityId(state, event.call_id);
      return {
        ...next,
        tools: upsertTool(state.tools, {
          id: event.call_id,
          timelineId,
          name: event.name,
          hook: event.hook,
          status: "running",
          details: formatValue(event.args),
          args: event.args,
        }),
        timeline: bindTimelineEntry(
          state.timeline,
          canonicalTimelineEntry(
            "tool",
            timelineId,
            state.activeRunId,
            state.activeRunOrdinal,
            seq,
            event.call_id,
          ),
        ),
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.name} ${formatValue(event.args)}`,
        ),
      };
    }
    case "tool_call_approval_needed": {
      const timelineId = toolTimelineEntityId(state, event.call_id);
      return {
        ...next,
        tools: upsertTool(state.tools, {
          id: event.call_id,
          timelineId,
          name: event.name,
          status: "waiting",
          details: event.reason,
          args: event.args,
          reason: event.reason,
          pendingApproval: {
            call_id: event.call_id,
            name: event.name,
            args: event.args as PendingApproval["args"],
            reason: event.reason,
          },
        }),
        timeline: bindTimelineEntry(
          state.timeline,
          canonicalTimelineEntry(
            "tool",
            timelineId,
            state.activeRunId,
            state.activeRunOrdinal,
            seq,
            event.call_id,
          ),
        ),
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.name} ${event.reason}`,
        ),
      };
    }
    case "tool_call_completed": {
      const timelineId = toolTimelineEntityId(state, event.call_id);
      return {
        ...next,
        subagents: settleSubagent(state.subagents, event.call_id, "done"),
        tools: upsertTool(state.tools, {
          id: event.call_id,
          timelineId,
          name: findToolName(state.tools, event.result.call_id),
          status: "done",
          details: event.result.output,
          output: event.result.output,
          mutations: event.result.mutations,
          metadata: normalizeToolExecutionMetadata(event.result.metadata),
          protocolMetadata: event.result.envelope?.protocol_metadata,
          // The envelope's own artifacts are authoritative for the completed
          // call. Per-artifact events may arrive first; both converge here.
          artifacts: event.result.envelope?.artifacts,
          outcome: event.result.envelope?.outcome,
        }),
        timeline: bindTimelineEntry(
          state.timeline,
          canonicalTimelineEntry(
            "tool",
            timelineId,
            state.activeRunId,
            state.activeRunOrdinal,
            seq,
            event.call_id,
          ),
        ),
        trace: prependTrace(
          state.trace,
          event.type,
          truncate(event.result.output, 220),
        ),
      };
    }
    // Artifact events accumulate onto the owning call. They never change its
    // status: an artifact is evidence about a call, not its outcome.
    case "tool_artifact_stored": {
      const existing = state.tools.find((tool) => tool.id === event.call_id);
      if (!existing) {
        return next;
      }
      const alreadyRecorded = (existing.artifacts ?? []).some(
        (artifact) => artifact.artifact_id === event.artifact.artifact_id,
      );
      return {
        ...next,
        tools: alreadyRecorded
          ? state.tools
          : upsertTool(state.tools, {
              ...existing,
              artifacts: [...(existing.artifacts ?? []), event.artifact],
            }),
      };
    }
    case "tool_artifact_rejected": {
      const existing = state.tools.find((tool) => tool.id === event.call_id);
      if (!existing) {
        return next;
      }
      const rejection: RejectedArtifactView = {
        blockOrdinal: event.block_ordinal,
        reason: event.reason,
        observedBytes: event.observed_bytes,
      };
      const alreadyRecorded = (existing.rejectedArtifacts ?? []).some(
        (entry) =>
          entry.blockOrdinal === rejection.blockOrdinal &&
          entry.reason === rejection.reason,
      );
      return {
        ...next,
        tools: alreadyRecorded
          ? state.tools
          : upsertTool(state.tools, {
              ...existing,
              rejectedArtifacts: [
                ...(existing.rejectedArtifacts ?? []),
                rejection,
              ],
            }),
        trace: prependTrace(
          state.trace,
          event.type,
          `block ${event.block_ordinal}: ${event.reason}`,
        ),
      };
    }
    case "mcp_server_degraded":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.server_config_id}: ${event.failure_code}`,
        ),
      };
    case "mcp_capabilities_refreshed":
      return {
        ...next,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.server_config_id}: +${event.added.length} -${event.removed.length} ~${event.changed.length}`,
        ),
      };
    case "tool_call_skipped": {
      const timelineId = toolTimelineEntityId(state, event.call_id);
      return {
        ...next,
        tools: upsertTool(state.tools, {
          id: event.call_id, timelineId, name: event.name,
          status: "error", details: event.reason,
        }),
        timeline: bindTimelineEntry(state.timeline, canonicalTimelineEntry(
          "tool", timelineId, state.activeRunId, state.activeRunOrdinal, seq, event.call_id,
        )),
        trace: prependTrace(state.trace, event.type, event.reason),
      };
    }
    case "tool_call_failed": {
      const timelineId = toolTimelineEntityId(state, event.call_id);
      return {
        ...next,
        subagents: settleSubagent(
          state.subagents,
          event.call_id,
          subagentFailureStatus(event.error),
        ),
        tools: upsertTool(state.tools, {
          id: event.call_id,
          timelineId,
          name: findToolName(state.tools, event.call_id),
          status: "error",
          details: formatToolError(event.error),
          error: event.error,
          metadata: normalizeToolExecutionMetadata(event.metadata),
        }),
        timeline: bindTimelineEntry(
          state.timeline,
          canonicalTimelineEntry(
            "tool",
            timelineId,
            state.activeRunId,
            state.activeRunOrdinal,
            seq,
            event.call_id,
          ),
        ),
        trace: prependTrace(
          state.trace,
          event.type,
          formatToolError(event.error),
        ),
      };
    }
    case "subagent_event": {
      const subagents = upsertSubagent(state.subagents, event.parent_call_id, seq);
      const index = subagents.findIndex(
        (subagent) => subagent.parentCallId === event.parent_call_id,
      );
      const projected = reduceSubagentEvent(subagents[index]!, event.event);
      const nextSubagents = [
        ...subagents.slice(0, index),
        projected,
        ...subagents.slice(index + 1),
      ];
      // Mark the parent `task` row so the transcript's topology card can draw
      // the orchestration without a second lookup. The parent tool's own
      // started/completed/failed events still resolve the row normally — this
      // only records that the call is delegating.
      const tools = markToolSubagentCount(
        state.tools,
        event.parent_call_id,
        nextSubagents,
      );
      return {
        ...next,
        subagents: nextSubagents,
        tools,
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.parent_call_id}: ${humanizeEventName(event.event.type)}`,
        ),
      };
    }
    case "input_needed": {
      const timelineId = inputTimelineEntityId(state, event.input_id);
      return {
        ...next,
        pendingInputs: [
          ...state.pendingInputs.filter((input) => input.input_id !== event.input_id),
          { input_id: event.input_id, prompt: event.prompt, options: event.options },
        ],
        transcriptInputs: upsertTranscriptInput(state.transcriptInputs, {
          id: event.input_id,
          timelineId,
          prompt: event.prompt,
          options: event.options,
          status: "waiting",
        }),
        timeline: bindTimelineEntry(
          state.timeline,
          canonicalTimelineEntry(
            "input",
            timelineId,
            state.activeRunId,
            state.activeRunOrdinal,
            seq,
            event.input_id,
          ),
        ),
        trace: prependTrace(state.trace, event.type, event.prompt),
      };
    }
    case "plan_approval_needed":
      return {
        ...next,
        pendingPlanApproval: {
          approvalId: event.approval_id,
          plan: event.plan,
          offeredModes: event.offered_modes,
          ...(event.actions?.length ? { actions: event.actions } : {}),
        },
        trace: prependTrace(
          state.trace,
          event.type,
          `${event.plan.steps.length} step(s) awaiting approval`,
        ),
      };
    case "plan_approval_resolved": {
      const actionLabel = (() => {
        if (event.action === "approve" || event.approved_policy) {
          return event.approved_policy
            ? `approved (${event.approved_policy})`
            : "approved";
        }
        if (event.action === "revise") {
          return "revision requested";
        }
        if (event.action === "end_discussion") {
          return "discussion ended";
        }
        return "rejected";
      })();
      const feedback = event.feedback;
      const parts = feedback
        ? [
            ...(feedback.feedback ? [feedback.feedback] : []),
            ...(feedback.step_comments ?? []).map(
              (comment) => `step ${comment.step_id}: ${comment.comment}`,
            ),
          ]
        : [];
      const reviewDetail = parts.length
        ? `${actionLabel} — ${parts.join("; ")}`
        : actionLabel;
      return {
        ...next,
        pendingPlanApproval: state.pendingPlanApproval?.approvalId === event.approval_id
          ? null
          : state.pendingPlanApproval,
        trace: prependTrace(state.trace, event.type, truncate(reviewDetail, 220)),
      };
    }
    case "plan_mode_updated": {
      const plan = event.state.approved_plan ?? event.state.draft ?? state.plan;
      const detail = event.state.active
        ? event.state.submitted
          ? "plan submitted for review"
          : "plan mode active"
        : event.state.approved_plan
          ? "plan approved"
          : "plan mode inactive";
      return {
        ...next,
        planSession: event.state,
        plan,
        trace: prependTrace(state.trace, event.type, detail),
      };
    }
    case "plan_created":
      return {
        ...next,
        plan: event.plan,
        planRevisions: event.plan_revision
          ? appendPlanRevision(state.planRevisions, event.plan_revision)
          : state.planRevisions,
        trace: prependTrace(state.trace, event.type, `${event.plan.steps.length} steps`),
      };
    case "plan_decision": {
      const planDecisions = appendPlanDecision(state.planDecisions, event.record);
      return {
        ...next,
        planDecisions,
        trace:
          planDecisions === state.planDecisions
            ? state.trace
            : prependTrace(
                state.trace,
                event.type,
                `${event.record.decision.kind.replaceAll("_", " ")}: ${truncate(
                  event.record.decision.safe_summary,
                  220,
                )}`,
              ),
      };
    }
    case "plan_revised": {
      const planRevisions = appendPlanRevision(state.planRevisions, event.revision);
      return {
        ...next,
        plan: event.plan,
        planRevisions,
        trace:
          planRevisions === state.planRevisions
            ? state.trace
            : prependTrace(
                state.trace,
                event.type,
                `revision ${event.revision.revision}; ${event.plan.steps.length} remaining step(s)`,
              ),
      };
    }
    case "plan_step_started":
      return {
        ...next,
        plan: updatePlan(state.plan, event.index, event.step, false),
        trace: prependTrace(state.trace, event.type, event.step.title),
      };
    case "step_result": {
      const stepRecords = appendStepRecord(state.stepRecords, event.record);
      if (stepRecords === state.stepRecords) {
        return next;
      }
      const succeeded =
        event.record.status === "succeeded" || event.record.status === "skipped";
      const failed =
        event.record.status === "failed" ||
        event.record.status === "blocked" ||
        event.record.status === "interrupted";
      const plan = state.plan
        ? {
            ...state.plan,
            steps: state.plan.steps.map((step) =>
              step.id === event.record.step_id
                ? { ...step, done: succeeded ? true : step.done }
                : step,
            ),
            current_step: succeeded
              ? (() => {
                  const updated = state.plan.steps.map((step) =>
                    step.id === event.record.step_id ? { ...step, done: true } : step,
                  );
                  const nextIndex = updated.findIndex((step) => !step.done);
                  return nextIndex === -1 ? updated.length : nextIndex;
                })()
              : state.plan.current_step,
          }
        : state.plan;
      const label = succeeded
        ? event.record.summary || event.record.step_id
        : failed
          ? `${event.record.step_id}: ${
              event.record.safe_error_summary || event.record.summary || event.record.status
            }`
          : event.record.summary || event.record.step_id;
      return {
        ...next,
        plan,
        stepRecords,
        trace:
          succeeded || failed
            ? prependTrace(state.trace, event.type, label)
            : state.trace,
      };
    }
    case "prompt_compacted":
      return {
        ...next,
        promptCompaction: event.state,
        statusText: event.state.degraded
          ? "Prompt compacted with fallback summary"
          : "Prompt compacted",
        trace: prependTrace(
          state.trace,
          event.type,
          formatPromptCompaction(event.summary, event.state),
        ),
      };
    case "prompt_built": {
      // The frame's metadata is flat and may omit every pruning member the
      // request did not need. Decoding it here is what makes a live turn's
      // message carry the same object the restored transcript does; storing the
      // frame verbatim left a live turn without a `pruning` member at all, so
      // its facts only appeared after a re-fetch.
      const metadata = readPromptBuildMetadata(event.metadata);
      if (metadata === null) {
        // The frame is counted and its signal is set, but its identity members are
        // not the shape this shell can describe — an empty hash, or a count that
        // is not an integer. Showing such a build as a normal one would invent an
        // identity it did not carry, so only the fact that it happened is kept,
        // and the trace says why the moment has no identity rather than leaving it
        // unexplained.
        //
        // The previously recorded build is cleared with it. A run emits one
        // `prompt_built` per model turn, and `llm_message` stamps whatever this
        // state holds onto the message it finalizes: keeping the earlier build
        // would label the next message with an identity from a turn that did not
        // produce it, and the trace row above would say "no prompt identity
        // recorded" while the evidence panel showed one. No identity is the honest
        // answer when this shell cannot read the one that was sent.
        return {
          ...next,
          promptBuild: null,
          trace: prependTrace(
            state.trace,
            event.type,
            "metadata not in a shape this shell can describe; no prompt identity recorded",
          ),
        };
      }
      return {
        ...next,
        promptBuild: metadata,
        trace: prependTrace(
          state.trace,
          event.type,
          formatPromptBuildMetadata(metadata),
        ),
      };
    }
    case "finalization_started":
    case "finalization_completed":
      return { ...next, finalization: event.record };
    case "run_completed": {
      const projection = finalizeRunMessage(
        state.messages,
        event.output,
        state.activeRunId,
        seq ?? next.eventCount,
        state.finalization,
      );
      return {
        ...next,
        busy: false,
        pendingPlanApproval: null,
        statusText: `Run completed: ${event.reason}`,
        lastSignal: `Run completed`,
        messages: projection.messages,
        timeline: projection.created
          ? appendTimelineEntry(
              state.timeline,
              canonicalTimelineEntry(
                "message",
                projection.messageId,
                state.activeRunId,
                state.activeRunOrdinal,
                seq,
                projection.messageId,
              ),
            )
          : state.timeline,
        pendingInputs: [],
        transcriptInputs: state.transcriptInputs.map((input) =>
          input.status === "waiting"
            ? { ...input, status: "closed" as const }
            : input,
        ),
        trace: prependTrace(
          state.trace,
          event.type,
          event.output ? truncate(event.output, 220) : event.reason,
        ),
      };
    }
    case "steer_accepted":
      return {
        ...next,
        statusText: "Steer accepted at a safe point",
        trace: prependTrace(state.trace, event.type, truncate(event.content, 220)),
      };
    case "steer_applied":
      return {
        ...next,
        statusText: "Steer applied to the next model turn",
        trace: prependTrace(state.trace, event.type, event.id),
      };
    case "steer_dropped":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, event.reason),
      };
    case "followup_queued":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, truncate(event.content, 220)),
      };
    case "followup_dequeued":
      return {
        ...next,
        statusText: "Starting queued follow-up",
        trace: prependTrace(state.trace, event.type, event.id),
      };
    case "followup_abandoned":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, event.reason),
      };
    case "message_queued":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, truncate(event.content, 220)),
      };
    case "message_intervention_requested":
      return {
        ...next,
        statusText: "Intervention requested for the current run",
        trace: prependTrace(state.trace, event.type, event.id),
      };
    case "message_applied_current_run":
      return {
        ...next,
        statusText: "Message applied to the current run",
        trace: prependTrace(state.trace, event.type, event.id),
      };
    case "message_claimed_successor":
      return {
        ...next,
        statusText: "Starting queued message",
        trace: prependTrace(state.trace, event.type, event.id),
      };
    case "message_needs_attention":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, event.reason),
      };
    case "message_revoked":
      return {
        ...next,
        trace: prependTrace(state.trace, event.type, event.id),
      };
    default:
      return next;
  }
}

function appendStepRecord(records: StepRecord[], record: StepRecord): StepRecord[] {
  return records.some((saved) => saved.record_id === record.record_id)
    ? records
    : [...records, record];
}

function appendPlanDecision(
  records: PlanDecisionRecord[],
  record: PlanDecisionRecord,
): PlanDecisionRecord[] {
  return records.some(
    (saved) =>
      saved.decision.decision_id === record.decision.decision_id ||
      saved.trigger_step_record_id === record.trigger_step_record_id,
  )
    ? records
    : [...records, record];
}

function appendPlanRevision(revisions: PlanRevision[], revision: PlanRevision): PlanRevision[] {
  return revisions.some((saved) => saved.revision_id === revision.revision_id)
    ? revisions
    : [...revisions, revision];
}

interface MessageProjection {
  messages: ChatMessage[];
  messageId: string;
  created: boolean;
}

function applyCanonicalUserMessage(
  messages: ChatMessage[],
  content: string,
  pendingUserMessageId: string | null,
  runId: string,
): MessageProjection {
  if (
    pendingUserMessageId &&
    messages.some((message) => message.id === pendingUserMessageId)
  ) {
    return {
      messages: messages.map((message) =>
        message.id === pendingUserMessageId
          ? { ...message, content, status: "final" as const }
          : message,
      ),
      messageId: pendingUserMessageId,
      created: false,
    };
  }
  const messageId = `message:${runId}:user`;
  return {
    messages: [
      ...messages,
      {
        id: messageId,
        role: "user",
        content,
        status: "final",
      },
    ],
    messageId,
    created: true,
  };
}

function appendAssistantDelta(
  messages: ChatMessage[],
  delta: string,
  runId: string | null,
  eventIdentity: number,
): MessageProjection {
  if (delta.length === 0) {
    return {
      messages,
      messageId: messages.at(-1)?.id ?? "",
      created: false,
    };
  }
  const last = messages[messages.length - 1];
  if (last?.role === "assistant" && last.status === "streaming") {
    return {
      messages: [
        ...messages.slice(0, -1),
        {
          ...last,
          content: last.content + delta,
        },
      ],
      messageId: last.id,
      created: false,
    };
  }
  const messageId = assistantMessageId(runId, eventIdentity);
  return {
    messages: [
      ...messages,
      {
        id: messageId,
        role: "assistant",
        content: delta,
        status: "streaming",
      },
    ],
    messageId,
    created: true,
  };
}

/**
 * Append one reasoning delta to the in-flight assistant message's `thinking`
 * stream, creating the streaming message when the provider reasons before it
 * writes any answer text. Mirrors `appendAssistantDelta`, writing `thinking`
 * instead of `content`.
 */
function appendAssistantThinking(
  messages: ChatMessage[],
  delta: string,
  runId: string | null,
  eventIdentity: number,
): MessageProjection {
  if (delta.length === 0) {
    return {
      messages,
      messageId: messages.at(-1)?.id ?? "",
      created: false,
    };
  }
  const last = messages[messages.length - 1];
  if (last?.role === "assistant" && last.status === "streaming") {
    return {
      messages: [
        ...messages.slice(0, -1),
        {
          ...last,
          thinking: (last.thinking ?? "") + delta,
        },
      ],
      messageId: last.id,
      created: false,
    };
  }
  const messageId = assistantMessageId(runId, eventIdentity);
  return {
    messages: [
      ...messages,
      {
        id: messageId,
        role: "assistant",
        content: "",
        thinking: delta,
        status: "streaming",
      },
    ],
    messageId,
    created: true,
  };
}

function finalizeAssistantMessage(
  messages: ChatMessage[],
  full: string,
  runId: string | null,
  eventIdentity: number,
  evidence: {
    usage: Usage;
    promptBuild: PromptBuildMetadata | null;
    promptCompaction: PromptCompactionState | null;
    /** True when the runtime salvaged this text from a cancelled turn. */
    aborted: boolean;
  },
): MessageProjection {
  const last = messages[messages.length - 1];
  if (last?.role === "assistant" && last.status === "streaming") {
    return {
      messages: [
        ...messages.slice(0, -1),
        {
          ...last,
          content: full,
          status: "final",
          usage: evidence.usage,
          promptBuild: evidence.promptBuild ?? undefined,
          promptCompaction: evidence.promptCompaction ?? undefined,
          aborted: evidence.aborted || undefined,
        },
      ],
      messageId: last.id,
      created: false,
    };
  }
  if (
    last?.role === "assistant" &&
    last.status === "final" &&
    last.content === full
  ) {
    // Duplicate completion for a message already finalized by a later segment
    // (possible on overlapping restore ranges). Omitted facts stay absent so
    // the replay cannot stamp a misleading zero-usage read onto it. The salvage
    // marker is the one exception: a replayed aborted fact must not be lost.
    if (last.aborted === true || !evidence.aborted) {
      return {
        messages,
        messageId: last.id,
        created: false,
      };
    }
    return {
      messages: [...messages.slice(0, -1), { ...last, aborted: true }],
      messageId: last.id,
      created: false,
    };
  }
  const messageId = assistantMessageId(runId, eventIdentity);
  return {
    messages: [
      ...messages,
      {
        id: messageId,
        role: "assistant",
        content: full,
        status: "final",
        usage: evidence.usage,
        promptBuild: evidence.promptBuild ?? undefined,
        promptCompaction: evidence.promptCompaction ?? undefined,
        aborted: evidence.aborted || undefined,
      },
    ],
    messageId,
    created: true,
  };
}

function finalizeRunMessage(
  messages: ChatMessage[],
  output: string | null | undefined,
  runId: string | null,
  eventIdentity: number,
  finalization?: FinalizationRecord | null,
): MessageProjection {
  if (!output) {
    return {
      messages,
      messageId: messages.at(-1)?.id ?? "",
      created: false,
    };
  }
  const last = messages[messages.length - 1];
  const runtimeFinalization =
    finalization?.phase === "completed" && finalization.output === output &&
    (finalization.mode === "deterministic" || finalization.mode === "deterministic_fallback")
      ? finalization : undefined;
  if (!runtimeFinalization && last?.role === "assistant" && last.status === "streaming") {
    return {
      messages: [
        ...messages.slice(0, -1),
        {
          ...last,
          content: output,
          status: "final",
        },
      ],
      messageId: last.id,
      created: false,
    };
  }
  if (last?.role === "assistant" && last.content === output &&
    ((!runtimeFinalization && !last.runtimeFinalization) ||
      (runtimeFinalization && last.runtimeFinalization?.finalization_id === runtimeFinalization.finalization_id))) {
    return {
      messages,
      messageId: last.id,
      created: false,
    };
  }
  const messageId = assistantMessageId(runId, eventIdentity);
  return {
    messages: [
      ...messages.map((message) => message.status === "streaming"
        ? { ...message, status: "final" as const } : message),
      {
        id: messageId,
        role: "assistant",
        content: output,
        status: "final",
        runtimeFinalization,
      },
    ],
    messageId,
    created: true,
  };
}

function assistantMessageId(runId: string | null, eventIdentity: number): string {
  return `message:${runId ?? "unbound"}:assistant:${eventIdentity}`;
}

function prependTrace(trace: TraceEntry[], label: string, detail: string): TraceEntry[] {
  return [
    {
      id: crypto.randomUUID(),
      label,
      detail,
    },
    ...trace,
  ];
}

/**
 * Open (or return) the `SubagentView` for one parent call id. The first
 * wrapped event is the child's whole lifecycle signal — a delegation that was
 * cancelled before its kernel produced anything is still a delegation the
 * transcript should name, so the view exists from the first frame onward.
 */
function upsertSubagent(
  subagents: SubagentView[],
  parentCallId: string,
  seq?: number,
): SubagentView[] {
  const existing = subagents.find(
    (subagent) => subagent.parentCallId === parentCallId,
  );
  if (existing) {
    return subagents;
  }
  return [
    ...subagents,
    {
      parentCallId,
      status: "running",
      startedSeq: seq,
      messages: [],
      tools: [],
      eventCount: 0,
    },
  ];
}

/**
 * Settle the child under `parentCallId` when the parent `task` call reaches a
 * terminal outcome. The child emits no run-lifecycle event of its own, so the
 * parent's completed/failed frame is the only place its end state is reported;
 * a call nobody delegated through is a no-op.
 */
function settleSubagent(
  subagents: SubagentView[],
  parentCallId: string,
  status: SubagentView["status"],
): SubagentView[] {
  const index = subagents.findIndex(
    (subagent) => subagent.parentCallId === parentCallId,
  );
  if (index === -1) {
    return subagents;
  }
  const current = subagents[index]!;
  if (current.status !== "running") {
    return subagents;
  }
  return [
    ...subagents.slice(0, index),
    {
      ...current,
      status,
      // A child that still had streaming text when the parent call ended is
      // finalized with it: the stream delivered everything it will ever carry.
      messages: current.messages.map((message) =>
        message.status === "streaming"
          ? { ...message, status: "final" as const }
          : message,
      ),
    },
    ...subagents.slice(index + 1),
  ];
}

/**
 * The per-subagent stop endpoint (stage 3) surfaces as `tool_call_failed` on
 * the parent `task` call with an execution_failed reason naming the cancel —
 * the same shape `DelegateTool` returns for `SubRunError::Cancelled`. Every
 * other failure keeps the generic `error` status.
 */
function subagentFailureStatus(error: ToolError): SubagentView["status"] {
  if (error.code === "execution_failed" && /cancelled/i.test(error.reason)) {
    return "cancelled";
  }
  return "error";
}

/**
 * Stamp the number of children projected under `parentCallId` onto the tool
 * row the topology card already renders. A call that never delegates keeps no
 * marker; a `task` row whose children all settled still shows the count so the
 * card can say how many agents ran.
 */
function markToolSubagentCount(
  tools: ToolCallView[],
  parentCallId: string,
  subagents: SubagentView[],
): ToolCallView[] {
  const count = subagents.filter(
    (subagent) => subagent.parentCallId === parentCallId,
  ).length;
  const existing = tools.find((tool) => tool.id === parentCallId);
  if (!existing || existing.subagentCount === count) {
    return tools;
  }
  return upsertTool(tools, { ...existing, subagentCount: count });
}

function stripSubagentMarker(tool: ToolCallView): ToolCallView {
  if (tool.subagentCount === undefined) {
    return tool;
  }
  const { subagentCount: _count, ...rest } = tool;
  return rest;
}

/**
 * Project one wrapped child event into its `SubagentView`.
 *
 * The child runs a plain agent kernel, so its event vocabulary is the model
 * and tool surface (`llm_chunk`, `thinking_delta`, `llm_message`,
 * `model_status`, `provider_retry`, `tool_call_*`, `tool_artifact_*`,
 * `input_needed`) — the same kinds the top-level arms handle, written into the
 * child view instead of the run's own messages/tools. Run-lifecycle and
 * steer/followup kinds cannot appear here (the child has no run loop of its
 * own and cannot steer or delegate), and a nested `subagent_event` is refused
 * explicitly rather than recursed — the runtime filters `task` out of the
 * child's tool surface, so a wrapped delegation frame means the stream, not
 * the child, is wrong.
 */
function reduceSubagentEvent(
  subagent: SubagentView,
  inner: StreamEvent,
): SubagentView {
  const counted = {
    ...subagent,
    eventCount: subagent.eventCount + 1,
    lastSignal: humanizeEventName(inner.type),
  };
  // The child's messages/tools are keyed to its own delegation edge rather
  // than a run id: `parentCallId` scopes every generated message id, so two
  // children of the same run can never collide on `message:run-1:assistant:*`.
  const childScope = `sub:${subagent.parentCallId}`;
  switch (inner.type) {
    case "llm_chunk": {
      const projection = appendAssistantDelta(
        counted.messages,
        inner.delta,
        childScope,
        counted.eventCount,
      );
      return { ...counted, messages: projection.messages };
    }
    case "thinking_delta": {
      const projection = appendAssistantThinking(
        counted.messages,
        inner.delta,
        childScope,
        counted.eventCount,
      );
      return { ...counted, messages: projection.messages };
    }
    case "llm_message": {
      const projection = finalizeAssistantMessage(
        counted.messages,
        inner.full,
        childScope,
        counted.eventCount,
        {
          usage: inner.usage,
          promptBuild: null,
          promptCompaction: null,
          aborted: inner.aborted === true,
        },
      );
      // The child's model identity arrives on the turn provenance, when the
      // provider adapter reported one — the only place the stream carries it.
      const model = inner.assistant_turn?.provenance?.model ?? counted.model;
      return { ...counted, model, messages: projection.messages };
    }
    case "tool_call_started":
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          id: inner.call_id,
          name: inner.name,
          status: "running",
          details: formatValue(inner.args),
          args: inner.args,
        }),
      };
    case "tool_call_approval_needed":
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          id: inner.call_id,
          name: inner.name,
          status: "waiting",
          details: inner.reason,
          args: inner.args,
          reason: inner.reason,
          pendingApproval: {
            call_id: inner.call_id,
            name: inner.name,
            args: inner.args as PendingApproval["args"],
            reason: inner.reason,
          },
        }),
      };
    case "tool_call_completed":
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          id: inner.call_id,
          name: findToolName(counted.tools, inner.result.call_id),
          status: "done",
          details: inner.result.output,
          output: inner.result.output,
          mutations: inner.result.mutations,
          metadata: normalizeToolExecutionMetadata(inner.result.metadata),
          protocolMetadata: inner.result.envelope?.protocol_metadata,
          artifacts: inner.result.envelope?.artifacts,
          outcome: inner.result.envelope?.outcome,
        }),
      };
    case "tool_call_skipped":
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          id: inner.call_id, name: inner.name, status: "error", details: inner.reason,
        }),
      };
    case "tool_call_failed":
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          id: inner.call_id,
          name: findToolName(counted.tools, inner.call_id),
          status: "error",
          details: formatToolError(inner.error),
          error: inner.error,
          metadata: normalizeToolExecutionMetadata(inner.metadata),
        }),
      };
    case "tool_artifact_stored": {
      const existing = counted.tools.find((tool) => tool.id === inner.call_id);
      if (!existing) {
        return counted;
      }
      const alreadyRecorded = (existing.artifacts ?? []).some(
        (artifact) => artifact.artifact_id === inner.artifact.artifact_id,
      );
      if (alreadyRecorded) {
        return counted;
      }
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          ...existing,
          artifacts: [...(existing.artifacts ?? []), inner.artifact],
        }),
      };
    }
    case "tool_artifact_rejected": {
      const existing = counted.tools.find((tool) => tool.id === inner.call_id);
      if (!existing) {
        return counted;
      }
      const rejection: RejectedArtifactView = {
        blockOrdinal: inner.block_ordinal,
        reason: inner.reason,
        observedBytes: inner.observed_bytes,
      };
      const alreadyRecorded = (existing.rejectedArtifacts ?? []).some(
        (entry) =>
          entry.blockOrdinal === rejection.blockOrdinal &&
          entry.reason === rejection.reason,
      );
      if (alreadyRecorded) {
        return counted;
      }
      return {
        ...counted,
        tools: upsertTool(counted.tools, {
          ...existing,
          rejectedArtifacts: [...(existing.rejectedArtifacts ?? []), rejection],
        }),
      };
    }
    case "model_status":
      // The child's own status line: surfaced as `lastSignal` so the topology
      // row can narrate what the delegation is doing without inventing a
      // phase vocabulary the child does not have.
      return { ...counted, lastSignal: inner.message };
    case "provider_retry":
      return counted;
    case "input_needed":
      return counted;
    case "subagent_event":
      // A child cannot delegate; a wrapped delegation frame is a wire bug the
      // projection refuses to nest rather than a shape it supports.
      return counted;
    default:
      return counted;
  }
}

function upsertTool(
  tools: ToolCallView[],
  next: ToolCallView,
): ToolCallView[] {
  const index = tools.findIndex((tool) => tool.id === next.id);
  if (index === -1) {
    return [next, ...tools];
  }
  const current = tools[index];
  return [
    ...tools.slice(0, index),
    {
      ...current,
      ...next,
      name: next.name || current.name,
    },
    ...tools.slice(index + 1),
  ];
}

function normalizeToolExecutionMetadata(
  metadata: ToolExecutionMetadata | undefined,
): ToolExecutionViewMetadata | undefined {
  if (!metadata) {
    return undefined;
  }
  return {
    ...metadata,
    affected_paths: Array.isArray(metadata.affected_paths)
      ? metadata.affected_paths
      : [],
    diff_summary: Array.isArray(metadata.diff_summary)
      ? metadata.diff_summary
      : [],
  };
}

function upsertTranscriptInput(
  inputs: TranscriptInputView[],
  next: TranscriptInputView,
): TranscriptInputView[] {
  const index = inputs.findIndex((input) => input.timelineId === next.timelineId);
  if (index === -1) {
    return [...inputs, next];
  }
  return [
    ...inputs.slice(0, index),
    { ...inputs[index]!, ...next },
    ...inputs.slice(index + 1),
  ];
}

function updatePlan(
  plan: TaskPlan | null,
  index: number,
  step: PlanStep,
  completed: boolean,
): TaskPlan | null {
  if (!plan) {
    return null;
  }
  const steps = plan.steps.map((current, currentIndex) =>
    currentIndex === index ? { ...step, done: completed } : current,
  );
  const currentStep = completed
    ? Math.min(index + 1, steps.length)
    : Math.min(index, steps.length);
  return {
    ...plan,
    steps,
    current_step: currentStep,
  };
}

function findToolName(tools: ToolCallView[], id: string): string {
  return tools.find((tool) => tool.id === id)?.name ?? "tool";
}

function formatToolError(error: ToolError): string {
  return formatValue(error);
}

function formatPromptCompaction(
  summary: string | null | undefined,
  state: Extract<StreamEvent, { type: "prompt_compacted" }>["state"],
): string {
  const source = `${state.source_message_count} message(s)`;
  const mode = state.mode.replaceAll("_", " ");
  const fallback = state.degraded ? " degraded" : "";
  const summaryText = summary ? `: ${truncate(summary, 160)}` : "";
  return `${mode}${fallback}; ${source}${summaryText}`;
}

function formatPromptBuildMetadata(
  metadata: Extract<StreamEvent, { type: "prompt_built" }>["metadata"],
): string {
  const history = `${metadata.included_history_messages}/${metadata.dropped_history_messages}`;
  return `${metadata.token_estimate} tokens; history ${history}; ${metadata.prompt_hash}`;
}

function formatValue(value: unknown): string {
  if (typeof value === "string") {
    return value;
  }
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

function emptyUsage(): Usage {
  return {
    prompt_tokens: 0,
    completion_tokens: 0,
    total_tokens: 0,
    cached_tokens: 0,
  };
}

function addUsage(current: Usage, next: Usage): Usage {
  return {
    prompt_tokens: current.prompt_tokens + next.prompt_tokens,
    completion_tokens: current.completion_tokens + next.completion_tokens,
    total_tokens: current.total_tokens + next.total_tokens,
    cached_tokens: (current.cached_tokens ?? 0) + (next.cached_tokens ?? 0),
  };
}

function truncate(value: string, max: number): string {
  return value.length <= max ? value : `${value.slice(0, max)}…`;
}

function humanizeEventName(value: string): string {
  return value
    .replaceAll("_", " ")
    .replace(/\b\w/g, (match) => match.toUpperCase());
}
