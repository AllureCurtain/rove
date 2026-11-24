import type { PromptBuildMetadata } from "../lib/rove-types";

/**
 * U6: the composer ring's popover decomposes the prompt into the regions the
 * runtime actually measured.
 *
 * `PromptBuildMetadata` carries serialized byte counts of disjoint prompt
 * regions — `stable_prefix_bytes` (the leading system-role block: system
 * prompt, working memory, compact summary), `history_bytes` (assistant and
 * tool messages — the conversation including tool results), and `total_bytes`
 * for the whole message list. The remainder (`total − prefix − history`) is
 * the current user turn plus framing. These are measured bytes of the request
 * the build assembled, not a proportioned guess, so the bar only ever
 * partitions a number the runtime published — it never invents a "tools"
 * segment, because tool schemas are not a measured prompt region (tool
 * *results* live inside the conversation bytes).
 *
 * The unit is bytes of serialized message JSON, and the bar is labeled as
 * such: it describes how the estimated prompt is composed, which is a related
 * but different quantity from the provider's billed `prompt_tokens`. A build
 * that carried no byte members renders no bar rather than a zero split.
 */

export type ContextSegmentKind = "system" | "conversation" | "turn";

export interface ContextSegment {
  kind: ContextSegmentKind;
  /** Measured serialized bytes of this prompt region. */
  bytes: number;
  /** Share of `total_bytes` in `[0, 1]`; the bar's fill for this segment. */
  share: number;
}

export interface ContextSegments {
  segments: ContextSegment[];
  /** Measured bytes of the whole request the segments partition. */
  totalBytes: number;
}

/**
 * Project one build's measured byte regions into the popover's bar.
 *
 * Returns `null` when the build carried none of the byte members — an older
 * runtime, or a record the decoder held back — because a bar of zeroes is not
 * a measurement either. A member that is present but inconsistent (a region
 * larger than the total, or a negative remainder) is clamped rather than
 * drawn inside-out: the counts came off one `messages` array, so they cannot
 * legitimately contradict, and a clamped view of them is still the build's own
 * numbers rather than a fabricated split.
 */
export function contextSegments(
  build: PromptBuildMetadata | undefined | null,
): ContextSegments | null {
  if (!build) {
    return null;
  }
  const { stable_prefix_bytes, history_bytes, total_bytes } = build;
  if (
    stable_prefix_bytes === undefined &&
    history_bytes === undefined &&
    total_bytes === undefined
  ) {
    return null;
  }
  const total = Math.max(0, total_bytes ?? 0);
  if (total === 0) {
    return null;
  }
  const system = Math.min(total, Math.max(0, stable_prefix_bytes ?? 0));
  const conversation = Math.min(total - system, Math.max(0, history_bytes ?? 0));
  const turn = total - system - conversation;
  return {
    totalBytes: total,
    segments: [
      { kind: "system", bytes: system, share: system / total },
      { kind: "conversation", bytes: conversation, share: conversation / total },
      { kind: "turn", bytes: turn, share: turn / total },
    ],
  };
}
