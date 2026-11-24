// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { createTranslator } from "../copy";
import type { ProductApiClient } from "../product/product-client";
import type { ProductUsageResponse } from "../product/product-api-types";
import { UsageSettings } from "./UsageSettings";
import {
  buildHeatmapGrid,
  buildModelBars,
  buildTrendBars,
  formatModelCost,
  formatUsageCost,
  heatLevel,
  normalizeUsageRange,
} from "./usage-dashboard-model";

function makeDay(
  date: string,
  prompt: number,
  completion: number,
  cached = 0,
) {
  return {
    date,
    prompt_tokens: prompt,
    completion_tokens: completion,
    cached_tokens: cached,
    total_tokens: prompt + completion,
  };
}

function makeUsage(
  overrides: Partial<ProductUsageResponse> = {},
): ProductUsageResponse {
  return {
    start_date: "2026-10-24",
    end_date: "2026-11-22",
    range_days: 30,
    days: [makeDay("2026-11-22", 100, 50)],
    models: [
      {
        model: "claude-sonnet-4-5",
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
        cost_usd: 0.01,
      },
    ],
    totals: {
      prompt_tokens: 100,
      completion_tokens: 50,
      total_tokens: 150,
      cached_tokens: 0,
    },
    totals_cost: {
      currency: "USD",
      availability: "priced",
      total_usd: 0.01,
    },
    runs_counted: 1,
    partial_reasons: [],
    ...overrides,
  };
}

function clientReturning(
  usage: ProductUsageResponse | Error,
): ProductApiClient {
  const getProductUsage = vi.fn(() =>
    usage instanceof Error
      ? Promise.reject(usage)
      : Promise.resolve(usage),
  );
  return { getProductUsage } as unknown as ProductApiClient;
}

describe("usage-dashboard-model", () => {
  it("normalizes the range against the offered options", () => {
    expect(normalizeUsageRange("7d")).toBe("7d");
    expect(normalizeUsageRange("90d")).toBe("90d");
    expect(normalizeUsageRange("999d")).toBe("30d");
    expect(normalizeUsageRange(undefined)).toBe("30d");
  });

  it("builds trend bars normalized to the window max", () => {
    const bars = buildTrendBars([
      makeDay("2026-11-20", 50, 50),
      makeDay("2026-11-21", 0, 0),
      makeDay("2026-11-22", 150, 50),
    ]);
    expect(bars).toHaveLength(3);
    expect(bars[0].height).toBe(0.5);
    expect(bars[1].height).toBe(0);
    expect(bars[1].promptShare).toBe(0);
    expect(bars[2].height).toBe(1);
    expect(bars[2].promptShare).toBe(0.75);
    expect(bars[0].label).toBe("11-20");
  });

  it("builds model rows sorted-share fractions and nullable cost", () => {
    const rows = buildModelBars([
      {
        model: "claude-sonnet-4-5",
        prompt_tokens: 600,
        completion_tokens: 300,
        total_tokens: 900,
        cost_usd: 0.06,
      },
      {
        model: "mystery-x",
        prompt_tokens: 300,
        completion_tokens: 0,
        total_tokens: 300,
      },
    ]);
    expect(rows[0].share).toBe(1);
    expect(rows[1].share).toBeCloseTo(1 / 3);
    expect(rows[0].costUsd).toBe(0.06);
    expect(rows[1].costUsd).toBeNull();
  });

  it("buckets heat levels into quartiles of the max", () => {
    expect(heatLevel(0, 100)).toBe(0);
    expect(heatLevel(10, 100)).toBe(1);
    expect(heatLevel(30, 100)).toBe(2);
    expect(heatLevel(60, 100)).toBe(3);
    expect(heatLevel(90, 100)).toBe(4);
    expect(heatLevel(10, 0)).toBe(0);
  });

  it("lays the heatmap out in week columns ending on the last day", () => {
    const days = [
      makeDay("2026-11-16", 10, 10),
      makeDay("2026-11-22", 20, 20),
    ];
    const grid = buildHeatmapGrid(days, 5);
    expect(grid).toHaveLength(5);
    for (const column of grid) {
      expect(column).toHaveLength(7);
    }
    // 2026-11-22 is a Sunday: it lands at the top of the last column and the
    // rest of that week is the future — null placeholders, not zero cells.
    const last = grid[grid.length - 1];
    expect(last[0]?.date).toBe("2026-11-22");
    expect(last[0]?.level).toBe(4);
    expect(last[6]).toBeNull();
    // Days before the window's first date are void too.
    const firstColumn = grid[0];
    expect(
      firstColumn.filter((cell) => cell === null).length,
    ).toBeGreaterThan(0);
  });

  it("honors the cost honesty contract", () => {
    expect(formatUsageCost(undefined, "n/a")).toBe("n/a");
    expect(
      formatUsageCost(
        {
          currency: "USD",
          availability: "unpriced",
        },
        "n/a",
      ),
    ).toBe("n/a");
    expect(
      formatUsageCost(
        { currency: "USD", availability: "local_zero", total_usd: 0 },
        "n/a",
      ),
    ).toBe("USD 0.00");
    expect(
      formatUsageCost(
        { currency: "USD", availability: "priced", total_usd: 0.0042 },
        "n/a",
      ),
    ).toBe("USD 0.004200");
    expect(formatModelCost(null, "USD")).toBe("—");
    expect(formatModelCost(1.5, "USD")).toBe("USD 1.50");
  });
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
    true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

async function render(client: ProductApiClient) {
  await act(async () => {
    root.render(
      <CopyProvider>
        <UsageSettings client={client} />
      </CopyProvider>,
    );
  });
}

describe("UsageSettings", () => {
  it("renders the section shell with range options and loading state", () => {
    const html = renderToStaticMarkup(
      <CopyProvider>
        <UsageSettings
          client={clientReturning(makeUsage())}
        />
      </CopyProvider>,
    );
    const t = createTranslator("zh-CN");
    expect(html).toContain(t("settings.sectionUsage"));
    expect(html).toContain(t("settings.usage.loading"));
    expect(html).toContain('data-active="true"');
    expect(html).toContain("30 天");
  });

  it("renders totals, trend, models, and heatmap when data arrives", async () => {
    await render(clientReturning(makeUsage()));
    const t = createTranslator("zh-CN");
    expect(container.textContent).toContain(t("settings.usage.totalsTitle"));
    expect(container.textContent).toContain("150");
    expect(container.textContent).toContain("USD 0.01");
    expect(container.textContent).toContain("claude-sonnet-4-5");
    expect(container.textContent).toContain(t("settings.usage.trendTitle"));
    expect(container.textContent).toContain(t("settings.usage.heatmapTitle"));
    expect(container.querySelectorAll(".usage-heatmap__cell").length)
      .toBeGreaterThan(0);
    expect(container.querySelectorAll(".usage-trend rect").length)
      .toBeGreaterThan(0);
  });

  it("renders the empty state when no runs were counted", async () => {
    await render(
      clientReturning(
        makeUsage({
          days: [],
          models: [],
          runs_counted: 0,
          totals: {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: 0,
          },
          totals_cost: {
            currency: "USD",
            availability: "local_zero",
            total_usd: 0,
          },
        }),
      ),
    );
    const t = createTranslator("zh-CN");
    expect(container.textContent).toContain(t("settings.usage.empty"));
    expect(container.textContent).not.toContain(t("settings.usage.totalsTitle"));
  });

  it("renders the error state when the load fails", async () => {
    await render(clientReturning(new Error("boom")));
    const t = createTranslator("zh-CN");
    expect(container.textContent).toContain(t("settings.usage.loadError"));
    expect(container.textContent).not.toContain("boom");
  });

  it("requests a different window when the range selector changes", async () => {
    const client = clientReturning(makeUsage());
    await render(client);
    const button = container.querySelector<HTMLButtonElement>(
      '.settings-segmented button[aria-pressed="false"]',
    );
    expect(button).not.toBeNull();
    await act(async () => {
      button!.click();
    });
    expect(client.getProductUsage).toHaveBeenCalledWith("7d");
  });
});
