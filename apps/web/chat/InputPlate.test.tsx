// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import type { TranscriptInputView } from "../lib/rove-state";
import type { TaskPlan } from "../lib/rove-types";
import { InputPlate } from "./InputPlate";
import { PendingInteractionSlot } from "./PendingInteractionSlot";

/**
 * §6 pending-interaction slot: a waiting input leaves the transcript's inline
 * flow for the composer plate — free-text as before when the request carries
 * no options, a single-choice wizard (radio per option + an always-available
 * Other path) when it does. The slot itself is exclusive: a pending plan gate
 * wins it over a waiting input, never stacks.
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

function input(overrides: Partial<TranscriptInputView> = {}): TranscriptInputView {
  return {
    id: "input-1",
    timelineId: "run:run-1:input:input-1",
    prompt: "Which mode?",
    status: "waiting",
    ...overrides,
  };
}

async function renderPlate(view: TranscriptInputView, onSubmit = vi.fn()) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <InputPlate input={view} busy={false} onSubmit={onSubmit} />
      </CopyProvider>,
    );
  });
  return onSubmit;
}

function submitForm() {
  const form = container.querySelector<HTMLFormElement>(".input-plate__form");
  expect(form).not.toBeNull();
  act(() => {
    form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
  });
}

function clickRadio(value: string) {
  const radio = container.querySelector<HTMLInputElement>(
    `input[type="radio"][value="${value}"]`,
  );
  expect(radio).not.toBeNull();
  act(() => {
    radio!.click();
  });
}

function typeText(value: string) {
  const field = container.querySelector<HTMLInputElement>(
    '.input-plate input[type="text"]',
  );
  expect(field).not.toBeNull();
  act(() => {
    const setter = Object.getOwnPropertyDescriptor(
      HTMLInputElement.prototype,
      "value",
    )!.set!;
    setter.call(field, value);
    field!.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

describe("InputPlate", () => {
  it("renders the bare prompt + free-text form when no options are offered", async () => {
    const onSubmit = await renderPlate(input());

    expect(container.textContent).toContain("Which mode?");
    expect(container.querySelectorAll('input[type="radio"]')).toHaveLength(0);
    const field = container.querySelector<HTMLInputElement>(
      '.input-plate input[type="text"]',
    );
    expect(field).not.toBeNull();
    // Submit is gated until an answer exists.
    const button = container.querySelector<HTMLButtonElement>(
      '.input-plate button[type="submit"]',
    )!;
    expect(button.disabled).toBe(true);

    typeText("the fast one");
    expect(button.disabled).toBe(false);
    submitForm();
    expect(onSubmit).toHaveBeenCalledWith("input-1", "the fast one");
  });

  it("renders options as a single-choice list and submits the picked label", async () => {
    const onSubmit = await renderPlate(
      input({
        options: [
          { id: "fast", label: "Fast" },
          { id: "safe", label: "Safe", description: "Review each step" },
        ],
      }),
    );

    const radios = container.querySelectorAll('input[type="radio"]');
    // Two offered options plus the always-present Other path.
    expect(radios).toHaveLength(3);
    expect(container.textContent).toContain("Fast");
    expect(container.textContent).toContain("Review each step");

    const button = container.querySelector<HTMLButtonElement>(
      '.input-plate button[type="submit"]',
    )!;
    // Nothing submits until a choice exists — the answer is still a string,
    // but a pick is the choice, not typed text.
    expect(button.disabled).toBe(true);
    clickRadio("safe");
    expect(button.disabled).toBe(false);
    submitForm();
    expect(onSubmit).toHaveBeenCalledWith("input-1", "Safe");
  });

  it("keeps an Other free-text path alongside the options", async () => {
    const onSubmit = await renderPlate(
      input({
        options: [{ id: "fast", label: "Fast" }],
      }),
    );

    clickRadio("__other__");
    const field = container.querySelector<HTMLInputElement>(
      '.input-plate input[type="text"]',
    );
    expect(field).not.toBeNull();

    const button = container.querySelector<HTMLButtonElement>(
      '.input-plate button[type="submit"]',
    )!;
    // Other picked but empty is still gated.
    expect(button.disabled).toBe(true);
    typeText("custom answer");
    expect(button.disabled).toBe(false);
    submitForm();
    expect(onSubmit).toHaveBeenCalledWith("input-1", "custom answer");
  });
});

describe("PendingInteractionSlot", () => {
  const gate = {
    approvalId: "approval-1",
    plan: { steps: [{ id: "step-1", title: "Do it" }] } as unknown as TaskPlan,
    offeredModes: ["ask"],
  };

  it("shows the plan gate and the waiting input exclusively — never both", async () => {
    await act(async () => {
      root.render(
        <CopyProvider>
          <PendingInteractionSlot
            gate={gate}
            gateBusy={false}
            onGateDecision={vi.fn()}
            input={input()}
            inputBusy={false}
            onInputSubmit={vi.fn()}
          />
        </CopyProvider>,
      );
    });
    expect(container.querySelector(".plan-approval-bar")).not.toBeNull();
    expect(container.querySelector(".input-plate")).toBeNull();

    await act(async () => {
      root.render(
        <CopyProvider>
          <PendingInteractionSlot
            gate={null}
            gateBusy={false}
            onGateDecision={vi.fn()}
            input={input()}
            inputBusy={false}
            onInputSubmit={vi.fn()}
          />
        </CopyProvider>,
      );
    });
    expect(container.querySelector(".plan-approval-bar")).toBeNull();
    expect(container.querySelector(".input-plate")).not.toBeNull();
    expect(container.textContent).toContain("Which mode?");

    await act(async () => {
      root.render(
        <CopyProvider>
          <PendingInteractionSlot
            gate={null}
            gateBusy={false}
            onGateDecision={vi.fn()}
            input={null}
            inputBusy={false}
            onInputSubmit={vi.fn()}
          />
        </CopyProvider>,
      );
    });
    expect(container.querySelector(".plan-approval-bar")).toBeNull();
    expect(container.querySelector(".input-plate")).toBeNull();
  });
});
