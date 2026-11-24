import type {
  ProductCostBreakdown,
  ProductModelUsage,
  ProductUsageDay,
} from "../product/product-api-types";

/**
 * Series-shaping helpers for the usage settings dashboard (U8).
 *
 * Everything here is pure — the component fetches a `ProductUsageResponse`
 * once per range and these helpers project it into chart-ready rows. Keeping
 * the math out of the component is what lets the vitest suite cover it without
 * a DOM.
 */

/** Largest stacked value one bar segment may render and still see its label. */
export interface TrendBar {
  date: string;
  /** Short `MM-DD` label for axis/heatmap cells. */
  label: string;
  promptTokens: number;
  completionTokens: number;
  cachedTokens: number;
  totalTokens: number;
  /** Stacked height as a 0..1 fraction of the window maximum. */
  height: number;
  /** Prompt fraction of this bar's total, 0..1. */
  promptShare: number;
  /** Completion fraction of this bar's total, 0..1. */
  completionShare: number;
  /** Cached fraction of this bar's total, 0..1. */
  cachedShare: number;
}

export interface ModelBar {
  model: string;
  totalTokens: number;
  promptTokens: number;
  completionTokens: number;
  costUsd: number | null;
  /** 0..1 fraction of the top model's total. */
  share: number;
}

/** GitHub-style intensity bucket 0..4 for the heatmap. */
export type HeatLevel = 0 | 1 | 2 | 3 | 4;

export interface HeatCell {
  date: string;
  level: HeatLevel;
  totalTokens: number;
}

export const USAGE_RANGE_OPTIONS = ["7d", "30d", "90d"] as const;
export type UsageRangeOption = (typeof USAGE_RANGE_OPTIONS)[number];

export function normalizeUsageRange(range?: string): UsageRangeOption {
  return (USAGE_RANGE_OPTIONS as readonly string[]).includes(range ?? "")
    ? (range as UsageRangeOption)
    : "30d";
}

/**
 * Trend rows for the stacked bar chart: each day's prompt/completion/cached
 * shares plus the bar's normalized height. Days with zero tokens keep height 0
 * so the heatmap and chart agree on "no usage".
 */
export function buildTrendBars(days: readonly ProductUsageDay[]): TrendBar[] {
  const max = days.reduce(
    (peak, day) => Math.max(peak, day.total_tokens),
    0,
  );
  return days.map((day) => {
    const total = day.total_tokens;
    const prompt = day.prompt_tokens;
    const completion = day.completion_tokens;
    const cached = day.cached_tokens;
    return {
      date: day.date,
      label: day.date.slice(5),
      promptTokens: prompt,
      completionTokens: completion,
      cachedTokens: cached,
      totalTokens: total,
      height: max > 0 ? total / max : 0,
      promptShare: total > 0 ? prompt / total : 0,
      completionShare: total > 0 ? completion / total : 0,
      cachedShare: total > 0 ? cached / total : 0,
    };
  });
}

/** Per-model rows normalized against the top model for the breakdown bars. */
export function buildModelBars(
  models: readonly ProductModelUsage[],
): ModelBar[] {
  const max = models.reduce(
    (peak, model) => Math.max(peak, model.total_tokens),
    0,
  );
  return models.map((model) => ({
    model: model.model,
    totalTokens: model.total_tokens,
    promptTokens: model.prompt_tokens,
    completionTokens: model.completion_tokens,
    costUsd: model.cost_usd ?? null,
    share: max > 0 ? model.total_tokens / max : 0,
  }));
}

/**
 * Intensity buckets for the contribution heatmap. Quartiles of the window max
 * give a stable five-step scale that does not shift with outliers the way a
 * percentile-of-nonzero scheme would.
 */
export function heatLevel(totalTokens: number, maxTokens: number): HeatLevel {
  if (totalTokens <= 0 || maxTokens <= 0) {
    return 0;
  }
  const ratio = totalTokens / maxTokens;
  if (ratio >= 0.75) {
    return 4;
  }
  if (ratio >= 0.5) {
    return 3;
  }
  if (ratio >= 0.25) {
    return 2;
  }
  return 1;
}

/**
 * Heatmap grid: the trailing `weeks × 7` cells ending on `endDate`, column per
 * week, so the grid renders exactly like a contribution graph. Days outside
 * the supplied series (the leading partial week) emit `null` placeholders.
 */
export function buildHeatmapGrid(
  days: readonly ProductUsageDay[],
  weeks = 5,
): (HeatCell | null)[][] {
  const byDate = new Map(days.map((day) => [day.date, day]));
  const startDate = days.length > 0 ? days[0].date : "";
  const endDate = days.length > 0 ? days[days.length - 1].date : "";
  const max = days.reduce(
    (peak, day) => Math.max(peak, day.total_tokens),
    0,
  );
  const end = endDate ? parseIsoDay(endDate) : null;
  if (!end) {
    return [];
  }
  // End the grid on Saturday of the end week so trailing empty cells are the
  // future days of this week, matching a contribution graph's layout. Cells
  // before the window's first day or after its last are void placeholders.
  const endColumnDay = end.getDay();
  const trailing = 6 - endColumnDay;
  const totalDays = weeks * 7;
  const firstOffset = totalDays - 1 - trailing;
  const grid: (HeatCell | null)[][] = [];
  for (let week = 0; week < weeks; week += 1) {
    const column: (HeatCell | null)[] = [];
    for (let weekday = 0; weekday < 7; weekday += 1) {
      const index = week * 7 + weekday;
      const offset = firstOffset - index;
      const date = addDays(end, -offset);
      const key = formatIsoDay(date);
      if (offset < 0 || key < startDate || key > endDate) {
        column.push(null);
        continue;
      }
      const day = byDate.get(key);
      const totalTokens = day?.total_tokens ?? 0;
      column.push({
        date: key,
        level: heatLevel(totalTokens, max),
        totalTokens,
      });
    }
    grid.push(column);
  }
  return grid;
}

function parseIsoDay(value: string): Date | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!match) {
    return null;
  }
  const date = new Date(
    Date.UTC(
      Number(match[1]),
      Number(match[2]) - 1,
      Number(match[3]),
    ),
  );
  return Number.isNaN(date.getTime()) ? null : date;
}

function addDays(date: Date, delta: number): Date {
  const next = new Date(date.getTime());
  next.setUTCDate(next.getUTCDate() + delta);
  return next;
}

function formatIsoDay(date: Date): string {
  const year = date.getUTCFullYear();
  const month = String(date.getUTCMonth() + 1).padStart(2, "0");
  const day = String(date.getUTCDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

/**
 * Cost label honoring the pricing honesty contract: `local_zero` is a real
 * `$0`, `unpriced`/absent is "unavailable", never an estimate.
 */
export function formatUsageCost(
  cost: ProductCostBreakdown | null | undefined,
  unavailable: string,
): string {
  if (!cost) {
    return unavailable;
  }
  if (
    cost.availability === "unpriced" ||
    cost.total_usd === undefined ||
    cost.total_usd === null
  ) {
    return unavailable;
  }
  if (cost.availability === "local_zero") {
    return `${cost.currency} 0.00`;
  }
  const digits = cost.total_usd > 0 && cost.total_usd < 0.01 ? 6 : 2;
  return `${cost.currency} ${cost.total_usd.toFixed(digits)}`;
}

/** Optional per-model cost: absent stays "—" so a missing price never prints as $0. */
export function formatModelCost(
  costUsd: number | null | undefined,
  currency: string,
): string {
  if (costUsd === null || costUsd === undefined) {
    return "—";
  }
  const digits = costUsd > 0 && costUsd < 0.01 ? 6 : 2;
  return `${currency} ${costUsd.toFixed(digits)}`;
}
