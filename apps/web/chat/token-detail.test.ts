import { describe, expect, it } from "vitest";

import { messageTokenBreakdown } from "./token-detail";

describe("messageTokenBreakdown", () => {
  it("splits the prompt into cached and uncached reads", () => {
    const breakdown = messageTokenBreakdown({
      prompt_tokens: 1_000,
      completion_tokens: 200,
      total_tokens: 1_200,
      cached_tokens: 600,
    });

    expect(breakdown).toEqual({
      prompt: 1_000,
      cached: 600,
      uncached: 400,
      completion: 200,
      total: 1_200,
      cacheRatio: 0.6,
    });
  });

  it("treats an absent cache report as unknown, not a measured zero", () => {
    // A provider that never reported cache reads leaves the wire member
    // absent; the popover must not draw a "0% cache hit" row for it.
    const breakdown = messageTokenBreakdown({
      prompt_tokens: 500,
      completion_tokens: 100,
      total_tokens: 600,
    });

    expect(breakdown).toEqual({
      prompt: 500,
      cached: null,
      uncached: 500,
      completion: 100,
      total: 600,
      cacheRatio: null,
    });
  });

  it("reports no hit rate when the prompt itself was empty", () => {
    const breakdown = messageTokenBreakdown({
      prompt_tokens: 0,
      completion_tokens: 40,
      total_tokens: 40,
      cached_tokens: 0,
    });

    // Dividing 0/0 would render NaN% — a readout, not a measurement.
    expect(breakdown?.cacheRatio).toBeNull();
    expect(breakdown?.cached).toBe(0);
    expect(breakdown?.uncached).toBe(0);
  });

  it("clamps a cache read wider than the prompt instead of going negative", () => {
    // A contradictory record is still a record the UI received; the rows are
    // clamped so the split never claims a negative uncached share.
    const breakdown = messageTokenBreakdown({
      prompt_tokens: 100,
      completion_tokens: 10,
      total_tokens: 110,
      cached_tokens: 250,
    });

    expect(breakdown?.cached).toBe(100);
    expect(breakdown?.uncached).toBe(0);
    expect(breakdown?.cacheRatio).toBe(1);
  });

  it("returns null when the message carried no usage at all", () => {
    expect(messageTokenBreakdown(undefined)).toBeNull();
    expect(messageTokenBreakdown(null)).toBeNull();
  });
});
