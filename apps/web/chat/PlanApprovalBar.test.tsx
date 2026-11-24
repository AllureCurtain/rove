// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { TaskPlan } from "../lib/rove-types";
import { PlanApprovalBar, type PlanApprovalGate } from "./PlanApprovalBar";

/**
 * §6 plan gate as review panel: a clean bar submits a bare reject, but once a
 * step comment or the feedback box carries text the reject button reads
 * "Send feedback (n)" and submits the review on `mode: "reject"`. Approves
 * stay clean — they never carry the collected review.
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

function gate(overrides: Partial<TaskPlan> = {}): PlanApprovalGate {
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
  };
}

async function renderBar(onDecision = vi.fn(), busy = false) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <PlanApprovalBar gate={gate()} busy={busy} onDecision={onDecision} />
      </CopyProvider>,
    );
  });
  return onDecision;
}

function rejectButton(): HTMLButtonElement {
  const match = container.querySelector<HTMLButtonElement>(
    ".plan-approval-bar__actions button.danger",
  );
  expect(match).not.toBeNull();
  return match!;
}

function approveButton(mode: "ask" | "auto"): HTMLButtonElement {
  // The approve buttons precede the danger reject button in action order and
  // carry no `danger` class — pick by position inside the action row.
  const buttons = [
    ...container.querySelectorAll<HTMLButtonElement>(
      ".plan-approval-bar__actions button:not(.danger)",
    ),
  ];
  const match = mode === "ask" ? buttons[0] : buttons[1];
  expect(match).toBeDefined();
  return match;
}

describe("PlanApprovalBar review", () => {
  it("submits a bare reject when no review was collected", async () => {
    const onDecision = await renderBar();
    await act(async () => {
      rejectButton().click();
    });
    expect(onDecision).toHaveBeenCalledWith("approval-1", "reject", undefined);
  });

  it("sends feedback and step comments on the reject path", async () => {
    const onDecision = await renderBar();
    // Open the per-step comment field on the first step.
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
    // The reject button now reads as the review submit.
    expect(rejectButton().textContent).toContain("(2)");
    await act(async () => {
      rejectButton().click();
    });
    expect(onDecision).toHaveBeenCalledWith("approval-1", "reject", {
      feedback: "plan misses the rollback step",
      stepComments: [{ step_id: "1", comment: "also read the migration" }],
    });
  });

  it("approving stays clean and never carries the review", async () => {
    const onDecision = await renderBar();
    const feedback = container.querySelector<HTMLTextAreaElement>(
      ".plan-approval-bar__feedback",
    );
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        HTMLTextAreaElement.prototype,
        "value",
      )!.set!;
      setter.call(feedback, "looks fine actually");
      feedback!.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      approveButton("auto").click();
    });
    expect(onDecision).toHaveBeenCalledWith("approval-1", "auto");
  });
});
