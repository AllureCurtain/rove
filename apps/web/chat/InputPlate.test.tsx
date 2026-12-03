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
  it("keeps cancellation reachable without an answer and prevents duplicate stops", async () => {
    let finish!: () => void;
    const onCancel = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
    const onInputSubmit = vi.fn();
    await act(async () => {
      root.render(<CopyProvider><PendingInteractionSlot
        gate={null} gateBusy={false} onGateDecision={vi.fn()}
        input={input()} inputBusy={false} onInputSubmit={onInputSubmit}
        onCancel={onCancel}
      /></CopyProvider>);
    });
    const stop = container.querySelector<HTMLButtonElement>('.input-plate button[type="button"]')!;
    expect(stop).not.toBeNull();
    await act(async () => { stop.click(); stop.click(); });
    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(stop.disabled).toBe(true);
    expect(onInputSubmit).not.toHaveBeenCalled();
    await act(async () => { finish(); });
    expect(stop.disabled).toBe(false);
  });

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
    // Clearing both drops the gate and never lets the input claim the slot —
    // what the exit keeps mounted afterwards is the takeover's own concern,
    // covered by the exit tests below.
    expect(container.querySelector(".plan-approval-bar")).toBeNull();
  });

  it("keeps the plates exclusive while a pending interaction exits", async () => {
    vi.useFakeTimers();
    try {
      const renderWith = (
        pendingGate: typeof gate | null,
        pendingInput: TranscriptInputView | null,
      ) =>
        act(async () => {
          root.render(
            <CopyProvider>
              <PendingInteractionSlot
                gate={pendingGate}
                gateBusy={false}
                onGateDecision={vi.fn()}
                input={pendingInput}
                inputBusy={false}
                onInputSubmit={vi.fn()}
              />
            </CopyProvider>,
          );
        });

      await renderWith(gate, input());
      expect(container.querySelector(".plan-approval-bar")).not.toBeNull();
      expect(container.querySelector(".input-plate")).toBeNull();

      await renderWith(null, input());
      expect(container.querySelector(".plan-approval-bar")).toBeNull();
      expect(container.querySelector(".input-plate")).not.toBeNull();
      expect(container.textContent).toContain("Which mode?");

      // Exclusivity includes the exit: while the answered plate is on its way
      // out nothing else claims the slot, and the plate never snaps out — it
      // stays mounted, inert and hidden, until the transition ends.
      await renderWith(null, null);
      const slot = container.querySelector<HTMLElement>(".pending-interaction-slot");
      expect(container.querySelector(".plan-approval-bar")).toBeNull();
      expect(container.querySelector(".input-plate")).not.toBeNull();
      expect(slot).not.toBeNull();
      expect(slot!.hasAttribute("inert")).toBe(true);
      expect(slot!.getAttribute("aria-hidden")).toBe("true");
      expect(slot!.dataset.exiting).toBe("true");

      await act(async () => {
        vi.advanceTimersByTime(600);
      });
      expect(container.querySelector(".pending-interaction-slot")).toBeNull();
      expect(container.querySelector(".input-plate")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the plate mounted and inert while its exit transition runs", async () => {
    vi.useFakeTimers();
    try {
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
      expect(container.querySelector(".input-plate")).not.toBeNull();

      // The answer lands and the interaction clears: the plate does not snap
      // out — it stays mounted, inert and hidden from the accessibility tree,
      // until the exit transition reports back.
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
      const slot = container.querySelector<HTMLElement>(".pending-interaction-slot");
      expect(slot).not.toBeNull();
      expect(container.querySelector(".input-plate")).not.toBeNull();
      expect(slot!.hasAttribute("inert")).toBe(true);
      expect(slot!.getAttribute("aria-hidden")).toBe("true");
      expect(slot!.dataset.exiting).toBe("true");

      act(() => {
        slot!.dispatchEvent(
          new TransitionEvent("transitionend", {
            bubbles: true,
            propertyName: "opacity",
          }),
        );
      });
      expect(container.querySelector(".pending-interaction-slot")).toBeNull();
      expect(container.querySelector(".input-plate")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("falls back to the timeout when no transitionend ever arrives", async () => {
    vi.useFakeTimers();
    try {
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
      // jsdom resolves no transition durations, so the fallback timer is the
      // only exit path here — the plate must still leave.
      expect(container.querySelector(".input-plate")).not.toBeNull();
      await act(async () => {
        vi.advanceTimersByTime(600);
      });
      expect(container.querySelector(".input-plate")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("treats a new interaction as a fresh entrance instead of waiting out the exit", async () => {
    vi.useFakeTimers();
    try {
      const renderWith = (view: TranscriptInputView | null) =>
        act(async () => {
          root.render(
            <CopyProvider>
              <PendingInteractionSlot
                gate={null}
                gateBusy={false}
                onGateDecision={vi.fn()}
                input={view}
                inputBusy={false}
                onInputSubmit={vi.fn()}
              />
            </CopyProvider>,
          );
        });

      await renderWith(input());
      await renderWith(null);
      // Mid-exit, the run parks on a second question: the slot answers
      // immediately — the animation never queues the interaction.
      expect(
        container.querySelector<HTMLElement>(".pending-interaction-slot")?.dataset.exiting,
      ).toBe("true");
      await renderWith(input({ id: "input-2", prompt: "Which colour?" }));
      const slot = container.querySelector<HTMLElement>(".pending-interaction-slot");
      expect(slot!.dataset.exiting).toBeUndefined();
      expect(slot!.hasAttribute("inert")).toBe(false);
      expect(container.textContent).toContain("Which colour?");
      // The first plate's stale fallback timer must not drop the new entrance.
      await act(async () => {
        vi.advanceTimersByTime(600);
      });
      expect(container.textContent).toContain("Which colour?");
    } finally {
      vi.useRealTimers();
    }
  });
});
