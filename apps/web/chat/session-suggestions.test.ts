import { describe, expect, it } from "vitest";

import {
  nextTurnEpoch,
  shouldFetchSuggestions,
  visibleSuggestions,
} from "./session-suggestions";

describe("nextTurnEpoch", () => {
  it("counts only the busy→idle edge", () => {
    expect(nextTurnEpoch(true, false, 0)).toBe(1);
    // Already idle, still idle, or a turn just starting: no new boundary.
    expect(nextTurnEpoch(false, false, 0)).toBe(0);
    expect(nextTurnEpoch(false, true, 0)).toBe(0);
    expect(nextTurnEpoch(true, true, 2)).toBe(2);
  });
});

describe("shouldFetchSuggestions", () => {
  it("requires the opt-in, a session, an idle edge, and an unfired boundary", () => {
    const fired = { sessionId: "s1", turnEpoch: 1 };
    // All gates pass for boundary 2.
    expect(shouldFetchSuggestions(true, "s1", false, 2, fired)).toBe(true);
    // Opt-out: no token spend.
    expect(shouldFetchSuggestions(false, "s1", false, 2, null)).toBe(false);
    // No session on screen.
    expect(shouldFetchSuggestions(true, null, false, 2, null)).toBe(false);
    // Still busy — the edge has not settled.
    expect(shouldFetchSuggestions(true, "s1", true, 2, null)).toBe(false);
    // The same boundary already fired.
    expect(shouldFetchSuggestions(true, "s1", false, 1, fired)).toBe(false);
    // A different session's fired marker does not dedup this one.
    expect(
      shouldFetchSuggestions(true, "s1", false, 1, {
        sessionId: "s2",
        turnEpoch: 1,
      }),
    ).toBe(true);
  });
});

describe("visibleSuggestions", () => {
  it("collapses the row once the draft holds text", () => {
    expect(visibleSuggestions(["a", "b"], "")).toEqual(["a", "b"]);
    expect(visibleSuggestions(["a"], "   ")).toEqual(["a"]);
    expect(visibleSuggestions(["a"], "typed")).toEqual([]);
    expect(visibleSuggestions([], "")).toEqual([]);
  });
});
