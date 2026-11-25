/**
 * Phase-locked running indicators (live animations).
 *
 * The product shell carries several always-on "running" indicators — transcript
 * status dots, tool-row spinners, session-rail spinners. As independent CSS
 * animations each one runs on its own clock: they never tick on the same frame,
 * and the compositor cannot batch their updates, so a busy session pays for
 * many staggered repaints per second.
 *
 * This module replaces those infinite CSS animations with Web Animations API
 * instances that all share one document-timeline origin: every animation gets
 * the same duration and a `startTime` of `-offset * period`, so the phase of
 * each indicator is a pure function of the shared timeline. They tick on the
 * same compositor beat, and stepping the period in discrete frames
 * (`steps(16, end)`) lowers the effective repaint rate below 60fps without
 * visible choppiness for this class of indicator.
 *
 * Because the animations are script-created, the module also owns a cheap
 * power saving CSS cannot express: when the window is hidden or unfocused,
 * every tracked animation is paused and resumed on return. Elements inside
 * `[data-animate-when-inactive]` are exempt (their motion is itself the
 * background signal).
 *
 * Under `prefers-reduced-motion: reduce` the module installs nothing. The
 * stylesheets keep correct static styling for these elements, so the no-op
 * path is the intended fallback — not a broken state. The same applies to any
 * host without `element.animate` (jsdom, SSR).
 */

/** Shared period for every running indicator, in milliseconds. */
export const PERIOD_MS = 1600;

/**
 * Discrete frames per period. Stepping the timeline caps indicator repaints
 * at 10fps regardless of display refresh rate — running indicators read as
 * alive at that cadence, and the compositor batches them into one beat.
 */
export const STEPS = 16;

interface LiveAnimationEntry {
  /** Selector matching the elements this entry animates. */
  selector: string;
  /** Keyframes passed to `element.animate`. */
  keyframes: Keyframe[];
  /**
   * Phase offset as a fraction of the period, or a function of the element.
   * Applied as a negative `startTime`, which locks the animation onto the
   * document timeline at that phase.
   */
  offset?: number | ((el: Element) => number);
}

const DOT_KEYFRAMES: Keyframe[] = [
  { opacity: 0.35, transform: "scale(1)" },
  { opacity: 1, transform: "scale(1.25)", offset: 0.5 },
  { opacity: 0.35, transform: "scale(1)" },
];

const SPIN_KEYFRAMES: Keyframe[] = [
  { transform: "rotate(0deg)" },
  { transform: "rotate(360deg)" },
];

/**
 * The three transcript status dots used to stagger with `animation-delay` of
 * 0s/0.15s/0.3s. As fractions of the shared 1600ms period those are 0, 0.09375
 * and 0.1875 — the absolute-time stagger is preserved and the dots stay
 * phase-locked to every other indicator.
 */
function dotIndexOffset(el: Element): number {
  let index = 0;
  let sibling = el.previousElementSibling;
  while (sibling) {
    index += 1;
    sibling = sibling.previousElementSibling;
  }
  return index * 0.09375;
}

/**
 * The registry: every converted indicator family. Both spinner classes share
 * one rotation entry — they are the same border-spinner visual at two sizes.
 */
const REGISTRY: LiveAnimationEntry[] = [
  {
    selector: ".runtime-status-indicator__dots i",
    keyframes: DOT_KEYFRAMES,
    offset: dotIndexOffset,
  },
  {
    selector: ".tool-card__spinner, .session-item__spinner",
    keyframes: SPIN_KEYFRAMES,
  },
];

interface TrackedAnimation {
  element: Element;
  animation: Animation;
}

function reduceMotionQuery(): MediaQueryList | null {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return null;
  }
  return window.matchMedia("(prefers-reduced-motion: reduce)");
}

function offsetFor(entry: LiveAnimationEntry, el: Element): number {
  if (entry.offset === undefined) {
    return 0;
  }
  return typeof entry.offset === "function" ? entry.offset(el) : entry.offset;
}

function entryFor(el: Element): LiveAnimationEntry | null {
  for (const entry of REGISTRY) {
    if (el.matches(entry.selector)) {
      return entry;
    }
  }
  return null;
}

/**
 * Attach phase-locked animations to every matching element under `root` and
 * keep them in sync as the tree changes. Returns an unsubscribe function that
 * disconnects the observer, removes the listeners, and cancels every tracked
 * animation.
 *
 * No-op when the user prefers reduced motion or the host has no Web Animations
 * API; in both cases the static stylesheet rendering is the correct output.
 */
export function installLiveAnimations(root: Document = document): () => void {
  const media = reduceMotionQuery();
  if (media?.matches) {
    return () => {};
  }
  const probe = root.createElement("span");
  if (typeof probe.animate !== "function") {
    return () => {};
  }

  const tracked = new Map<Element, TrackedAnimation>();

  /**
   * Hidden or unfocused windows get no compositor benefit from ticking
   * indicators — pause them all and resume on return. Elements inside
   * `[data-animate-when-inactive]` opt out: there the background motion is
   * itself the signal (e.g. a session still working in another tab).
   */
  const isActive = () =>
    document.visibilityState === "visible" && document.hasFocus();

  const pauseOne = (el: Element, animation: Animation) => {
    if (el.closest("[data-animate-when-inactive]")) {
      return;
    }
    animation.pause();
  };

  const attach = (el: Element) => {
    if (tracked.has(el)) {
      return;
    }
    const entry = entryFor(el);
    if (!entry) {
      return;
    }
    const animation = el.animate(entry.keyframes, {
      duration: PERIOD_MS,
      easing: `steps(${STEPS}, end)`,
      iterations: Infinity,
    });
    // Negative startTime places the animation at `offset` through its first
    // iteration on the document timeline's origin. Every indicator computed
    // this way is a pure function of one shared clock, so they all tick on
    // the same frame.
    animation.startTime = -offsetFor(entry, el) * PERIOD_MS;
    tracked.set(el, { element: el, animation });
    if (!isActive()) {
      pauseOne(el, animation);
    }
  };

  const detach = (el: Element) => {
    const record = tracked.get(el);
    if (!record) {
      return;
    }
    record.animation.cancel();
    tracked.delete(el);
  };

  const sync = (el: Element) => {
    if (tracked.has(el)) {
      if (!entryFor(el)) {
        detach(el);
      }
      return;
    }
    attach(el);
  };

  /** Depth-first scan used both for the initial pass and for added subtrees. */
  const scan = (node: Element) => {
    sync(node);
    for (const entry of REGISTRY) {
      for (const el of node.querySelectorAll(entry.selector)) {
        attach(el);
      }
    }
  };

  for (const entry of REGISTRY) {
    for (const el of root.querySelectorAll(entry.selector)) {
      attach(el);
    }
  }

  const observer = new MutationObserver((mutations) => {
    for (const mutation of mutations) {
      if (mutation.type === "childList") {
        for (const node of mutation.addedNodes) {
          if (node.nodeType === 1) {
            scan(node as Element);
          }
        }
        for (const node of mutation.removedNodes) {
          if (node.nodeType !== 1) {
            continue;
          }
          // A removed subtree's elements no longer match anything, but they
          // never re-enter `matches` lookup paths either — cancel by identity.
          const el = node as Element;
          detach(el);
          for (const record of [...tracked.values()]) {
            if (el.contains(record.element)) {
              detach(record.element);
            }
          }
        }
        continue;
      }
      // Attribute mutation: class/data-tone/data-status can move an element
      // in or out of a selector.
      const target = mutation.target;
      if (target.nodeType === 1) {
        sync(target as Element);
      }
    }
  });

  observer.observe(root.documentElement ?? root, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["class", "data-tone", "data-status"],
  });

  const applyActivityState = () => {
    const active = isActive();
    for (const record of tracked.values()) {
      if (record.element.closest("[data-animate-when-inactive]")) {
        continue;
      }
      if (active) {
        record.animation.play();
      } else {
        record.animation.pause();
      }
    }
  };

  const onVisibility = () => applyActivityState();
  const onFocusChange = () => applyActivityState();

  document.addEventListener("visibilitychange", onVisibility);
  window.addEventListener("blur", onFocusChange);
  window.addEventListener("focus", onFocusChange);
  applyActivityState();

  return () => {
    observer.disconnect();
    document.removeEventListener("visibilitychange", onVisibility);
    window.removeEventListener("blur", onFocusChange);
    window.removeEventListener("focus", onFocusChange);
    for (const record of tracked.values()) {
      record.animation.cancel();
    }
    tracked.clear();
  };
}
