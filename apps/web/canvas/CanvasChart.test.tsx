// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { CopyProvider } from "../copy/CopyProvider";
import { CanvasChart, type CanvasChartBlock } from "./CanvasChart";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

function block(
  chartType: "bar" | "line",
  values: readonly { name: string; values: number[] }[],
): CanvasChartBlock {
  return {
    kind: "chart",
    id: "weekly-activity",
    chart_type: chartType,
    labels: ["Alpha", "Beta", "Gamma"],
    series: values.map((series) => ({ name: series.name, values: [...series.values] })),
  };
}

async function render(input: CanvasChartBlock): Promise<void> {
  await act(async () =>
    root.render(
      <CopyProvider>
        <CanvasChart block={input} />
      </CopyProvider>,
    ),
  );
}

async function click(element: Element): Promise<void> {
  await act(async () => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

function tooltip(): HTMLElement | null {
  return container.querySelector(".canvas-chart__tooltip");
}

describe("CanvasChart table access", () => {
  it("offers every value through a keyboard-accessible table toggle", async () => {
    await render(block("line", [{ name: "Revenue", values: [1, 2, 4] }]));
    const toggle = container.querySelector<HTMLButtonElement>(".canvas-chart__table-toggle")!;
    expect(toggle.type).toBe("button");
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    toggle.focus();
    await act(async () => toggle.click());
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    const table = container.querySelector<HTMLTableElement>(".canvas-chart__table")!;
    expect(table).not.toBeNull();
    expect(table.textContent).toContain("Revenue");
    expect(table.textContent).toContain("Gamma");
    expect(table.textContent).toContain("4");
    await act(async () => toggle.click());
    expect(container.querySelector(".canvas-chart__svg")).not.toBeNull();
  });

  it("folds extra series explicitly and exposes Other in the legend and table", async () => {
    await render(block("bar", ["A", "B", "C", "D", "E"].map((name, index) => ({
      name,
      values: [index + 1, index + 1, index + 1],
    }))));
    expect(container.textContent).toContain("另有 2 组系列已汇总至「Other (2)」");
    expect(container.querySelector(".canvas-chart__legend")?.textContent).toContain("Other (2)");
    await click(container.querySelector(".canvas-chart__table-toggle")!);
    const table = container.querySelector(".canvas-chart__table")!;
    expect(table.textContent).toContain("Other (2)");
    // D=4 and E=5 sum to nine in the folded series.
    expect(table.textContent).toContain("9");
  });
});

describe("CanvasChart bar interaction", () => {
  it("shows the same bounded category/value tooltip on pointer and keyboard focus", async () => {
    await render(block("bar", [{ name: "Revenue", values: [12, -4, 0] }]));
    const mark = container.querySelector<SVGRectElement>('[data-testid="canvas-bar-0-0"]')!;
    await act(async () => {
      mark.dispatchEvent(new MouseEvent("pointermove", { bubbles: true }));
    });
    expect(tooltip()?.textContent).toContain("Alpha");
    expect(tooltip()?.textContent).toContain("12");
    expect(tooltip()?.textContent).toContain("Revenue");
    await act(async () => {
      mark.dispatchEvent(new MouseEvent("pointerleave", { bubbles: false }));
    });
    await act(async () => mark.focus());
    expect(mark.getAttribute("aria-describedby")).toBe(tooltip()?.id);
    expect(tooltip()?.textContent).toContain("12");
  });

  it("renders negative bars from the zero baseline and keeps all-zero data at zero", async () => {
    await render(block("bar", [{ name: "Revenue", values: [12, -4, 0] }]));
    const paths = Array.from(container.querySelectorAll(".canvas-chart__bar"));
    expect(paths).toHaveLength(3);
    expect(paths.every((path) => !path.getAttribute("d")?.includes("NaN"))).toBe(true);
    expect(paths[1]?.getAttribute("d")).toContain("Z");

    await render(block("bar", [{ name: "Zero", values: [0, 0, 0] }]));
    const zeroPaths = Array.from(container.querySelectorAll(".canvas-chart__bar"));
    expect(zeroPaths).toHaveLength(3);
    expect(container.querySelector(".canvas-chart__tick-label")?.textContent).toBe("0");
    expect(container.textContent).not.toContain("Infinity");
  });
});

describe("CanvasChart line interaction", () => {
  it("snaps pointer and keyboard navigation to X and lists every series value", async () => {
    await render(block("line", [
      { name: "Revenue", values: [10, 20, 30] },
      { name: "Cost", values: [4, 8, 12] },
    ]));
    const plot = container.querySelector<HTMLDivElement>(".canvas-chart__plot")!;
    plot.getBoundingClientRect = () => ({
      left: 100,
      width: 200,
      top: 0,
      right: 300,
      bottom: 200,
      height: 200,
      x: 100,
      y: 0,
      toJSON: () => ({}),
    });
    await act(async () => {
      plot.dispatchEvent(new MouseEvent("pointermove", { bubbles: true, clientX: 160 }));
    });
    expect(container.querySelector('[data-testid="canvas-chart-crosshair"]')).not.toBeNull();
    expect(tooltip()?.textContent).toContain("Beta");
    expect(tooltip()?.textContent).toContain("Revenue");
    expect(tooltip()?.textContent).toContain("Cost");
    expect(tooltip()?.textContent).toContain("20");
    expect(tooltip()?.textContent).toContain("8");

    await act(async () => plot.focus());
    await act(async () => {
      plot.dispatchEvent(new KeyboardEvent("keydown", { key: "Home", bubbles: true }));
    });
    expect(tooltip()?.textContent).toContain("Alpha");
    expect(tooltip()?.textContent).toContain("10");
    await act(async () => {
      plot.dispatchEvent(new KeyboardEvent("keydown", { key: "End", bubbles: true }));
    });
    expect(tooltip()?.textContent).toContain("Gamma");
    expect(tooltip()?.textContent).toContain("30");
  });

  it("uses clean finite geometry and selective endpoint labels for negative/all-zero series", async () => {
    await render(block("line", [{ name: "Balance", values: [-5, 0, 5] }]));
    const line = container.querySelector(".canvas-chart__line")!;
    expect(line.getAttribute("d")).not.toContain("NaN");
    expect(line.getAttribute("stroke-width")).toBe("2");
    expect(container.querySelectorAll(".canvas-chart__endpoint")).toHaveLength(1);

    await render(block("line", [{ name: "Zero", values: [0, 0, 0] }]));
    expect(container.querySelector(".canvas-chart__line")?.getAttribute("d")).not.toContain("NaN");
    expect(container.querySelector(".canvas-chart__end-label")?.textContent).toBe("0");
  });
});
