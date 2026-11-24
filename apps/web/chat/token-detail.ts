import type { Usage } from "../lib/rove-types";

/**
 * One assistant message's token burn, segmented for the hover popover (U12).
 *
 * The wire `Usage` carries four numbers — prompt, completion, total, and an
 * optional cached count inside the prompt — so the prompt row is split here
 * into the part the provider served from cache and the part it had to read.
 * `cached_tokens` absent means the provider did not report cache reads at all,
 * which is a different fact from a measured zero: the popover then renders the
 * prompt whole rather than a segmentation the server never made.
 */
export interface MessageTokenBreakdown {
  /** Prompt tokens the provider billed as input, cached reads included. */
  prompt: number;
  /** The share of `prompt` the provider read from its cache, or null when it did not say. */
  cached: number | null;
  /** `prompt - cached`, or the whole prompt when no cache read was reported. */
  uncached: number;
  /** Tokens the model wrote as its reply. */
  completion: number;
  /** The wire total: prompt plus completion as the provider counted it. */
  total: number;
  /**
   * Cache read share of the prompt, or null when the provider reported no
   * cache number at all — never a computed zero dressed up as a measurement.
   */
  cacheRatio: number | null;
}

/**
 * Project one message's wire usage into the popover's rows.
 *
 * Negative or missing members cannot arrive from the decoder but a hand-built
 * fixture can carry them; every member is clamped so a row never renders a
 * negative count, and `cached` is clamped into `prompt` so the uncached split
 * never goes below zero either.
 */
export function messageTokenBreakdown(usage: Usage | undefined | null): MessageTokenBreakdown | null {
  if (!usage) {
    return null;
  }
  const prompt = Math.max(0, usage.prompt_tokens);
  const completion = Math.max(0, usage.completion_tokens);
  const total = Math.max(0, usage.total_tokens);
  if (usage.cached_tokens === undefined || usage.cached_tokens === null) {
    return { prompt, cached: null, uncached: prompt, completion, total, cacheRatio: null };
  }
  const cached = Math.min(prompt, Math.max(0, usage.cached_tokens));
  return {
    prompt,
    cached,
    uncached: prompt - cached,
    completion,
    total,
    cacheRatio: prompt === 0 ? null : cached / prompt,
  };
}
