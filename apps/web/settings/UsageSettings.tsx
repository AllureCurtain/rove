"use client";

import { useEffect, useMemo, useState } from "react";

import { useCopy } from "../copy/CopyProvider";
import {
  createProductApiClient,
  type ProductApiClient,
} from "../product/product-client";
import type { ProductUsageResponse } from "../product/product-api-types";
import {
  USAGE_RANGE_OPTIONS,
  buildHeatmapGrid,
  buildModelBars,
  buildTrendBars,
  formatModelCost,
  formatUsageCost,
  type UsageRangeOption,
} from "./usage-dashboard-model";

type UsageLoadState =
  | { status: "loading" }
  | { status: "error"; message: string }
  | { status: "ready"; data: ProductUsageResponse };

function formatNumber(value: number): string {
  return new Intl.NumberFormat("en-US").format(value);
}

/**
 * Cross-session usage dashboard (U8): token trend, per-model breakdown,
 * cumulative totals, and a contribution heatmap, all from the single
 * `GET /product/usage` aggregate. Charts are hand-rolled SVG on design tokens —
 * no chart dependency, matching the console's inline-SVG convention.
 */
export function UsageSettings({
  client: injected,
}: {
  /** Tests inject a stub; production leaves the default product client. */
  client?: ProductApiClient;
}) {
  const { t } = useCopy();
  const client = useMemo(
    () => injected ?? createProductApiClient(),
    [injected],
  );
  const [range, setRange] = useState<UsageRangeOption>("30d");
  const [state, setState] = useState<UsageLoadState>({ status: "loading" });

  useEffect(() => {
    let cancelled = false;
    setState({ status: "loading" });
    client
      .getProductUsage(range)
      .then((data) => {
        if (!cancelled) {
          setState({ status: "ready", data });
        }
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setState({
            status: "error",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      });
    return () => {
      cancelled = true;
    };
  }, [client, range]);

  const trend = useMemo(
    () =>
      state.status === "ready" ? buildTrendBars(state.data.days) : [],
    [state],
  );
  const models = useMemo(
    () =>
      state.status === "ready" ? buildModelBars(state.data.models) : [],
    [state],
  );
  const heatmap = useMemo(
    () =>
      state.status === "ready"
        ? buildHeatmapGrid(
            state.data.days,
            Math.max(1, Math.ceil(state.data.range_days / 7)),
          )
        : [],
    [state],
  );
  const hasUsage =
    state.status === "ready" && state.data.runs_counted > 0;

  return (
    <section className="settings-panel" aria-labelledby="usage-settings-title">
      <h1 id="usage-settings-title">{t("settings.sectionUsage")}</h1>
      <p className="lede">{t("settings.usage.lede")}</p>

      <div className="settings-card">
        <div className="settings-card__heading">
          <h2>{t("settings.usage.rangeTitle")}</h2>
          <div
            className="settings-segmented"
            role="group"
            aria-label={t("settings.usage.rangeTitle")}
          >
            {USAGE_RANGE_OPTIONS.map((option) => (
              <button
                key={option}
                type="button"
                aria-pressed={range === option}
                data-active={range === option}
                onClick={() => setRange(option)}
              >
                {t(`settings.usage.range.${option}`)}
              </button>
            ))}
          </div>
        </div>

        {state.status === "loading" ? (
          <p className="settings-inline-note" role="status">
            {t("settings.usage.loading")}
          </p>
        ) : null}

        {state.status === "error" ? (
          <div className="chat-error" role="alert">
            {t("settings.usage.loadError")}
          </div>
        ) : null}

        {state.status === "ready" && !hasUsage ? (
          <p className="settings-inline-note">{t("settings.usage.empty")}</p>
        ) : null}
      </div>

      {state.status === "ready" && hasUsage ? (
        <>
          <div className="settings-card">
            <h2>{t("settings.usage.totalsTitle")}</h2>
            <div className="inspector-kv inspector-kv--metrics usage-summary">
              <div>
                <span>{t("settings.usage.totalTokens")}</span>
                <strong>{formatNumber(state.data.totals.total_tokens)}</strong>
              </div>
              <div>
                <span>{t("settings.usage.promptTokens")}</span>
                <strong>{formatNumber(state.data.totals.prompt_tokens)}</strong>
              </div>
              <div>
                <span>{t("settings.usage.completionTokens")}</span>
                <strong>
                  {formatNumber(state.data.totals.completion_tokens)}
                </strong>
              </div>
              <div>
                <span>{t("settings.usage.cachedTokens")}</span>
                <strong>{formatNumber(state.data.totals.cached_tokens)}</strong>
              </div>
              <div>
                <span>{t("settings.usage.totalCost")}</span>
                <strong>
                  {formatUsageCost(
                    state.data.totals_cost,
                    t("settings.usage.costUnavailable"),
                  )}
                </strong>
              </div>
              <div>
                <span>{t("settings.usage.runsCounted")}</span>
                <strong>{formatNumber(state.data.runs_counted)}</strong>
              </div>
            </div>
            {state.data.totals_cost?.availability === "unpriced" ? (
              <p className="settings-inline-note">
                {t("settings.usage.unpricedNote")}
              </p>
            ) : null}
            {state.data.partial_reasons.length > 0 ? (
              <p className="settings-inline-note">
                {t("settings.usage.partialNote", {
                  count: state.data.partial_reasons.length,
                })}
              </p>
            ) : null}
          </div>

          <div className="settings-card">
            <h2>{t("settings.usage.trendTitle")}</h2>
            <TrendChart bars={trend} />
            <div className="usage-legend">
              <span data-series="prompt">
                {t("settings.usage.promptTokens")}
              </span>
              <span data-series="completion">
                {t("settings.usage.completionTokens")}
              </span>
              <span data-series="cached">
                {t("settings.usage.cachedTokens")}
              </span>
            </div>
          </div>

          <div className="settings-card">
            <h2>{t("settings.usage.modelsTitle")}</h2>
            {models.length === 0 ? (
              <p className="settings-inline-note">{t("settings.usage.empty")}</p>
            ) : (
              <div className="usage-models">
                {models.map((model) => (
                  <div className="usage-model-row" key={model.model}>
                    <div className="usage-model-row__label">
                      <strong title={model.model}>{model.model}</strong>
                      <span>
                        {t("settings.usage.modelTokens", {
                          count: formatNumber(model.totalTokens),
                        })}
                      </span>
                    </div>
                    <div className="usage-model-row__bar" aria-hidden="true">
                      <span style={{ width: `${model.share * 100}%` }} />
                    </div>
                    <span className="usage-model-row__cost">
                      {formatModelCost(
                        model.costUsd,
                        state.data.totals_cost?.currency ?? "USD",
                      )}
                    </span>
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="settings-card">
            <h2>{t("settings.usage.heatmapTitle")}</h2>
            <HeatmapGrid grid={heatmap} />
            <div className="usage-legend usage-legend--heat">
              <span>{t("settings.usage.heatLess")}</span>
              {[0, 1, 2, 3, 4].map((level) => (
                <i key={level} data-level={level} aria-hidden="true" />
              ))}
              <span>{t("settings.usage.heatMore")}</span>
            </div>
          </div>
        </>
      ) : null}
    </section>
  );
}

/**
 * Stacked daily tokens — prompt and completion stacked, cached overlaid as a
 * marker line since it is a subset of prompt rather than an additive share.
 */
function TrendChart({ bars }: { bars: ReturnType<typeof buildTrendBars> }) {
  const { t } = useCopy();
  const height = 160;
  const barGap = 3;
  const width = Math.max(bars.length * 14, 14);
  const barWidth = Math.max((width - barGap * (bars.length + 1)) / bars.length, 4);

  return (
    <svg
      className="usage-trend"
      viewBox={`0 0 ${width} ${height}`}
      role="img"
      aria-label={t("settings.usage.trendTitle")}
    >
      {bars.map((bar, index) => {
        const x = barGap + index * (barWidth + barGap);
        const totalHeight = bar.height * (height - 20);
        const promptHeight = totalHeight * bar.promptShare;
        const completionHeight = totalHeight * bar.completionShare;
        const cachedHeight = totalHeight * bar.cachedShare;
        const yBase = height - 16;
        return (
          <g key={bar.date}>
            <title>
              {`${bar.date} · ${formatNumber(bar.totalTokens)} ${t("settings.usage.tokensUnit")}`}
            </title>
            {bar.totalTokens > 0 ? (
              <>
                <rect
                  className="usage-trend__prompt"
                  x={x}
                  y={yBase - promptHeight}
                  width={barWidth}
                  height={promptHeight}
                />
                <rect
                  className="usage-trend__completion"
                  x={x}
                  y={yBase - promptHeight - completionHeight}
                  width={barWidth}
                  height={completionHeight}
                />
                {cachedHeight > 0 ? (
                  <rect
                    className="usage-trend__cached"
                    x={x}
                    y={yBase - cachedHeight}
                    width={barWidth}
                    height={Math.min(cachedHeight, promptHeight)}
                  />
                ) : null}
              </>
            ) : (
              <rect
                className="usage-trend__empty"
                x={x}
                y={yBase - 2}
                width={barWidth}
                height={2}
              />
            )}
          </g>
        );
      })}
    </svg>
  );
}

function HeatmapGrid({
  grid,
}: {
  grid: ReturnType<typeof buildHeatmapGrid>;
}) {
  const { t } = useCopy();
  const cell = 12;
  const gap = 3;
  const size = cell + gap;

  return (
    <svg
      className="usage-heatmap"
      viewBox={`0 0 ${grid.length * size} ${7 * size}`}
      role="img"
      aria-label={t("settings.usage.heatmapTitle")}
    >
      {grid.map((week, weekIndex) =>
        week.map((day, weekday) =>
          day ? (
            <rect
              key={day.date}
              className="usage-heatmap__cell"
              data-level={day.level}
              x={weekIndex * size}
              y={weekday * size}
              width={cell}
              height={cell}
              rx={2}
            >
              <title>
                {`${day.date} · ${formatNumber(day.totalTokens)} ${t("settings.usage.tokensUnit")}`}
              </title>
            </rect>
          ) : (
            <rect
              key={`empty-${weekIndex}-${weekday}`}
              className="usage-heatmap__cell usage-heatmap__cell--void"
              x={weekIndex * size}
              y={weekday * size}
              width={cell}
              height={cell}
              rx={2}
            />
          ),
        ),
      )}
    </svg>
  );
}
