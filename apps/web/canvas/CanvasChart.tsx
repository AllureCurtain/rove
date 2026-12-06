"use client";

import {
  useEffect,
  useId,
  useMemo,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from "react";

import type { components } from "../generated/api-types";
import { useCopy } from "../copy/CopyProvider";
import {
  boundedLabel,
  chartDomain,
  chartY,
  formatChartValue,
  nearestChartIndex,
  nonCollidingEndLabels,
  normalizeChartData,
  type NormalizedChartSeries,
} from "./canvas-utils";

export type CanvasChartBlock = Extract<
  components["schemas"]["CanvasBlock"],
  { kind: "chart" }
>;

export interface CanvasChartProps {
  block: CanvasChartBlock;
}

interface ActiveDatum {
  readonly index: number;
  readonly seriesIndex?: number;
}

const VIEW_WIDTH = 760;
const VIEW_HEIGHT = 340;
const PLOT_LEFT = 64;
const PLOT_RIGHT = 144;
const PLOT_TOP = 24;
const PLOT_BOTTOM = 58;
const PLOT_WIDTH = VIEW_WIDTH - PLOT_LEFT - PLOT_RIGHT;
const PLOT_HEIGHT = VIEW_HEIGHT - PLOT_TOP - PLOT_BOTTOM;
const MAX_BAR_WIDTH = 24;
const BAR_GAP = 2;

export function chartSeriesColor(slot: number): string {
  return `var(--cp-chart-${Math.max(0, Math.min(3, slot)) + 1})`;
}

/** Accessible chart + table twin. Tooltip detail never replaces the table. */
export function CanvasChart({ block }: CanvasChartProps) {
  const { t } = useCopy();
  const reactId = useId();
  const tableId = `canvas-chart-table-${reactId}`;
  const tooltipId = `canvas-chart-tooltip-${reactId}`;
  const titleId = `canvas-chart-title-${reactId}`;
  const data = useMemo(
    () => normalizeChartData(block.labels, block.series),
    [block.labels, block.series],
  );
  const domain = useMemo(() => chartDomain(data.series), [data.series]);
  const [showTable, setShowTable] = useState(false);
  const [active, setActive] = useState<ActiveDatum | null>(null);
  const chartType = block.chart_type;

  useEffect(() => setActive(null), [block]);

  function xFor(index: number): number {
    if (data.labels.length <= 1) return PLOT_LEFT + PLOT_WIDTH / 2;
    return PLOT_LEFT + (index / (data.labels.length - 1)) * PLOT_WIDTH;
  }

  function categoryX(index: number): number {
    return PLOT_LEFT + (index + 0.5) * (PLOT_WIDTH / Math.max(1, data.labels.length));
  }

  function yFor(value: number): number {
    return chartY(value, domain, PLOT_TOP, PLOT_HEIGHT);
  }

  function activateLineIndex(index: number | null) {
    if (index === null) return;
    setActive({ index });
  }

  function onLinePointerMove(event: ReactPointerEvent<HTMLDivElement>) {
    if (chartType !== "line") return;
    const bounds = event.currentTarget.getBoundingClientRect();
    const plotBounds = {
      left: bounds.left + (PLOT_LEFT / VIEW_WIDTH) * bounds.width,
      width: (PLOT_WIDTH / VIEW_WIDTH) * bounds.width,
    };
    activateLineIndex(nearestChartIndex(event.clientX, plotBounds, data.labels.length));
  }

  function onLineKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    if (chartType !== "line" || data.labels.length === 0) return;
    const current = active?.index ?? data.labels.length - 1;
    const next =
      event.key === "ArrowLeft"
        ? Math.max(0, current - 1)
        : event.key === "ArrowRight"
          ? Math.min(data.labels.length - 1, current + 1)
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? data.labels.length - 1
              : null;
    if (next === null) return;
    event.preventDefault();
    activateLineIndex(next);
  }

  const activeLabel = active === null ? null : data.labels[active.index];
  const activeBarSeries =
    chartType === "bar" && active?.seriesIndex !== undefined
      ? data.series[active.seriesIndex]
      : null;
  const activeBarValue =
    active && activeBarSeries ? (activeBarSeries.values[active.index] ?? null) : null;

  return (
    <section className="canvas-chart" data-chart-type={chartType} aria-labelledby={titleId}>
      <div className="canvas-chart__heading">
        <h3 id={titleId}>{boundedLabel(humanizeIdentifier(block.id), 100)}</h3>
        <button
          type="button"
          className="canvas-chart__table-toggle secondary"
          aria-pressed={showTable}
          aria-controls={tableId}
          onClick={() => {
            setActive(null);
            setShowTable((value) => !value);
          }}
        >
          {showTable ? t("canvas.chart.showChart") : t("canvas.chart.showTable")}
        </button>
      </div>

      {data.foldedSeriesCount > 0 ? (
        <p className="canvas-chart__fold-note" role="note">
          {t("canvas.chart.foldNote", {
            count: data.foldedSeriesCount,
            other: `Other (${data.foldedSeriesCount})`,
          })}
        </p>
      ) : null}

      {data.series.length >= 2 ? (
        <ul className="canvas-chart__legend" aria-label={t("canvas.chart.legendAria")}>
          {data.series.map((series, seriesIndex) => (
            <li key={`${seriesIndex}:${series.name}`}>
              <span
                className={`canvas-chart__legend-mark canvas-chart__legend-mark--${chartType}`}
                style={legendMarkStyle(chartType, seriesIndex)}
                aria-hidden="true"
              />
              <span>{series.name}</span>
            </li>
          ))}
        </ul>
      ) : null}

      {!data.hasFiniteValues ? (
        <p className="canvas-chart__empty" role="status">
          {t("canvas.chart.noFiniteValues")}
        </p>
      ) : null}

      {!showTable && data.labels.length > 0 && data.series.length > 0 ? (
        <div
          className="canvas-chart__plot"
          tabIndex={chartType === "line" ? 0 : undefined}
          role="group"
          aria-label={
            chartType === "line"
              ? t("canvas.chart.lineExplorerAria")
              : t("canvas.chart.barExplorerAria")
          }
          aria-describedby={active ? tooltipId : undefined}
          onPointerMove={onLinePointerMove}
          onPointerLeave={(event) => {
            if (chartType === "line" && document.activeElement !== event.currentTarget) {
              setActive(null);
            }
          }}
          onFocus={() => {
            if (chartType === "line") activateLineIndex(active?.index ?? data.labels.length - 1);
          }}
          onBlur={(event) => {
            if (chartType === "line" && !event.currentTarget.contains(event.relatedTarget)) {
              setActive(null);
            }
          }}
          onKeyDown={onLineKeyDown}
        >
          <svg
            className="canvas-chart__svg"
            viewBox={`0 0 ${VIEW_WIDTH} ${VIEW_HEIGHT}`}
            role="group"
            aria-label={t("canvas.chart.chartAria", {
              type: chartType === "line" ? t("canvas.chart.lineChartWord") : t("canvas.chart.barChartWord"),
              id: block.id,
            })}
          >
            <title>
              {t("canvas.chart.chartAria", {
                type: chartType === "line" ? t("canvas.chart.lineChartWord") : t("canvas.chart.barChartWord"),
                id: block.id,
              })}
            </title>
            {domain.ticks.map((tick) => {
              const y = yFor(tick);
              return (
                <g className="canvas-chart__tick" key={tick}>
                  <line
                    className="canvas-chart__gridline"
                    x1={PLOT_LEFT}
                    x2={PLOT_LEFT + PLOT_WIDTH}
                    y1={y}
                    y2={y}
                    stroke="var(--cp-border-soft)"
                    strokeWidth={1}
                  />
                  <text
                    className="canvas-chart__tick-label"
                    x={PLOT_LEFT - 10}
                    y={y + 4}
                    textAnchor="end"
                    fill="var(--cp-muted)"
                  >
                    {formatChartValue(tick)}
                  </text>
                </g>
              );
            })}
            <line
              className="canvas-chart__baseline"
              x1={PLOT_LEFT}
              x2={PLOT_LEFT + PLOT_WIDTH}
              y1={yFor(0)}
              y2={yFor(0)}
              stroke="var(--cp-border-strong)"
              strokeWidth={1}
            />

            {chartType === "bar" ? (
              <BarMarks
                data={data.series}
                labels={data.labels}
                active={active}
                yFor={yFor}
                tooltipId={tooltipId}
                onActivate={setActive}
              />
            ) : (
              <LineMarks data={data.series} xFor={xFor} yFor={yFor} />
            )}

            {chartType === "line" && active ? (
              <line
                className="canvas-chart__crosshair"
                data-testid="canvas-chart-crosshair"
                x1={xFor(active.index)}
                x2={xFor(active.index)}
                y1={PLOT_TOP}
                y2={PLOT_TOP + PLOT_HEIGHT}
                stroke="var(--cp-muted)"
                strokeWidth={1}
                pointerEvents="none"
              />
            ) : null}

            <XAxisLabels labels={data.labels} xFor={chartType === "bar" ? categoryX : xFor} />
          </svg>

          {active && activeLabel !== null ? (
            <div
              id={tooltipId}
              className="canvas-chart__tooltip"
              role="tooltip"
              style={{ left: `${tooltipLeft(chartType === "bar" ? categoryX(active.index) : xFor(active.index))}%` }}
            >
              <strong className="canvas-chart__tooltip-label">{activeLabel}</strong>
              {chartType === "line" ? (
                <ul>
                  {data.series.map((series, seriesIndex) => (
                    <li key={`${seriesIndex}:${series.name}`}>
                      <span
                        className="canvas-chart__tooltip-key"
                        style={{ borderTopColor: chartSeriesColor(seriesIndex) }}
                        aria-hidden="true"
                      />
                      <strong>{formatChartValue(series.values[active.index])}</strong>
                      <span>{series.name}</span>
                    </li>
                  ))}
                </ul>
              ) : activeBarSeries ? (
                <p>
                  <strong>{formatChartValue(activeBarValue)}</strong>{" "}
                  <span>{activeBarSeries.name}</span>
                </p>
              ) : null}
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="canvas-chart__table-wrap" id={tableId} hidden={!showTable}>
        <table className="canvas-chart__table">
          <caption>
            {t("canvas.chart.tableCaption", {
              name: boundedLabel(humanizeIdentifier(block.id), 100),
            })}
          </caption>
          <thead>
            <tr>
              <th scope="col">{t("canvas.chart.labelColumn")}</th>
              {data.series.map((series, index) => (
                <th scope="col" key={`${index}:${series.name}`}>{series.name}</th>
              ))}
            </tr>
          </thead>
          <tbody>
            {data.labels.map((label, labelIndex) => (
              <tr key={`${labelIndex}:${label}`}>
                <th scope="row">{label}</th>
                {data.series.map((series, seriesIndex) => (
                  <td key={`${seriesIndex}:${series.name}`}>
                    {formatChartValue(series.values[labelIndex])}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

function BarMarks({
  data,
  labels,
  active,
  yFor,
  tooltipId,
  onActivate,
}: {
  data: readonly NormalizedChartSeries[];
  labels: readonly string[];
  active: ActiveDatum | null;
  yFor: (value: number) => number;
  tooltipId: string;
  onActivate: (value: ActiveDatum | null) => void;
}) {
  const baseline = yFor(0);
  const categorySlot = PLOT_WIDTH / Math.max(1, labels.length);
  const seriesSlot = categorySlot / Math.max(1, data.length);
  const width = Math.max(0, Math.min(MAX_BAR_WIDTH, seriesSlot - BAR_GAP));
  return (
    <g className="canvas-chart__bars">
      {data.map((series, seriesIndex) =>
        series.values.map((value, index) => {
          if (value === null) return null;
          const x = PLOT_LEFT + index * categorySlot + seriesIndex * seriesSlot +
            Math.max(0, (seriesSlot - width) / 2);
          const valueY = yFor(value);
          const selected = active?.index === index && active.seriesIndex === seriesIndex;
          const hitWidth = Math.max(width, Math.min(MAX_BAR_WIDTH, seriesSlot));
          const hitX = x + width / 2 - hitWidth / 2;
          const hitY = Math.min(baseline, valueY) - 8;
          const hitHeight = Math.max(24, Math.abs(baseline - valueY) + 16);
          return (
            <g key={`${seriesIndex}:${index}`} className="canvas-chart__bar-group">
              <path
                className="canvas-chart__bar"
                data-active={selected || undefined}
                d={barPath(x, width, baseline, valueY)}
                fill={chartSeriesColor(seriesIndex)}
                pointerEvents="none"
              />
              <rect
                className="canvas-chart__bar-hit"
                data-testid={`canvas-bar-${seriesIndex}-${index}`}
                x={hitX}
                y={hitY}
                width={hitWidth}
                height={hitHeight}
                fill="none"
                pointerEvents="all"
                tabIndex={0}
                role="img"
                aria-label={`${labels[index]}, ${series.name}: ${formatChartValue(value)}`}
                aria-describedby={selected ? tooltipId : undefined}
                onPointerMove={() => onActivate({ index, seriesIndex })}
                onPointerLeave={(event) => {
                  if (document.activeElement !== event.currentTarget) onActivate(null);
                }}
                onFocus={() => onActivate({ index, seriesIndex })}
                onBlur={() => onActivate(null)}
              />
            </g>
          );
        }),
      )}
    </g>
  );
}

function LineMarks({
  data,
  xFor,
  yFor,
}: {
  data: readonly NormalizedChartSeries[];
  xFor: (index: number) => number;
  yFor: (value: number) => number;
}) {
  const endpoints = data.flatMap((series, seriesIndex) => {
    const valueIndex = lastFiniteIndex(series.values);
    if (valueIndex === null) return [];
    const value = series.values[valueIndex]!;
    return [{ seriesIndex, valueIndex, value, y: yFor(value) }];
  });
  const visibleLabels = new Set(
    nonCollidingEndLabels(endpoints).map((point) => point.seriesIndex),
  );
  return (
    <g className="canvas-chart__lines">
      {data.map((series, seriesIndex) => {
        const color = chartSeriesColor(seriesIndex);
        const endpoint = endpoints.find((point) => point.seriesIndex === seriesIndex);
        return (
          <g key={`${seriesIndex}:${series.name}`} className="canvas-chart__line-series">
            <path
              className="canvas-chart__line"
              d={linePath(series.values, xFor, yFor)}
              fill="none"
              stroke={color}
              strokeWidth={2}
              strokeLinecap="round"
              strokeLinejoin="round"
              pointerEvents="none"
            />
            {endpoint ? (
              <circle
                className="canvas-chart__endpoint"
                cx={xFor(endpoint.valueIndex)}
                cy={endpoint.y}
                r={4}
                fill={color}
                stroke="var(--cp-surface-raised)"
                strokeWidth={2}
                pointerEvents="none"
              />
            ) : null}
            {endpoint && visibleLabels.has(seriesIndex) ? (
              <text
                className="canvas-chart__end-label"
                x={xFor(endpoint.valueIndex) + 10}
                y={endpoint.y + 4}
                fill="var(--cp-fg-2)"
                pointerEvents="none"
              >
                {formatChartValue(endpoint.value)}
              </text>
            ) : null}
          </g>
        );
      })}
    </g>
  );
}

function XAxisLabels({
  labels,
  xFor,
}: {
  labels: readonly string[];
  xFor: (index: number) => number;
}) {
  const stride = Math.max(1, Math.ceil(labels.length / 8));
  return (
    <g className="canvas-chart__x-axis">
      {labels.map((label, index) => {
        if (index % stride !== 0 && index !== labels.length - 1) return null;
        return (
          <text
            key={`${index}:${label}`}
            className="canvas-chart__x-label"
            x={xFor(index)}
            y={PLOT_TOP + PLOT_HEIGHT + 30}
            textAnchor={index === 0 ? "start" : index === labels.length - 1 ? "end" : "middle"}
            fill="var(--cp-muted)"
          >
            {boundedLabel(label, 18)}
          </text>
        );
      })}
    </g>
  );
}

function linePath(
  values: readonly (number | null)[],
  xFor: (index: number) => number,
  yFor: (value: number) => number,
): string {
  let path = "";
  let continuing = false;
  values.forEach((value, index) => {
    if (value === null) {
      continuing = false;
      return;
    }
    path += `${continuing ? " L" : "M"}${round(xFor(index))} ${round(yFor(value))}`;
    continuing = true;
  });
  return path;
}

function lastFiniteIndex(values: readonly (number | null)[]): number | null {
  for (let index = values.length - 1; index >= 0; index -= 1) {
    if (values[index] !== null) return index;
  }
  return null;
}

/** Rounded data-end and square baseline, for both positive and negative bars. */
function barPath(x: number, width: number, baseline: number, valueY: number): string {
  if (width <= 0) return "";
  const height = Math.abs(valueY - baseline);
  if (height === 0) return `M${round(x)} ${round(baseline)}h${round(width)}`;
  const radius = Math.min(4, width / 2, height);
  if (valueY < baseline) {
    return [
      `M${round(x)} ${round(baseline)}`,
      `L${round(x)} ${round(valueY + radius)}`,
      `Q${round(x)} ${round(valueY)} ${round(x + radius)} ${round(valueY)}`,
      `L${round(x + width - radius)} ${round(valueY)}`,
      `Q${round(x + width)} ${round(valueY)} ${round(x + width)} ${round(valueY + radius)}`,
      `L${round(x + width)} ${round(baseline)}Z`,
    ].join(" ");
  }
  return [
    `M${round(x)} ${round(valueY)}`,
    `L${round(x + width)} ${round(valueY)}`,
    `L${round(x + width)} ${round(baseline - radius)}`,
    `Q${round(x + width)} ${round(baseline)} ${round(x + width - radius)} ${round(baseline)}`,
    `L${round(x + radius)} ${round(baseline)}`,
    `Q${round(x)} ${round(baseline)} ${round(x)} ${round(baseline - radius)}Z`,
  ].join(" ");
}

function legendMarkStyle(chartType: string, slot: number): CSSProperties {
  return chartType === "line"
    ? { borderTopColor: chartSeriesColor(slot) }
    : { backgroundColor: chartSeriesColor(slot) };
}

function tooltipLeft(x: number): number {
  return Math.max(14, Math.min(82, (x / VIEW_WIDTH) * 100));
}

function humanizeIdentifier(value: string): string {
  const human = value.replace(/[-_]+/gu, " ").trim();
  return human ? human.charAt(0).toUpperCase() + human.slice(1) : "Chart";
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}
