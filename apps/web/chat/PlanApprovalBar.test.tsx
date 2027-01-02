// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { PlanApprovalAction, TaskPlan } from "../lib/rove-types";
import { PlanApprovalBar, type PlanApprovalGate } from "./PlanApprovalBar";

/**
 * §6 plan gate as review panel: legacy gates keep Approve + Reject, while
 * shared Plan Mode gates expose Approve + Revise + End discussion (never a
 * 4th Reject button). Every action preserves collected feedback and step
 * comments.
 */

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

function gate(
  overrides: Partial<TaskPlan> = {},
  actions?: PlanApprovalAction[],
): PlanApprovalGate {
  return {
    approvalId: "approval-1",
    plan: {
      goal: "fix docs",
      current_step: 0,
      steps: [
        { id: "1", title: "inspect docs", done: false },
        { id: "2", title: "write fix", done: false },
      ],
      ...overrides,
    },
    offeredModes: ["ask", "auto"],
    ...(actions ? { actions } : {}),
  };
}

async function renderBar(
  onDecision = vi.fn(),
  busy = false,
  actions?: PlanApprovalAction[],
  allowSaveDefault = false,
) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <PlanApprovalBar
          gate={gate({}, actions)}
          busy={busy}
          allowSaveDefault={allowSaveDefault}
          onDecision={onDecision}
        />
      </CopyProvider>,
    );
  });
  return onDecision;
}

function actionButtons(action: PlanApprovalAction): HTMLButtonElement[] {
  return [
    ...container.querySelectorAll<HTMLButtonElement>(
      `.plan-approval-bar__actions button[data-action="${action}"]`,
    ),
  ];
}

function rejectButton(): HTMLButtonElement {
  const match = actionButtons("reject")[0];
  expect(match).toBeDefined();
  return match!;
}

function approveButton(mode: "ask" | "auto"): HTMLButtonElement {
  const buttons = actionButtons("approve");
  const match = mode === "ask" ? buttons[0] : buttons[1];
  expect(match).toBeDefined();
  return match!;
}

async function fillReview() {
  const toggle = container.querySelector<HTMLButtonElement>(
    ".plan-approval-bar__comment-toggle",
  );
  expect(toggle).not.toBeNull();
  await act(async () => {
    toggle!.click();
  });
  const commentInput = container.querySelector<HTMLInputElement>(
    ".plan-approval-bar__comment-input",
  );
  expect(commentInput).not.toBeNull();
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )!.set!;
    setter.call(commentInput, "also read the migration");
    commentInput!.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const feedback = container.querySelector<HTMLTextAreaElement>(
    ".plan-approval-bar__feedback",
  );
  expect(feedback).not.toBeNull();
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(
      HTMLTextAreaElement.prototype,
      "value",
    )!.set!;
    setter.call(feedback, "plan misses the rollback step");
    feedback!.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("PlanApprovalBar review", () => {
  it("submits a bare reject on a legacy gate when no review was collected", async () => {
    const onDecision = await renderBar();
    expect(actionButtons("revise")).toHaveLength(0);
    expect(actionButtons("end_discussion")).toHaveLength(0);
    await act(async () => {
      rejectButton().click();
    });
    expect(onDecision).toHaveBeenCalledWith(
      "approval-1",
      "reject",
      undefined,
      undefined,
      "reject",
    );
  });

  it("sends feedback and step comments on the legacy reject path", async () => {
    const onDecision = await renderBar(vi.fn(), false, ["approve", "reject"]);
    await fillReview();
    expect(rejectButton().textContent).toContain("(2)");
    await act(async () => {
      rejectButton().click();
    });
    expect(onDecision).toHaveBeenCalledWith(
      "approval-1",
      "reject",
      {
        feedback: "plan misses the rollback step",
        stepComments: [{ step_id: "1", comment: "also read the migration" }],
      },
      undefined,
      "reject",
    );
  });

  it("preserves collected review and persist flag when approving", async () => {
    const onDecision = await renderBar(vi.fn(), false, undefined, true);
    await fillReview();
    const saveDefault = container.querySelector<HTMLInputElement>(
      '.settings-checkbox input[type="checkbox"]',
    );
    expect(saveDefault).not.toBeNull();
    await act(async () => {
      saveDefault!.click();
    });
    await act(async () => {
      approveButton("auto").click();
    });
    expect(onDecision).toHaveBeenCalledWith(
      "approval-1",
      "auto",
      {
        feedback: "plan misses the rollback step",
        stepComments: [{ step_id: "1", comment: "also read the migration" }],
      },
      true,
      "approve",
    );
  });

  it("renders Approve, Revise, and End discussion without Reject on a 3-action shared gate", async () => {
    const onDecision = await renderBar(vi.fn(), false, [
      "approve",
      "revise",
      "end_discussion",
    ]);
    expect(actionButtons("approve")).toHaveLength(2);
    expect(actionButtons("revise")).toHaveLength(1);
    expect(actionButtons("end_discussion")).toHaveLength(1);
    expect(actionButtons("reject")).toHaveLength(0);

    await fillReview();
    const reviseBtn = actionButtons("revise")[0]!;
    expect(reviseBtn.className).toContain("secondary");
    expect(reviseBtn.textContent).toContain("(2)");
    await act(async () => {
      reviseBtn.click();
    });
    expect(onDecision).toHaveBeenLastCalledWith(
      "approval-1",
      "revise",
      {
        feedback: "plan misses the rollback step",
        stepComments: [{ step_id: "1", comment: "also read the migration" }],
      },
      undefined,
      "revise",
    );

    const endBtn = actionButtons("end_discussion")[0]!;
    expect(endBtn.textContent).toContain("(2)");
    await act(async () => {
      endBtn.click();
    });
    expect(onDecision).toHaveBeenLastCalledWith(
      "approval-1",
      "end_discussion",
      {
        feedback: "plan misses the rollback step",
        stepComments: [{ step_id: "1", comment: "also read the migration" }],
      },
      undefined,
      "end_discussion",
    );
  });
});
