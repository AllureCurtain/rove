"use client";

import {
  CheckIcon,
  ChevronDownIcon,
  Cross2Icon,
  LockClosedIcon,
  Pencil1Icon,
} from "@radix-ui/react-icons";
import { useState } from "react";

import type { PlanReviewSubmission } from "../api/run-controller";
import { useCopy } from "../copy/CopyProvider";
import type { PlanStepComment, TaskPlan } from "../lib/rove-types";
import type { ProductApprovalPreference } from "../product/product-api-types";

/** One approve-mode the server advertised on the plan gate. */
export type PlanApprovalMode = ProductApprovalPreference;

export interface PlanApprovalGate {
  approvalId: string;
  plan: TaskPlan;
  offeredModes: string[];
}

function isApprovalPreference(mode: string): mode is ProductApprovalPreference {
  return mode === "ask" || mode === "auto" || mode === "never";
}

/**
 * The pending-plan gate at the head of the composer stack (design §6): when a
 * run's drafted plan is waiting on approval, the bar shows the goal and the
 * step list and splits approval into the advertised modes — approving also
 * sets how the run's steps may mutate the workspace for the rest of the turn.
 * Choosing an approve-mode persists it as the default approval policy; the
 * backend still enforces `offered_modes` server-side, so an unadvertised mode
 * can never be submitted from here. Renders nothing when no gate is pending.
 *
 * The bar doubles as the review panel: each step row exposes a comment field
 * and the foot carries a free-text box. With a clean review the reject button
 * reads as a bare reject; once any step comment or feedback text exists the
 * same button reads "Send feedback (n)" and submits the review on
 * `mode: "reject"` so the server can record it on the resolved event.
 * Approving never carries review — the mode is the whole answer.
 */
export function PlanApprovalBar({
  gate,
  busy,
  onDecision,
}: {
  gate: PlanApprovalGate | null;
  busy: boolean;
  onDecision: (approvalId: string, mode: "reject" | PlanApprovalMode, review?: PlanReviewSubmission) => void;
}) {
  const { t } = useCopy();
  const [open, setOpen] = useState(true);
  const [feedback, setFeedback] = useState("");
  const [stepComments, setStepComments] = useState<Record<string, string>>({});
  const [commentingStepId, setCommentingStepId] = useState<string | null>(null);
  if (!gate) {
    return null;
  }
  const approveModes = gate.offeredModes.filter(isApprovalPreference);
  const modeLabel = (mode: PlanApprovalMode) =>
    mode === "ask"
      ? t("chat.planApprovalApproveAsk")
      : mode === "auto"
        ? t("chat.planApprovalApproveAuto")
        : mode;
  const collectedComments: PlanStepComment[] = gate.plan.steps
    .filter((step) => (stepComments[step.id] ?? "").trim().length > 0)
    .map((step) => ({ step_id: step.id, comment: stepComments[step.id].trim() }));
  const trimmedFeedback = feedback.trim();
  const reviewCount = collectedComments.length + (trimmedFeedback ? 1 : 0);
  const hasReview = reviewCount > 0;
  const review: PlanReviewSubmission | undefined = hasReview
    ? {
        ...(trimmedFeedback ? { feedback: trimmedFeedback } : {}),
        ...(collectedComments.length ? { stepComments: collectedComments } : {}),
      }
    : undefined;
  return (
    <section
      className="plan-approval-bar"
      aria-label={t("chat.planApprovalTitle")}
      role="alert"
    >
      <button
        type="button"
        className="plan-approval-bar__header"
        aria-expanded={open}
        onClick={() => setOpen((current) => !current)}
      >
        <LockClosedIcon aria-hidden="true" />
        <span className="plan-approval-bar__title">
          {t("chat.planApprovalTitle")}
        </span>
        <span className="plan-approval-bar__count">
          {t("chat.planApprovalSteps", { count: gate.plan.steps.length })}
        </span>
        <ChevronDownIcon
          className="plan-approval-bar__chevron"
          aria-hidden="true"
        />
      </button>
      {open ? (
        <div className="plan-approval-bar__body">
          {gate.plan.goal ? (
            <p className="plan-approval-bar__goal">{gate.plan.goal}</p>
          ) : null}
          <ol className="plan-approval-bar__steps">
            {gate.plan.steps.map((step, index) => {
              const comment = stepComments[step.id] ?? "";
              const isCommenting = commentingStepId === step.id;
              return (
                <li key={step.id} className="plan-approval-bar__step">
                  <div className="plan-approval-bar__step-row">
                    <span className="plan-approval-bar__step-title">
                      {index + 1}. {step.title}
                    </span>
                    <button
                      type="button"
                      className="plan-approval-bar__comment-toggle"
                      aria-label={t("chat.planFeedbackStepComment", {
                        step: index + 1,
                      })}
                      aria-expanded={isCommenting}
                      disabled={busy}
                      onClick={() =>
                        setCommentingStepId((current) =>
                          current === step.id ? null : step.id,
                        )
                      }
                    >
                      <Pencil1Icon aria-hidden="true" />
                      {comment ? (
                        <span
                          className="plan-approval-bar__comment-dot"
                          aria-hidden="true"
                        />
                      ) : null}
                    </button>
                  </div>
                  {isCommenting || comment ? (
                    <input
                      type="text"
                      className="plan-approval-bar__comment-input"
                      value={comment}
                      disabled={busy}
                      placeholder={t("chat.planFeedbackStepPlaceholder")}
                      aria-label={t("chat.planFeedbackStepComment", {
                        step: index + 1,
                      })}
                      onChange={(event) =>
                        setStepComments((current) => ({
                          ...current,
                          [step.id]: event.target.value,
                        }))
                      }
                    />
                  ) : null}
                </li>
              );
            })}
          </ol>
          <textarea
            className="plan-approval-bar__feedback"
            value={feedback}
            disabled={busy}
            rows={2}
            placeholder={t("chat.planFeedbackPlaceholder")}
            aria-label={t("chat.planFeedbackLabel")}
            onChange={(event) => setFeedback(event.target.value)}
          />
          <p className="plan-approval-bar__hint">
            {t("chat.planApprovalPersistHint")}
          </p>
        </div>
      ) : null}
      <div className="plan-approval-bar__actions field-actions">
        {busy ? (
          <span role="status">{t("inspector.approvalSubmitting")}</span>
        ) : null}
        {approveModes.map((mode) => (
          <button
            key={mode}
            type="button"
            disabled={busy}
            onClick={() => onDecision(gate.approvalId, mode)}
          >
            <CheckIcon />
            {modeLabel(mode)}
          </button>
        ))}
        <button
          type="button"
          className="danger"
          disabled={busy}
          onClick={() => onDecision(gate.approvalId, "reject", review)}
        >
          <Cross2Icon />
          {hasReview
            ? t("chat.planFeedbackSend", { count: reviewCount })
            : t("chat.reject")}
        </button>
      </div>
    </section>
  );
}
