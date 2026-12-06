export const CANVAS_CHART_SERIES_LIMIT = 4;
export const CANVAS_TEXT_PREVIEW_LIMIT = 64 * 1024;

export interface ChartSeriesInput {
  readonly name: string;
  readonly values: readonly number[];
}

export interface NormalizedChartSeries {
  readonly name: string;
  readonly values: readonly (number | null)[];
}

export interface NormalizedChartData {
  readonly labels: readonly string[];
  readonly series: readonly NormalizedChartSeries[];
  readonly hasFiniteValues: boolean;
  readonly foldedSeriesCount: number;
}

export interface ChartDomain {
  readonly min: number;
  readonly max: number;
  readonly ticks: readonly number[];
  readonly empty: boolean;
  readonly allZero: boolean;
}

/** Bounds untrusted display text without changing its meaning into markup. */
export function boundedText(value: unknown, maximum = 80): string {
  const text = typeof value === "string" ? value : String(value ?? "");
  if (maximum <= 0) return "";
  const characters = Array.from(text);
  return characters.length <= maximum
    ? text
    : `${characters.slice(0, Math.max(0, maximum - 1)).join("")}…`;
}

export function boundedLabel(value: unknown, maximum = 80): string {
  return boundedText(typeof value === "string" ? value.trim() : value, maximum);
}

/**
 * Strips leaked internal subtask prompt headers or workbench control markers
 * that a model echoed into comparison cells, while leaving normal text intact.
 */
export function sanitizeCanvasComparisonCell(value: unknown): string {
  const raw = typeof value === "string" ? value : String(value ?? "");
  const cleaned = raw
    .replace(
      /^(?:(?:REVISE_CANVAS|DISTILL_SKILL|SUBTASK_PROMPT:|TASK_INSTRUCTIONS:|\[SUBTASK\]|\[ROLE:[^\]]+\]|##\s*(?:任务要求|Subtask prompt))\s*(?:\r?\n|$)|(?:SUBTASK_PROMPT:|TASK_INSTRUCTIONS:|\[SUBTASK\]|\[ROLE:[^\]]+\])\s+)/gimu,
      "",
    )
    .trim();
  return cleaned.length > 0 ? cleaned : "—";
}

/**
 * Keeps color slots stable. When more than four series arrive, the first three
 * keep their identities and every remaining series is summed into an explicit
 * Other series. Non-finite input survives as NaN for the normalization boundary.
 */
export function foldChartSeries(
  input: readonly ChartSeriesInput[],
  maximum = CANVAS_CHART_SERIES_LIMIT,
): ChartSeriesInput[] {
  const limit = Math.max(1, Math.floor(maximum));
  if (input.length <= limit) {
    return input.map((series) => ({ name: series.name, values: [...series.values] }));
  }
  const kept = input.slice(0, limit - 1).map((series) => ({
    name: series.name,
    values: [...series.values],
  }));
  const folded = input.slice(limit - 1);
  const length = folded.reduce((size, series) => Math.max(size, series.values.length), 0);
  const values = Array.from({ length }, (_, valueIndex) => {
    let total = 0;
    let found = false;
    for (const series of folded) {
      const value = series.values[valueIndex];
      if (typeof value === "number" && Number.isFinite(value)) {
        total += value;
        found = true;
      }
    }
    return found ? total : Number.NaN;
  });
  return [...kept, { name: `Other (${folded.length})`, values }];
}

/** Guards malformed lengths, names, labels, and non-finite values at the UI edge. */
export function normalizeChartData(
  labels: readonly string[],
  input: readonly ChartSeriesInput[],
): NormalizedChartData {
  const folded = foldChartSeries(input);
  const normalizedLabels = labels.map((label, index) =>
    boundedLabel(label, 60) || `Item ${index + 1}`,
  );
  const series = folded.map((item, seriesIndex) => ({
    name: boundedLabel(item.name, 80) || `Series ${seriesIndex + 1}`,
    values: normalizedLabels.map((_, valueIndex) => {
      const value = item.values[valueIndex];
      return typeof value === "number" && Number.isFinite(value) ? value : null;
    }),
  }));
  return {
    labels: normalizedLabels,
    series,
    hasFiniteValues: series.some((item) => item.values.some((value) => value !== null)),
    foldedSeriesCount: Math.max(0, input.length - CANVAS_CHART_SERIES_LIMIT + 1),
  };
}

/**
 * One shared Y domain, including an honest zero baseline. Nice 1/2/5 ticks cover
 * negative and positive values. Empty and all-zero data never invent a range.
 */
export function chartDomain(
  series: readonly { readonly values: readonly (number | null)[] }[],
): ChartDomain {
  const values = series.flatMap((item) =>
    item.values.filter((value): value is number => value !== null && Number.isFinite(value)),
  );
  if (values.length === 0) {
    return { min: 0, max: 0, ticks: [], empty: true, allZero: false };
  }
  if (values.every((value) => value === 0)) {
    return { min: 0, max: 0, ticks: [0], empty: false, allZero: true };
  }

  const observedMin = Math.min(0, ...values);
  const observedMax = Math.max(0, ...values);
  const observedRange = observedMax - observedMin;
  if (!Number.isFinite(observedRange) || observedRange <= 0) {
    return {
      min: observedMin,
      max: observedMax,
      ticks: Array.from(new Set([observedMin, 0, observedMax])),
      empty: false,
      allZero: false,
    };
  }
  const step = niceStep(observedRange / 4);
  const min = cleanZero(Math.floor(observedMin / step) * step);
  const max = cleanZero(Math.ceil(observedMax / step) * step);
  if (!Number.isFinite(min) || !Number.isFinite(max) || !Number.isFinite(step) || step <= 0) {
    return {
      min: observedMin,
      max: observedMax,
      ticks: Array.from(new Set([observedMin, 0, observedMax])),
      empty: false,
      allZero: false,
    };
  }
  const ticks: number[] = [];
  for (let index = 0; index < 32; index += 1) {
    const value = cleanZero(min + index * step);
    if (value > max + step * 1e-9) break;
    ticks.push(value);
  }
  if (ticks.length === 0 || Math.abs(ticks[0]! - min) > step * 1e-9) ticks.unshift(min);
  if (Math.abs(ticks.at(-1)! - max) > step * 1e-9) ticks.push(max);
  return { min, max, ticks, empty: false, allZero: false };
}

function niceStep(rawStep: number): number {
  if (!Number.isFinite(rawStep) || rawStep <= 0) return 1;
  const exponent = Math.floor(Math.log10(rawStep));
  const magnitude = 10 ** exponent;
  const fraction = rawStep / magnitude;
  const niceFraction = fraction <= 1 ? 1 : fraction <= 2 ? 2 : fraction <= 5 ? 5 : 10;
  return niceFraction * magnitude;
}

function cleanZero(value: number): number {
  return Object.is(value, -0) ? 0 : value;
}

export function chartY(
  value: number,
  domain: ChartDomain,
  plotTop: number,
  plotHeight: number,
): number {
  if (domain.max === domain.min) return plotTop + plotHeight;
  const ratio = (domain.max - value) / (domain.max - domain.min);
  return plotTop + Math.max(0, Math.min(1, ratio)) * plotHeight;
}

export function nearestChartIndex(
  clientX: number,
  bounds: { readonly left: number; readonly width: number },
  count: number,
): number | null {
  if (count <= 0) return null;
  if (!Number.isFinite(clientX) || !Number.isFinite(bounds.width) || bounds.width <= 0) return 0;
  const ratio = Math.max(0, Math.min(1, (clientX - bounds.left) / bounds.width));
  return Math.max(0, Math.min(count - 1, Math.round(ratio * (count - 1))));
}

/** Selective direct labels: colliding endpoints are left to the legend/tooltip. */
export function nonCollidingEndLabels<T extends { readonly y: number }>(
  points: readonly T[],
  minimumGap = 18,
): T[] {
  const selected: T[] = [];
  for (const point of [...points].sort((left, right) => left.y - right.y)) {
    if (selected.every((other) => Math.abs(other.y - point.y) >= minimumGap)) {
      selected.push(point);
    }
  }
  return selected;
}

export function formatChartValue(value: number | null | undefined): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return "—";
  if (Object.is(value, -0)) return "0";
  const absolute = Math.abs(value);
  return new Intl.NumberFormat("en-US", {
    notation: absolute >= 10_000 ? "compact" : "standard",
    maximumFractionDigits: absolute > 0 && absolute < 1 ? 3 : 2,
  }).format(value);
}

export function formatCanvasTimestamp(value: string): string {
  const date = new Date(value);
  if (!Number.isFinite(date.getTime())) return boundedText(value, 80);
  return new Intl.DateTimeFormat("en-US", {
    dateStyle: "medium",
    timeStyle: "short",
  }).format(date);
}

/** Every block key remains stable even if a malformed payload omits its ID. */
export function canvasBlockKey(
  block: { readonly id?: unknown; readonly kind?: unknown },
  index: number,
): string {
  const kind = typeof block.kind === "string" && block.kind ? block.kind : "unknown";
  const id = typeof block.id === "string" && block.id ? block.id : `index-${index}`;
  return `${kind}:${id}`;
}
