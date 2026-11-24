import { describe, expect, it } from "vitest";

import type { PromptBuildMetadata } from "../lib/rove-types";
import { contextSegments } from "./context-segments";

function build(overrides: Partial<PromptBuildMetadata> = {}): PromptBuildMetadata {
  return {
    prompt_hash: "sha256:prompt",
    stable_prefix_hash: "sha256:prefix",
    workspace_fingerprint: "sha256:workspace",
    tool_signature: "sha256:tools",
    token_estimate: 512,
    included_history_messages: 6,
    dropped_history_messages: 4,
    ...overrides,
  };
}

describe("contextSegments", () => {
  it("partitions the measured byte regions of the whole request", () => {
    const segments = contextSegments(
      build({
        stable_prefix_bytes: 2_000,
        history_bytes: 6_000,
        total_bytes: 10_000,
      }),
    );
    expect(segments).not.toBeNull();
    expect(segments!.totalBytes).toBe(10_000);
    expect(segments!.segments.map((segment) => segment.kind)).toEqual([
      "system",
      "conversation",
      "turn",
    ]);
    // The remainder is the current turn plus framing — the part of the total
    // the named regions did not claim, not an independently measured count.
    expect(segments!.segments.map((segment) => segment.bytes)).toEqual([
      2_000, 6_000, 2_000,
    ]);
    const shares = segments!.segments.map((segment) => segment.share);
    expect(shares.reduce((sum, share) => sum + share, 0)).toBeCloseTo(1);
  });

  it("returns null when the build carried no byte members", () => {
    // An older record predates the fields; a withheld one arrives without them.
    // Either way the honest view is no bar, not a split of zeroes.
    expect(contextSegments(build())).toBeNull();
    expect(contextSegments(null)).toBeNull();
    expect(contextSegments(undefined)).toBeNull();
  });

  it("returns null on a zero total rather than dividing by it", () => {
    expect(
      contextSegments(
        build({ stable_prefix_bytes: 0, history_bytes: 0, total_bytes: 0 }),
      ),
    ).toBeNull();
  });

  it("clamps regions that overshoot the total instead of drawing inside-out", () => {
    const segments = contextSegments(
      build({
        stable_prefix_bytes: 8_000,
        history_bytes: 8_000,
        total_bytes: 10_000,
      }),
    );
    expect(segments).not.toBeNull();
    expect(segments!.segments.map((segment) => segment.bytes)).toEqual([
      8_000, 2_000, 0,
    ]);
  });
});
