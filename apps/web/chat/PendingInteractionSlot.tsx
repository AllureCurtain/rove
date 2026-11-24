"use client";

import type { PlanReviewSubmission } from "../api/run-controller";
import type { TranscriptInputView } from "../lib/rove-state";
import { InputPlate } from "./InputPlate";
import { PlanApprovalBar, type PlanApprovalGate, type PlanApprovalMode } from "./PlanApprovalBar";

/**
 * The single pending-interaction slot on the composer stack (design §6).
 *
 * A run can only be parked on one question at a time — a plan gate or an input
 * request — and the slot enforces that visually: the plan gate leads (it
 * blocks the run's first step), the input card fills the slot otherwise, and
 * the two never stack. Both render nothing when no interaction is pending.
 */
export function PendingInteractionSlot({
  gate,
  gateBusy,
  onGateDecision,
  input,
  inputBusy,
  onInputSubmit,
}: {
  gate: PlanApprovalGate | null;
  gateBusy: boolean;
  onGateDecision: (approvalId: string, mode: "reject" | PlanApprovalMode, review?: PlanReviewSubmission) => void;
  input: TranscriptInputView | null;
  inputBusy: boolean;
  onInputSubmit: (inputId: string, answer: string) => void;
}) {
  if (gate) {
    return <PlanApprovalBar gate={gate} busy={gateBusy} onDecision={onGateDecision} />;
  }
  if (input) {
    // A fresh request resets the wizard's draft — a second question never
    // inherits the previous card's half-picked answer.
    return (
      <InputPlate
        key={input.id}
        input={input}
        busy={inputBusy}
        onSubmit={onInputSubmit}
      />
    );
  }
  return null;
}
