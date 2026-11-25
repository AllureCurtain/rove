/**
 * Timing of the pending-interaction plate's enter/exit (design §6).
 *
 * The motion itself is CSS — `pending-interaction-slot` transitions opacity
 * and a 12px rise on the `--motion-duration-collapse` clock — but the exit
 * needs the element to stay mounted until its transition has finished, and
 * only the browser knows exactly when that is. One transitionend on the slot
 * lands it; a fallback timer covers everything else (zero-duration
 * transitions under prefers-reduced-motion still fire the event, but a
 * display:none subtree or an interrupted transition never does).
 */

/** Reads the slot's resolved exit length so the timer can never drift from the token. */
export function readSlotExitTimeoutMs(element: HTMLElement): number {
  const style = window.getComputedStyle(element);
  const durations = style.transitionDuration.split(",").map(parseTimeToMs);
  const delays = style.transitionDelay.split(",").map(parseTimeToMs);
  return Math.max(0, ...durations.map((duration, index) => duration + (delays[index] ?? 0))) + 80;
}

function parseTimeToMs(value: string): number {
  const trimmed = value.trim();
  if (trimmed.endsWith("ms")) {
    return Number.parseFloat(trimmed) || 0;
  }
  if (trimmed.endsWith("s")) {
    return (Number.parseFloat(trimmed) || 0) * 1000;
  }
  return 0;
}
