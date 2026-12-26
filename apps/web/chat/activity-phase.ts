/**
 * What the composer tells the reader while a turn produces no text.
 *
 * The runtime reports these as separate events (model status, compaction,
 * degradation). Collapsing them into one spinner hides the difference between
 * "thinking", "compacting" and "something went wrong". Unknown statuses fall
 * back to waiting rather than being shown verbatim.
 */

import type { ToolCallView, TranscriptInputView, WorkbenchState } from "../lib/rove-state";
import type { StreamEvent } from "../lib/rove-types";

export type ActivityPhase =
  | { kind: "idle" }
  | { kind: "waiting-approval"; name: string }
  | { kind: "waiting-input" }
  | { kind: "waiting-plan" }
  | { kind: "stopping" }
  | { kind: "sending" }
  | { kind: "waiting-model" }
  | {
      kind: "waiting-for-subagents";
      /** Distinct parent `task` calls whose children are being awaited. */
      count: number;
      /**
       * Parent call ids already counted in this wait, kept on the phase so a
       * steady `subagent_event` stream under one delegation does not inflate
       * the number. Call ids are bounded by the run's delegation count.
       */
      callIds: string[];
    }
  | { kind: "compacting"; degraded: boolean }
  | { kind: "tool"; name: string }
  | { kind: "planning" }
  | { kind: "finalizing" }
  | { kind: "degraded"; summary: string };

export type ActivityEvent =
  | { type: "reset" }
  | { type: "send" }
  | { type: "run_started" }
  | { type: "llm_chunk" }
  | { type: "run_completed" }
  | { type: "model_status"; status: string }
  | { type: "prompt_compacted"; degraded: boolean }
  | { type: "tool_call_started"; name: string }
  | { type: "subagent_event"; parentCallId: string }
  | { type: "plan_step_started" }
  | { type: "finalization_started" }
  | { type: "execution_degraded"; summary: string };

const KNOWN_MODEL_STATUSES = new Set([
  "queued",
  "running",
  "retrying",
  "waiting",
  // The run produced no visible response and the runtime is spending its one
  // recovery turn. It is still a wait on the model, so the composer keeps
  // announcing the model phase; the runtime's own message is what the status
  // line shows (`lib/rove-state.ts`).
  "recovering_silent_turn",
]);

export const IDLE_PHASE: ActivityPhase = { kind: "idle" };

export function reduceActivityPhase(phase: ActivityPhase, event: ActivityEvent): ActivityPhase {
  switch (event.type) {
    case "reset":
      return IDLE_PHASE;
    case "send":
      return { kind: "sending" };
    case "run_started":
      return { kind: "waiting-model" };
    case "model_status":
      return KNOWN_MODEL_STATUSES.has(event.status) ? { kind: "waiting-model" } : phase;
    case "prompt_compacted":
      return { kind: "compacting", degraded: event.degraded };
    case "tool_call_started":
      return { kind: "tool", name: event.name };
    case "subagent_event": {
      // A wrapped child event means a `task` call is mid-delegation. The count
      // is how many distinct parent calls this phase has seen — each one a
      // separate child the parent is waiting on. Events under a call id that
      // is already counted keep the phase and its count unchanged.
      if (phase.kind === "waiting-for-subagents") {
        if (phase.callIds.includes(event.parentCallId)) {
          return phase;
        }
        return {
          kind: "waiting-for-subagents",
          count: phase.count + 1,
          callIds: [...phase.callIds, event.parentCallId],
        };
      }
      return {
        kind: "waiting-for-subagents",
        count: 1,
        callIds: [event.parentCallId],
      };
    }
    case "plan_step_started":
      return { kind: "planning" };
    case "finalization_started":
      return { kind: "finalizing" };
    case "execution_degraded":
      return { kind: "degraded", summary: event.summary };
    case "llm_chunk":
    case "run_completed":
      return IDLE_PHASE;
  }
}

/**
 * Map a canonical stream event onto an activity event. Events the phase does
 * not express (traces, artifacts, plan bookkeeping) return null and leave the
 * phase untouched.
 */
export function activityEventForStreamEvent(event: StreamEvent): ActivityEvent | null {
  switch (event.type) {
    case "run_started":
      return { type: "run_started" };
    case "llm_chunk":
      return { type: "llm_chunk" };
    case "thinking_delta":
      // Chain-of-thought is model output the same way an answer chunk is: the
      // waiting phase ends when it arrives, and it renders beside the answer.
      return { type: "llm_chunk" };
    case "run_completed":
      return { type: "run_completed" };
    case "model_status":
      return { type: "model_status", status: event.status };
    case "provider_retry":
      // A scheduled retry is still a wait on the model. Mapping it onto the
      // known "retrying" status keeps the composer announcing the model phase
      // instead of leaving whatever phase ran before it.
      return { type: "model_status", status: "retrying" };
    case "prompt_compacted":
      return {
        type: "prompt_compacted",
        degraded: Boolean(event.state.degraded) || Boolean(event.state.circuit_open),
      };
    case "tool_call_started":
      return { type: "tool_call_started", name: event.name };
    case "subagent_event":
      // The child kernel emits model and tool events the phase never models
      // directly; the frame's own arrival is the signal that the parent is
      // blocked on a delegation, which is the one phase fact it carries.
      return { type: "subagent_event", parentCallId: event.parent_call_id };
    case "plan_step_started":
      return { type: "plan_step_started" };
    case "finalization_started":
      return { type: "finalization_started" };
    case "execution_degraded":
      return { type: "execution_degraded", summary: event.record.safe_summary };
    default:
      return null;
  }
}

/** Stable text for a phase, so repeat events do not change what is announced. */
export function activityPhaseKey(phase: ActivityPhase): string {
  switch (phase.kind) {
    case "waiting-approval":
      return `waiting-approval:${phase.name}`;
    case "tool":
      return `tool:${phase.name}`;
    case "waiting-for-subagents":
      return `waiting-for-subagents:${phase.count}`;
    case "compacting":
      return `compacting:${phase.degraded}`;
    case "degraded":
      return `degraded:${phase.summary}`;
    default:
      return phase.kind;
  }
}

export type PendingInteraction = { key: string } & (
  | { kind: "plan"; gate: NonNullable<WorkbenchState["pendingPlanApproval"]> }
  | { kind: "tool"; tool: ToolCallView; parentCallId?: string }
  | { kind: "input"; input: TranscriptInputView }
);

/** Only the active run owns decisions. Retained and inherited panes are read-only. */
export function pendingInteractions(state: WorkbenchState): PendingInteraction[] {
  if (!state.busy || !state.activeJobId || !state.activeRunId) return [];
  const pending: PendingInteraction[] = [];
  const entries = new Map(state.timeline.map((entry, index) => [entry.entityId, { entry, index }]));
  const current = (id?: string) => {
    const row = id ? entries.get(id)?.entry : undefined;
    return !row || (!row.inherited && row.runId === state.activeRunId);
  };
  const gate = state.pendingPlanApproval;
  if (gate) pending.push({ key: "plan:" + gate.approvalId, kind: "plan", gate });
  for (const tool of state.tools) {
    if (tool.status !== "waiting" || !tool.pendingApproval || !current(tool.timelineId)) continue;
    const parent = state.subagents.find((child) => child.tools.some((call) => call.id === tool.id));
    pending.push({ kind: "tool", key: "tool:" + tool.id, tool, parentCallId: parent?.parentCallId });
  }
  for (const input of state.transcriptInputs) {
    if (input.status === "waiting" && current(input.timelineId) && state.pendingInputs.some((item) => item.input_id === input.id)) {
      pending.push({ kind: "input", key: "input:" + input.id, input });
    }
  }
  if (pending.length > 1) {
    const position = (item: PendingInteraction) => {
      if (item.kind === "plan") return -1;
      const id = item.kind === "input" ? item.input.timelineId : item.tool.timelineId;
      return id ? entries.get(id)?.index ?? Infinity : Infinity;
    };
    pending.sort((a, b) => position(a) - position(b));
  }
  return pending;
}

export function interactionPhase(request: PendingInteraction): ActivityPhase {
  switch (request.kind) {
    case "plan": return { kind: "waiting-plan" };
    case "tool": return { kind: "waiting-approval", name: request.tool.name };
    case "input": return { kind: "waiting-input" };
  }
}
