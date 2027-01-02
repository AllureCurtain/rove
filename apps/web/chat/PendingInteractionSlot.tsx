"use client";

import { useCallback, useEffect, useRef, useState, type ComponentProps } from "react";

import type { PlanReviewSubmission } from "../api/run-controller";
import { ApprovalCard } from "./Transcript";
import type { ToolCallView, TranscriptInputView } from "../lib/rove-state";
import type { PlanApprovalAction } from "../lib/rove-types";
import { InputPlate } from "./InputPlate";
import { readSlotExitTimeoutMs } from "./pending-interaction-motion";
import {
  PlanApprovalBar,
  type PlanApprovalDecisionTarget,
  type PlanApprovalGate,
} from "./PlanApprovalBar";

/** The live plan, tool request or question carried by a decision form. */
interface SlotPresence {
  key: string;
  tool?: ToolCallView;
  gate: PlanApprovalGate | null;
  input: TranscriptInputView | null;
}

function presenceOf(
  gate: PlanApprovalGate | null,
  input: TranscriptInputView | null,
  tool?: ToolCallView,
): SlotPresence | null {
  if (gate) {
    return { key: `plan:${gate.approvalId}`, gate, input: null };
  }
  if (tool) return { key: "tool:" + tool.id, tool, gate: null, input: null };
  if (input) {
    return { key: `input:${input.id}`, gate: null, input };
  }
  return null;
}

function samePresence(a: SlotPresence | null, b: SlotPresence | null): boolean {
  return a?.key === b?.key && a?.gate === b?.gate && a?.input === b?.input && a?.tool === b?.tool;
}

/**
 * The single pending-interaction slot on the composer stack (design §6).
 *
 * Each request owns its form state while the user switches between decisions.
 *
 * The slot is a takeover, not a pop-in: the plate enters with a 12px rise and
 * fade, and on the way out it stays mounted — already inert and out of the
 * accessibility tree — until its exit transition reports back, so the
 * hand-off never snaps. The plate is keyed by the interaction it carries, so
 * one question handing over to the next exits and re-enters instead of
 * hot-swapping half a wizard. Below the fold the composer shell crossfades
 * to inert on `data-pending` (it never unmounts, so the draft and the dock
 * height survive) while the plate's footprint opens on the grid-fold pattern
 * the project group fold already uses — the band grows, nothing jumps.
 */
export function PendingInteractionSlot({
  gate,
  gateBusy,
  toolCard,
  onGateDecision,
  input,
  inputBusy,
  onInputSubmit,
  onCancel,
}: {
  gate: PlanApprovalGate | null;
  gateBusy: boolean;
  toolCard?: ComponentProps<typeof ApprovalCard>;
  onGateDecision: (
    approvalId: string,
    mode: PlanApprovalDecisionTarget,
    review?: PlanReviewSubmission,
    persist?: boolean,
    action?: PlanApprovalAction,
  ) => void;
  input: TranscriptInputView | null;
  inputBusy: boolean;
  onInputSubmit: (inputId: string, answer: string) => void;
  onCancel?: () => Promise<void>;
}) {
  // `live` tracks what the props say is pending, even mid-render; `rendered`
  // is what is on screen. During an exit they differ — rendered keeps its
  // plate, frozen with the props that plate arrived with, until the
  // transition ends.
  const [live, setLive] = useState<SlotPresence | null>(() => presenceOf(gate, input, toolCard?.tool));
  const [rendered, setRendered] = useState<SlotPresence | null>(live);
  const [cancelBusy, setCancelBusy] = useState(false);
  const cancelInFlight = useRef(false);
  async function cancelRun() {
    if (!onCancel || cancelInFlight.current) return;
    cancelInFlight.current = true;
    setCancelBusy(true);
    try {
      await onCancel();
    } finally {
      cancelInFlight.current = false;
      setCancelBusy(false);
    }
  }
  const next = presenceOf(gate, input, toolCard?.tool);
  if (!samePresence(next, live)) {
    setLive(next);
    if (next !== null) {
      // A new interaction never waits for the previous one's exit — the queue
      // of questions belongs to the run, not to the animation.
      setRendered(next);
    }
  }

  const exiting = rendered !== null && live === null;
  const slotRef = useRef<HTMLDivElement | null>(null);
  const exitTimerRef = useRef<number | null>(null);

  const clearExitTimer = useCallback(() => {
    if (exitTimerRef.current !== null) {
      window.clearTimeout(exitTimerRef.current);
      exitTimerRef.current = null;
    }
  }, []);

  useEffect(() => {
    if (!exiting) {
      return;
    }
    const node = slotRef.current;
    const exitKey = rendered.key;
    const finish = () => {
      clearExitTimer();
      setRendered((current) =>
        // Only drop the plate this exit belongs to: a newer interaction may
        // already own the slot.
        current?.key === exitKey ? null : current,
      );
    };
    const onEnd = (event: TransitionEvent) => {
      if (event.target === node && event.propertyName === "opacity") {
        finish();
      }
    };
    node?.addEventListener("transitionend", onEnd);
    // The fallback is read off the element itself, so the timer follows the
    // token the transition uses instead of duplicating a magic number here.
    const timeoutMs = node ? readSlotExitTimeoutMs(node) : 400;
    exitTimerRef.current = window.setTimeout(finish, timeoutMs);
    return () => {
      node?.removeEventListener("transitionend", onEnd);
      clearExitTimer();
    };
  }, [exiting, rendered?.key, clearExitTimer]);

  if (rendered === null) {
    return null;
  }
  return (
    <div
      ref={slotRef}
      className="pending-interaction-slot"
      tabIndex={-1}
      data-exiting={exiting ? "true" : undefined}
      inert={exiting ? true : undefined}
      aria-hidden={exiting ? true : undefined}
    >
      <div className="pending-interaction-slot__clip">
        {rendered.tool && toolCard ? (
          <ApprovalCard key={rendered.key} {...toolCard} />
        ) : rendered.gate ? (
          <PlanApprovalBar
            key={rendered.key}
            gate={rendered.gate}
            allowSaveDefault
            busy={gateBusy}
            onDecision={onGateDecision}
          />
        ) : rendered.input ? (
          // A fresh request resets the wizard's draft — a second question never
          // inherits the previous card's half-picked answer. The plate key is
          // the slot key itself, so the takeover treats one question handing
          // over to the next as an exit plus a new entrance, not a repaint.
          <InputPlate
            key={rendered.key}
            input={rendered.input}
            busy={inputBusy}
            onSubmit={onInputSubmit}
            onCancel={onCancel ? cancelRun : undefined}
            cancelBusy={cancelBusy}
          />
        ) : null}
      </div>
    </div>
  );
}
