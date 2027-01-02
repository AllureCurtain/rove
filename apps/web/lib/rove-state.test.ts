import { describe, expect, it } from "vitest";

import {
  createWorkbenchState,
  selectSubagentForCall,
  selectTranscriptTimeline,
  workbenchReducer,
} from "./rove-state";
import type { FinalizationRecord, PlanRevision, StreamEvent } from "./rove-types";

const emptyBudgetSnapshot = {
  plan_steps: 0,
  step_attempts: 0,
  model_turns: 0,
  tool_calls: 0,
  plan_revisions: 0,
  model_repairs: 0,
  planner_turns: 0,
  evaluator_turns: 0,
  replanner_turns: 0,
  finalization_turns: 0,
  wall_time_ms: 0,
  total_tokens: 0,
  cost_microunits: 0,
};

function planRevision(overrides: Partial<PlanRevision> = {}): PlanRevision {
  return {
    plan_id: "plan-1",
    revision_id: "revision-0",
    revision: 0,
    created_at: "2026-07-20T00:00:00Z",
    decision_id: "initial-decision",
    remaining_steps: [{ id: "1", title: "Inspect docs", done: false }],
    budget_snapshot: emptyBudgetSnapshot,
    ...overrides,
  };
}

describe("workbenchReducer", () => {
  it("preserves command hook attribution through completion and replay", () => {
    const hook = { parent_call_id: "target-1", phase: "pre_tool" as const };
    const events: StreamEvent[] = [
      { type: "tool_call_started", call_id: "target-1", name: "echo", args: {} },
      { type: "tool_call_started", call_id: "hook-1", name: "run_shell", args: {}, hook },
      { type: "tool_call_completed", call_id: "hook-1", result: { call_id: "hook-1", output: "hook output", mutations: [] } },
      { type: "tool_call_completed", call_id: "target-1", result: { call_id: "target-1", output: "target output", mutations: [] } },
    ];
    const state = events.reduce((state, event) => workbenchReducer(state, { type: "stream_event", event }), createWorkbenchState());
    expect(state.tools.find((tool) => tool.id === "hook-1")).toMatchObject({ hook, output: "hook output", status: "done" });
    expect(state.tools.find((tool) => tool.id === "target-1")).toMatchObject({ output: "target output", status: "done" });
    expect(state.tools.find((tool) => tool.id === "target-1")?.hook).toBeUndefined();
  });

  describe("runtime final output", () => {
    const output = "Goal: inspect\noutcome: success\nEvidence: tool_call:1";
    const record: FinalizationRecord = {
      finalization_id: "final-1", phase: "completed", mode: "deterministic",
      finish_reason: "completed", started_at: "2026-11-09T00:00:00Z", output, outcome: "success",
    };
    function replay(events: StreamEvent[]) {
      return events.reduce((state, event) => workbenchReducer(state, {
        type: "stream_event", event,
      }), createWorkbenchState());
    }
    const start: StreamEvent = { type: "run_started", job_id: "job-1", run_id: "run-1", user_message: "Inspect" };
    const complete: StreamEvent = { type: "run_completed", reason: "final", output };

    it.each(["deterministic", "deterministic_fallback"] as const)("keeps streamed prose and a distinct %s result", (mode) => {
      const final = { ...record, mode };
      const state = replay([start, { type: "llm_chunk", delta: "Model answer" },
        { type: "finalization_completed", record: final }, complete]);
      expect(state.messages.slice(1).map(({ content, status, runtimeFinalization }) =>
        [content, status, runtimeFinalization])).toEqual([
        ["Model answer", "final", undefined], [output, "final", final],
      ]);
      expect(selectTranscriptTimeline(state)[0]?.items).toHaveLength(3);
      const duplicate = workbenchReducer(state, { type: "stream_event", event: complete });
      expect(duplicate.messages).toEqual(state.messages);
      expect(duplicate.timeline).toEqual(state.timeline);
    });

    it.each([
      undefined, { ...record, mode: "direct" as const }, { ...record, mode: "model" as const },
      { ...record, phase: "started" as const }, { ...record, output: "different" },
    ])("leaves ordinary, legacy and unmatched output as prose (%j)", (final) => {
      const state = replay([start, ...(final ? [{ type: "finalization_completed" as const, record: final }] : []), complete]);
      expect(state.messages.at(-1)?.content).toBe(output);
      expect(state.messages.at(-1)?.runtimeFinalization).toBeUndefined();
    });

    it("does not relabel model prose even when it matches the runtime summary", () => {
      const state = replay([start, { type: "llm_message", full: output, usage: { prompt_tokens: 0, completion_tokens: 0, total_tokens: 0 } },
        { type: "finalization_completed", record }, complete]);
      expect(state.messages).toHaveLength(3);
      expect(state.messages[1]?.runtimeFinalization).toBeUndefined();
      expect(state.messages[2]?.runtimeFinalization).toEqual(record);
    });

    it("resets pending finalization at the next run and prepared turn", () => {
      const first = replay([start, { type: "finalization_completed", record }, complete]);
      const prepared = workbenchReducer(first, { type: "prepare_turn" });
      expect(prepared.finalization).toBeNull();
      const next = workbenchReducer(first, { type: "stream_event", event: {
        ...start, run_id: "run-2", job_id: "job-2",
      } });
      const completed = workbenchReducer(next, { type: "stream_event", event: complete });
      expect(completed.messages.at(-1)?.runtimeFinalization).toBeUndefined();
      expect(completed.messages[1]?.runtimeFinalization).toEqual(record);
    });
  });

  it("keeps the observed terminal tail across a stale same-run hydration", () => {
    const observed = {
      ...createWorkbenchState(), activeJobId: "job-1", activeRunId: "run-1", eventCount: 6,
      statusText: "Run cancelled", activeRunOrdinal: 2,
      timeline: [{ id: "tail", kind: "message" as const, entityId: "answer", runId: "run-1", runOrdinal: 2, eventSeq: 6, inherited: false, sourceSessionId: null }],
      tools: [{ id: "call", name: "shell", status: "running" as const, details: "running" }],
      subagents: [{ parentCallId: "child", status: "running" as const, messages: [], tools: [], eventCount: 1 }],
      messages: [{ id: "answer", role: "assistant" as const, content: "Already received", status: "final" as const, aborted: true }],
    };
    const stale = { ...createWorkbenchState(), activeJobId: "job-1", activeRunId: "run-1", eventCount: 3 };
    const kept = workbenchReducer(observed, { type: "hydrate", state: stale, preserveObservedTerminal: true });
    expect(kept.messages).toEqual(observed.messages);
    expect(kept.busy).toBe(false);
    expect(kept.tools[0]?.status).toBe("error");
    expect(kept.subagents[0]?.status).toBe("error");
    const older = {
      ...stale, activeRunId: "older-run", activeRunOrdinal: 1,
      messages: [{ id: "older", role: "user" as const, content: "Older question", status: "final" as const }],
      timeline: [{ id: "older", kind: "message" as const, entityId: "older", runId: "older-run", runOrdinal: 1, eventSeq: 1, inherited: false, sourceSessionId: null }],
    };
    for (const incoming of [older, { ...older, activeRunId: "run-1", activeRunOrdinal: 2 }, createWorkbenchState()]) {
      const merged = workbenchReducer(observed, { type: "hydrate", state: incoming, preserveObservedTerminal: true });
      expect(merged.messages).toContainEqual(observed.messages[0]);
      if (incoming.timeline.length) {
        expect(selectTranscriptTimeline(merged).map((group) => group.runId)).toEqual(["older-run", "run-1"]);
        expect(merged.messages).toContainEqual(older.messages[0]);
      }
    }
    expect(workbenchReducer(observed, { type: "hydrate", state: stale })).toBe(stale);
    const successor = { ...stale, activeRunId: "run-2", activeRunOrdinal: 3, resumedFromRunId: "run-1", busy: true };
    expect(workbenchReducer(observed, { type: "hydrate", state: successor, preserveObservedTerminal: true })).toBe(successor);
    const caughtUp = { ...stale, eventCount: 7 };
    expect(workbenchReducer(observed, { type: "hydrate", state: caughtUp, preserveObservedTerminal: true })).toBe(caughtUp);
  });

  /**
   * One `prompt_built` frame as the job stream really delivers it.
   *
   * The wire record is flat and unvalidated — `api/run-controller.ts` casts the
   * parsed frame to `StreamEvent` instead of checking it — so the flat pruning
   * keys have to be written as a plain record and cast here too. The declared
   * `metadata` type is the decoded shape a consumer reads, which is exactly what
   * this reducer now has to produce from the frame.
   */
  function wirePromptBuilt(metadata: Record<string, unknown>): StreamEvent {
    return { type: "prompt_built", metadata } as unknown as StreamEvent;
  }

  it("decodes a live prompt_built frame into the facts the restored path produces", () => {
    // The runtime skips every pruning member that is zero or empty
    // (`prompt_metadata.rs`), so this frame is a probe that dropped older
    // messages and elided no tool payload. Storing the frame verbatim used to
    // leave the message without a `pruning` member at all, and the panel's facts
    // only appeared after the transcript had been re-fetched.
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: wirePromptBuilt({
        prompt_hash: "sha256:prompt",
        stable_prefix_hash: "sha256:prefix",
        workspace_fingerprint: "sha256:workspace",
        tool_signature: "sha256:tools",
        token_estimate: 40_000,
        included_history_messages: 6,
        dropped_history_messages: 4,
        pruned_omitted_messages: 12,
        pruned_omitted_bytes: 44_000,
        pruning_policy: "rove.pruning.v1",
      }),
    });

    expect(state.promptBuild).toEqual({
      prompt_hash: "sha256:prompt",
      stable_prefix_hash: "sha256:prefix",
      workspace_fingerprint: "sha256:workspace",
      tool_signature: "sha256:tools",
      token_estimate: 40_000,
      included_history_messages: 6,
      dropped_history_messages: 4,
      pruning: {
        pruned_tool_results: 0,
        pruned_payload_bytes: 0,
        pruned_excerpt_bytes: 0,
        pruned_omitted_messages: 12,
        pruned_omitted_bytes: 44_000,
        pruned_payload_digests: [],
        pruning_policy: "rove.pruning.v1",
      },
    });
  });

  it("keeps the moment and says why a prompt_built event is not decodable", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: wirePromptBuilt({
        prompt_hash: "",
        stable_prefix_hash: "sha256:prefix",
        workspace_fingerprint: "sha256:workspace",
        tool_signature: "sha256:tools",
        token_estimate: 40_000,
        included_history_messages: 6,
        dropped_history_messages: 4,
      }),
    });

    // Half a build would render as "undefined tokens" in the trace and the
    // evidence panel, so no build description is recorded. The moment itself is
    // not erased: the frame is counted and the trace says why it has no identity,
    // which is what makes a build with no panel entry explicable rather than
    // invisible.
    expect(state.promptBuild).toBeNull();
    expect(state.eventCount).toBe(1);
    expect(state.lastSignal).toBe("Prompt Built");
    expect(
      state.trace.some(
        (entry) =>
          entry.label === "prompt_built" &&
          entry.detail.includes("not in a shape"),
      ),
    ).toBe(true);
  });

  it("does not label the next message with the build an unusable frame replaced", () => {
    // A run emits one `prompt_built` per model turn and `llm_message` stamps
    // whatever the reducer holds onto the message it finalizes. Keeping the earlier
    // build across an undecodable frame would label the next message with an
    // identity a different turn produced — and the trace row for the unusable frame
    // says "no prompt identity recorded" while the evidence panel showed one.
    const started = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "run_started",
        job_id: "job-1",
        run_id: "run-1",
        user_message: "hello",
      },
    });
    const firstBuild = workbenchReducer(started, {
      type: "stream_event",
      event: wirePromptBuilt({
        prompt_hash: "sha256:first",
        stable_prefix_hash: "sha256:prefix",
        workspace_fingerprint: "sha256:workspace",
        tool_signature: "sha256:tools",
        token_estimate: 40_000,
        included_history_messages: 6,
        dropped_history_messages: 4,
      }),
    });
    expect(firstBuild.promptBuild?.prompt_hash).toBe("sha256:first");

    const replaced = workbenchReducer(firstBuild, {
      type: "stream_event",
      event: wirePromptBuilt({
        prompt_hash: "",
        stable_prefix_hash: "sha256:prefix",
        workspace_fingerprint: "sha256:workspace",
        tool_signature: "sha256:tools",
        token_estimate: 41_000,
        included_history_messages: 7,
        dropped_history_messages: 3,
      }),
    });
    expect(replaced.promptBuild).toBeNull();

    const state = workbenchReducer(replaced, {
      type: "stream_event",
      event: {
        type: "llm_message",
        full: "answered",
        usage: { prompt_tokens: 10, completion_tokens: 4, total_tokens: 14 },
      },
    });

    const message = state.messages.at(-1);
    expect(message?.role).toBe("assistant");
    expect(message?.promptBuild).toBeUndefined();
    // The moment itself is still in the trace, with the reason it has no identity.
    expect(
      state.trace.filter((entry) => entry.label === "prompt_built").map((entry) => entry.detail),
    ).toEqual([
      "metadata not in a shape this shell can describe; no prompt identity recorded",
      expect.stringContaining("sha256:first"),
    ]);
  });

  it("stamps the live pruning facts on the message the panel reads", () => {
    // The panel does not read `state.promptBuild`; it reads the message the build
    // belongs to (`chat/prompt-pruning.ts`). A decode that only filled the
    // reducer's own field would still leave the panel empty, so this pins the
    // message.
    const started = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "run_started",
        job_id: "job-1",
        run_id: "run-1",
        user_message: "hello",
      },
    });
    const built = workbenchReducer(started, {
      type: "stream_event",
      event: wirePromptBuilt({
        prompt_hash: "sha256:prompt",
        stable_prefix_hash: "sha256:prefix",
        workspace_fingerprint: "sha256:workspace",
        tool_signature: "sha256:tools",
        token_estimate: 40_000,
        included_history_messages: 6,
        dropped_history_messages: 4,
        pruned_tool_results: 2,
        pruned_payload_bytes: 4_096,
        pruned_payload_digests: ["sha256:one", "sha256:two"],
        pruning_policy: "rove.pruning.v1",
      }),
    });
    const state = workbenchReducer(built, {
      type: "stream_event",
      event: {
        type: "llm_message",
        full: "answered",
        usage: { prompt_tokens: 10, completion_tokens: 4, total_tokens: 14 },
      },
    });

    const message = state.messages.at(-1);
    expect(message?.role).toBe("assistant");
    expect(message?.promptBuild?.pruning).toEqual({
      pruned_tool_results: 2,
      pruned_payload_bytes: 4_096,
      pruned_excerpt_bytes: 0,
      pruned_omitted_messages: 0,
      pruned_omitted_bytes: 0,
      pruned_payload_digests: ["sha256:one", "sha256:two"],
      pruning_policy: "rove.pruning.v1",
    });
  });

  it("normalizes execution lists omitted from live tool metadata", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_completed",
        call_id: "call-input",
        result: {
          call_id: "call-input",
          output: "main",
          metadata: {
            status: "ok",
            risk_level: "low",
            read_only: true,
            workspace_changed: false,
          },
        },
      },
    });

    expect(state.tools[0]?.metadata).toEqual({
      status: "ok",
      risk_level: "low",
      read_only: true,
      affected_paths: [],
      workspace_changed: false,
      diff_summary: [],
    });
  });

  it("keeps canonical message, approval, input, tool-result, and follow-up order", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    const events: Array<{ seq: number; event: StreamEvent }> = [
      {
        seq: 1,
        event: {
          type: "run_started",
          run_id: "run-1",
          job_id: "job-1",
          user_message: "Inspect the workspace",
        },
      },
      {
        seq: 2,
        event: {
          type: "llm_message",
          full: "I will inspect it.",
          usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
        },
      },
      {
        seq: 3,
        event: {
          type: "tool_call_started",
          call_id: "approval-call",
          name: "write_file",
          args: { path: "notes.txt" },
        },
      },
      {
        seq: 4,
        event: {
          type: "tool_call_approval_needed",
          call_id: "approval-call",
          name: "write_file",
          args: { path: "notes.txt" },
          reason: "Writing a file requires approval",
        },
      },
      {
        seq: 5,
        event: {
          type: "input_needed",
          input_id: "input-1",
          prompt: "Which format should I use?",
        },
      },
      {
        seq: 6,
        event: {
          type: "tool_call_started",
          call_id: "read-call",
          name: "read_file",
          args: { path: "README.md" },
        },
      },
      {
        seq: 7,
        event: {
          type: "tool_call_completed",
          call_id: "read-call",
          result: {
            call_id: "read-call",
            output: "read complete",
            mutations: [],
          },
        },
      },
      {
        seq: 8,
        event: {
          type: "llm_message",
          full: "The read is complete.",
          usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
        },
      },
    ];
    for (const stored of events) {
      state = workbenchReducer(state, { type: "stream_event", ...stored });
    }

    const group = selectTranscriptTimeline(state)[0]!;
    expect(group.runId).toBe("run-1");
    expect(
      group.items.map((item) => {
        switch (item.kind) {
          case "message":
            return `message:${item.message.content}`;
          case "tool":
            return `tool:${item.tool.id}:${item.tool.status}`;
          case "input":
            return `input:${item.input.id}`;
        }
      }),
    ).toEqual([
      "message:Inspect the workspace",
      "message:I will inspect it.",
      "tool:approval-call:waiting",
      "input:input-1",
      "tool:read-call:done",
      "message:The read is complete.",
    ]);
    expect(group.items[2]?.entry.eventSeq).toBe(3);

    const replayed = workbenchReducer(state, {
      type: "stream_event",
      ...events[6]!,
    });
    expect(replayed).toBe(state);
    expect(selectTranscriptTimeline(replayed)[0]?.items).toHaveLength(6);
  });

  it("places distinct run completion output after intervening tool activity", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    const events: Array<{ seq: number; event: StreamEvent }> = [
      {
        seq: 1,
        event: {
          type: "run_started",
          run_id: "run-1",
          job_id: "job-1",
          user_message: "Inspect the workspace",
        },
      },
      {
        seq: 2,
        event: {
          type: "llm_message",
          full: "I will inspect it.",
          usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
        },
      },
      {
        seq: 3,
        event: {
          type: "tool_call_started",
          call_id: "read-call",
          name: "read_file",
          args: { path: "README.md" },
        },
      },
      {
        seq: 4,
        event: {
          type: "tool_call_completed",
          call_id: "read-call",
          result: { call_id: "read-call", output: "read complete", mutations: [] },
        },
      },
      {
        seq: 5,
        event: {
          type: "run_completed",
          reason: "error",
          output: "The run stopped after the read failed.",
        },
      },
    ];
    for (const stored of events) {
      state = workbenchReducer(state, { type: "stream_event", ...stored });
    }

    const group = selectTranscriptTimeline(state)[0]!;
    expect(
      group.items.map((item) => {
        switch (item.kind) {
          case "message":
            return `message:${item.message.content}`;
          case "tool":
            return `tool:${item.tool.id}`;
          case "input":
            return `input:${item.input.id}`;
        }
      }),
    ).toEqual([
      "message:Inspect the workspace",
      "message:I will inspect it.",
      "tool:read-call",
      "message:The run stopped after the read failed.",
    ]);
    expect(group.items.at(-1)?.entry.eventSeq).toBe(5);
    expect(state.messages.map((message) => message.content)).toEqual([
      "Inspect the workspace",
      "I will inspect it.",
      "The run stopped after the read failed.",
    ]);
  });

  it("sorts a recovered earlier sequence into its canonical position without replay duplicates", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 1,
      event: {
        type: "run_started",
        run_id: "run-1",
        job_id: "job-1",
        user_message: "Question",
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "tool_call_started",
        call_id: "call-1",
        name: "read_file",
        args: { path: "README.md" },
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "tool_call_completed",
        call_id: "call-1",
        result: { call_id: "call-1", output: "done", mutations: [] },
      },
    });
    const recovered = workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "llm_message",
        full: "Earlier assistant turn",
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      },
    });

    expect(
      selectTranscriptTimeline(recovered)[0]?.items.map((item) => [
        item.kind,
        item.entry.eventSeq,
      ]),
    ).toEqual([
      ["message", 1],
      ["message", 2],
      ["tool", 3],
    ]);
    const replayed = workbenchReducer(recovered, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "llm_message",
        full: "Earlier assistant turn",
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
      },
    });
    expect(replayed).toBe(recovered);
    expect(selectTranscriptTimeline(replayed)[0]?.items).toHaveLength(3);
  });

  it("hydrates user messages from run_started events and ignores duplicate seq values", () => {
    const runStarted = {
      type: "run_started",
      run_id: "run-1",
      job_id: "job-1",
      user_message: "hello",
    } as const;

    const started = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: runStarted,
    });
    const replayed = workbenchReducer(started, {
      type: "stream_event",
      seq: 1,
      event: runStarted,
    });

    expect(replayed.eventCount).toBe(1);
    expect(replayed.messages).toEqual([
      expect.objectContaining({
        role: "user",
        content: "hello",
        status: "final",
      }),
    ]);
    expect(replayed.trace).toHaveLength(1);
  });

  it("tracks resumed source run identity from create and synced job state", () => {
    const created = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-2",
      resumedFromRunId: "run-1",
    });

    expect(created.activeJobId).toBe("job-1");
    expect(created.activeRunId).toBe("run-2");
    expect(created.resumedFromRunId).toBe("run-1");
    expect(created.lastSignal).toBe("Resumed run");

    const synced = workbenchReducer(created, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-2",
        resumed_from_run_id: "run-1",
        status: "done",
        event_count: 1,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(synced.resumedFromRunId).toBe("run-1");
    expect(synced.busy).toBe(false);
  });

  it("projects the plan-approval gate from stream and snapshot, clearing on resolve", () => {
    const plan = {
      goal: "inspect",
      current_step: 0,
      steps: [
        { id: "1", title: "Check", done: false },
        { id: "2", title: "Edit", done: false },
      ],
    };
    const gated = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "plan_approval_needed",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        revision: 1,
        approval_id: "approval-1",
        plan,
        offered_modes: ["ask", "auto"],
      } as StreamEvent,
    });
    expect(gated.pendingPlanApproval).toEqual({
      approvalId: "approval-1",
      plan,
      offeredModes: ["ask", "auto"],
    });

    // A resolution for a different approval id must not clear the live gate.
    const mismatched = workbenchReducer(gated, {
      type: "stream_event",
      event: {
        type: "plan_approval_resolved",
        approval_id: "approval-other",
        approved_policy: "auto",
      } as StreamEvent,
    });
    expect(mismatched.pendingPlanApproval?.approvalId).toBe("approval-1");

    const resolved = workbenchReducer(gated, {
      type: "stream_event",
      event: {
        type: "plan_approval_resolved",
        approval_id: "approval-1",
        approved_policy: null,
      } as StreamEvent,
    });
    expect(resolved.pendingPlanApproval).toBeNull();

    // The server snapshot is authoritative: it restores a live gate after a
    // reload and clears a stale projection once the gate resolved elsewhere.
    const restored = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 3,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
        pending_plan_approvals: [
          { approval_id: "approval-2", plan, offered_modes: ["ask"] },
        ],
      },
    });
    expect(restored.pendingPlanApproval).toEqual({
      approvalId: "approval-2",
      plan,
      offeredModes: ["ask"],
    });
    const cleared = workbenchReducer(restored, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 4,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });
    expect(cleared.pendingPlanApproval).toBeNull();
  });

  it("projects 3-action plan gates, plan_mode_updated, and non-reject resolutions without error states", () => {
    const draft = {
      goal: "refactor module",
      current_step: 0,
      steps: [{ id: "1", title: "Read module", done: false }],
    };
    const entered = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "plan_mode_updated",
        state: {
          active: true,
          submitted: false,
          draft,
          approved_plan: null,
          approved_policy: null,
          previous_approval_policy: "ask",
          pending_approval_id: null,
          plan_identity: null,
          approval_feedback: null,
        },
      },
    });
    expect(entered.planSession?.active).toBe(true);
    expect(entered.plan).toEqual(draft);
    expect(entered.error).toBeNull();

    const gated = workbenchReducer(entered, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "plan_approval_needed",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        revision: 1,
        approval_id: "approval-3action",
        plan: draft,
        offered_modes: ["ask", "auto", "never"],
        actions: ["approve", "revise", "end_discussion"],
      },
    });
    expect(gated.pendingPlanApproval).toEqual({
      approvalId: "approval-3action",
      plan: draft,
      offeredModes: ["ask", "auto", "never"],
      actions: ["approve", "revise", "end_discussion"],
    });

    const revised = workbenchReducer(gated, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "plan_approval_resolved",
        approval_id: "approval-3action",
        action: "revise",
        approved_policy: null,
        feedback: { feedback: "add rollback step", step_comments: [] },
      },
    });
    expect(revised.pendingPlanApproval).toBeNull();
    expect(revised.error).toBeNull();
    expect(revised.trace[0]?.detail).toContain("revision requested");
    expect(revised.trace[0]?.detail).not.toContain("rejected");

    const ended = workbenchReducer(gated, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "plan_approval_resolved",
        approval_id: "approval-3action",
        action: "end_discussion",
        approved_policy: null,
        feedback: null,
      },
    });
    expect(ended.pendingPlanApproval).toBeNull();
    expect(ended.error).toBeNull();
    expect(ended.trace[0]?.detail).toBe("discussion ended");

    const snapshotRestored = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 2,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
        pending_plan_approvals: [
          {
            approval_id: "approval-3action",
            plan: draft,
            offered_modes: ["ask", "auto"],
            actions: ["approve", "revise", "end_discussion"],
          },
        ],
      },
    });
    expect(snapshotRestored.pendingPlanApproval?.actions).toEqual([
      "approve",
      "revise",
      "end_discussion",
    ]);

    const prepared = workbenchReducer(entered, { type: "prepare_turn" });
    expect(prepared.planSession).toBeNull();
    expect(workbenchReducer(entered, { type: "reset" }).planSession).toBeNull();
  });

  it("clears resumed source identity on reset and fresh jobs", () => {
    const resumed = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-2",
      resumedFromRunId: "run-1",
    });

    const fresh = workbenchReducer(resumed, {
      type: "job_created",
      jobId: "job-2",
      runId: "run-3",
    });

    expect(fresh.resumedFromRunId).toBeNull();
    expect(workbenchReducer(resumed, { type: "reset" }).resumedFromRunId).toBeNull();
  });

  it("does not append duplicate message, tool, trace, input, or plan state on replay", () => {
    const withChunk = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 2,
      event: { type: "llm_chunk", delta: "Hi" },
    });
    const duplicateChunk = workbenchReducer(withChunk, {
      type: "stream_event",
      seq: 2,
      event: { type: "llm_chunk", delta: "Hi" },
    });
    expect(duplicateChunk.messages).toHaveLength(1);
    expect(duplicateChunk.messages[0].content).toBe("Hi");

    const withTool = workbenchReducer(duplicateChunk, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "tool_call_started",
        call_id: "call-1",
        name: "echo",
        args: { text: "hello" },
      },
    });
    const duplicateTool = workbenchReducer(withTool, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "tool_call_started",
        call_id: "call-1",
        name: "echo",
        args: { text: "hello" },
      },
    });
    expect(duplicateTool.tools).toHaveLength(1);
    expect(duplicateTool.trace).toHaveLength(1);

    const withPlan = workbenchReducer(duplicateTool, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "plan_created",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        revision: 1,
        plan: {
          goal: "test",
          current_step: 0,
          steps: [{ id: "1", title: "Check", done: false }],
        },
      },
    });
    const duplicatePlan = workbenchReducer(withPlan, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "plan_created",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        revision: 1,
        plan: {
          goal: "test",
          current_step: 0,
          steps: [{ id: "1", title: "Check", done: false }],
        },
      },
    });
    expect(duplicatePlan.plan?.steps).toHaveLength(1);
    expect(duplicatePlan.trace).toHaveLength(2);

    const withInput = workbenchReducer(duplicatePlan, {
      type: "stream_event",
      seq: 5,
      event: {
        type: "input_needed",
        input_id: "input-1",
        prompt: "Which branch?",
      },
    });
    const duplicateInput = workbenchReducer(withInput, {
      type: "stream_event",
      seq: 5,
      event: {
        type: "input_needed",
        input_id: "input-1",
        prompt: "Which branch?",
      },
    });
    expect(duplicateInput.pendingInputs).toHaveLength(1);
    expect(duplicateInput.trace).toHaveLength(3);
  });

  it("projects and deduplicates plan decisions and immutable revisions", () => {
    const firstPlan = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "plan_created",
        plan: {
          goal: "fix docs",
          current_step: 0,
          steps: [{ id: "1", title: "Inspect docs", done: false }],
        },
        plan_id: "plan-1",
        plan_revision_id: "revision-0",
        revision: 0,
        plan_revision: planRevision(),
      },
    });

    const decided = workbenchReducer(firstPlan, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "plan_decision",
        record: {
          trigger_step_record_id: "record-1",
          decided_at: "2026-07-20T00:00:01Z",
          decision: {
            decision_id: "decision-1",
            kind: "replace_remaining",
            safe_reason_codes: ["recoverable_step_failure"],
            safe_summary: "Replace the failed remaining work.",
            remaining_work_requirements: ["Use a safe alternative."],
          },
        },
      },
    });
    const replayedDecision = workbenchReducer(decided, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "plan_decision",
        record: decided.planDecisions[0],
      },
    });
    const childRevision = planRevision({
      revision_id: "revision-1",
      parent_revision_id: "revision-0",
      revision: 1,
      created_at: "2026-07-20T00:00:02Z",
      trigger_step_record_id: "record-1",
      decision_id: "decision-1",
      remaining_steps: [{ id: "2", title: "Inspect docs without a tool", done: false }],
    });
    const replanned = workbenchReducer(replayedDecision, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "plan_revised",
        plan: {
          goal: "fix docs",
          current_step: 0,
          steps: [{ id: "2", title: "Inspect docs without a tool", done: false }],
        },
        revision: childRevision,
      },
    });
    const replayedRevision = workbenchReducer(replanned, {
      type: "stream_event",
      seq: 5,
      event: {
        type: "plan_revised",
        plan: replanned.plan!,
        revision: childRevision,
      },
    });

    expect(replayedRevision.plan?.steps).toEqual([
      { id: "2", title: "Inspect docs without a tool", done: false },
    ]);
    expect(replayedRevision.plan?.current_step).toBe(0);
    expect(replayedRevision.planDecisions).toHaveLength(1);
    expect(replayedRevision.planRevisions.map((revision) => revision.revision)).toEqual([0, 1]);
    expect(
      replayedRevision.trace.filter((entry) => entry.label === "plan_decision"),
    ).toHaveLength(1);
    expect(
      replayedRevision.trace.filter((entry) => entry.label === "plan_revised"),
    ).toHaveLength(1);
  });

  it("projects step_result records without duplicating the visible trace", () => {
    const event: StreamEvent = {
      type: "step_result",
      record: {
        record_id: "record-1",
        plan_id: "plan-1",
        plan_revision_id: "revision-1",
        step_id: "1",
        attempt: 1,
        status: "succeeded",
        started_at: "2026-07-20T00:00:00Z",
        finished_at: "2026-07-20T00:00:01Z",
        summary: "inspection complete",
        completion_basis: "model_conclusion",
        model_turns_used: 1,
        tool_calls_used: 0,
        token_usage: {
          prompt_tokens: 1,
          completion_tokens: 1,
          total_tokens: 2,
        },
      },
    };
    const recorded = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event,
    });
    const replayedWithNewSequence = workbenchReducer(recorded, {
      type: "stream_event",
      seq: 2,
      event,
    });

    expect(replayedWithNewSequence.stepRecords).toEqual([event.record]);
    // First delivery projects one visible step_result row; replay must not
    // duplicate either the structured record or the trace entry.
    expect(replayedWithNewSequence.trace).toHaveLength(1);
    expect(replayedWithNewSequence.trace[0]?.label).toBe("step_result");
  });

  it("hydrates recoverable UI state from sequenced job state events", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 6,
        events: [
          {
            seq: 1,
            event: {
              type: "run_started",
              job_id: "job-1",
              run_id: "run-1",
              user_message: "summarize",
            },
          },
          {
            seq: 2,
            event: {
              type: "llm_message",
              full: "summary",
              usage: {
                prompt_tokens: 1,
                completion_tokens: 1,
                total_tokens: 2,
              },
            },
          },
          {
            seq: 3,
            event: {
              type: "plan_created",
              plan_id: "plan-1",
              plan_revision_id: "rev-1",
              revision: 1,
              plan: {
                goal: "summarize",
                current_step: 0,
                steps: [{ id: "1", title: "Read", done: false }],
              },
            },
          },
          {
            seq: 4,
            event: {
              type: "tool_call_started",
              call_id: "call-1",
              name: "echo",
              args: { text: "ok" },
            },
          },
          {
            seq: 5,
            event: {
              type: "tool_call_completed",
              call_id: "call-1",
              result: {
                call_id: "call-1",
                output: "ok",
              },
            },
          },
          {
            seq: 6,
            event: {
              type: "input_needed",
              input_id: "input-1",
              prompt: "Continue?",
            },
          },
        ],
        pending_approvals: [
          {
            call_id: "call-2",
            name: "write_file",
            args: { path: "notes.md" },
            reason: "destructive tool requires explicit approval",
          },
        ],
        pending_inputs: [
          {
            input_id: "input-1",
            prompt: "Continue?",
          },
        ],
      },
    });

    expect(state.activeJobId).toBe("job-1");
    expect(state.activeRunId).toBe("run-1");
    expect(state.eventCount).toBe(6);
    expect(state.messages.map((message) => message.content)).toEqual([
      "summarize",
      "summary",
    ]);
    expect(state.plan?.goal).toBe("summarize");
    expect(state.tools).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: "call-1", status: "done", details: "ok" }),
        expect.objectContaining({ id: "call-2", status: "waiting" }),
      ]),
    );
    expect(state.pendingInputs).toEqual([
      {
        input_id: "input-1",
        prompt: "Continue?",
      },
    ]);
    expect(state.trace.length).toBeGreaterThanOrEqual(4);
  });

  it("does not let a stale job snapshot overwrite newer stream events", () => {
    const created = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    const completed = workbenchReducer(created, {
      type: "stream_event",
      seq: 12,
      event: {
        type: "run_completed",
        reason: "final",
        output: "main",
      },
    });

    const synced = workbenchReducer(completed, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 9,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(synced).toBe(completed);
    expect(synced.eventCount).toBe(12);
    expect(synced.busy).toBe(false);
    expect(synced.statusText).toBe("Run completed: final");
    expect(synced.lastSignal).toBe("Run completed");
  });

  it("accepts a lower event count when the same job advances to a new run", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 12,
      event: { type: "run_completed", reason: "final", output: "first done" },
    });
    state = workbenchReducer(state, {
      type: "prepare_job_attachment",
      jobId: "job-1",
      runId: "run-2",
    });

    expect(state.activeRunId).toBe("run-2");
    expect(state.eventCount).toBe(0);

    state = workbenchReducer(state, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-2",
        resumed_from_run_id: "run-1",
        status: "running",
        event_count: 3,
        events: [
          {
            seq: 1,
            event: {
              type: "run_started",
              job_id: "job-1",
              run_id: "run-2",
              user_message: "write the note",
            },
          },
          {
            seq: 2,
            event: {
              type: "tool_call_started",
              call_id: "call-2",
              name: "write_file",
              args: { path: "notes.md" },
            },
          },
          {
            seq: 3,
            event: {
              type: "tool_call_approval_needed",
              call_id: "call-2",
              name: "write_file",
              args: { path: "notes.md" },
              reason: "destructive tool requires explicit approval",
            },
          },
        ],
        pending_approvals: [
          {
            call_id: "call-2",
            name: "write_file",
            args: { path: "notes.md" },
            reason: "destructive tool requires explicit approval",
          },
        ],
        pending_inputs: [],
      },
    });

    expect(state.activeJobId).toBe("job-1");
    expect(state.activeRunId).toBe("run-2");
    expect(state.resumedFromRunId).toBe("run-1");
    expect(state.eventCount).toBe(3);
    expect(state.tools).toEqual([
      expect.objectContaining({
        id: "call-2",
        name: "write_file",
        status: "waiting",
      }),
    ]);
  });

  it("preserves state when syncing prompt-built events from job history", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "done",
        event_count: 3,
        events: [
          {
            seq: 1,
            event: {
              type: "run_started",
              job_id: "job-1",
              run_id: "run-1",
              user_message: "hello",
            },
          },
          {
            seq: 2,
            event: {
              type: "prompt_built",
              metadata: {
                prompt_hash: "sha256:prompt",
                stable_prefix_hash: "sha256:prefix",
                workspace_fingerprint: "sha256:workspace",
                tool_signature: "sha256:tools",
                token_estimate: 42,
                included_history_messages: 1,
                dropped_history_messages: 0,
                prompt_cache_key: "sha256:cache",
              },
            },
          },
          {
            seq: 3,
            event: {
              type: "run_completed",
              reason: "final",
              output: "done",
            },
          },
        ],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(state.activeJobId).toBe("job-1");
    expect(state.statusText).toBe("Run completed");
    expect(state.seenEventSeqs).toEqual([1, 2, 3]);
    expect(state.trace.map((entry) => entry.label)).toContain("prompt_built");
  });

  it("decodes the pruning facts a replayed job-state history carries", () => {
    // A reattach replays the job's stored events through the same reducer instead
    // of the live stream, so the replay path has to reach the same decoded shape —
    // otherwise a turn that pruned looks pruned while it is live and unpruned
    // after a reload. The stored event is the flat wire record, as persisted.
    const state = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "done",
        event_count: 4,
        events: [
          {
            seq: 1,
            event: {
              type: "run_started",
              job_id: "job-1",
              run_id: "run-1",
              user_message: "hello",
            },
          },
          {
            seq: 2,
            event: wirePromptBuilt({
              prompt_hash: "sha256:prompt",
              stable_prefix_hash: "sha256:prefix",
              workspace_fingerprint: "sha256:workspace",
              tool_signature: "sha256:tools",
              token_estimate: 42,
              included_history_messages: 1,
              dropped_history_messages: 0,
              pruned_omitted_messages: 3,
              pruned_omitted_bytes: 1_200,
              pruning_policy: "rove.pruning.v1",
            }),
          },
          {
            seq: 3,
            event: {
              type: "llm_message",
              full: "replayed answer",
              usage: { prompt_tokens: 8, completion_tokens: 3, total_tokens: 11 },
            },
          },
          {
            seq: 4,
            event: {
              type: "run_completed",
              reason: "final",
              output: "replayed answer",
            },
          },
        ],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(state.promptBuild?.pruning).toEqual({
      pruned_tool_results: 0,
      pruned_payload_bytes: 0,
      pruned_excerpt_bytes: 0,
      pruned_omitted_messages: 3,
      pruned_omitted_bytes: 1_200,
      pruned_payload_digests: [],
      pruning_policy: "rove.pruning.v1",
    });
    const message = state.messages.find((entry) => entry.role === "assistant");
    expect(message?.promptBuild?.pruning?.pruned_omitted_messages).toBe(3);
  });

  it("renders every runtime stream event variant into recoverable UI state", () => {
    const events: StreamEvent[] = [
      {
        type: "run_started",
        job_id: "job-1",
        run_id: "run-1",
        user_message: "summarize",
      },
      {
        type: "model_status",
        status: "thinking",
        message: "Model is thinking",
      },
      {
        type: "provider_retry",
        attempt: 2,
        max_attempts: 4,
        delay_ms: 2_000,
        reason: "transient:request_failed",
        phase: "model_call",
      },
      { type: "llm_chunk", delta: "sum" },
      {
        type: "llm_message",
        full: "summary",
        usage: {
          prompt_tokens: 1,
          completion_tokens: 1,
          total_tokens: 2,
        },
        tool_calls: [
          {
            id: "toolu-1",
            name: "echo",
            args: { text: "ok" },
          },
        ],
      },
      {
        type: "tool_call_started",
        call_id: "call-1",
        tool_use_id: "toolu-1",
        name: "echo",
        args: { text: "ok" },
      },
      {
        type: "tool_call_approval_needed",
        call_id: "call-2",
        name: "write_file",
        args: { path: "notes.md" },
        reason: "destructive tool requires explicit approval",
      },
      {
        type: "tool_call_completed",
        call_id: "call-1",
        result: {
          call_id: "call-1",
          output: "ok",
          mutations: [
            {
              path: "notes.md",
              operation: "create",
              diff: "+ok",
            },
          ],
        },
      },
      {
        type: "tool_call_failed",
        call_id: "call-2",
        error: {
          code: "execution_failed",
          reason: "user rejected",
        },
      },
      {
        type: "input_needed",
        input_id: "input-1",
        prompt: "Continue?",
      },
      {
        type: "plan_created",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        revision: 1,
        plan: {
          goal: "summarize",
          current_step: 0,
          steps: [{ id: "1", title: "Read", done: false }],
        },
      },
      {
        type: "plan_step_started",
        plan_id: "plan-1",
        plan_revision_id: "rev-1",
        started_at: "2026-07-26T00:00:00.000Z",
        attempt: 1,
        step_id: "1",
        index: 0,
        step: { id: "1", title: "Read", done: false },
      },
      {
        type: "step_result",
        record: {
          record_id: "record-1",
          plan_id: "plan-1",
          plan_revision_id: "revision-0",
          step_id: "1",
          attempt: 1,
          status: "succeeded",
          started_at: "2026-07-20T00:00:00Z",
          finished_at: "2026-07-20T00:00:01Z",
          summary: "Read",
          completion_basis: "model_conclusion",
          model_turns_used: 1,
          tool_calls_used: 0,
          token_usage: {
            prompt_tokens: 1,
            completion_tokens: 1,
            total_tokens: 2,
          },
        },
      },
      {
        type: "prompt_compacted",
        summary: "Earlier context summarized",
        state: {
          mode: "model_generated",
          auto_triggered: true,
          degraded: false,
          consecutive_failures: 0,
          circuit_open: false,
          model: "fake",
          prompt_version: "rove.compaction.v1",
          source_message_count: 4,
        },
      },
      {
        type: "run_completed",
        reason: "final",
        output: "done",
      },
    ];

    const state = events.reduce(
      (current, event, index) =>
        workbenchReducer(current, {
          type: "stream_event",
          seq: index + 1,
          event,
        }),
      createWorkbenchState(),
    );

    expect(state.activeJobId).toBe("job-1");
    expect(state.activeRunId).toBe("run-1");
    expect(state.busy).toBe(false);
    expect(state.statusText).toBe("Run completed: final");
    expect(state.messages.map((message) => message.content)).toEqual([
      "summarize",
      "summary",
      "done",
    ]);
    expect(state.tools).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: "call-1", status: "done" }),
        expect.objectContaining({ id: "call-2", status: "error" }),
      ]),
    );
    expect(state.pendingInputs).toEqual([]);
    expect(state.transcriptInputs).toEqual([
      expect.objectContaining({
        id: "input-1",
        prompt: "Continue?",
        status: "closed",
      }),
    ]);
    expect(state.plan?.current_step).toBe(1);
    expect(state.trace.map((entry) => entry.label)).toEqual(
      expect.arrayContaining([
        "run_started",
        "model_status",
        "provider_retry",
        "tool_call_started",
        "tool_call_approval_needed",
        "tool_call_completed",
        "tool_call_failed",
        "input_needed",
        "plan_created",
        "plan_step_started",
        "step_result",
        "prompt_compacted",
        "run_completed",
      ]),
    );
  });

  it("narrates a runtime retry notice as the fact it was given", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "provider_retry",
        attempt: 2,
        max_attempts: 4,
        delay_ms: 2_000,
        reason: "transient:request_failed",
        phase: "model_call",
      },
    });

    expect(state.statusText).toBe(
      "Retrying model call (attempt 2/4) in 2.0s: transient:request failed.",
    );
    expect(state.trace.map((entry) => entry.label)).toContain(
      "provider_retry",
    );
  });

  it("marks an approved waiting tool as running and clears the pending approval", () => {
    const withWaitingTool = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_approval_needed",
        call_id: "call-1",
        name: "write_file",
        args: { path: "foo.txt" },
        reason: "destructive tool requires explicit approval",
      },
    });

    const approved = workbenchReducer(withWaitingTool, {
      type: "approval_decision",
      callId: "call-1",
      decision: "approve",
    });

    expect(approved.tools[0]).toMatchObject({
      id: "call-1",
      status: "running",
    });
    expect(approved.tools[0].pendingApproval).toBeUndefined();
  });

  it("marks a rejected waiting tool as errored and clears the pending approval", () => {
    const withWaitingTool = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_approval_needed",
        call_id: "call-1",
        name: "write_file",
        args: { path: "foo.txt" },
        reason: "destructive tool requires explicit approval",
      },
    });

    const rejected = workbenchReducer(withWaitingTool, {
      type: "approval_decision",
      callId: "call-1",
      decision: "reject",
    });

    expect(rejected.tools[0]).toMatchObject({
      id: "call-1",
      status: "error",
      details: "Rejected by user",
    });
    expect(rejected.tools[0].pendingApproval).toBeUndefined();
  });

  it("preserves pending approval details on approval-needed events", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_approval_needed",
        call_id: "call-2",
        name: "run_shell",
        args: { command: "rm -rf /tmp/test" },
        reason: "destructive tool requires explicit approval",
      },
    });

    expect(state.tools[0]).toMatchObject({
      id: "call-2",
      status: "waiting",
      pendingApproval: {
        call_id: "call-2",
        name: "run_shell",
        reason: "destructive tool requires explicit approval",
      },
    });
  });

  it("renders model status events in status text and trace", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "model_status",
        status: "thinking",
        message: "Model is thinking",
      },
    });

    expect(state.statusText).toBe("Model is thinking");
    expect(state.trace[0]).toMatchObject({
      label: "model_status",
      detail: "Model is thinking",
    });
  });

  it("shows the runtime's own message while it recovers a silent turn", () => {
    // R2a: the runtime owns the nudge text and the shell narrates exactly what
    // it was given, so no shell-side copy is needed for this status.
    const nudge =
      "Your previous turn produced no visible response. Continue: either finish the task or summarize the progress you have so far.";
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "model_status",
        status: "recovering_silent_turn",
        message: nudge,
      },
    });

    expect(state.statusText).toBe(nudge);
    expect(state.trace[0]).toMatchObject({
      label: "model_status",
      detail: nudge,
    });
  });

  it("projects MCP degradation and capability refresh into the canonical trace", () => {
    const degraded = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "mcp_server_degraded",
        server_config_id: "monitoring",
        required: false,
        failure_code: "mcp_catalog_refresh_failed",
      },
    });
    const refreshed = workbenchReducer(degraded, {
      type: "stream_event",
      event: {
        type: "mcp_capabilities_refreshed",
        server_config_id: "monitoring",
        snapshot_id: "sha256:catalog-v2",
        added: ["mcp__monitoring__new"],
        removed: ["mcp__monitoring__retired"],
        changed: ["mcp__monitoring__query"],
      },
    });

    expect(refreshed.trace.slice(0, 2)).toMatchObject([
      {
        label: "mcp_capabilities_refreshed",
        detail: "monitoring: +1 -1 ~1",
      },
      {
        label: "mcp_server_degraded",
        detail: "monitoring: mcp_catalog_refresh_failed",
      },
    ]);
  });

  it("adds pending input on input_needed event", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "input_needed",
        input_id: "input-1",
        prompt: "What is your name?",
      },
    });

    expect(state.pendingInputs).toHaveLength(1);
    expect(state.pendingInputs[0]).toEqual({
      input_id: "input-1",
      prompt: "What is your name?",
    });
    expect(state.trace[0].label).toBe("input_needed");
  });

  it("removes pending input on input_submitted action", () => {
    const withInput = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "input_needed",
        input_id: "input-1",
        prompt: "What is your name?",
      },
    });

    const submitted = workbenchReducer(withInput, {
      type: "input_submitted",
      inputId: "input-1",
    });

    expect(submitted.pendingInputs).toHaveLength(0);
    expect(submitted.transcriptInputs[0]).toMatchObject({
      id: "input-1",
      status: "submitted",
    });
    expect(selectTranscriptTimeline(submitted)[0]?.items[0]).toMatchObject({
      kind: "input",
      input: { id: "input-1", status: "submitted" },
    });
  });

  it("syncs pending interactions from a job state response", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 7,
        events: [],
        pending_approvals: [
          {
            call_id: "call-1",
            name: "write_file",
            args: { path: "notes.md" },
            reason: "destructive tool requires explicit approval",
          },
        ],
        pending_inputs: [
          {
            input_id: "input-1",
            prompt: "Which branch should I use?",
          },
        ],
      },
    });

    expect(state.activeJobId).toBe("job-1");
    expect(state.activeRunId).toBe("run-1");
    expect(state.busy).toBe(true);
    expect(state.eventCount).toBe(7);
    expect(state.pendingInputs).toEqual([
      {
        input_id: "input-1",
        prompt: "Which branch should I use?",
      },
    ]);
    expect(state.tools[0]).toMatchObject({
      id: "call-1",
      name: "write_file",
      status: "waiting",
      pendingApproval: {
        call_id: "call-1",
        reason: "destructive tool requires explicit approval",
      },
    });
  });

  it("keeps a terminal tool outcome when a snapshot drops its pending approval", () => {
    const created = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    const waiting = workbenchReducer(created, {
      type: "stream_event",
      seq: 1,
      event: {
        type: "tool_call_approval_needed",
        call_id: "call-1",
        name: "write_file",
        args: { path: "notes.md" },
        reason: "destructive tool requires explicit approval",
      },
    });
    // The call finishes while the approval object is still attached to it, so
    // the reducer leaves a stale pendingApproval on a terminal tool.
    const completed = workbenchReducer(waiting, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "tool_call_completed",
        call_id: "call-1",
        result: {
          call_id: "call-1",
          output: "wrote notes.md",
          mutations: [{ path: "notes.md", operation: "create", diff: "+hello" }],
        },
      },
    });
    expect(completed.tools[0]).toMatchObject({
      id: "call-1",
      status: "done",
      details: "wrote notes.md",
    });
    expect(completed.tools[0]?.pendingApproval).toBeDefined();

    const synced = workbenchReducer(completed, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 2,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    // The durable outcome is authoritative. A stale pendingApproval must be
    // dropped, and it must never rewrite the finished call back to "running"
    // with a generic "Approval state synced" detail.
    expect(synced.tools[0]).toMatchObject({
      id: "call-1",
      status: "done",
      details: "wrote notes.md",
    });
    expect(synced.tools[0]?.pendingApproval).toBeUndefined();
  });

  it("closes a missing pending input from a running job snapshot", () => {
    const created = workbenchReducer(createWorkbenchState(), {
      type: "job_created",
      jobId: "job-1",
      runId: "run-1",
    });
    const waiting = workbenchReducer(created, {
      type: "stream_event",
      seq: 1,
      event: {
        type: "input_needed",
        input_id: "input-1",
        prompt: "Which branch should I use?",
      },
    });

    const synced = workbenchReducer(waiting, {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "running",
        event_count: 1,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(synced.busy).toBe(true);
    expect(synced.pendingInputs).toEqual([]);
    expect(synced.transcriptInputs).toEqual([
      expect.objectContaining({ id: "input-1", status: "closed" }),
    ]);
    expect(selectTranscriptTimeline(synced)[0]?.items[0]).toMatchObject({
      kind: "input",
      input: { id: "input-1", status: "closed" },
    });
  });

  it("clears pending interactions when a synced job state is terminal", () => {
    const withPending = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_approval_needed",
        call_id: "call-1",
        name: "write_file",
        args: { path: "notes.md" },
        reason: "destructive tool requires explicit approval",
      },
    });

    const cancelled = workbenchReducer(
      {
        ...withPending,
        pendingInputs: [
          {
            input_id: "input-1",
            prompt: "Which branch should I use?",
          },
        ],
      },
      {
        type: "job_state_synced",
        state: {
          job_id: "job-1",
          run_id: "run-1",
          status: "cancelled",
          event_count: 8,
          events: [],
          pending_approvals: [],
          pending_inputs: [],
        },
      },
    );

    expect(cancelled.busy).toBe(false);
    expect(cancelled.statusText).toBe("Run cancelled");
    expect(cancelled.pendingInputs).toHaveLength(0);
    expect(cancelled.tools[0]).toMatchObject({
      id: "call-1",
      status: "error",
      details: "Run cancelled",
    });
    expect(cancelled.tools[0].pendingApproval).toBeUndefined();
  });

  it("treats interrupted job state as terminal after API restart", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "job_state_synced",
      state: {
        job_id: "job-1",
        run_id: "run-1",
        status: "interrupted",
        event_count: 3,
        events: [],
        pending_approvals: [],
        pending_inputs: [],
      },
    });

    expect(state.busy).toBe(false);
    expect(state.statusText).toBe("Run interrupted");
  });

  it("accumulates stored and rejected artifacts onto the owning tool call", () => {
    const artifact = {
      artifact_id: "art_0123456789abcdef0123456789abcdef",
      kind: "image" as const,
      mime_type: "image/png",
      byte_length: 2048,
      sha256: "a".repeat(64),
      storage_ref: "artifacts/art_0123456789abcdef0123456789abcdef/payload",
      source: {
        run_id: "run-1",
        call_id: "call-art",
        block_ordinal: 0,
        captured_at: "2026-08-09T00:00:00Z",
      },
    };
    const events: StreamEvent[] = [
      {
        type: "tool_call_started",
        call_id: "call-art",
        name: "render",
        args: {},
      },
      { type: "tool_artifact_stored", call_id: "call-art", artifact },
      // A replayed duplicate must not double-count.
      { type: "tool_artifact_stored", call_id: "call-art", artifact },
      {
        type: "tool_artifact_rejected",
        call_id: "call-art",
        block_ordinal: 3,
        reason: "artifact_single_bytes_exceeded",
        observed_bytes: 9_000_000,
      },
      {
        type: "tool_artifact_rejected",
        call_id: "call-art",
        block_ordinal: 3,
        reason: "artifact_single_bytes_exceeded",
        observed_bytes: 9_000_000,
      },
    ];

    const state = events.reduce(
      (current, event) => workbenchReducer(current, { type: "stream_event", event }),
      createWorkbenchState(),
    );

    const tool = state.tools.find((entry) => entry.id === "call-art");
    expect(tool?.artifacts).toHaveLength(1);
    expect(tool?.artifacts?.[0]?.artifact_id).toBe(artifact.artifact_id);
    expect(tool?.rejectedArtifacts).toEqual([
      {
        blockOrdinal: 3,
        reason: "artifact_single_bytes_exceeded",
        observedBytes: 9_000_000,
      },
    ]);
    // An artifact is evidence about a call, never its status.
    expect(tool?.status).toBe("running");
  });

  it("records the rich outcome and artifacts from a completed envelope", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_call_completed",
        call_id: "call-env",
        result: {
          call_id: "call-env",
          output: "called the remote tool",
          metadata: {
            status: "error",
            risk_level: "high",
            read_only: false,
            workspace_changed: false,
          },
          envelope: {
            outcome: "indeterminate",
            summary_text: "called the remote tool",
            external_effects: [
              { kind: "mcp_tool_call", target: "deploy", indeterminate: true },
            ],
          },
        },
      },
    });

    const tool = state.tools.find((entry) => entry.id === "call-env");
    expect(tool?.outcome).toBe("indeterminate");
    expect(tool?.status).toBe("done");
    expect(tool?.metadata?.status).toBe("error");
  });

  it("ignores an artifact event for a call it has never seen", () => {
    const state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      event: {
        type: "tool_artifact_rejected",
        call_id: "call-unknown",
        block_ordinal: 0,
        reason: "artifact_run_bytes_exceeded",
        observed_bytes: 1,
      },
    });

    expect(state.tools).toHaveLength(0);
  });

  it("keeps the salvaged partial from a cancelled turn and marks it aborted", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "run_started",
        run_id: "run-1",
        job_id: "job-1",
        user_message: "Inspect the workspace",
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: { type: "llm_chunk", delta: "partial" },
    });
    // R2b: after a stop the runtime sends the accumulated text as a final
    // message with the marker, so the deltas on screen become durable text.
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "llm_message",
        full: "partial worth keeping",
        usage: { prompt_tokens: 1, completion_tokens: 2, total_tokens: 3 },
        aborted: true,
      },
    });

    const assistant = state.messages.find(
      (message) => message.role === "assistant",
    );
    expect(assistant?.content).toBe("partial worth keeping");
    expect(assistant?.status).toBe("final");
    expect(assistant?.aborted).toBe(true);
    expect(state.messages).toHaveLength(2);
  });

  it("does not mark a complete model message as aborted", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "run_started",
        run_id: "run-1",
        job_id: "job-1",
        user_message: "Inspect the workspace",
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "llm_message",
        full: "The read is complete.",
        usage: { prompt_tokens: 1, completion_tokens: 2, total_tokens: 3 },
      },
    });

    const assistant = state.messages.find(
      (message) => message.role === "assistant",
    );
    expect(assistant?.content).toBe("The read is complete.");
    expect(assistant?.aborted).toBeUndefined();
  });

  it("keeps reasoning on the thinking stream and out of the answer text", () => {
    let state = workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "run_started",
        run_id: "run-1",
        job_id: "job-1",
        user_message: "Reason about this",
      },
    });
    // The provider reasons before it writes: the thinking delta opens the
    // streaming assistant message on its own, ahead of any answer text.
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: { type: "thinking_delta", delta: "chain of " },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: { type: "thinking_delta", delta: "thought" },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: { type: "llm_chunk", delta: "the " },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 5,
      event: {
        type: "llm_message",
        full: "the answer",
        usage: { prompt_tokens: 1, completion_tokens: 2, total_tokens: 3 },
      },
    });

    const assistant = state.messages.find(
      (message) => message.role === "assistant",
    );
    expect(assistant?.thinking).toBe("chain of thought");
    expect(assistant?.content).toBe("the answer");
    expect(assistant?.status).toBe("final");
    // Reasoning never merged into the reply the transcript copies or renders.
    expect(assistant?.content).not.toContain("thought");
  });
});

describe("subagent projection", () => {
  function runStarted(): ReturnType<typeof createWorkbenchState> {
    return workbenchReducer(createWorkbenchState(), {
      type: "stream_event",
      seq: 1,
      event: {
        type: "run_started",
        run_id: "run-1",
        job_id: "job-1",
        user_message: "Delegate this",
      },
    });
  }

  function parentTaskStarted(state: ReturnType<typeof createWorkbenchState>) {
    return workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "tool_call_started",
        call_id: "call-task-1",
        name: "task",
        args: { prompt: "Survey the repo" },
      },
    });
  }

  function subagentFrame(
    inner: StreamEvent,
    parentCallId = "call-task-1",
    seq = 3,
  ): StreamEvent {
    return {
      type: "subagent_event",
      parent_call_id: parentCallId,
      event: inner,
    } as StreamEvent;
  }

  it("opens a running SubagentView on the first wrapped event", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "scanning" }),
    });

    expect(state.subagents).toHaveLength(1);
    const subagent = state.subagents[0]!;
    expect(subagent.parentCallId).toBe("call-task-1");
    expect(subagent.status).toBe("running");
    expect(subagent.startedSeq).toBe(3);
    expect(subagent.eventCount).toBe(1);
  });

  it("accumulates the child's chunks, thinking, and final message on the child view", () => {
    let state = parentTaskStarted(runStarted());
    const frames: StreamEvent[] = [
      subagentFrame({ type: "thinking_delta", delta: "plan: " }, "call-task-1", 3),
      subagentFrame({ type: "thinking_delta", delta: "read files" }, "call-task-1", 4),
      subagentFrame({ type: "llm_chunk", delta: "draft " }, "call-task-1", 5),
      subagentFrame({ type: "llm_chunk", delta: "answer" }, "call-task-1", 6),
      subagentFrame(
        {
          type: "llm_message",
          full: "draft answer",
          usage: { prompt_tokens: 3, completion_tokens: 4, total_tokens: 7 },
        },
        "call-task-1",
        7,
      ),
    ];
    for (const [index, event] of frames.entries()) {
      state = workbenchReducer(state, {
        type: "stream_event",
        seq: index + 3,
        event,
      });
    }

    const subagent = state.subagents[0]!;
    expect(subagent.eventCount).toBe(5);
    expect(subagent.messages).toHaveLength(1);
    expect(subagent.messages[0]).toMatchObject({
      role: "assistant",
      status: "final",
      content: "draft answer",
      thinking: "plan: read files",
    });
    // The child's text never leaks into the parent's own transcript.
    expect(
      state.messages.every(
        (message) => message.role !== "assistant" || message.content !== "draft answer",
      ),
    ).toBe(true);
  });

  it("projects the child's own tool calls inside the subagent view", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({
        type: "tool_call_started",
        call_id: "child-call-1",
        name: "read_file",
        args: { path: "src/main.rs" },
      }),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: subagentFrame({
        type: "tool_call_completed",
        call_id: "child-call-1",
        result: {
          call_id: "child-call-1",
          output: "fn main() {}",
          metadata: {
            status: "ok",
            risk_level: "low",
            read_only: true,
            affected_paths: [],
            workspace_changed: false,
            diff_summary: [],
          },
        },
      }),
    });

    const subagent = state.subagents[0]!;
    expect(subagent.tools).toHaveLength(1);
    expect(subagent.tools[0]).toMatchObject({
      id: "child-call-1",
      name: "read_file",
      status: "done",
      output: "fn main() {}",
    });
    // The parent's own tool list holds only the `task` call; the child's calls
    // stay inside the delegation view.
    expect(state.tools.map((tool) => tool.id)).toEqual(["call-task-1"]);
  });

  it("marks the parent task row as orchestrating once a child event arrives", () => {
    let state = parentTaskStarted(runStarted());
    expect(state.tools[0]!.subagentCount).toBeUndefined();
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "hi" }),
    });

    expect(state.tools[0]!.subagentCount).toBe(1);
    // The row is still a normal running tool call in every other respect.
    expect(state.tools[0]).toMatchObject({ id: "call-task-1", name: "task", status: "running" });
  });

  it("settles the child done when the parent task call completes", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "work" }),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "tool_call_completed",
        call_id: "call-task-1",
        result: {
          call_id: "call-task-1",
          output: "survey done",
          metadata: {
            status: "ok",
            risk_level: "low",
            read_only: true,
            affected_paths: [],
            workspace_changed: false,
            diff_summary: [],
          },
        },
      },
    });

    expect(state.subagents[0]!.status).toBe("done");
    expect(state.tools[0]!.status).toBe("done");
    // A streaming child message is finalized with the delegation's end.
    expect(state.subagents[0]!.messages[0]!.status).toBe("final");
  });

  it("settles the child as cancelled when the parent task call reports the stop", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "partial" }),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "tool_call_failed",
        call_id: "call-task-1",
        error: { code: "execution_failed", reason: "subagent run was cancelled" },
      },
    });

    expect(state.subagents[0]!.status).toBe("cancelled");
  });

  it("settles the child as error on a non-cancel parent task failure", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "partial" }),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "tool_call_failed",
        call_id: "call-task-1",
        error: { code: "execution_failed", reason: "subagent model call failed: timeout" },
      },
    });

    expect(state.subagents[0]!.status).toBe("error");
  });

  it("keeps two delegations under one run apart", () => {
    let state = runStarted();
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 2,
      event: {
        type: "tool_call_started",
        call_id: "call-task-a",
        name: "task",
        args: { prompt: "one" },
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: {
        type: "tool_call_started",
        call_id: "call-task-b",
        name: "task",
        args: { prompt: "two" },
      },
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: subagentFrame({ type: "llm_chunk", delta: "alpha" }, "call-task-a", 4),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 5,
      event: subagentFrame({ type: "llm_chunk", delta: "beta" }, "call-task-b", 5),
    });

    expect(state.subagents).toHaveLength(2);
    expect(selectSubagentForCall(state, "call-task-a")!.messages[0]!.content).toBe("alpha");
    expect(selectSubagentForCall(state, "call-task-b")!.messages[0]!.content).toBe("beta");
    expect(
      state.tools.find((tool) => tool.id === "call-task-a")!.subagentCount,
    ).toBe(1);
    expect(
      state.tools.find((tool) => tool.id === "call-task-b")!.subagentCount,
    ).toBe(1);
  });

  it("clears subagents and the orchestration marker on the next turn", () => {
    let state = parentTaskStarted(runStarted());
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 3,
      event: subagentFrame({ type: "llm_chunk", delta: "done" }),
    });
    state = workbenchReducer(state, {
      type: "stream_event",
      seq: 4,
      event: {
        type: "tool_call_completed",
        call_id: "call-task-1",
        result: {
          call_id: "call-task-1",
          output: "ok",
          metadata: {
            status: "ok",
            risk_level: "low",
            read_only: true,
            affected_paths: [],
            workspace_changed: false,
            diff_summary: [],
          },
        },
      },
    });

    const next = workbenchReducer(state, {
      type: "prepare_turn",
      preserveTools: true,
    });
    expect(next.subagents).toEqual([]);
    expect(next.tools).toEqual([]);
    expect(
      next.historicalTools.every((tool) => tool.subagentCount === undefined),
    ).toBe(true);
  });
});
