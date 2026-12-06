import { describe, expect, it } from "vitest";

import {
  boundedText,
  chartDomain,
  chartY,
  foldChartSeries,
  nearestChartIndex,
  nonCollidingEndLabels,
  normalizeChartData,
  sanitizeCanvasComparisonCell,
} from "./canvas-utils";

describe("foldChartSeries", () => {
  it("keeps the first three identities and explicitly folds every extra series into Other", () => {
    const input = ["A", "B", "C", "D", "E", "F"].map((name, index) => ({
      name,
      values: [index + 1, (index + 1) * -1],
    }));
    const folded = foldChartSeries(input);
    expect(folded.map((series) => series.name)).toEqual(["A", "B", "C", "Other (3)"]);
    expect(folded[3]?.values).toEqual([15, -15]);
    expect(folded.slice(0, 3).map((series) => series.values)).toEqual(
      input.slice(0, 3).map((series) => series.values),
    );
  });

  it("does not reorder or recolor a small series list", () => {
    const input = [
      { name: "Second", values: [2] },
      { name: "First", values: [1] },
    ];
    expect(foldChartSeries(input)).toEqual(input);
  });
});

describe("normalizeChartData", () => {
  it("guards malformed lengths and non-finite values without failing the render", () => {
    const data = normalizeChartData(["A", "B", "C"], [
      { name: "  ", values: [1, Number.NaN] },
      { name: "Long", values: [3, 4, 5, 999] },
    ]);
    expect(data.series[0]).toEqual({ name: "Series 1", values: [1, null, null] });
    expect(data.series[1]).toEqual({ name: "Long", values: [3, 4, 5] });
    expect(data.hasFiniteValues).toBe(true);
  });

  it("reports an all-missing chart as empty", () => {
    const data = normalizeChartData(["A"], [{ name: "Bad", values: [Number.POSITIVE_INFINITY] }]);
    expect(data.hasFiniteValues).toBe(false);
    expect(chartDomain(data.series).empty).toBe(true);
  });
});

describe("chartDomain", () => {
  it("uses one clean zero-aware domain for negative and positive values", () => {
    const domain = chartDomain([{ values: [-10, -5, 0, 15] }]);
    expect(domain.min).toBeLessThanOrEqual(-10);
    expect(domain.max).toBeGreaterThanOrEqual(15);
    expect(domain.ticks).toContain(0);
    expect(domain.ticks.some((tick) => tick < 0)).toBe(true);
    expect(domain.ticks.some((tick) => tick > 0)).toBe(true);
    expect(domain.ticks).toEqual([...domain.ticks].sort((a, b) => a - b));
  });

  it("does not invent a nonzero range for all-zero data", () => {
    const domain = chartDomain([{ values: [0, 0, -0] }]);
    expect(domain).toMatchObject({ min: 0, max: 0, ticks: [0], empty: false, allZero: true });
    expect(chartY(0, domain, 20, 200)).toBe(220);
  });

  it("keeps every tick finite for large and small magnitudes", () => {
    for (const values of [[1e-6, 2e-6], [-1e9, 1e9], [5], [-5]]) {
      const domain = chartDomain([{ values }]);
      expect(domain.ticks.length).toBeGreaterThan(0);
      expect(domain.ticks.every(Number.isFinite)).toBe(true);
    }
  });
});

describe("interaction helpers", () => {
  it("snaps to the nearest X and clamps both ends", () => {
    expect(nearestChartIndex(110, { left: 100, width: 200 }, 3)).toBe(0);
    expect(nearestChartIndex(200, { left: 100, width: 200 }, 3)).toBe(1);
    expect(nearestChartIndex(310, { left: 100, width: 200 }, 3)).toBe(2);
    expect(nearestChartIndex(100, { left: 100, width: 0 }, 3)).toBe(0);
    expect(nearestChartIndex(100, { left: 100, width: 200 }, 0)).toBeNull();
  });

  it("drops colliding direct labels instead of stacking them", () => {
    const labels = nonCollidingEndLabels([
      { name: "A", y: 100 },
      { name: "B", y: 105 },
      { name: "C", y: 130 },
    ]);
    expect(labels.map((label) => label.name)).toEqual(["A", "C"]);
  });
});

describe("boundedText", () => {
  it("bounds untrusted strings as data rather than interpreting HTML", () => {
    expect(boundedText("<img src=x onerror=alert(1)>", 1000)).toBe("<img src=x onerror=alert(1)>");
    expect(boundedText("abcdef", 4)).toBe("abc…");
  });
});

describe("sanitizeCanvasComparisonCell", () => {
  it("strips leaked subtask prompt headers and control prefixes without hiding real content", () => {
    expect(sanitizeCanvasComparisonCell("SUBTASK_PROMPT:\n482 MWh in Q3")).toBe("482 MWh in Q3");
    expect(sanitizeCanvasComparisonCell("[SUBTASK] Compare solar vs wind")).toBe("Compare solar vs wind");
    expect(sanitizeCanvasComparisonCell("REVISE_CANVAS\nUpdated summary")).toBe("Updated summary");
    expect(sanitizeCanvasComparisonCell("## 任务要求\n检查边界")).toBe("检查边界");
    expect(sanitizeCanvasComparisonCell("SUBTASK_PROMPT:")).toBe("—");
    expect(sanitizeCanvasComparisonCell("$12,500 · +14%")).toBe("$12,500 · +14%");
  });
});
