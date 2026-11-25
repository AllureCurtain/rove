// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import {
  PERIOD_MS,
  STEPS,
  installLiveAnimations,
} from "./live-animations";

/**
 * jsdom has no Web Animations API, so `element.animate` is stubbed with a
 * recorder that captures keyframes, options and the assigned startTime.
 * `matchMedia` is stubbed because jsdom does not implement it at all.
 */

interface RecordedAnimation {
  keyframes: Keyframe[];
  options: KeyframeAnimationOptions;
  startTime: number | null;
  playState: string;
  cancelled: boolean;
  element: Element;
}

const recorded: RecordedAnimation[] = [];

function installAnimateStub() {
  Element.prototype.animate = function animate(
    keyframes: Keyframe[] | null,
    options?: number | KeyframeAnimationOptions,
  ): Animation {
    const record: RecordedAnimation = {
      keyframes: (keyframes ?? []) as Keyframe[],
      options: (typeof options === "object" ? options : {}) as KeyframeAnimationOptions,
      startTime: null,
      playState: "running",
      cancelled: false,
      element: this,
    };
    recorded.push(record);
    const animation = {
      pause() {
        record.playState = "paused";
      },
      play() {
        record.playState = "running";
      },
      cancel() {
        record.cancelled = true;
        record.playState = "idle";
      },
    } as unknown as Animation;
    Object.defineProperty(animation, "startTime", {
      get: () => record.startTime,
      set: (value: number | null) => {
        record.startTime = value;
      },
    });
    Object.defineProperty(animation, "playState", {
      get: () => record.playState,
    });
    return animation;
  };
}

function stubMatchMedia(matches: boolean) {
  vi.stubGlobal(
    "matchMedia",
    (query: string) =>
      ({
        matches,
        media: query,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
      }) as unknown as MediaQueryList,
  );
}

function flushMutations(): Promise<void> {
  // MutationObserver delivery in jsdom is a macrotask queued through the
  // event loop; a zero-timeout await flushes pending deliveries.
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function dotsHost(): { host: HTMLElement; dots: HTMLElement[] } {
  const host = document.createElement("span");
  host.className = "runtime-status-indicator__dots";
  const dots = [0, 1, 2].map(() => {
    const dot = document.createElement("i");
    host.append(dot);
    return dot as unknown as HTMLElement;
  });
  document.body.append(host);
  return { host, dots };
}

beforeEach(() => {
  recorded.length = 0;
  document.body.innerHTML = "";
  installAnimateStub();
  stubMatchMedia(false);
  // jsdom reports no focus; the module treats an unfocused window as
  // inactive, so tests stub focus on the visible path.
  vi.spyOn(document, "hasFocus").mockReturnValue(true);
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

describe("installLiveAnimations", () => {
  it("animates matching elements with the shared period and stepped easing", () => {
    dotsHost();
    const dispose = installLiveAnimations(document);

    expect(recorded).toHaveLength(3);
    for (const record of recorded) {
      expect(record.options.duration).toBe(PERIOD_MS);
      expect(record.options.easing).toBe(`steps(${STEPS}, end)`);
      expect(record.options.iterations).toBe(Infinity);
    }
    dispose();
  });

  it("locks dot phases onto the document timeline as negative startTime offsets", () => {
    dotsHost();
    const dispose = installLiveAnimations(document);

    // The CSS used animation-delay 0s / 0.15s / 0.3s; as fractions of the
    // 1600ms period the steps are 0.09375 each.
    expect(recorded[0]!.startTime).toBeCloseTo(-0 * PERIOD_MS, 5);
    expect(recorded[1]!.startTime).toBeCloseTo(-0.09375 * PERIOD_MS, 5);
    expect(recorded[2]!.startTime).toBeCloseTo(-0.1875 * PERIOD_MS, 5);
    dispose();
  });

  it("uses zero phase offset for spinners and passes rotate keyframes", () => {
    const spinner = document.createElement("span");
    spinner.className = "tool-card__spinner";
    document.body.append(spinner);
    const dispose = installLiveAnimations(document);

    expect(recorded).toHaveLength(1);
    expect(recorded[0]!.startTime).toBeCloseTo(0, 5);
    const transforms = recorded[0]!.keyframes.map((frame) => frame.transform);
    expect(transforms).toEqual(["rotate(0deg)", "rotate(360deg)"]);
    dispose();
  });

  it("attaches animations to nodes added after install", async () => {
    const dispose = installLiveAnimations(document);
    expect(recorded).toHaveLength(0);

    const spinner = document.createElement("span");
    spinner.className = "session-item__spinner";
    document.body.append(spinner);
    await flushMutations();

    expect(recorded).toHaveLength(1);
    dispose();
  });

  it("detaches when an element stops matching via class removal", async () => {
    const spinner = document.createElement("span");
    spinner.className = "tool-card__spinner";
    document.body.append(spinner);
    const dispose = installLiveAnimations(document);
    expect(recorded).toHaveLength(1);

    spinner.classList.remove("tool-card__spinner");
    await flushMutations();

    expect(recorded[0]!.cancelled).toBe(true);
    dispose();
  });

  it("detaches when a matching node is removed from the tree", async () => {
    const spinner = document.createElement("span");
    spinner.className = "tool-card__spinner";
    document.body.append(spinner);
    const dispose = installLiveAnimations(document);
    expect(recorded).toHaveLength(1);

    spinner.remove();
    await flushMutations();

    expect(recorded[0]!.cancelled).toBe(true);
    dispose();
  });

  it("cancels everything on unsubscribe", () => {
    dotsHost();
    const dispose = installLiveAnimations(document);
    expect(recorded).toHaveLength(3);

    dispose();
    for (const record of recorded) {
      expect(record.cancelled).toBe(true);
    }
  });

  it("is a no-op under prefers-reduced-motion", () => {
    stubMatchMedia(true);
    dotsHost();
    const dispose = installLiveAnimations(document);

    expect(recorded).toHaveLength(0);
    dispose();
  });

  it("is a no-op when the host has no Web Animations API", () => {
    // @ts-expect-error deliberately removing the stub for this test
    delete Element.prototype.animate;
    dotsHost();
    const dispose = installLiveAnimations(document);

    expect(recorded).toHaveLength(0);
    dispose();
  });

  it("pauses tracked animations while the document is hidden and resumes on visible", () => {
    dotsHost();
    const dispose = installLiveAnimations(document);

    for (const record of recorded) {
      expect(record.playState).toBe("running");
    }

    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "hidden",
    });
    document.dispatchEvent(new Event("visibilitychange"));
    for (const record of recorded) {
      expect(record.playState).toBe("paused");
    }

    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      get: () => "visible",
    });
    document.dispatchEvent(new Event("visibilitychange"));
    for (const record of recorded) {
      expect(record.playState).toBe("running");
    }
    dispose();
  });
});
